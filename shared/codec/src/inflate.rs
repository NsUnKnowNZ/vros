//! Inflate: deflate data undone (RFC 1951), and the zlib (RFC 1950) and
//! gzip (RFC 1952) wrappers with their checksums.
//!
//! [`Inflater`] gives its output a piece at a time, so the PNG reader
//! holds a megabyte of rows instead of the whole picture twice;
//! [`inflate`], [`zlib`] and [`gzip`] give it all at once, up to a limit.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::Error;

/// Codes up to this long are read with one table look-up.
const FAST: u32 = 10;
/// The longest code deflate has.
const LONGEST: usize = 15;
/// How far back a copy may reach.
pub const WINDOW: usize = 32768;

/// The input, read a bit at a time from the low end.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    /// Bits in `acc` that count.
    n: u32,
    /// Zero bytes put in `acc` after the data ended.
    pad: u32,
}

impl Bits<'_> {
    /// Brings `acc` to 56 bits or more.
    fn fill(&mut self) {
        if let Some(w) = self.data.get(self.pos..).and_then(|d| d.first_chunk::<8>()) {
            self.acc |= u64::from_le_bytes(*w) << self.n;
            self.pos += ((63 - self.n) >> 3) as usize;
            self.n |= 56;
            return;
        }
        while self.n <= 56 {
            let b = match self.data.get(self.pos) {
                Some(&b) => {
                    self.pos += 1;
                    b
                }
                None => {
                    self.pad += 1;
                    0
                }
            };
            self.acc |= u64::from(b) << self.n;
            self.n += 8;
        }
    }

    fn drop(&mut self, k: u32) {
        self.acc >>= k;
        self.n -= k;
    }

    fn take(&mut self, k: u32) -> usize {
        let v = self.acc & ((1 << k) - 1);
        self.drop(k);
        v as usize
    }

    /// Bits were used that the data did not have.
    fn overrun(&self) -> bool {
        self.pad * 8 > self.n
    }
}

/// One Huffman code: a table for the short codes, and the counts and
/// sorted symbols for the long ones.
struct Huff {
    /// `symbol << 4 | length` for each `FAST` bits a short code can start
    /// with; 0 where the code is longer.
    fast: [u16; 1 << FAST],
    count: [u16; LONGEST + 1],
    symbol: [u16; 288],
}

impl Huff {
    fn empty() -> Box<Huff> {
        Box::new(Huff {
            fast: [0; 1 << FAST],
            count: [0; LONGEST + 1],
            symbol: [0; 288],
        })
    }

