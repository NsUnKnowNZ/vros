//! ECDSA signature checks on P-256 and P-384 (FIPS 186-4, SEC 1), in
//! Jacobian coordinates over [`Mont`] arithmetic.

use crate::bignum::{self, Mont};
use alloc::vec::Vec;
use core::cmp::Ordering;

/// A short Weierstrass curve with `a = -3`.
pub struct Curve {
    p: Mont,
    n: Mont,
    /// `b`, `G`: Montgomery form modulo `p`.
    b: Vec<u64>,
    gx: Vec<u64>,
    gy: Vec<u64>,
    /// Bytes of a coordinate.
    pub size: usize,
}

fn hex(s: &str, limbs: usize) -> Vec<u64> {
    let bytes: Vec<u8> = (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap_or(0))
        .collect();
    bignum::from_be(&bytes, limbs).unwrap_or_default()
}

impl Curve {
    fn new(size: usize, p: &str, n: &str, b: &str, gx: &str, gy: &str) -> Option<Curve> {
        let l = size / 8;
        let pm = Mont::new(hex(p, l))?;
        let nm = Mont::new(hex(n, l))?;
        Some(Curve {
            b: pm.to(&hex(b, l)),
            gx: pm.to(&hex(gx, l)),
            gy: pm.to(&hex(gy, l)),
            p: pm,
            n: nm,
            size,
        })
    }

    pub fn p256() -> Option<Curve> {
        Curve::new(
            32,
            "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
            "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
            "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
            "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
            "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
        )
    }

    pub fn p384() -> Option<Curve> {
        Curve::new(
            48,
            "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
            "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
            "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
            "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
            "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
        )
    }

    fn double(&self, (x, y, z): &Point) -> Point {
        let p = &self.p;
        if bignum::is_zero(z) {
            return (x.clone(), y.clone(), z.clone());
        }
        let delta = p.mul(z, z);
        let gamma = p.mul(y, y);
        let beta = p.mul(x, &gamma);
        let t = p.mul(&p.sub(x, &delta), &p.add(x, &delta));
        let alpha = p.add(&p.add(&t, &t), &t);
        let beta2 = p.add(&beta, &beta);
        let beta4 = p.add(&beta2, &beta2);
        let beta8 = p.add(&beta4, &beta4);
        let x3 = p.sub(&p.mul(&alpha, &alpha), &beta8);
        let yz = p.add(y, z);
        let z3 = p.sub(&p.sub(&p.mul(&yz, &yz), &gamma), &delta);
        let g2 = p.mul(&gamma, &gamma);
        let g4 = p.add(&g2, &g2);
        let g8 = p.add(&p.add(&g4, &g4), &p.add(&g4, &g4));
        let y3 = p.sub(&p.mul(&alpha, &p.sub(&beta4, &x3)), &g8);
        (x3, y3, z3)
    }

    fn add(&self, a: &Point, b: &Point) -> Point {
        let p = &self.p;
        if bignum::is_zero(&a.2) {
            return b.clone();
        }
        if bignum::is_zero(&b.2) {
            return a.clone();
        }
        let (x1, y1, z1) = a;
        let (x2, y2, z2) = b;
        let z1z1 = p.mul(z1, z1);
        let z2z2 = p.mul(z2, z2);
        let u1 = p.mul(x1, &z2z2);
        let u2 = p.mul(x2, &z1z1);
        let s1 = p.mul(&p.mul(y1, z2), &z2z2);
        let s2 = p.mul(&p.mul(y2, z1), &z1z1);
        if u1 == u2 {
            return if s1 == s2 {
                self.double(a)
            } else {
                (p.one.clone(), p.one.clone(), alloc::vec![0; p.limbs()])
            };
        }
        let h = p.sub(&u2, &u1);
        let h2 = p.add(&h, &h);
        let i = p.mul(&h2, &h2);
        let j = p.mul(&h, &i);
        let d = p.sub(&s2, &s1);
        let r = p.add(&d, &d);
        let v = p.mul(&u1, &i);
        let x3 = p.sub(&p.sub(&p.mul(&r, &r), &j), &p.add(&v, &v));
        let s1j = p.mul(&s1, &j);
        let y3 = p.sub(&p.mul(&r, &p.sub(&v, &x3)), &p.add(&s1j, &s1j));
        let zz = p.add(z1, z2);
        let z3 = p.mul(&p.sub(&p.sub(&p.mul(&zz, &zz), &z1z1), &z2z2), &h);
        (x3, y3, z3)
    }

