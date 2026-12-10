//! AES-128 and AES-256 (FIPS 197) and AES-GCM (NIST SP 800-38D), written
//! here.
//!
//! No table is indexed by a secret and no branch depends on one, so
//! the time taken says nothing about keys or text. That rules out the
//! usual table of S-box values; instead four blocks at a time are
//! turned into eight words, word `i` holding bit `i` of each of the 64
//! bytes, and every step of the cipher is done on those words with
//! AND, XOR and shifts ("bit slicing"). The S-box is worked out as the
//! standard defines it: the inverse in GF(2^8), then the affine map.
//! It is slower than the processor's own AES instructions would be;
//! using those needs `unsafe` and is left for a later stage.

use alloc::vec::Vec;

/// Bit `i` of each of 64 bytes: bit `j` of word `i` belongs to byte `j`.
type Planes = [u64; 8];

/// Swaps the bits of `x` chosen by `mask` with those `shift` places
/// higher.
fn swap_within(x: &mut u64, mask: u64, shift: u32) {
    let t = (*x ^ (*x >> shift)) & mask;
    *x ^= t ^ (t << shift);
}

/// 64 bytes (eight words, least byte first) to planes, and back: the
/// same steps in the other order undo it.
fn pack(w: &mut Planes) {
    // In each word, bit i of byte m changes places with bit m of
    // byte i.
    for x in w.iter_mut() {
        swap_within(x, 0x00AA_00AA_00AA_00AA, 7);
        swap_within(x, 0x0000_CCCC_0000_CCCC, 14);
        swap_within(x, 0x0000_0000_F0F0_F0F0, 28);
    }
    across(w);
}

fn unpack(w: &mut Planes) {
    across(w);
    for x in w.iter_mut() {
        swap_within(x, 0x00AA_00AA_00AA_00AA, 7);
        swap_within(x, 0x0000_CCCC_0000_CCCC, 14);
        swap_within(x, 0x0000_0000_F0F0_F0F0, 28);
    }
}

/// Byte m of word k changes places with byte k of word m.
fn across(w: &mut Planes) {
    let mut step = |a: usize, b: usize, mask: u64, shift: u32| {
        let t = ((w[a] >> shift) ^ w[b]) & mask;
        w[b] ^= t;
        w[a] ^= t << shift;
    };
    for k in [0, 2, 4, 6] {
        step(k, k + 1, 0x00FF_00FF_00FF_00FF, 8);
    }
    for k in [0, 1, 4, 5] {
        step(k, k + 2, 0x0000_FFFF_0000_FFFF, 16);
    }
    for k in 0..4 {
        step(k, k + 4, 0x0000_0000_FFFF_FFFF, 32);
    }
}

/// The product of two bytes in GF(2^8) (x^8 = x^4 + x^3 + x + 1), for
/// all 64 at once.
fn gf_mul(a: &Planes, b: &Planes) -> Planes {
    let mut c = [0u64; 15];
    for i in 0..8 {
        for j in 0..8 {
            c[i + j] ^= a[i] & b[j];
        }
    }
    reduce(c)
}

fn reduce(mut c: [u64; 15]) -> Planes {
    for k in (8..15).rev() {
        let t = c[k];
        c[k - 8] ^= t;
        c[k - 7] ^= t;
        c[k - 5] ^= t;
        c[k - 4] ^= t;
    }
    let mut out = [0u64; 8];
    out.copy_from_slice(&c[..8]);
    out
}

fn gf_square(a: &Planes) -> Planes {
    let mut c = [0u64; 15];
    for i in 0..8 {
        c[2 * i] = a[i];
    }
    reduce(c)
}

/// SubBytes: each byte's inverse in GF(2^8) (its 254th power; zero
/// stays zero), then the affine map.
fn sub_bytes(q: &mut Planes) {
    let x2 = gf_square(q);
    let x3 = gf_mul(&x2, q);
    let x6 = gf_square(&x3);
    let x12 = gf_square(&x6);
    let x15 = gf_mul(&x12, &x3);
    let x30 = gf_square(&x15);
    let x60 = gf_square(&x30);
    let x120 = gf_square(&x60);
    let x240 = gf_square(&x120);
    let x252 = gf_mul(&x240, &x12);
    let inv = gf_mul(&x252, &x2);
    for i in 0..8 {
        q[i] = inv[i] ^ inv[(i + 4) % 8] ^ inv[(i + 5) % 8] ^ inv[(i + 6) % 8] ^ inv[(i + 7) % 8];
    }
    // The constant 0x63.
    q[0] = !q[0];
    q[1] = !q[1];
    q[5] = !q[5];
    q[6] = !q[6];
}

