//! ChaCha20-Poly1305 (RFC 8439 §2.8), with Poly1305 written here and
//! ChaCha20 from `vros-chacha20`.

use alloc::vec::Vec;

/// Poly1305 of `msg` under a one-time key (RFC 8439 §2.5), in 26-bit
/// limbs.
pub fn poly1305(key: &[u8; 32], msg: &[u8]) -> [u8; 16] {
    let le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    // r, clamped.
    let r0 = le(&key[0..]) & 0x3ff_ffff;
    let r1 = (le(&key[3..]) >> 2) & 0x3ff_ff03;
    let r2 = (le(&key[6..]) >> 4) & 0x3ff_c0ff;
    let r3 = (le(&key[9..]) >> 6) & 0x3f0_3fff;
    let r4 = (le(&key[12..]) >> 8) & 0x00f_ffff;
    let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (0u32, 0u32, 0u32, 0u32, 0u32);
    for chunk in msg.chunks(16) {
        let mut b = [0u8; 17];
        b[..chunk.len()].copy_from_slice(chunk);
        b[chunk.len()] = 1;
        h0 += le(&b[0..]) & 0x3ff_ffff;
        h1 += (le(&b[3..]) >> 2) & 0x3ff_ffff;
        h2 += (le(&b[6..]) >> 4) & 0x3ff_ffff;
        h3 += (le(&b[9..]) >> 6) & 0x3ff_ffff;
        h4 += (le(&b[12..]) >> 8) | (u32::from(b[16]) << 24);
        let m = |a: u32, b: u32| u64::from(a) * u64::from(b);
        let d0 = m(h0, r0) + m(h1, s4) + m(h2, s3) + m(h3, s2) + m(h4, s1);
        let mut d1 = m(h0, r1) + m(h1, r0) + m(h2, s4) + m(h3, s3) + m(h4, s2);
        let mut d2 = m(h0, r2) + m(h1, r1) + m(h2, r0) + m(h3, s4) + m(h4, s3);
        let mut d3 = m(h0, r3) + m(h1, r2) + m(h2, r1) + m(h3, r0) + m(h4, s4);
        let mut d4 = m(h0, r4) + m(h1, r3) + m(h2, r2) + m(h3, r1) + m(h4, r0);
        let mut c = (d0 >> 26) as u32;
        h0 = d0 as u32 & 0x3ff_ffff;
        d1 += u64::from(c);
        c = (d1 >> 26) as u32;
        h1 = d1 as u32 & 0x3ff_ffff;
        d2 += u64::from(c);
        c = (d2 >> 26) as u32;
        h2 = d2 as u32 & 0x3ff_ffff;
        d3 += u64::from(c);
        c = (d3 >> 26) as u32;
        h3 = d3 as u32 & 0x3ff_ffff;
        d4 += u64::from(c);
        c = (d4 >> 26) as u32;
        h4 = d4 as u32 & 0x3ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x3ff_ffff;
        h1 += c;
    }
    // Full carry, then h mod 2^130 - 5.
    let mut c = h1 >> 26;
    h1 &= 0x3ff_ffff;
    h2 += c;
    c = h2 >> 26;
    h2 &= 0x3ff_ffff;
    h3 += c;
    c = h3 >> 26;
    h3 &= 0x3ff_ffff;
    h4 += c;
    c = h4 >> 26;
    h4 &= 0x3ff_ffff;
    h0 += c * 5;
    c = h0 >> 26;
    h0 &= 0x3ff_ffff;
    h1 += c;
    let mut g0 = h0.wrapping_add(5);
    c = g0 >> 26;
    g0 &= 0x3ff_ffff;
    let mut g1 = h1.wrapping_add(c);
    c = g1 >> 26;
    g1 &= 0x3ff_ffff;
    let mut g2 = h2.wrapping_add(c);
    c = g2 >> 26;
    g2 &= 0x3ff_ffff;
    let mut g3 = h3.wrapping_add(c);
    c = g3 >> 26;
    g3 &= 0x3ff_ffff;
    let g4 = h4.wrapping_add(c).wrapping_sub(1 << 26);
    // g4's top bit set: h < p, keep h.
    let mask = (g4 >> 31).wrapping_sub(1);
    let pick = |g: u32, h: u32| (g & mask) | (h & !mask);
    let (h0, h1, h2, h3, h4) = (
        pick(g0, h0),
        pick(g1, h1),
        pick(g2, h2),
        pick(g3, h3),
        pick(g4, h4),
    );
    let w0 = h0 | (h1 << 26);
    let w1 = (h1 >> 6) | (h2 << 20);
    let w2 = (h2 >> 12) | (h3 << 14);
    let w3 = (h3 >> 18) | (h4 << 8);
    let mut f = u64::from(w0) + u64::from(le(&key[16..]));
    let o0 = f as u32;
    f = u64::from(w1) + u64::from(le(&key[20..])) + (f >> 32);
    let o1 = f as u32;
    f = u64::from(w2) + u64::from(le(&key[24..])) + (f >> 32);
    let o2 = f as u32;
    f = u64::from(w3) + u64::from(le(&key[28..])) + (f >> 32);
    let o3 = f as u32;
    let mut out = [0u8; 16];
    for (i, w) in [o0, o1, o2, o3].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

fn tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let block = vros_chacha20::block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&block[..32]);
    let pad = |n: usize| (16 - n % 16) % 16;
    let mut mac = Vec::with_capacity(aad.len() + ct.len() + 48);
    mac.extend_from_slice(aad);
    mac.resize(mac.len() + pad(aad.len()), 0);
    mac.extend_from_slice(ct);
    mac.resize(mac.len() + pad(ct.len()), 0);
    mac.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    mac.extend_from_slice(&(ct.len() as u64).to_le_bytes());
    poly1305(&otk, &mac)
}

/// Encrypts `data` in place and appends the tag.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &mut Vec<u8>) {
    vros_chacha20::apply_keystream(key, 1, nonce, data);
    let t = tag(key, nonce, aad, data);
    data.extend_from_slice(&t);
}

/// Checks the tag at the end of `data` and decrypts the rest in place;
/// false if the tag is wrong (data then unchanged but for the tag).
pub fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &mut Vec<u8>) -> bool {
    if data.len() < 16 {
        return false;
    }
    let at = data.len() - 16;
    let want = tag(key, nonce, aad, &data[..at]);
    let diff = want
        .iter()
        .zip(&data[at..])
        .fold(0u8, |d, (a, b)| d | (a ^ b));
    if diff != 0 {
        return false;
    }
    data.truncate(at);
    vros_chacha20::apply_keystream(key, 1, nonce, data);
    true
}