    /// Checks `(r, s)` (big-endian integers) over a message hash, with
    /// the public key `04 || x || y`.
    pub fn verify(&self, key: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
        let (l, size) = (self.p.limbs(), self.size);
        if key.len() != 1 + 2 * size || key[0] != 4 {
            return false;
        }
        let (Some(qx), Some(qy), Some(r), Some(s)) = (
            bignum::from_be(&key[1..1 + size], l),
            bignum::from_be(&key[1 + size..], l),
            bignum::from_be(r, l),
            bignum::from_be(s, l),
        ) else {
            return false;
        };
        let below = |a: &[u64], m: &[u64]| bignum::cmp(a, m) == Ordering::Less;
        if !below(&qx, &self.p.m) || !below(&qy, &self.p.m) {
            return false;
        }
        if bignum::is_zero(&r)
            || bignum::is_zero(&s)
            || !below(&r, &self.n.m)
            || !below(&s, &self.n.m)
        {
            return false;
        }
        // The key is on the curve: y^2 = x^3 - 3x + b.
        let p = &self.p;
        let (qx, qy) = (p.to(&qx), p.to(&qy));
        let rhs = p.add(
            &p.sub(&p.mul(&p.mul(&qx, &qx), &qx), &p.add(&p.add(&qx, &qx), &qx)),
            &self.b,
        );
        if p.mul(&qy, &qy) != rhs {
            return false;
        }
        // e: the hash's leftmost bits, as many as n has (n is 8 * size
        // bits on both curves).
        let mut e = bignum::from_be(&hash[..hash.len().min(size)], l).unwrap_or_default();
        if !below(&e, &self.n.m) {
            bignum::sub_in(&mut e, &self.n.m);
        }
        let n = &self.n;
        let w = n.inv(&n.to(&s));
        let u1 = n.from(&n.mul(&n.to(&e), &w));
        let u2 = n.from(&n.mul(&n.to(&r), &w));
        let g: Point = (self.gx.clone(), self.gy.clone(), p.one.clone());
        let q: Point = (qx, qy, p.one.clone());
        let gq = self.add(&g, &q);
        let mut acc: Point = (p.one.clone(), p.one.clone(), alloc::vec![0; l]);
        for i in (0..64 * l).rev() {
            acc = self.double(&acc);
            let b1 = u1[i / 64] >> (i % 64) & 1 == 1;
            let b2 = u2[i / 64] >> (i % 64) & 1 == 1;
            match (b1, b2) {
                (true, true) => acc = self.add(&acc, &gq),
                (true, false) => acc = self.add(&acc, &g),
                (false, true) => acc = self.add(&acc, &q),
                (false, false) => {}
            }
        }
        if bignum::is_zero(&acc.2) {
            return false;
        }
        let zi = p.inv(&acc.2);
        let mut x = p.from(&p.mul(&acc.0, &p.mul(&zi, &zi)));
        if !below(&x, &self.n.m) {
            bignum::sub_in(&mut x, &self.n.m);
        }
        x == r
    }

    /// Signs a message hash with the private key `key` and the per-message
    /// secret `k` (both big-endian, below `n`): `(r, s)`. Only for the
    /// test server: not constant-time, and the caller chooses `k`.
    #[cfg(any(test, feature = "server"))]
    pub fn sign(&self, key: &[u8], hash: &[u8], k: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
        let (l, size, p, n) = (self.p.limbs(), self.size, &self.p, &self.n);
        let (d, k) = (bignum::from_be(key, l)?, bignum::from_be(k, l)?);
        let below = |a: &[u64], m: &[u64]| bignum::cmp(a, m) == Ordering::Less;
        if bignum::is_zero(&d) || bignum::is_zero(&k) || !below(&d, &n.m) || !below(&k, &n.m) {
            return None;
        }
        let g: Point = (self.gx.clone(), self.gy.clone(), p.one.clone());
        let mut acc: Point = (p.one.clone(), p.one.clone(), alloc::vec![0; l]);
        for i in (0..64 * l).rev() {
            acc = self.double(&acc);
            if k[i / 64] >> (i % 64) & 1 == 1 {
                acc = self.add(&acc, &g);
            }
        }
        let zi = p.inv(&acc.2);
        let mut r = p.from(&p.mul(&acc.0, &p.mul(&zi, &zi)));
        if !below(&r, &n.m) {
            bignum::sub_in(&mut r, &n.m);
        }
        let mut e = bignum::from_be(&hash[..hash.len().min(size)], l).unwrap_or_default();
        if !below(&e, &n.m) {
            bignum::sub_in(&mut e, &n.m);
        }
        let sum = n.add(&n.to(&e), &n.mul(&n.to(&r), &n.to(&d)));
        let s = n.from(&n.mul(&n.inv(&n.to(&k)), &sum));
        if bignum::is_zero(&r) || bignum::is_zero(&s) {
            return None;
        }
        Some((bignum::to_be(&r, size), bignum::to_be(&s, size)))
    }
}

type Point = (Vec<u64>, Vec<u64>, Vec<u64>);
