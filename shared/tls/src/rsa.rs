//! RSA signature checks: PKCS #1 v1.5 (certificates) and PSS (TLS 1.3
//! CertificateVerify), RFC 8017.

use crate::bignum::{self, Mont};
use crate::hash::Alg;
use alloc::vec::Vec;

/// `sig^e mod n` as `k` bytes (`k` = the modulus' length), if `sig` is a
/// number below `n`.
fn public(n: &[u8], e: &[u8], sig: &[u8]) -> Option<(Vec<u8>, usize)> {
    let n = &n[n.iter().take_while(|&&b| b == 0).count()..];
    let k = n.len();
    if !(128..=1024).contains(&k) || sig.len() != k {
        return None;
    }
    let limbs = k.div_ceil(8);
    let m = Mont::new(bignum::from_be(n, limbs)?)?;
    let s = bignum::from_be(sig, limbs)?;
    if bignum::cmp(&s, &m.m) != core::cmp::Ordering::Less {
        return None;
    }
    let r = m.from(&m.pow(&m.to(&s), e));
    let bits = 8 * k - n[0].leading_zeros() as usize;
    Some((bignum::to_be(&r, k), bits))
}

fn digest_info(alg: Alg) -> &'static [u8] {
    match alg {
        Alg::Sha256 => &[
            0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x01, 0x05, 0x00, 0x04, 0x20,
        ],
        Alg::Sha384 => &[
            0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x02, 0x05, 0x00, 0x04, 0x30,
        ],
        Alg::Sha512 => &[
            0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x03, 0x05, 0x00, 0x04, 0x40,
        ],
    }
}

/// RSASSA-PKCS1-v1_5 over `hash` (the message's `alg` hash).
pub fn verify_pkcs1(n: &[u8], e: &[u8], alg: Alg, hash: &[u8], sig: &[u8]) -> bool {
    let Some((em, _)) = public(n, e, sig) else {
        return false;
    };
    let t = digest_info(alg);
    let k = em.len();
    let need = t.len() + hash.len() + 11;
    if k < need || hash.len() != alg.size() {
        return false;
    }
    let ps = k - t.len() - hash.len() - 3;
    em[0] == 0
        && em[1] == 1
        && em[2..2 + ps].iter().all(|&b| b == 0xff)
        && em[2 + ps] == 0
        && &em[3 + ps..3 + ps + t.len()] == t
        && &em[3 + ps + t.len()..] == hash
}

fn mgf1(alg: Alg, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + alg.size());
    let mut c = 0u32;
    while out.len() < len {
        out.extend_from_slice(&alg.hash(&[seed, &c.to_be_bytes()]));
        c += 1;
    }
    out.truncate(len);
    out
}

/// RSASSA-PSS with MGF1 of the same hash and a salt as long as the hash.
pub fn verify_pss(n: &[u8], e: &[u8], alg: Alg, hash: &[u8], sig: &[u8]) -> bool {
    let Some((m, bits)) = public(n, e, sig) else {
        return false;
    };
    let em_bits = bits - 1;
    let em_len = em_bits.div_ceil(8);
    // `m` is k bytes; EM is its last em_len (the rest must be zero).
    let (lead, em) = m.split_at(m.len() - em_len);
    let (h_len, s_len) = (alg.size(), alg.size());
    if lead.iter().any(|&b| b != 0) || hash.len() != h_len || em_len < h_len + s_len + 2 {
        return false;
    }
    if em[em_len - 1] != 0xbc {
        return false;
    }
    let db_len = em_len - h_len - 1;
    let (masked, h) = (&em[..db_len], &em[db_len..em_len - 1]);
    let top_bits = 8 * em_len - em_bits;
    let top_mask = (0xffu16 >> top_bits) as u8;
    if masked[0] & !top_mask != 0 {
        return false;
    }
    let mut db: Vec<u8> = masked
        .iter()
        .zip(mgf1(alg, h, db_len))
        .map(|(a, b)| a ^ b)
        .collect();
    db[0] &= top_mask;
    let ps = db_len - s_len - 1;
    if db[..ps].iter().any(|&b| b != 0) || db[ps] != 1 {
        return false;
    }
    let salt = &db[ps + 1..];
    alg.hash(&[&[0u8; 8], hash, salt]) == h
}
