//! Reading bits: plain bits for the uncompressed header (specification
//! section 9.1) and the Boolean decoder everything else is coded with
//! (section 9.2).

/// Bits from most significant to least, as `f(n)` reads them.
pub struct BitReader<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// One bit; `None` past the end.
    pub fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos >> 3)?;
        let bit = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Some(u32::from(bit))
    }

    /// `n` bits (at most 32) as a number.
    pub fn bits(&mut self, n: u32) -> Option<u32> {
        let mut x = 0u32;
        for _ in 0..n {
            x = (x << 1) | self.bit()?;
        }
        Some(x)
    }

    /// `s(n)`: `n` bits of magnitude, then a sign bit.
    pub fn signed(&mut self, n: u32) -> Option<i32> {
        let value = self.bits(n)? as i32;
        Some(if self.bit()? == 1 { -value } else { value })
    }

    /// Bytes read so far, counting a started byte as read.
    pub fn bytes_read(&self) -> usize {
        self.pos.div_ceil(8)
    }
}

/// The Boolean decoder (an arithmetic decoder of single bits with a given
/// probability of zero).
///
/// `value` holds the coded bits left-aligned: its top eight bits are the
/// specification's `BoolValue`. Bits past the end of the data read as
/// zero, as the specification's padding rule says.
pub struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u64,
    /// Valid bits in `value`.
    bits: i32,
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    /// Starts on `data`; `None` if it is empty or its marker bit is set.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        if data.is_empty() {
            return None;
        }
        let mut d = Self {
            data,
            pos: 0,
            value: 0,
            bits: 0,
            range: 255,
        };
        d.fill();
        if d.read(128) { None } else { Some(d) }
    }

    fn fill(&mut self) {
        while self.bits <= 56 {
            match self.data.get(self.pos) {
                Some(&b) => {
                    self.value |= u64::from(b) << (56 - self.bits);
                    self.pos += 1;
                    self.bits += 8;
                }
                None => {
                    // Nothing more to load: zeros from here on.
                    self.bits = i32::MAX / 2;
                    return;
                }
            }
        }
    }

    /// One bit whose probability of being zero is `p`/256.
    #[inline]
    pub fn read(&mut self, p: u8) -> bool {
        let split = 1 + (((self.range - 1) * u32::from(p)) >> 8);
        if self.bits < 8 {
            self.fill();
        }
        let big = u64::from(split) << 56;
        let bit = self.value >= big;
        if bit {
            self.range -= split;
            self.value -= big;
        } else {
            self.range = split;
        }
        // `range` is 1..=255: bring it back to 128..=255.
        let shift = self.range.leading_zeros() - 24;
        self.range <<= shift;
        self.value <<= shift;
        self.bits -= shift as i32;
        bit
    }

    /// `L(n)`: `n` bits of even probability, most significant first.
    pub fn literal(&mut self, n: u32) -> u32 {
        let mut x = 0;
        for _ in 0..n {
            x = (x << 1) | u32::from(self.read(128));
        }
        x
    }

    /// A value coded with `tree` (section 9.3.3): entries above zero are
    /// the next index, the others are minus the value; `probs[i >> 1]` is
    /// the probability at index `i`.
    #[inline]
    pub fn tree(&mut self, tree: &[i8], probs: &[u8]) -> usize {
        let mut n = 0usize;
        loop {
            let next = tree[n + usize::from(self.read(probs[n >> 1]))];
            if next <= 0 {
                return (-next) as usize;
            }
            n = next as usize;
        }
    }
}