/// ShiftRows: in each block of 16 bits (byte `r + 4c` is row `r`,
/// column `c`), row `r` moves `r` columns to the left.
fn shift_rows(q: &mut Planes) {
    for x in q.iter_mut() {
        let v = *x;
        *x = (v & 0x1111_1111_1111_1111)
            | ((v & 0x2220_2220_2220_2220) >> 4)
            | ((v & 0x0002_0002_0002_0002) << 12)
            | ((v & 0x4400_4400_4400_4400) >> 8)
            | ((v & 0x0044_0044_0044_0044) << 8)
            | ((v & 0x8000_8000_8000_8000) >> 12)
            | ((v & 0x0888_0888_0888_0888) << 4);
    }
}

/// Each byte takes the place of the one `n` rows above it in its
/// column.
fn rows_up(x: u64, n: u32) -> u64 {
    let low = 0x1111_1111_1111_1111u64 * ((1u64 << (4 - n)) - 1);
    ((x >> n) & low) | ((x << (4 - n)) & !low)
}

/// MixColumns: each byte becomes 2a + 3b + c + d of its column, where
/// b, c, d are the bytes below it (round the column).
fn mix_columns(q: &mut Planes) {
    let a = *q;
    let mut t = [0u64; 8];
    let mut rest = [0u64; 8];
    for i in 0..8 {
        let b = rows_up(a[i], 1);
        t[i] = a[i] ^ b;
        rest[i] = b ^ rows_up(a[i], 2) ^ rows_up(a[i], 3);
    }
    // Twice t: every bit one place up, and the top bit comes back as
    // x^4 + x^3 + x + 1.
    q[0] = t[7] ^ rest[0];
    q[1] = t[0] ^ t[7] ^ rest[1];
    q[2] = t[1] ^ rest[2];
    q[3] = t[2] ^ t[7] ^ rest[3];
    q[4] = t[3] ^ t[7] ^ rest[4];
    q[5] = t[4] ^ rest[5];
    q[6] = t[5] ^ rest[6];
    q[7] = t[6] ^ rest[7];
}

fn load(bytes: &[u8; 64]) -> Planes {
    let mut w = [0u64; 8];
    for (x, c) in w.iter_mut().zip(bytes.as_chunks::<8>().0) {
        *x = u64::from_le_bytes(*c);
    }
    pack(&mut w);
    w
}

fn store(mut w: Planes) -> [u8; 64] {
    unpack(&mut w);
    let mut out = [0u8; 64];
    for (x, c) in w.iter().zip(out.as_chunks_mut::<8>().0) {
        *c = x.to_le_bytes();
    }
    out
}

/// A key made ready: the round keys, each as planes (the same key for
/// all four blocks).
pub struct Aes {
    rounds: Vec<Planes>,
}

