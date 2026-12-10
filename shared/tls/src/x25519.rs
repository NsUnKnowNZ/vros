//! X25519 (RFC 7748): the key agreement TLS 1.3 uses here, written
//! here.
//!
//! Numbers modulo 2^255 - 19 are five limbs of 51 bits. Nothing secret
//! decides a branch or an index: the ladder does the same work for
//! every key, and the swap it needs is done with a mask.

/// A number modulo 2^255 - 19, in limbs of 51 bits (each may be a
/// little over between operations).
#[derive(Clone, Copy)]
struct Fe([u64; 5]);

const MASK: u64 = (1 << 51) - 1;

impl Fe {
    const ZERO: Fe = Fe([0; 5]);
    const ONE: Fe = Fe([1, 0, 0, 0, 0]);

    /// Reads 32 bytes, least first; the top bit is left out, as the
    /// RFC says.
    fn from_bytes(b: &[u8; 32]) -> Fe {
        let w = |i: usize| {
            let mut v = [0u8; 8];
            v.copy_from_slice(&b[i..i + 8]);
            u64::from_le_bytes(v)
        };
        Fe([
            w(0) & MASK,
            (w(6) >> 3) & MASK,
            (w(12) >> 6) & MASK,
            (w(19) >> 1) & MASK,
            (w(24) >> 12) & MASK,
        ])
    }

    /// The one value below 2^255 - 19 that this is, as 32 bytes.
    fn to_bytes(self) -> [u8; 32] {
        let mut h = self.carried().0;
        // Add 19; if that reaches 2^255 the number was p or more, and
        // taking the low 255 bits of the sum takes p away.
        let mut q = (h[0] + 19) >> 51;
        q = (h[1] + q) >> 51;
        q = (h[2] + q) >> 51;
        q = (h[3] + q) >> 51;
        q = (h[4] + q) >> 51;
        h[0] += 19 * q;
        let mut c = h[0] >> 51;
        h[0] &= MASK;
        for limb in &mut h[1..] {
            *limb += c;
            c = *limb >> 51;
            *limb &= MASK;
        }
        let mut out = [0u8; 32];
        let mut acc: u128 = 0;
        let mut bits = 0;
        let mut at = 0;
        for limb in h {
            acc |= u128::from(limb) << bits;
            bits += 51;
            while bits >= 8 && at < 32 {
                out[at] = acc as u8;
                acc >>= 8;
                bits -= 8;
                at += 1;
            }
        }
        if at < 32 {
            out[at] = acc as u8;
        }
        out
    }

    /// Every limb brought under 2^51 (and a little, in the first).
    fn carried(self) -> Fe {
        let mut h = self.0;
        for _ in 0..2 {
            let mut c = 0;
            for limb in &mut h {
                *limb += c;
                c = *limb >> 51;
                *limb &= MASK;
            }
            h[0] += 19 * c;
        }
        Fe(h)
    }

    fn add(self, o: Fe) -> Fe {
        let mut h = self.0;
        for (a, b) in h.iter_mut().zip(o.0) {
            *a += b;
        }
        Fe(h)
    }

    /// `self - o`: four times the modulus is added first so no limb
    /// goes below zero (limbs are under 2^52 here).
    fn sub(self, o: Fe) -> Fe {
        const FOUR_P: [u64; 5] = [
            4 * ((1 << 51) - 19),
            4 * ((1 << 51) - 1),
            4 * ((1 << 51) - 1),
            4 * ((1 << 51) - 1),
            4 * ((1 << 51) - 1),
        ];
        let mut h = self.0;
        for i in 0..5 {
            h[i] = h[i] + FOUR_P[i] - o.0[i];
        }
        Fe(h).carried()
    }

