//! The block protocol (ARCHITECTURE.md §8.3), between a block driver and a
//! client holding a channel to it (from `devmgr`, class `block`).
//!
//! The client calls [`INFO`] once. The reply is an `i32` status (as in
//! [`fsproto`](crate::fsproto)), then [`Info`], with four handles:
//!
//! 1. the ring: a memory object of [`RING_BYTES`] laid out as below;
//! 2. the data area: a DMA buffer the device reads and writes directly
//!    (requests name byte offsets into it);
//! 3. the submit event: the client sets `SIGNALED` after adding requests;
//! 4. the complete event: the driver sets `SIGNALED` after adding
//!    completions.
//!
//! Ring layout (little-endian `u32` indexes that only ever grow; slot =
//! index % [`ENTRIES`]):
//!
//! | Offset | Field | Written by |
//! |---|---|---|
//! | 0 | submission tail | client |
//! | 4 | submission head | driver |
//! | 8 | completion tail | driver |
//! | 12 | completion head | client |
//! | [`SQ`] | [`ENTRIES`] requests of [`SQ_ENTRY`] bytes | client |
//! | [`CQ`] | [`ENTRIES`] completions of [`CQ_ENTRY`] bytes | driver |
//!
//! Request: `op` u8 at 0, `id` u32 at 4, `lba` u64 at 8, `sectors` u32 at
//! 16, data offset u64 at 24. Completion: `id` u32 at 0, status i32 at 4
//! (0 or an `Error` code; [`IO_ERROR`] when the device failed it), bytes
//! u32 at 8. A client keeps at most [`ENTRIES`] requests outstanding. When
//! the driver ends, the channel's peer closes: requests without a
//! completion did not happen and may be submitted again on a new
//! connection.

/// Call: the device's size and the shared objects.
pub const INFO: &[u8] = b"info";

/// Request operations.
pub mod op {
    /// Read sectors into the data area.
    pub const READ: u8 = 1;
    /// Write sectors from the data area.
    pub const WRITE: u8 = 2;
    /// Make written data durable.
    pub const FLUSH: u8 = 3;
}

/// Completion status when the device reported an error.
pub const IO_ERROR: i32 = -5;

/// Ring slots.
pub const ENTRIES: u32 = 64;
/// Size of the ring memory object.
pub const RING_BYTES: usize = 4096;
/// Offset of the submission entries.
pub const SQ: usize = 64;
/// Bytes per submission entry.
pub const SQ_ENTRY: usize = 32;
/// Offset of the completion entries.
pub const CQ: usize = SQ + ENTRIES as usize * SQ_ENTRY;
/// Bytes per completion entry.
pub const CQ_ENTRY: usize = 16;

/// What [`INFO`] returns after the status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// Sectors on the device.
    pub sectors: u64,
    /// Bytes per sector.
    pub sector_size: u32,
    /// Most bytes one request may move.
    pub max_transfer: u32,
    /// Bytes in the data area.
    pub data_bytes: u64,
    /// Whether writes are refused.
    pub read_only: bool,
}

impl Info {
    /// Encoded size in bytes.
    pub const SIZE: usize = 32;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.sectors.to_le_bytes());
        out[8..12].copy_from_slice(&self.sector_size.to_le_bytes());
        out[12..16].copy_from_slice(&self.max_transfer.to_le_bytes());
        out[16..24].copy_from_slice(&self.data_bytes.to_le_bytes());
        out[24] = u8::from(self.read_only);
        out[25..].fill(0);
    }

    /// Decodes from `b`.
    pub fn decode(b: &[u8; Self::SIZE]) -> Self {
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or([0; 8]));
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap_or([0; 4]));
        Self {
            sectors: u64_at(0),
            sector_size: u32_at(8),
            max_transfer: u32_at(12),
            data_bytes: u64_at(16),
            read_only: b[24] != 0,
        }
    }
}