impl Aes {
    /// `key` is 16 or 32 bytes (AES-128, AES-256); anything else is
    /// refused.
    pub fn new(key: &[u8]) -> Option<Aes> {
        let nk = match key.len() {
            16 => 4,
            32 => 8,
            _ => return None,
        };
        let rounds = nk + 6;
        // The key schedule, in words of four bytes.
        let mut w: Vec<[u8; 4]> = key.as_chunks::<4>().0.to_vec();
        let sub = |word: [u8; 4]| -> [u8; 4] {
            let mut bytes = [0u8; 64];
            bytes[..4].copy_from_slice(&word);
            let mut q = load(&bytes);
            sub_bytes(&mut q);
            let out = store(q);
            [out[0], out[1], out[2], out[3]]
        };
        let mut rcon = 1u8;
        for i in nk..4 * (rounds + 1) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = sub([t[1], t[2], t[3], t[0]]);
                t[0] ^= rcon;
                // Twice rcon in GF(2^8), without a branch.
                rcon = (rcon << 1) ^ (0x1b & 0u8.wrapping_sub(rcon >> 7));
            } else if nk == 8 && i % nk == 4 {
                t = sub(t);
            }
            let prev = w[i - nk];
            w.push([
                prev[0] ^ t[0],
                prev[1] ^ t[1],
                prev[2] ^ t[2],
                prev[3] ^ t[3],
            ]);
        }
        let rounds = w
            .as_chunks::<4>()
            .0
            .iter()
            .map(|k| {
                let mut bytes = [0u8; 64];
                for (dst, word) in bytes
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(k.iter().cycle())
                {
                    *dst = *word;
                }
                load(&bytes)
            })
            .collect();
        Some(Aes { rounds })
    }

    /// Enciphers four blocks.
    pub fn encrypt4(&self, blocks: &[u8; 64]) -> [u8; 64] {
        let mut q = load(blocks);
        let last = self.rounds.len() - 1;
        for (r, key) in self.rounds.iter().enumerate() {
            if r > 0 {
                sub_bytes(&mut q);
                shift_rows(&mut q);
                if r < last {
                    mix_columns(&mut q);
                }
            }
            for (x, k) in q.iter_mut().zip(key) {
                *x ^= k;
            }
        }
        store(q)
    }

    /// Enciphers one block.
    pub fn encrypt(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut four = [0u8; 64];
        four[..16].copy_from_slice(block);
        let out = self.encrypt4(&four);
        let mut one = [0u8; 16];
        one.copy_from_slice(&out[..16]);
        one
    }
}

/// The product of two polynomials over GF(2) of 64 terms each.
///
/// Whole-number multiplication is used, on every fifth bit at a time:
/// with at most 13 bits set in each factor a column's sum stays under
/// 16, so it cannot reach the next bit of its own fifth, and the bits
/// between are thrown away.
fn clmul64(a: u64, b: u64) -> u128 {
    /// Every fifth bit.
    const M: u128 = {
        let mut m = 0u128;
        let mut t = 0;
        while t < 128 {
            m |= 1 << t;
            t += 5;
        }
        m
    };
    let mut x = [0u128; 5];
    let mut y = [0u128; 5];
    for k in 0..5 {
        x[k] = u128::from(a) & (M << k);
        y[k] = u128::from(b) & (M << k);
    }
    let mut out = 0u128;
    for k in 0..5 {
        let mut c = 0u128;
        for i in 0..5 {
            c ^= x[i].wrapping_mul(y[(k + 5 - i) % 5]);
        }
        out |= c & (M << k);
    }
    out
}

/// GHASH (SP 800-38D §6.4) under the key `h`.
struct Ghash {
    /// The key and the sum so far, bits turned round so that the term
    /// x^i is bit i.
    h: u128,
    y: u128,
}

impl Ghash {
    fn new(h: [u8; 16]) -> Ghash {
        Ghash {
            h: u128::from_be_bytes(h).reverse_bits(),
            y: 0,
        }
    }

    fn block(&mut self, block: &[u8; 16]) {
        let x = self.y ^ u128::from_be_bytes(*block).reverse_bits();
        let (x0, x1) = (x as u64, (x >> 64) as u64);
        let (h0, h1) = (self.h as u64, (self.h >> 64) as u64);
        let z0 = clmul64(x0, h0);
        let z2 = clmul64(x1, h1);
        let z1 = clmul64(x0 ^ x1, h0 ^ h1) ^ z0 ^ z2;
        let lo = z0 ^ (z1 << 64);
        let hi = z2 ^ (z1 >> 64);
        // x^128 = x^7 + x^2 + x + 1.
        let over = (hi >> 127) ^ (hi >> 126) ^ (hi >> 121);
        self.y = lo
            ^ hi
            ^ (hi << 1)
            ^ (hi << 2)
            ^ (hi << 7)
            ^ over
            ^ (over << 1)
            ^ (over << 2)
            ^ (over << 7);
    }

    /// `data`, the last block filled up with zeros.
    fn update(&mut self, data: &[u8]) {
        for c in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..c.len()].copy_from_slice(c);
            self.block(&b);
        }
    }

    fn sum(&self) -> [u8; 16] {
        self.y.reverse_bits().to_be_bytes()
    }
}

/// AES-GCM with a 96-bit nonce and a 128-bit tag.
pub struct Gcm {
    aes: Aes,
    h: [u8; 16],
}

impl Gcm {
    pub fn new(key: &[u8]) -> Option<Gcm> {
        let aes = Aes::new(key)?;
        let h = aes.encrypt(&[0u8; 16]);
        Some(Gcm { aes, h })
    }

