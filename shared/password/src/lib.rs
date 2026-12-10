//! The screen lock's password (docs/plans/M17.md §5; decision L1). The
//! shell never keeps the password, only a [`Record`]: a random salt and
//! the Argon2id hash of the password with it, in a small text file
//! ([`FILE`]). Checking a password hashes it again with the record's salt
//! and cost and compares.
//!
//! The cost is OWASP's minimum for Argon2id: 19 MiB of memory, 2 passes,
//! 1 lane. Guessing a password costs that much memory per guess, which
//! is what keeps graphics cards slow at it.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use argon2::{Algorithm, Argon2, Params, Version};

/// Where the shell keeps the record (from the root of its namespace).
pub const FILE: &str = "/volume/etc/password";
/// Memory per hash, KiB (19 MiB).
pub const MEMORY_KIB: u32 = 19 * 1024;
/// Passes over the memory.
pub const PASSES: u32 = 2;
/// The most memory and passes a record may ask for (a damaged or planted
/// file cannot make a check take the machine's memory).
pub const MEMORY_KIB_MAX: u32 = 64 * 1024;
pub const PASSES_MAX: u32 = 10;
pub const SALT: usize = 16;
pub const HASH: usize = 32;

/// Why a password could not be hashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The cost is outside what Argon2 or [`MEMORY_KIB_MAX`] allows.
    Cost,
    /// No memory for the hash.
    Memory,
}

/// Argon2id of `password` with `salt`.
fn derive(password: &[u8], salt: &[u8], memory_kib: u32, passes: u32) -> Result<[u8; HASH], Error> {
    if memory_kib > MEMORY_KIB_MAX || passes > PASSES_MAX {
        return Err(Error::Cost);
    }
    let params = Params::new(memory_kib, passes, 1, Some(HASH)).map_err(|_| Error::Cost)?;
    let mut out = [0u8; HASH];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, salt, &mut out)
        .map_err(|_| Error::Memory)?;
    Ok(out)
}

/// What is kept of a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub memory_kib: u32,
    pub passes: u32,
    pub salt: [u8; SALT],
    pub hash: [u8; HASH],
}

impl Record {
    /// The record of `password` with a fresh random `salt`, at the
    /// standard cost.
    pub fn new(password: &str, salt: [u8; SALT]) -> Result<Self, Error> {
        Self::with_cost(password, salt, MEMORY_KIB, PASSES)
    }

    /// As [`Record::new`] at another cost (tests use a small one).
    pub fn with_cost(
        password: &str,
        salt: [u8; SALT],
        memory_kib: u32,
        passes: u32,
    ) -> Result<Self, Error> {
        Ok(Record {
            memory_kib,
            passes,
            salt,
            hash: derive(password.as_bytes(), &salt, memory_kib, passes)?,
        })
    }

    /// Whether `password` is the one this record was made from. Every
    /// byte of the two hashes is compared, whatever differs.
    pub fn matches(&self, password: &str) -> bool {
        let Ok(hash) = derive(
            password.as_bytes(),
            &self.salt,
            self.memory_kib,
            self.passes,
        ) else {
            return false;
        };
        let mut differ = 0u8;
        for (a, b) in hash.iter().zip(&self.hash) {
            differ |= a ^ b;
        }
        differ == 0
    }

    /// The file's text.
    pub fn to_text(&self) -> String {
        format!(
            "# The screen lock's password, kept by the shell as a salted Argon2id\n\
             # hash (docs/plans/M17.md). `vros password` changes it; deleting this\n\
             # file removes the lock.\n\
             argon2id v=19 m={} t={} p=1\nsalt={}\nhash={}\n",
            self.memory_kib,
            self.passes,
            hex(&self.salt),
            hex(&self.hash)
        )
    }

    /// Reads a file's text; `None` if it is not a record.
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'));
        let mut head = lines.next()?.split(' ');
        if head.next()? != "argon2id" || head.next()? != "v=19" {
            return None;
        }
        let memory_kib: u32 = head.next()?.strip_prefix("m=")?.parse().ok()?;
        let passes: u32 = head.next()?.strip_prefix("t=")?.parse().ok()?;
        if head.next()? != "p=1" || head.next().is_some() {
            return None;
        }
        if memory_kib > MEMORY_KIB_MAX || passes > PASSES_MAX {
            return None;
        }
        let mut record = Record {
            memory_kib,
            passes,
            salt: [0; SALT],
            hash: [0; HASH],
        };
        unhex(lines.next()?.strip_prefix("salt=")?, &mut record.salt)?;
        unhex(lines.next()?.strip_prefix("hash=")?, &mut record.hash)?;
        lines.next().is_none().then_some(record)
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn unhex(text: &str, out: &mut [u8]) -> Option<()> {
    if text.len() != out.len() * 2 || !text.is_ascii() {
        return None;
    }
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2id_gives_the_reference_implementation_s_hash() {
        // phc-winner-argon2 `test.c`: Argon2id v19, t=2, m=2^16 KiB, p=1.
        let hash = derive(b"password", b"somesalt", 1 << 16, 2).unwrap();
        assert_eq!(
            hex(&hash),
            "09316115d5cf24ed5a15a31a3ba326e5cf32edc24702987c02b6566f61913cf7"
        );
    }

    #[test]
    fn a_record_takes_its_password_and_no_other() {
        let r = Record::new("correct horse", [7; SALT]).unwrap();
        assert_eq!((r.memory_kib, r.passes), (19456, 2));
        assert!(r.matches("correct horse"));
        assert!(!r.matches("correct horsf"));
        assert!(!r.matches(""));
        // Another salt gives another hash for the same password.
        let other = Record::new("correct horse", [8; SALT]).unwrap();
        assert_ne!(r.hash, other.hash);
    }

    #[test]
    fn the_file_reads_back_and_a_damaged_one_is_no_record() {
        let r = Record::with_cost("pw", [0xab; SALT], 64, 1).unwrap();
        let text = r.to_text();
        assert!(
            text.contains("\nargon2id v=19 m=64 t=1 p=1\nsalt=abababab"),
            "{text}"
        );
        assert_eq!(Record::parse(&text), Some(r.clone()));
        assert!(Record::parse(&text).unwrap().matches("pw"));
        for bad in [
            "",
            "argon2i v=19 m=64 t=1 p=1\nsalt=00\nhash=00\n",
            &text.replace("m=64", "m=99999999"),
            &text.replace("t=1", "t=11"),
            &text.replace("salt=ab", "salt=zz"),
            &text.replace("hash=", "hash=00"),
            &format!("{text}more\n"),
        ] {
            assert_eq!(Record::parse(bad), None, "{bad}");
        }
        assert_eq!(
            Record::with_cost("pw", [0; SALT], MEMORY_KIB_MAX + 1, 1),
            Err(Error::Cost)
        );
    }
}
