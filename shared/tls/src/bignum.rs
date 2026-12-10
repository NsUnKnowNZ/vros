//! Unsigned big numbers in 64-bit limbs (little-endian) and Montgomery
//! arithmetic modulo an odd number: enough for RSA and the two NIST
//! curves' signature checks. Only public data passes through here (the
//! client never signs), so nothing needs to run in constant time.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

/// `bytes` (big-endian) in `limbs` limbs; `None` if it does not fit.
pub fn from_be(bytes: &[u8], limbs: usize) -> Option<Vec<u64>> {
    let bytes = &bytes[bytes.iter().take_while(|&&b| b == 0).count()..];
    if bytes.len() > limbs * 8 {
        return None;
    }
    let mut out = vec![0u64; limbs];
    for (i, &b) in bytes.iter().rev().enumerate() {
        out[i / 8] |= u64::from(b) << (8 * (i % 8));
    }
    Some(out)
}

/// `a` as `len` big-endian bytes (high bytes beyond `len` dropped).
pub fn to_be(a: &[u64], len: usize) -> Vec<u8> {
    (0..len)
        .rev()
        .map(|i| a.get(i / 8).map_or(0, |l| (l >> (8 * (i % 8))) as u8))
        .collect()
}

pub fn cmp(a: &[u64], b: &[u64]) -> Ordering {
    for (x, y) in a.iter().zip(b).rev() {
        match x.cmp(y) {
            Ordering::Equal => {}
            o => return o,
        }
    }
    Ordering::Equal
}

pub fn is_zero(a: &[u64]) -> bool {
    a.iter().all(|&l| l == 0)
}

/// `a -= b`; the borrow out.
pub fn sub_in(a: &mut [u64], b: &[u64]) -> bool {
    let mut borrow = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (d, b1) = x.overflowing_sub(y);
        let (d, b2) = d.overflowing_sub(u64::from(borrow));
        *x = d;
        borrow = b1 || b2;
    }
    borrow
}

/// `a += b`; the carry out.
pub fn add_in(a: &mut [u64], b: &[u64]) -> bool {
    let mut carry = false;
    for (x, &y) in a.iter_mut().zip(b) {
        let (s, c1) = x.overflowing_add(y);
        let (s, c2) = s.overflowing_add(u64::from(carry));
        *x = s;
        carry = c1 || c2;
    }
    carry
}

/// Arithmetic modulo an odd `m`, numbers in Montgomery form (`aR mod m`,
/// `R = 2^(64 n)`).
#[derive(Debug, Clone)]
pub struct Mont {
    pub m: Vec<u64>,
    n0: u64,
    r2: Vec<u64>,
    /// 1 in Montgomery form.
    pub one: Vec<u64>,
}

impl Mont {
    /// For an odd modulus (its top limb non-zero).
    pub fn new(m: Vec<u64>) -> Option<Mont> {
        if m.first().is_none_or(|&l| l & 1 == 0) {
            return None;
        }
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(m[0].wrapping_mul(inv)));
        }
        let n = m.len();
        // R mod m and R^2 mod m by doubling.
        let mut x = vec![0u64; n];
        x[0] = 1;
        let double = |x: &mut Vec<u64>| {
            let top = x[n - 1] >> 63;
            for i in (1..n).rev() {
                x[i] = (x[i] << 1) | (x[i - 1] >> 63);
            }
            x[0] <<= 1;
            if top == 1 || cmp(x, &m) != Ordering::Less {
                sub_in(x, &m);
            }
        };
        for _ in 0..64 * n {
            double(&mut x);
        }
        let one = x.clone();
        for _ in 0..64 * n {
            double(&mut x);
        }
        Some(Mont {
            n0: inv.wrapping_neg(),
            r2: x,
            one,
            m,
        })
    }

    pub fn limbs(&self) -> usize {
        self.m.len()
    }

    /// `a b R^-1 mod m` (both below `m`).
    pub fn mul(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let n = self.m.len();
        let mut t = vec![0u64; n + 2];
        for &bi in b.iter().take(n) {
            let mut c = 0u128;
            for j in 0..n {
                let s = u128::from(t[j]) + u128::from(a[j]) * u128::from(bi) + c;
                t[j] = s as u64;
                c = s >> 64;
            }
            let s = u128::from(t[n]) + c;
            t[n] = s as u64;
            t[n + 1] = (s >> 64) as u64;
            let mm = t[0].wrapping_mul(self.n0);
            let s = u128::from(t[0]) + u128::from(self.m[0]) * u128::from(mm);
            let mut c = s >> 64;
            for j in 1..n {
                let s = u128::from(t[j]) + u128::from(self.m[j]) * u128::from(mm) + c;
                t[j - 1] = s as u64;
                c = s >> 64;
            }
            let s = u128::from(t[n]) + c;
            t[n - 1] = s as u64;
            let s = u128::from(t[n + 1]) + (s >> 64);
            t[n] = s as u64;
            t[n + 1] = 0;
        }
        let over = t[n] != 0;
        t.truncate(n);
        if over || cmp(&t, &self.m) != Ordering::Less {
            sub_in(&mut t, &self.m);
        }
        t
    }

    /// Into Montgomery form (`a` below `m`).
    pub fn to(&self, a: &[u64]) -> Vec<u64> {
        self.mul(a, &self.r2)
    }

    /// Out of Montgomery form.
    pub fn from(&self, a: &[u64]) -> Vec<u64> {
        let mut one = vec![0u64; self.m.len()];
        one[0] = 1;
        self.mul(a, &one)
    }

    /// `base^exp` (base in Montgomery form, `exp` big-endian bytes).
    pub fn pow(&self, base: &[u64], exp: &[u8]) -> Vec<u64> {
        let mut x = self.one.clone();
        for &byte in exp {
            for bit in (0..8).rev() {
                x = self.mul(&x, &x);
                if byte >> bit & 1 == 1 {
                    x = self.mul(&x, base);
                }
            }
        }
        x
    }

    pub fn add(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut r = a.to_vec();
        if add_in(&mut r, b) || cmp(&r, &self.m) != Ordering::Less {
            sub_in(&mut r, &self.m);
        }
        r
    }

    pub fn sub(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let mut r = a.to_vec();
        if sub_in(&mut r, b) {
            add_in(&mut r, &self.m);
        }
        r
    }

    /// `a^-1` for a prime modulus (Montgomery form in and out).
    pub fn inv(&self, a: &[u64]) -> Vec<u64> {
        let mut e = self.m.clone();
        e[0] -= 2;
        let bytes = to_be(&e, e.len() * 8);
        self.pow(a, &bytes)
    }
}