    /// XORs the key stream into `data`: counter blocks from 2 on.
    fn ctr(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let mut counter = 2u32;
        for chunk in data.chunks_mut(64) {
            let mut blocks = [0u8; 64];
            for b in blocks.as_chunks_mut::<16>().0 {
                b[..12].copy_from_slice(nonce);
                b[12..].copy_from_slice(&counter.to_be_bytes());
                counter = counter.wrapping_add(1);
            }
            let stream = self.aes.encrypt4(&blocks);
            for (d, s) in chunk.iter_mut().zip(stream) {
                *d ^= s;
            }
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], cipher: &[u8]) -> [u8; 16] {
        let mut g = Ghash::new(self.h);
        g.update(aad);
        g.update(cipher);
        let mut lens = [0u8; 16];
        lens[..8].copy_from_slice(&(aad.len() as u64 * 8).to_be_bytes());
        lens[8..].copy_from_slice(&(cipher.len() as u64 * 8).to_be_bytes());
        g.block(&lens);
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        let mask = self.aes.encrypt(&j0);
        let mut tag = g.sum();
        for (t, m) in tag.iter_mut().zip(mask) {
            *t ^= m;
        }
        tag
    }

    /// The text enciphered, with its tag after it.
    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plain: &[u8]) -> Vec<u8> {
        let mut out = plain.to_vec();
        self.ctr(nonce, &mut out);
        let tag = self.tag(nonce, aad, &out);
        out.extend_from_slice(&tag);
        out
    }

    /// The text of `sealed` if its tag is right.
    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        let at = sealed.len().checked_sub(16)?;
        let (cipher, tag) = sealed.split_at(at);
        let want = self.tag(nonce, aad, cipher);
        // Every byte is compared, whatever the first ones say.
        let diff = want.iter().zip(tag).fold(0u8, |d, (a, b)| d | (a ^ b));
        if diff != 0 {
            return None;
        }
        let mut out = cipher.to_vec();
        self.ctr(nonce, &mut out);
        Some(out)
    }
}

/// The steps above, one byte at a time and plainly, to check the
/// sliced ones against.
#[cfg(test)]
pub(crate) mod plain {
    fn mul(mut a: u8, mut b: u8) -> u8 {
        let mut p = 0;
        while b != 0 {
            if b & 1 != 0 {
                p ^= a;
            }
            a = (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 };
            b >>= 1;
        }
        p
    }

    pub fn sbox(x: u8) -> u8 {
        let mut inv = 0;
        for c in 1..=255u8 {
            if x != 0 && mul(x, c) == 1 {
                inv = c;
            }
        }
        inv ^ inv.rotate_left(1)
            ^ inv.rotate_left(2)
            ^ inv.rotate_left(3)
            ^ inv.rotate_left(4)
            ^ 0x63
    }

    pub fn shift_rows(s: &[u8; 16]) -> [u8; 16] {
        let mut out = [0u8; 16];
        for r in 0..4 {
            for c in 0..4 {
                out[r + 4 * c] = s[r + 4 * ((c + r) % 4)];
            }
        }
        out
    }

    pub fn mix_columns(s: &[u8; 16]) -> [u8; 16] {
        let mut out = [0u8; 16];
        for c in 0..4 {
            for r in 0..4 {
                let at = |k: usize| s[(r + k) % 4 + 4 * c];
                out[r + 4 * c] = mul(at(0), 2) ^ mul(at(1), 3) ^ at(2) ^ at(3);
            }
        }
        out
    }

    /// The whole 64 bytes through one step of the sliced code.
    pub fn sliced(bytes: &[u8; 64], step: u8) -> [u8; 64] {
        let mut q = super::load(bytes);
        match step {
            0 => {}
            1 => super::sub_bytes(&mut q),
            2 => super::shift_rows(&mut q),
            _ => super::mix_columns(&mut q),
        }
        super::store(q)
    }

    pub fn clmul(a: u64, b: u64) -> u128 {
        let mut out = 0u128;
        for i in 0..64 {
            if (b >> i) & 1 == 1 {
                out ^= u128::from(a) << i;
            }
        }
        out
    }

    pub fn clmul_fast(a: u64, b: u64) -> u128 {
        super::clmul64(a, b)
    }
}
