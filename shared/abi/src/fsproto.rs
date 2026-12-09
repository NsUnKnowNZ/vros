//! The protocol of the `fs` service (user space; M3 step 6).
//!
//! A process's namespace is a channel to `fs` (the start-up block's
//! `namespace` handle). Each request is a `channel_call`: one op byte, then
//! a path in normal form (`bin/fs`; empty for the root, see
//! `vros_archive::valid_path`). Each reply starts with a `u32` status: 0,
//! or an [`Error`](crate::Error) code.
//!
//! - [`op::OPEN`]: a [`Stat`] after the status; for a file, the reply
//!   carries a memory object holding its bytes (read-only; executable if
//!   the file is a program).
//! - [`op::STAT`]: a [`Stat`] after the status.
//! - [`op::READ_DIR`]: after the status, a `u32` count, then per entry
//!   one kind byte, a `u16` name length and the name.
//! - [`op::CONNECT`]: the reply carries a new channel to the same
//!   namespace (for a child process); with a path, a channel whose root
//!   is that directory (a directory capability: `..` cannot leave it).
//!
//! Writable volumes (M8, docs/plans/M8.md): the root volume appears as
//! the directory [`VOLUME`] at the root of the boot archive's namespace.
//! Files there are used through sessions, numbered per channel:
//!
//! - [`op::OPEN_FILE`]: one [`open`] flags byte, then the path. Reply: a
//!   [`Stat`] and a `u32` session (or, for a boot archive file opened
//!   read-only, a memory object as with [`op::OPEN`] and session
//!   `u32::MAX`). [`op::OPEN`] of a volume file answers with a memory
//!   object holding a copy of its bytes (taken then).
//! - [`op::LIST`]: `u32` index to start at, then the path. Reply: a `u32`
//!   index to ask for next (0: the listing is complete), then a `u32`
//!   count and the entries as in [`op::READ_DIR`] (whose reply must fit
//!   one message).
//! - [`op::READ`]: `u32` session, `u64` offset, `u32` length. Reply: the
//!   bytes (fewer at the end of the file; at most [`DATA_MAX`]).
//! - [`op::WRITE`]: `u32` session, `u64` offset, the bytes (at most
//!   [`DATA_MAX`]). Reply: `u32` bytes written.
//! - [`op::TRUNCATE`]: `u32` session, `u64` size.
//! - [`op::FILE_STAT`]: `u32` session. Reply: a [`Stat`].
//! - [`op::SYNC`]: `u32` session (or `u32::MAX`: the whole volume).
//!   Returns once everything written before it is durable.
//! - [`op::CLOSE`]: `u32` session.
//! - [`op::MKDIR`], [`op::REMOVE`] (one byte: 1 for a directory, which
//!   must be empty, 0 for a file; then the path), [`op::RENAME`] (`u16`
//!   length of the old path, the old path, the new path; it replaces a
//!   file of the new name): paths as above.
//! - [`op::CHECK`]: checks the whole volume (reading every block); the
//!   reply is a text report, empty of problems on a clean volume.

use crate::Error;

/// Request codes.
pub mod op {
    /// Open a file (or check a directory exists).
    pub const OPEN: u8 = 1;
    /// Metadata only.
    pub const STAT: u8 = 2;
    /// List a directory.
    pub const READ_DIR: u8 = 3;
    /// A new channel to this namespace (or to a directory in it).
    pub const CONNECT: u8 = 4;
    /// Open a file through a session, with [`super::open`] flags.
    pub const OPEN_FILE: u8 = 5;
    pub const READ: u8 = 6;
    pub const WRITE: u8 = 7;
    pub const TRUNCATE: u8 = 8;
    pub const FILE_STAT: u8 = 9;
    pub const SYNC: u8 = 10;
    pub const CLOSE: u8 = 11;
    pub const MKDIR: u8 = 12;
    pub const REMOVE: u8 = 13;
    pub const RENAME: u8 = 14;
    pub const CHECK: u8 = 15;
    /// List a directory in parts.
    pub const LIST: u8 = 16;
}

