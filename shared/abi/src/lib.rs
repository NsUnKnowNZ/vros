//! The VROS system call ABI (ARCHITECTURE.md §6.2).
//!
//! Calling convention: `syscall` with the number in `rax` and arguments in
//! `rdi, rsi, rdx, r10, r8, r9`. The result comes back in `rax`: values
//! `0..=isize::MAX` are success, and `-1..=-4095` encode an [`Error`].
//!
//! Process entry: execution starts at the ELF entry point with all general
//! registers zero and `rsp ≡ 8 (mod 16)`, as if `_start` had been called.
//!
//! Milestone 1 implements only the calls `init` needs. `PROCESS_LIST` is
//! temporary and will be replaced by `object_inspect` in Milestone 2.
#![no_std]
#![forbid(unsafe_code)]

/// ABI version checked by `vros-rt` (bumped on any incompatible change).
pub const ABI_VERSION: u32 = 1;

/// System call numbers.
pub mod nr {
    /// `log_write(ptr, len) -> len`: write UTF-8 text to the kernel log and console.
    pub const LOG_WRITE: usize = 0;
    /// `clock_get() -> ns`: monotonic nanoseconds since the kernel started.
    pub const CLOCK_GET: usize = 1;
    /// `process_list(buf, cap) -> count`: fill `buf` with up to `cap` [`ProcessRecord`]s.
    ///
    /// [`ProcessRecord`]: super::ProcessRecord
    pub const PROCESS_LIST: usize = 2;
    /// `process_exit(code) -> !`: end the calling process.
    pub const PROCESS_EXIT: usize = 3;
}

/// Errors a system call can return.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The call number does not exist.
    UnknownCall = 1,
    /// A pointer argument is not a valid, mapped user address range.
    BadAddress = 2,
    /// An argument is out of range.
    InvalidArgument = 3,
    /// Text passed to `log_write` is not UTF-8.
    NotUtf8 = 4,
}

impl Error {
    /// Encodes the error as a raw `rax` value.
    pub fn to_raw(self) -> usize {
        (self as usize).wrapping_neg()
    }

    /// Decodes a raw `rax` value.
    pub fn decode(raw: usize) -> Result<usize, Error> {
        let neg = raw.wrapping_neg();
        if raw as isize >= 0 {
            return Ok(raw);
        }
        Err(match neg {
            1 => Error::UnknownCall,
            2 => Error::BadAddress,
            3 => Error::InvalidArgument,
            _ => Error::NotUtf8,
        })
    }
}

/// States a process can be in.
pub mod state {
    /// Running or ready to run.
    pub const RUNNING: u32 = 1;
    /// Exited; the record is kept until reaped.
    pub const EXITED: u32 = 2;
}

/// One row of the process table as returned by `process_list`.
///
/// Transferred as [`ProcessRecord::SIZE`] little-endian bytes so neither side
/// needs to reinterpret raw memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessRecord {
    /// Process id, never reused within a boot.
    pub pid: u64,
    /// Parent process id (0 for processes created by the kernel).
    pub parent: u64,
    /// One of the [`state`] constants.
    pub state: u32,
    /// Privilege level the process runs at (3 for every user process).
    pub cpl: u32,
    /// Process name, UTF-8, zero padded.
    pub name: [u8; 16],
}

impl ProcessRecord {
    /// Encoded size in bytes.
    pub const SIZE: usize = 40;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.pid.to_le_bytes());
        out[8..16].copy_from_slice(&self.parent.to_le_bytes());
        out[16..20].copy_from_slice(&self.state.to_le_bytes());
        out[20..24].copy_from_slice(&self.cpl.to_le_bytes());
        out[24..40].copy_from_slice(&self.name);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let u64_at = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8]));
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap_or([0; 4]));
        let mut name = [0; 16];
        name.copy_from_slice(&bytes[24..40]);
        Self {
            pid: u64_at(0),
            parent: u64_at(8),
            state: u32_at(16),
            cpl: u32_at(20),
            name,
        }
    }

    /// The name as text, without padding.
    pub fn name_str(&self) -> &str {
        let len = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}
