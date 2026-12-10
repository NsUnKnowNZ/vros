//! A TLS 1.3 client (RFC 8446) for `web` (docs/plans/M16.md §4).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod aead;
pub mod bignum;
pub mod client;
pub mod der;
pub mod ec;
pub mod hash;
pub mod rsa;
#[cfg(any(test, feature = "server"))]
pub mod server;
pub mod x509;

#[cfg(test)]
mod tests;