    fn set(&mut self, lengths: &[u8]) -> Result<(), Error> {
        self.fast = [0; 1 << FAST];
        self.count = [0; LONGEST + 1];
        for &l in lengths {
            self.count[usize::from(l)] += 1;
        }
        self.count[0] = 0;
        let codes: u32 = self.count.iter().map(|&c| u32::from(c)).sum();
        let mut left = 1i32;
        for &count in &self.count[1..] {
            left = (left << 1) - i32::from(count);
            if left < 0 {
                return Err(Error::Damaged(
                    "deflate: more codes than their lengths allow",
                ));
            }
        }
        // A code with gaps is only allowed when it is one code of one bit
        // (or nothing at all: a block with no copies).
        if left > 0 && !(codes == 0 || (codes == 1 && self.count[1] == 1)) {
            return Err(Error::Damaged("deflate: a code with gaps"));
        }
        let mut at = [0u16; LONGEST + 2];
        for len in 1..=LONGEST {
            at[len + 1] = at[len] + self.count[len];
        }
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                let slot = &mut at[usize::from(l)];
                self.symbol[usize::from(*slot)] = sym as u16;
                *slot += 1;
            }
        }
        let mut code = 0u32;
        let mut index = 0;
        for len in 1..=FAST {
            for _ in 0..self.count[len as usize] {
                let entry = self.symbol[index] << 4 | len as u16;
                index += 1;
                let mut i = (code.reverse_bits() >> (32 - len)) as usize;
                while i < 1 << FAST {
                    self.fast[i] = entry;
                    i += 1 << len;
                }
                code += 1;
            }
            code <<= 1;
        }
        Ok(())
    }

    /// The next symbol. `bits` holds 15 bits or more.
    fn decode(&self, bits: &mut Bits) -> Result<usize, Error> {
        let e = self.fast[(bits.acc & ((1 << FAST) - 1)) as usize];
        if e != 0 {
            bits.drop(u32::from(e & 15));
            return Ok(usize::from(e >> 4));
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        let mut acc = bits.acc;
        for len in 1..=LONGEST {
            code |= (acc & 1) as i32;
            acc >>= 1;
            let count = i32::from(self.count[len]);
            if code - count < first {
                bits.drop(len as u32);
                return Ok(usize::from(self.symbol[(index + code - first) as usize]));
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(Error::Damaged("deflate: a code that stands for nothing"))
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// The order the lengths of the length code come in.
const ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

enum State {
    /// Before a block's first three bits.
    Head,
    /// In a stored block with this many bytes to go.
    Stored(usize),
    /// In a block of codes.
    Codes,
    Done,
}

/// Deflate data being undone, a piece at a time.
pub struct Inflater<'a> {
    bits: Bits<'a>,
    state: State,
    last: bool,
    lit: Box<Huff>,
    dist: Box<Huff>,
    out: Vec<u8>,
}

impl<'a> Inflater<'a> {
    pub fn new(data: &'a [u8]) -> Inflater<'a> {
        Inflater {
            bits: Bits {
                data,
                pos: 0,
                acc: 0,
                n: 0,
                pad: 0,
            },
            state: State::Head,
            last: false,
            lit: Huff::empty(),
            dist: Huff::empty(),
            out: Vec::new(),
        }
    }

    /// What has come out and was not forgotten.
    pub fn out(&self) -> &[u8] {
        &self.out
    }

    /// Gives up the output.
    pub fn into_out(self) -> Vec<u8> {
        self.out
    }

    /// Drops up to `n` bytes from the front of the output, keeping what
    /// later copies may reach back to. Says how many went.
    pub fn forget(&mut self, n: usize) -> usize {
        let n = n.min(self.out.len().saturating_sub(WINDOW));
        self.out.drain(..n);
        n
    }

    /// Bytes of the input used so far (once done: the whole stream,
    /// rounded up to a byte).
    pub fn used(&self) -> usize {
        let held = (self.bits.n / 8).saturating_sub(self.bits.pad) as usize;
        self.bits.pos.saturating_sub(held)
    }

    /// Goes on until the output is `upto` bytes long or the stream ends
    /// (it may run up to 257 bytes past `upto`). True when it ended.
    pub fn more(&mut self, upto: usize) -> Result<bool, Error> {
        loop {
            match self.state {
                State::Done => return Ok(true),
                State::Head => self.head()?,
                State::Stored(left) => {
                    if left > 0 && self.out.len() >= upto {
                        return Ok(false);
                    }
                    let n = left.min(upto.saturating_sub(self.out.len()));
                    let from = self.bits.pos;
                    let bytes = self.bits.data.get(from..from + n).ok_or(Error::Short)?;
                    self.out.extend_from_slice(bytes);
                    self.bits.pos += n;
                    self.state = if left == n {
                        self.after()
                    } else {
                        State::Stored(left - n)
                    };
                }
                State::Codes => {
                    let ended = self.codes(upto)?;
                    // Nothing made from bits the data did not have is
                    // handed on.
                    if self.bits.overrun() {
                        return Err(Error::Short);
                    }
                    if !ended {
                        return Ok(false);
                    }
                    self.state = self.after();
                }
            }
        }
    }

    fn after(&self) -> State {
        if self.last { State::Done } else { State::Head }
    }

    fn head(&mut self) -> Result<(), Error> {
        let b = &mut self.bits;
        b.fill();
        self.last = b.take(1) == 1;
        let kind = b.take(2);
        if b.overrun() {
            return Err(Error::Short);
        }
        match kind {
            0 => {
                // Stored: the rest of this byte is skipped, then a length
                // and its complement, then the bytes themselves.
                b.drop(b.n % 8);
                let held = (b.n / 8).checked_sub(b.pad).ok_or(Error::Short)? as usize;
                let start = b.pos - held;
                (b.acc, b.n, b.pad) = (0, 0, 0);
                let h = b.data.get(start..start + 4).ok_or(Error::Short)?;
                let len = u16::from_le_bytes([h[0], h[1]]);
                if len != !u16::from_le_bytes([h[2], h[3]]) {
                    return Err(Error::Damaged(
                        "deflate: a stored block's two lengths differ",
                    ));
                }
                b.pos = start + 4;
                self.state = State::Stored(usize::from(len));
            }
            1 => {
                let mut lens = [8u8; 288];
                lens[144..256].fill(9);
                lens[256..280].fill(7);
                self.lit.set(&lens)?;
                // Thirty-two distance codes fill five bits; the last two
                // stand for nothing and are refused when met.
                self.dist.set(&[5; 32])?;
                self.state = State::Codes;
            }
            2 => {
                self.dynamic()?;
                self.state = State::Codes;
            }
            _ => return Err(Error::Damaged("deflate: a block of no known kind")),
        }
        Ok(())
    }

    /// Reads a block's own two codes.
    fn dynamic(&mut self) -> Result<(), Error> {
        let b = &mut self.bits;
        let lits = b.take(5) + 257;
        let dists = b.take(5) + 1;
        let n = b.take(4) + 4;
        if lits > 286 || dists > 30 {
            return Err(Error::Damaged("deflate: too many codes"));
        }
        let mut first = [0u8; 19];
        for &slot in &ORDER[..n] {
            if b.n < 3 {
                b.fill();
            }
            first[slot] = b.take(3) as u8;
        }
        // The code for the lengths uses the literal table for a moment.
        self.lit.set(&first)?;
        let mut lens = [0u8; 286 + 30];
        let total = lits + dists;
        let mut i = 0;
        while i < total {
            if b.n < 32 {
                b.fill();
            }
            if b.overrun() {
                return Err(Error::Short);
            }
            let sym = self.lit.decode(b)?;
            let (value, times) = match sym {
                0..=15 => (sym as u8, 1),
                16 => {
                    if i == 0 {
                        return Err(Error::Damaged("deflate: a repeat with nothing before it"));
                    }
                    (lens[i - 1], 3 + b.take(2))
                }
                17 => (0, 3 + b.take(3)),
                _ => (0, 11 + b.take(7)),
            };
            let run = lens
                .get_mut(i..i + times)
                .filter(|_| i + times <= total)
                .ok_or(Error::Damaged("deflate: more lengths than codes"))?;
            run.fill(value);
            i += times;
        }
        if lens[256] == 0 {
            return Err(Error::Damaged("deflate: a block with no end"));
        }
        self.lit.set(&lens[..lits])?;
        self.dist.set(&lens[lits..total])
    }

    /// Literals and copies until the block ends (true) or the output is
    /// `upto` long (false).
    fn codes(&mut self, upto: usize) -> Result<bool, Error> {
        let Inflater {
            bits: b,
            lit,
            dist,
            out,
            ..
        } = self;
        loop {
            if out.len() >= upto {
                return Ok(false);
            }
            // A code is at most 15 bits; a filling brings 56, so several
            // literals go by between fillings.
            if b.n < 15 {
                b.fill();
                if b.overrun() {
                    return Err(Error::Short);
                }
            }
            let sym = lit.decode(b)?;
            if sym < 256 {
                out.push(sym as u8);
                continue;
            }
            if sym == 256 {
                return Ok(true);
            }
            // A length's extra bits, a distance code and its extra bits:
            // 5 + 15 + 13.
            if b.n < 33 {
                b.fill();
                if b.overrun() {
                    return Err(Error::Short);
                }
            }
            let i = sym - 257;
            if i >= 29 {
                return Err(Error::Damaged("deflate: a length that does not exist"));
            }
            let len = usize::from(LEN_BASE[i]) + b.take(u32::from(LEN_EXTRA[i]));
            let i = dist.decode(b)?;
            if i >= 30 {
                return Err(Error::Damaged("deflate: a distance that does not exist"));
            }
            let d = usize::from(DIST_BASE[i]) + b.take(u32::from(DIST_EXTRA[i]));
            if d > out.len() {
                return Err(Error::Damaged("deflate: a copy from before the start"));
            }
            let start = out.len() - d;
            if d >= len {
                out.extend_from_within(start..start + len);
            } else if d == 1 {
                let v = out[start];
                out.resize(out.len() + len, v);
            } else {
                for k in start..start + len {
                    let v = out[k];
                    out.push(v);
                }
            }
        }
    }
}

/// Undoes bare deflate data. Says how many bytes of `data` it was.
pub fn inflate(data: &[u8], max: usize) -> Result<(Vec<u8>, usize), Error> {
    let mut inf = Inflater::new(data);
    let done = inf.more(max.saturating_add(1))?;
    if inf.out.len() > max || !done {
        return Err(Error::TooLarge);
    }
    let used = inf.used();
    Ok((inf.into_out(), used))
}

/// Whether `head` is a zlib header (RFC 1950 §2.2) this crate reads.
pub fn zlib_header(head: [u8; 2]) -> Result<(), Error> {
    if head[0] & 15 != 8 || head[0] >> 4 > 7 || u16::from_be_bytes(head) % 31 != 0 {
        return Err(Error::Damaged("zlib: not a zlib header"));
    }
    if head[1] & 0x20 != 0 {
        return Err(Error::Unsupported("zlib data that needs a dictionary"));
    }
    Ok(())
}

/// Undoes zlib data: a two-byte header, deflate, an Adler-32.
pub fn zlib(data: &[u8], max: usize) -> Result<Vec<u8>, Error> {
    let (head, rest) = data.split_first_chunk::<2>().ok_or(Error::Short)?;
    zlib_header(*head)?;
    let (out, used) = inflate(rest, max)?;
    let sum = rest
        .get(used..)
        .and_then(|r| r.first_chunk::<4>())
        .ok_or(Error::Short)?;
    let mut adler = Adler::new();
    adler.update(&out);
    if adler.sum() != u32::from_be_bytes(*sum) {
        return Err(Error::Damaged("zlib: the data does not match its checksum"));
    }
    Ok(out)
}

/// Undoes gzip data: a header, deflate, a CRC-32 and the length.
pub fn gzip(data: &[u8], max: usize) -> Result<Vec<u8>, Error> {
    let head = data.first_chunk::<10>().ok_or(Error::Short)?;
    if head[0] != 0x1F || head[1] != 0x8B {
        return Err(Error::Damaged("gzip: not a gzip header"));
    }
    if head[2] != 8 {
        return Err(Error::Unsupported("gzip data packed some other way"));
    }
    let flags = head[3];
    let mut at = 10;
    if flags & 4 != 0 {
        let n = data
            .get(at..)
            .and_then(|d| d.first_chunk::<2>())
            .ok_or(Error::Short)?;
        at += 2 + usize::from(u16::from_le_bytes(*n));
    }
    // A file name, then a comment, each ended by a zero byte.
    for bit in [8, 16] {
        if flags & bit != 0 {
            let rest = data.get(at..).ok_or(Error::Short)?;
            at += rest.iter().position(|&b| b == 0).ok_or(Error::Short)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    let rest = data.get(at..).ok_or(Error::Short)?;
    let (out, used) = inflate(rest, max)?;
    let tail = rest
        .get(used..)
        .and_then(|r| r.first_chunk::<8>())
        .ok_or(Error::Short)?;
    let (sum, len) = (
        u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]),
        u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]),
    );
    if crc32(0, &out) != sum || out.len() as u32 != len {
        return Err(Error::Damaged("gzip: the data does not match its checksum"));
    }
    Ok(out)
}

/// The Adler-32 of zlib (RFC 1950 §8.2), fed in pieces.
pub struct Adler {
    a: u32,
    b: u32,
}

impl Adler {
    pub fn new() -> Adler {
        Adler { a: 1, b: 0 }
    }

    pub fn update(&mut self, data: &[u8]) {
        // 5552 bytes is the most the two sums take before they must be
        // brought back under 65521.
        for piece in data.chunks(5552) {
            for &byte in piece {
                self.a += u32::from(byte);
                self.b += self.a;
            }
            self.a %= 65521;
            self.b %= 65521;
        }
    }

    pub fn sum(&self) -> u32 {
        self.b << 16 | self.a
    }
}

impl Default for Adler {
    fn default() -> Adler {
        Adler::new()
    }
}

const CRC: [[u32; 256]; 4] = {
    let mut t = [[0u32; 256]; 4];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 {
        let mut k = 1;
        while k < 4 {
            t[k][i] = (t[k - 1][i] >> 8) ^ t[0][(t[k - 1][i] & 255) as usize];
            k += 1;
        }
        i += 1;
    }
    t
};

/// The CRC-32 of gzip and PNG, carried on from `crc` (0 to start).
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    let (words, rest) = data.as_chunks::<4>();
    for w in words {
        c ^= u32::from_le_bytes(*w);
        c = CRC[3][(c & 255) as usize]
            ^ CRC[2][(c >> 8 & 255) as usize]
            ^ CRC[1][(c >> 16 & 255) as usize]
            ^ CRC[0][(c >> 24) as usize];
    }
    for &b in rest {
        c = CRC[0][((c ^ u32::from(b)) & 255) as usize] ^ (c >> 8);
    }
    !c
}
