//! ChaCha20 (RFC 8439) in safe, portable Rust, and the random generator the
//! kernel's `random_get` uses (ARCHITECTURE.md §6.2).
//!
//! The generator uses "fast key erasure": every request first produces a
//! fresh block, whose first 32 bytes replace the key before anything is
//! handed out, so a later compromise of the state reveals nothing about
//! earlier output. Host tests check the block function against RFC 8439's
//! test vectors and against OpenSSL.
#![no_std]
#![forbid(unsafe_code)]

/// Bytes per ChaCha20 block.
pub const BLOCK_LEN: usize = 64;

const CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn words<const N: usize>(bytes: &[u8]) -> [u32; N] {
    let mut out = [0u32; N];
    for (w, chunk) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *w = u32::from_le_bytes(*chunk);
    }
    out
}

/// The ChaCha20 block function (RFC 8439 §2.3): 64 bytes of key stream for
/// `key`, block `counter` and `nonce`.
pub fn block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; BLOCK_LEN] {
    let key: [u32; 8] = words(key);
    let nonce: [u32; 3] = words(nonce);
    let mut initial = [0u32; 16];
    initial[..4].copy_from_slice(&CONSTANTS);
    initial[4..12].copy_from_slice(&key);
    initial[12] = counter;
    initial[13..].copy_from_slice(&nonce);
    let mut s = initial;
    for _ in 0..10 {
        quarter_round(&mut s, 0, 4, 8, 12);
        quarter_round(&mut s, 1, 5, 9, 13);
        quarter_round(&mut s, 2, 6, 10, 14);
        quarter_round(&mut s, 3, 7, 11, 15);
        quarter_round(&mut s, 0, 5, 10, 15);
        quarter_round(&mut s, 1, 6, 11, 12);
        quarter_round(&mut s, 2, 7, 8, 13);
        quarter_round(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; BLOCK_LEN];
    for (i, chunk) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        chunk.copy_from_slice(&s[i].wrapping_add(initial[i]).to_le_bytes());
    }
    out
}

/// XORs `data` with the key stream starting at block `counter` (RFC 8439
/// §2.4: encryption and decryption are the same operation).
pub fn apply_keystream(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    for (i, chunk) in data.chunks_mut(BLOCK_LEN).enumerate() {
        let stream = block(key, counter.wrapping_add(i as u32), nonce);
        for (d, k) in chunk.iter_mut().zip(stream) {
            *d ^= k;
        }
    }
}

/// A random generator: ChaCha20 with fast key erasure.
pub struct Rng {
    key: [u8; 32],
}

impl core::fmt::Debug for Rng {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Rng { .. }") // never print the key
    }
}

impl Rng {
    /// A generator keyed with `seed`, which must come from a good entropy
    /// source.
    pub fn new(seed: [u8; 32]) -> Self {
        Self { key: seed }
    }

    /// Mixes more entropy into the key (the old key still contributes, so a
    /// weak `entropy` cannot make the state worse).
    pub fn reseed(&mut self, entropy: &[u8; 32]) {
        let mut nonce = [0u8; 12];
        nonce[0] = 1; // a stream that `fill` never uses
        let mut next = [0u8; 32];
        next.copy_from_slice(&block(&self.key, 0, &nonce)[..32]);
        for (k, e) in next.iter_mut().zip(entropy) {
            *k ^= e;
        }
        self.key = next;
    }

    /// Fills `out` with random bytes. Everything comes from the current
    /// key: block 0 becomes the next key (and its second half the first 32
    /// output bytes), blocks 1.. the rest; then the current key is gone.
    /// Up to 256 GiB per call (the block counter is 32 bits); callers ask
    /// for far less.
    pub fn fill(&mut self, out: &mut [u8]) {
        const NONCE: [u8; 12] = [0; 12];
        let key = self.key;
        let first = block(&key, 0, &NONCE);
        self.key.copy_from_slice(&first[..32]);
        let (head, rest) = out.split_at_mut(out.len().min(32));
        head.copy_from_slice(&first[32..32 + head.len()]);
        for (i, chunk) in rest.chunks_mut(BLOCK_LEN).enumerate() {
            let stream = block(&key, i as u32 + 1, &NONCE);
            chunk.copy_from_slice(&stream[..chunk.len()]);
        }
    }
}

#[cfg(test)]
mod tests;