    fn mul(self, o: Fe) -> Fe {
        let a = self.0;
        let b = o.0;
        let m = |x: u64, y: u64| u128::from(x) * u128::from(y);
        // What reaches past the fifth limb comes back times 19.
        let b19 = [0, b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19];
        let t0 =
            m(a[0], b[0]) + m(a[1], b19[4]) + m(a[2], b19[3]) + m(a[3], b19[2]) + m(a[4], b19[1]);
        let t1 =
            m(a[0], b[1]) + m(a[1], b[0]) + m(a[2], b19[4]) + m(a[3], b19[3]) + m(a[4], b19[2]);
        let t2 = m(a[0], b[2]) + m(a[1], b[1]) + m(a[2], b[0]) + m(a[3], b19[4]) + m(a[4], b19[3]);
        let t3 = m(a[0], b[3]) + m(a[1], b[2]) + m(a[2], b[1]) + m(a[3], b[0]) + m(a[4], b19[4]);
        let t4 = m(a[0], b[4]) + m(a[1], b[3]) + m(a[2], b[2]) + m(a[3], b[1]) + m(a[4], b[0]);
        let mut t = [t0, t1, t2, t3, t4];
        let mut h = [0u64; 5];
        let mut c: u128 = 0;
        for i in 0..5 {
            t[i] += c;
            h[i] = (t[i] as u64) & MASK;
            c = t[i] >> 51;
        }
        let c = c * 19 + u128::from(h[0]);
        h[0] = (c as u64) & MASK;
        h[1] += (c >> 51) as u64;
        Fe(h)
    }

    fn square(self) -> Fe {
        self.mul(self)
    }

    /// Times a small number (the ladder's `a24` = 121665).
    fn mul_small(self, k: u64) -> Fe {
        let mut h = [0u64; 5];
        let mut c: u128 = 0;
        for i in 0..5 {
            let t = u128::from(self.0[i]) * u128::from(k) + c;
            h[i] = (t as u64) & MASK;
            c = t >> 51;
        }
        let c = c * 19 + u128::from(h[0]);
        h[0] = (c as u64) & MASK;
        h[1] += (c >> 51) as u64;
        Fe(h)
    }

    /// 1 / self, as self to the power p - 2 (zero stays zero).
    fn invert(self) -> Fe {
        let sq = |mut x: Fe, n: usize| {
            for _ in 0..n {
                x = x.square();
            }
            x
        };
        let z2 = self.square();
        let z9 = sq(z2, 2).mul(self);
        let z11 = z9.mul(z2);
        let z2_5_0 = z11.square().mul(z9);
        let z2_10_0 = sq(z2_5_0, 5).mul(z2_5_0);
        let z2_20_0 = sq(z2_10_0, 10).mul(z2_10_0);
        let z2_40_0 = sq(z2_20_0, 20).mul(z2_20_0);
        let z2_50_0 = sq(z2_40_0, 10).mul(z2_10_0);
        let z2_100_0 = sq(z2_50_0, 50).mul(z2_50_0);
        let z2_200_0 = sq(z2_100_0, 100).mul(z2_100_0);
        let z2_250_0 = sq(z2_200_0, 50).mul(z2_50_0);
        sq(z2_250_0, 5).mul(z11)
    }

    /// Swaps the two when `swap` is 1, with a mask.
    fn cswap(a: &mut Fe, b: &mut Fe, swap: u64) {
        let mask = 0u64.wrapping_sub(swap);
        for i in 0..5 {
            let t = mask & (a.0[i] ^ b.0[i]);
            a.0[i] ^= t;
            b.0[i] ^= t;
        }
    }
}

/// The base point: u = 9.
pub const BASE: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 9;
    b
};

/// X25519(k, u) of RFC 7748 §5: the scalar is clamped as it says.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let x1 = Fe::from_bytes(u);
    let mut x2 = Fe::ONE;
    let mut z2 = Fe::ZERO;
    let mut x3 = x1;
    let mut z3 = Fe::ONE;
    let mut swap = 0u64;
    for t in (0..255).rev() {
        let bit = u64::from((k[t / 8] >> (t % 8)) & 1);
        swap ^= bit;
        Fe::cswap(&mut x2, &mut x3, swap);
        Fe::cswap(&mut z2, &mut z3, swap);
        swap = bit;
        let a = x2.add(z2);
        let aa = a.square();
        let b = x2.sub(z2);
        let bb = b.square();
        let e = aa.sub(bb);
        let c = x3.add(z3);
        let d = x3.sub(z3);
        let da = d.mul(a);
        let cb = c.mul(b);
        x3 = da.add(cb).square();
        z3 = x1.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        z2 = e.mul(aa.add(e.mul_small(121_665)));
    }
    Fe::cswap(&mut x2, &mut x3, swap);
    Fe::cswap(&mut z2, &mut z3, swap);
    x2.mul(z2.invert()).to_bytes()
}

/// The public key of `secret`: X25519(secret, 9).
pub fn public(secret: &[u8; 32]) -> [u8; 32] {
    x25519(secret, &BASE)
}
