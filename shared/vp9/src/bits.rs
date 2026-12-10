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
    /// When set, bits come from here instead of from `data`.
    #[cfg(feature = "generate")]
    script: Option<Script>,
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
            #[cfg(feature = "generate")]
            script: None,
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
        #[cfg(feature = "generate")]
        if let Some(script) = &mut self.script {
            return script.choose(p);
        }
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

#[cfg(feature = "generate")]
pub use generate::*;

/// Writing streams (the `generate` feature): a decoder whose bits are
/// made up as it asks for them, and the encoder that turns the record of
/// those bits into data a decoder reads the same bits from.
#[cfg(feature = "generate")]
mod generate {
    use super::BoolDecoder;
    use alloc::vec::Vec;

    /// A small random number generator (xorshift64*): the same seed gives
    /// the same stream on every machine.
    #[derive(Clone)]
    pub struct Rng(u64);

    impl Rng {
        pub fn new(seed: u64) -> Self {
            Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
        }

        pub fn bits(&mut self) -> u32 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32
        }

        /// A number below `n`.
        pub fn below(&mut self, n: u32) -> u32 {
            self.bits() % n.max(1)
        }

        /// True `num` times in `den`.
        pub fn chance(&mut self, num: u32, den: u32) -> bool {
            self.below(den) < num
        }

        /// A number from `low` to `high`, both included.
        pub fn range(&mut self, low: u32, high: u32) -> u32 {
            low + self.below(high - low + 1)
        }
    }

    /// The source of made-up bits, and the record of them.
    pub struct Script {
        pub rng: Rng,
        /// Each bit decided, with the probability it was asked with.
        pub log: Vec<(u8, bool)>,
        /// While coefficients are read (`calm`), ones are at most this
        /// likely (of 256): large coefficients overflow the transforms,
        /// which the format forbids.
        pub cap: u32,
        /// And at least this likely, for pictures with more in them than
        /// the probabilities alone would give.
        pub floor: u32,
        pub calm: bool,
        /// Of eight bits outside coefficients, how many are a coin toss
        /// instead of following the probability: reaches unlikely paths.
        pub wild: u32,
    }

    impl Script {
        pub fn new(rng: Rng, cap: u32, floor: u32, wild: u32) -> Self {
            Self {
                rng,
                log: Vec::new(),
                cap,
                floor,
                calm: false,
                wild,
            }
        }

        pub fn choose(&mut self, p: u8) -> bool {
            let r = self.rng.bits();
            let mut ones = 256 - u32::from(p);
            if self.calm {
                ones = ones.min(self.cap).max(self.floor);
            } else if (r >> 16) % 8 < self.wild {
                ones = 128;
            }
            let bit = (r & 255) < ones;
            self.log.push((p, bit));
            bit
        }
    }

    impl BoolDecoder<'_> {
        /// A decoder that makes its bits up.
        pub fn scripted(script: Script) -> Self {
            Self {
                data: &[],
                pos: 0,
                value: 0,
                bits: 0,
                range: 255,
                script: Some(script),
            }
        }

        /// Tells the script that coefficients are being read, or no
        /// longer.
        pub fn calm(&mut self, on: bool) {
            if let Some(script) = &mut self.script {
                script.calm = on;
            }
        }

        /// The data that makes a decoder read the bits this one made up.
        pub fn written(self) -> Vec<u8> {
            encode(&self.script.map(|s| s.log).unwrap_or_default())
        }
    }

    /// The Boolean encoder: the inverse of [`BoolDecoder::read`], with
    /// the marker bit every coded part starts with.
    pub fn encode(log: &[(u8, bool)]) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        // `low` is the lower end of the range of codes that decode to the
        // bits so far, as far as it is not written out yet: eight bits,
        // `shifts` more bits above them, and a carry above those.
        let (mut low, mut range, mut shifts) = (0u32, 255u32, 0u32);
        fn flush(out: &mut Vec<u8>, low: &mut u32) {
            if *low >> 16 != 0 {
                for byte in out.iter_mut().rev() {
                    if *byte == 0xff {
                        *byte = 0;
                    } else {
                        *byte += 1;
                        break;
                    }
                }
            }
            out.push((*low >> 8) as u8);
            *low &= 0xff;
        }
        for &(p, bit) in core::iter::once(&(128u8, false)).chain(log) {
            let split = 1 + (((range - 1) * u32::from(p)) >> 8);
            if bit {
                low += split;
                range -= split;
            } else {
                range = split;
            }
            while range < 128 {
                range <<= 1;
                low <<= 1;
                shifts += 1;
                if shifts == 8 {
                    flush(&mut out, &mut low);
                    shifts = 0;
                }
            }
        }
        low <<= 8 - shifts;
        flush(&mut out, &mut low);
        out.push(low as u8);
        // Room for a decoder that looks a little ahead.
        out.push(0);
        out
    }

    /// Bits from most significant to least, as the uncompressed header
    /// is written.
    #[derive(Default)]
    pub struct BitWriter {
        pub bytes: Vec<u8>,
        used: u32,
    }

    impl BitWriter {
        pub fn put(&mut self, value: u32, bits: u32) {
            for i in (0..bits).rev() {
                if self.used == 0 {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= (((value >> i) & 1) as u8) << (7 - self.used);
                self.used = (self.used + 1) & 7;
            }
        }

        pub fn flag(&mut self, on: bool) {
            self.put(u32::from(on), 1);
        }

        /// `s(n)`: the size of the number, then its sign.
        pub fn signed(&mut self, value: i32, bits: u32) {
            self.put(value.unsigned_abs(), bits);
            self.flag(value < 0);
        }
    }
}