/// [`op::OPEN_FILE`] flags.
pub mod open {
    pub const WRITE: u8 = 1;
    /// Create the file if it does not exist.
    pub const CREATE: u8 = 2;
    /// Fail if it exists (with `CREATE`).
    pub const EXCLUSIVE: u8 = 4;
    /// Cut it to 0 bytes.
    pub const TRUNCATE: u8 = 8;
}

/// The directory under which the root volume appears.
pub const VOLUME: &[u8] = b"volume";

/// Most bytes one [`op::READ`] returns or one [`op::WRITE`] carries.
pub const DATA_MAX: usize = 60 * 1024;

/// Session number meaning "no session" (a memory object was given) or
/// "the whole volume" ([`op::SYNC`]).
pub const NO_SESSION: u32 = u32::MAX;

/// Node kinds.
pub mod kind {
    /// A file.
    pub const FILE: u8 = 1;
    /// A directory.
    pub const DIR: u8 = 2;
}

/// Longest path in a request.
pub const PATH_MAX: usize = 4096;

/// Metadata of a node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    /// [`kind::FILE`] or [`kind::DIR`].
    pub kind: u8,
    /// Whether the file is a program.
    pub executable: bool,
    /// Whether it can be changed (on a volume, not in the boot archive).
    pub writable: bool,
    /// Bytes (0 for directories).
    pub size: u64,
}

impl Stat {
    /// Encoded size (after the status).
    pub const SIZE: usize = 12;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0] = self.kind;
        out[1] = u8::from(self.executable);
        out[2] = u8::from(self.writable);
        out[3] = 0;
        out[4..12].copy_from_slice(&self.size.to_le_bytes());
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let mut size = [0u8; 8];
        size.copy_from_slice(&bytes[4..12]);
        Self {
            kind: bytes[0],
            executable: bytes[1] & 1 != 0,
            writable: bytes[2] & 1 != 0,
            size: u64::from_le_bytes(size),
        }
    }
}

/// Splits a reply into its status and the rest.
pub fn reply_status(reply: &[u8]) -> Result<&[u8], Error> {
    let (status, rest) = reply
        .split_first_chunk::<4>()
        .ok_or(Error::InvalidArgument)?;
    match i32::from_le_bytes(*status) {
        0 => Ok(rest),
        code => Err(Error::from_code(code).unwrap_or(Error::InvalidArgument)),
    }
}

/// Puts a path into normal form in `out` (no leading `/`, no empty, `.`
/// or `..` components; `..` at the root stays at the root, as there is
/// nothing above a namespace). Returns the length, or `None` if it does
/// not fit.
pub fn normalize(path: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    for c in path.split(|&b| b == b'/') {
        match c {
            b"" | b"." => {}
            b".." => {
                len = out[..len].iter().rposition(|&b| b == b'/').unwrap_or(0);
            }
            name => {
                let sep = usize::from(len != 0);
                let end = len + sep + name.len();
                if end > out.len() {
                    return None;
                }
                if sep == 1 {
                    out[len] = b'/';
                }
                out[len + sep..end].copy_from_slice(name);
                len = end;
            }
        }
    }
    Some(len)
}

/// One entry of a [`op::READ_DIR`] reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirEntry<'a> {
    /// Its name.
    pub name: &'a [u8],
    /// [`kind::FILE`] or [`kind::DIR`].
    pub kind: u8,
}

/// Iterates the entries of a [`op::READ_DIR`] reply body (after the
/// status); stops at the first malformed entry.
pub fn dir_entries(body: &[u8]) -> impl Iterator<Item = DirEntry<'_>> {
    let (count, mut rest) = match body.split_first_chunk::<4>() {
        Some((c, r)) => (u32::from_le_bytes(*c), r),
        None => (0, &[][..]),
    };
    (0..count).map_while(move |_| {
        let (&kind, r) = rest.split_first()?;
        let (len, r) = r.split_first_chunk::<2>()?;
        let (name, r) = r.split_at_checked(u16::from_le_bytes(*len) as usize)?;
        rest = r;
        Some(DirEntry { name, kind })
    })
}
