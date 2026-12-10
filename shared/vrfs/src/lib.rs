//! VRFS, the VROS root filesystem (docs/plans/M8.md §1-§6).
//!
//! A copy-on-write B+tree over a block device: a commit writes every
//! changed block to free space, flushes, then writes the superblock that
//! points at the new tree and flushes again. Until that superblock lands
//! the previous tree is complete and untouched, so a crash at any moment
//! leaves the last committed state, with nothing to replay. Every block
//! reference carries the checksum of the block it points to, so a torn or
//! corrupted block is reported ([`Error::Corrupt`]), never returned.
//!
//! The crate does no I/O of its own: it works on a [`BlockDevice`]. The
//! `fs` service gives it a virtio-blk connection; tests give it memory.
//!
//! Layout: block 0 unused; blocks 1 and 2 the two superblock copies;
//! the rest tree nodes, file data and the space map (the free extents,
//! rewritten whole at each commit).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod check;
mod format;
mod fs;
mod space;
mod tree;

pub use check::Report;
pub use format::{BLOCK, Ref};
pub use fs::{DirEntry, Fs, Kind, Stat};

/// Bytes in a file's data kept inside the tree (small files).
pub const INLINE_MAX: usize = 1536;
/// Longest name in a directory.
pub const NAME_MAX: usize = 255;
/// Most blocks one extent item covers.
pub const EXTENT_BLOCKS: u64 = 32;

/// Why an operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The device failed a read, write or flush.
    Io,
    /// A block's checksum did not match its reference (or a structure is
    /// malformed): the block number.
    Corrupt(u64),
    /// No valid superblock: not a VRFS volume.
    NotVrfs,
    /// No space left for the data (deletes still work).
    NoSpace,
    NotFound,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
    /// The name is empty, too long, or contains `/` or NUL.
    BadName,
    /// The operation makes no sense (a directory moved into itself, ...).
    Invalid,
    /// An earlier commit failed half-way: the volume must be mounted again.
    Broken,
}

/// A device of [`BLOCK`]-byte blocks. `flush` returns once everything
/// written before it is durable.
pub trait BlockDevice {
    /// Number of blocks.
    fn blocks(&self) -> u64;
    /// Reads `buf.len() / BLOCK` blocks from `start`.
    fn read(&mut self, start: u64, buf: &mut [u8]) -> Result<(), Error>;
    /// Writes `buf.len() / BLOCK` blocks at `start`.
    fn write(&mut self, start: u64, buf: &[u8]) -> Result<(), Error>;
    /// Makes every completed write durable.
    fn flush(&mut self) -> Result<(), Error>;
}

/// An object (file or directory) number. The root directory is 1.
pub type Id = u64;
/// The root directory.
pub const ROOT: Id = 1;

/// For the fuzzer (`cargo xtask fuzz`): gives one block's bytes to every
/// decoder that normally sits behind a checksum (superblock, tree node
/// and its items, space map). Whatever the bytes, it only returns.
#[doc(hidden)]
pub fn decode_block(block: u64, bytes: &[u8]) {
    if bytes.len() != BLOCK {
        return;
    }
    let _ = format::Super::decode(bytes);
    let _ = format::decode_space(block, bytes);
    if let Ok((_, format::Stored::Leaf(items))) = format::decode_node(block, bytes) {
        for (_, value) in items {
            let _ = fs::Stat::decode(&value);
            let _ = fs::decode_names(&value);
            let _ = fs::Extent::decode(&value);
        }
    }
}

#[cfg(test)]
mod tests;
