//! SHA-2 (from `sha2`), HMAC and HKDF (RFC 2104, RFC 5869), and TLS 1.3's
//! `HKDF-Expand-Label` (RFC 8446 §7.1).

use alloc::vec::Vec;
use sha2::Digest;

/// A hash function TLS and certificates use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alg {
    Sha256,
    Sha384,
    Sha512,
}

impl Alg {
    /// Output length in bytes.
    pub fn size(self) -> usize {
        match self {
            Alg::Sha256 => 32,
            Alg::Sha384 => 48,
            Alg::Sha512 => 64,
        }
    }

    fn block(self) -> usize {
        match self {
            Alg::Sha256 => 64,
            Alg::Sha384 | Alg::Sha512 => 128,
        }
    }

    /// The hash of the parts, one after the other.
    pub fn hash(self, parts: &[&[u8]]) -> Vec<u8> {
        fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut d = D::new();
            for p in parts {
                d.update(p);
            }
            d.finalize().to_vec()
        }
        match self {
            Alg::Sha256 => run::<sha2::Sha256>(parts),
            Alg::Sha384 => run::<sha2::Sha384>(parts),
            Alg::Sha512 => run::<sha2::Sha512>(parts),
        }
    }

    /// HMAC of the parts under `key`.
    pub fn hmac(self, key: &[u8], parts: &[&[u8]]) -> Vec<u8> {
        let mut k = if key.len() > self.block() {
            self.hash(&[key])
        } else {
            key.to_vec()
        };
        k.resize(self.block(), 0);
        let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
        let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
        let mut inner = Vec::with_capacity(parts.len() + 1);
        inner.push(ipad.as_slice());
        inner.extend_from_slice(parts);
        let ih = self.hash(&inner);
        self.hash(&[&opad, &ih])
    }

    /// HKDF-Extract.
    pub fn extract(self, salt: &[u8], ikm: &[u8]) -> Vec<u8> {
        let zero = alloc::vec![0u8; self.size()];
        self.hmac(if salt.is_empty() { &zero } else { salt }, &[ikm])
    }

    /// HKDF-Expand to `len` bytes.
    pub fn expand(self, prk: &[u8], info: &[u8], len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut t: Vec<u8> = Vec::new();
        let mut i = 1u8;
        while out.len() < len {
            t = self.hmac(prk, &[&t, info, &[i]]);
            out.extend_from_slice(&t);
            i = i.wrapping_add(1);
        }
        out.truncate(len);
        out
    }

    /// HKDF-Expand-Label(secret, "tls13 " + label, context, len).
    pub fn expand_label(self, secret: &[u8], label: &str, context: &[u8], len: usize) -> Vec<u8> {
        let mut info = Vec::with_capacity(10 + label.len() + context.len());
        info.extend_from_slice(&(len as u16).to_be_bytes());
        info.push((6 + label.len()) as u8);
        info.extend_from_slice(b"tls13 ");
        info.extend_from_slice(label.as_bytes());
        info.push(context.len() as u8);
        info.extend_from_slice(context);
        self.expand(secret, &info, len)
    }

    /// Derive-Secret(secret, label, transcript hash).
    pub fn derive_secret(self, secret: &[u8], label: &str, transcript_hash: &[u8]) -> Vec<u8> {
        self.expand_label(secret, label, transcript_hash, self.size())
    }
}
