//! Physical frame allocator: a binary buddy allocator over orders 0–18
//! (4 KiB to 1 GiB) with a 16-byte metadata entry per frame
//! (ARCHITECTURE.md §4.1).
//!
//! Only `region::USABLE` memory at or above 1 MiB is ever handed out, so
//! firmware, ACPI and everything `vros-boot` set up (`VROS_BOOT`) stay
//! untouched. The metadata array itself is carved from the start of the first
//! usable range large enough to hold it.
//!
//! Invariant kept by every operation: a frame's metadata says `FREE` exactly
//! when the frame heads a block on free list `order`. Frames inside a block
//! (free or used) are `TAIL` or `RESERVED`, never `FREE`, so a buddy check
//! cannot be fooled by stale state.

use crate::layout::PHYS_OFFSET;
use crate::sync::SpinLock;
use vros_bootinfo::{BootInfo, region};

/// Size of a frame.
pub const FRAME_SIZE: u64 = 4096;
/// Largest block order (2^18 frames = 1 GiB).
pub const MAX_ORDER: usize = 18;
const NONE: u32 = u32::MAX;

/// Per-frame metadata, 16 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct FrameMeta {
    state: u8,
    order: u8,
    flags: u16,
    /// Free block head: next block on its list. Used block head: reference count.
    count: u32,
    /// Free block head: previous block on its list. Used: owning object id.
    word: u64,
}

/// State 0, what the zeroed array starts as: not managed (holes, firmware).
#[expect(
    dead_code,
    reason = "named for documentation; the zeroed array is all RESERVED"
)]
const RESERVED: u8 = 0;
const FREE: u8 = 1;
const TAIL: u8 = 2;
const USED: u8 = 3;

const _: () = assert!(size_of::<FrameMeta>() == 16);

struct Allocator {
    meta: Option<&'static mut [FrameMeta]>,
    heads: [u32; MAX_ORDER + 1],
    free_frames: u64,
    total_frames: u64,
    meta_frames: u64,
}

static FRAMES: SpinLock<Allocator> = SpinLock::new(Allocator {
    meta: None,
    heads: [NONE; MAX_ORDER + 1],
    free_frames: 0,
    total_frames: 0,
    meta_frames: 0,
});

/// Usage figures, in frames.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    /// Frames available for allocation.
    pub free: u64,
    /// Usable frames the allocator manages (excluding its own metadata).
    pub total: u64,
    /// Frames holding the metadata array.
    pub metadata: u64,
}

/// Why `init` could not set up the allocator.
#[derive(Clone, Copy, Debug)]
pub enum InitError {
    /// No usable range can hold the metadata array.
    NoRoomForMetadata,
}

fn usable_ranges(info: &BootInfo) -> impl Iterator<Item = (u64, u64)> + '_ {
    info.regions()
        .iter()
        .filter(|r| r.kind == region::USABLE)
        .map(|r| (r.start.max(0x10_0000), r.end()))
        .filter(|(s, e)| s < e)
}

/// Takes ownership of the usable memory described by the boot memory map.
pub(crate) fn init(info: &BootInfo) -> Result<(), InitError> {
    let frame_count = usable_ranges(info)
        .map(|(_, e)| e / FRAME_SIZE)
        .max()
        .unwrap_or(0);
    let meta_bytes = frame_count * size_of::<FrameMeta>() as u64;
    let meta_frames = meta_bytes.div_ceil(FRAME_SIZE);
    let meta_phys = usable_ranges(info)
        .find(|(s, e)| e - s >= meta_frames * FRAME_SIZE)
        .map(|(s, _)| s)
        .ok_or(InitError::NoRoomForMetadata)?;
    let ptr = (PHYS_OFFSET + meta_phys) as *mut FrameMeta;
    // SAFETY: the range is usable RAM (covered by the direct map, invariant 2)
    // that nothing else owns yet, since the allocator is not initialised; it
    // is zeroed, which is a valid `FrameMeta` (all `RESERVED`), before the
    // slice is created, and is never handed out because the loop below
    // starts usable memory after it.
    unsafe {
        ptr.cast::<u8>()
            .write_bytes(0, (meta_frames * FRAME_SIZE) as usize)
    };
    // SAFETY: as above; the memory is exclusively owned from here on through
    // the allocator lock, and `frame_count` entries fit in it.
    let meta = unsafe { core::slice::from_raw_parts_mut(ptr, frame_count as usize) };

    let mut a = FRAMES.lock();
    a.meta = Some(meta);
    a.meta_frames = meta_frames;
    let meta_end = meta_phys + meta_frames * FRAME_SIZE;
    for (start, end) in usable_ranges(info) {
        let start = if start == meta_phys { meta_end } else { start };
        let (mut f, end) = (start / FRAME_SIZE, end / FRAME_SIZE);
        while f < end {
            let order = (0..=MAX_ORDER)
                .rev()
                .find(|&k| f.is_multiple_of(1 << k) && f + (1 << k) <= end)
                .unwrap_or(0);
            a.push(f as u32, order);
            a.free_frames += 1 << order;
            f += 1 << order;
        }
    }
    a.total_frames = a.free_frames;
    Ok(())
}

impl Allocator {
    fn meta(&mut self) -> &mut [FrameMeta] {
        self.meta.as_deref_mut().unwrap_or(&mut [])
    }

    fn push(&mut self, f: u32, order: usize) {
        let head = self.heads[order];
        let m = self.meta();
        m[f as usize] = FrameMeta {
            state: FREE,
            order: order as u8,
            flags: 0,
            count: head,
            word: u64::from(NONE),
        };
        if head != NONE {
            m[head as usize].word = u64::from(f);
        }
        self.heads[order] = f;
    }

    fn remove(&mut self, f: u32, order: usize) {
        let m = self.meta();
        let (next, prev) = (m[f as usize].count, m[f as usize].word as u32);
        if next != NONE {
            m[next as usize].word = u64::from(prev);
        }
        if prev != NONE {
            m[prev as usize].count = next;
        } else {
            self.heads[order] = next;
        }
        self.meta()[f as usize].state = TAIL;
    }

    fn alloc(&mut self, order: usize) -> Option<u32> {
        let mut k = (order..=MAX_ORDER).find(|&k| self.heads[k] != NONE)?;
        let f = self.heads[k];
        self.remove(f, k);
        while k > order {
            k -= 1;
            self.push(f + (1 << k), k);
        }
        self.meta()[f as usize] = FrameMeta {
            state: USED,
            order: order as u8,
            flags: 0,
            count: 1,
            word: 0,
        };
        self.free_frames -= 1 << order;
        Some(f)
    }

    fn free(&mut self, f: u32) -> Result<(), FreeError> {
        let m = self.meta();
        let entry = m.get(f as usize).copied().ok_or(FreeError::NotManaged)?;
        if entry.state != USED {
            return Err(FreeError::NotAllocated);
        }
        let order = usize::from(entry.order);
        self.free_frames += 1 << order;
        let (mut f, mut k) = (f, order);
        while k < MAX_ORDER {
            let buddy = f ^ (1 << k);
            let m = self.meta();
            let mergeable = m
                .get(buddy as usize)
                .is_some_and(|b| b.state == FREE && usize::from(b.order) == k);
            if !mergeable {
                break;
            }
            self.remove(buddy, k);
            self.meta()[f as usize].state = TAIL;
            f = f.min(buddy);
            k += 1;
        }
        self.push(f, k);
        Ok(())
    }
}

/// Why `free` refused a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreeError {
    /// The address is outside the managed memory.
    NotManaged,
    /// The frame does not head an allocated block.
    NotAllocated,
}

/// Zero-fills `frames` frames starting at `phys` through the direct map.
fn zero(phys: u64, frames: u64) {
    let ptr = (PHYS_OFFSET + phys) as *mut u8;
    // SAFETY: the block was just taken from the allocator, so no one else uses
    // it; usable memory is always covered by the direct map (invariant 2).
    unsafe { ptr.write_bytes(0, (frames * FRAME_SIZE) as usize) };
}

/// Smallest order whose block holds `frames` frames.
pub fn order_for(frames: u64) -> usize {
    frames.max(1).next_power_of_two().trailing_zeros() as usize
}

/// Allocates a zeroed block of 2^`order` contiguous frames, aligned to its
/// size, and returns its physical address.
pub(crate) fn alloc_order(order: usize) -> Option<u64> {
    if order > MAX_ORDER {
        return None;
    }
    let f = FRAMES.lock().alloc(order)?;
    let phys = u64::from(f) * FRAME_SIZE;
    zero(phys, 1 << order);
    Some(phys)
}

/// Allocates one zeroed frame and returns its physical address.
pub(crate) fn alloc() -> Option<u64> {
    alloc_order(0)
}

/// Allocates at least `n` physically contiguous zeroed frames (rounded up to
/// a power of two); `free` returns the whole block.
pub(crate) fn alloc_contiguous(n: u64) -> Option<u64> {
    alloc_order(order_for(n))
}

/// Returns a block from `alloc*` to the allocator.
pub(crate) fn free(phys: u64) -> Result<(), FreeError> {
    let f = u32::try_from(phys / FRAME_SIZE).map_err(|_| FreeError::NotManaged)?;
    FRAMES.lock().free(f)
}

/// Current usage.
pub fn stats() -> Stats {
    let a = FRAMES.lock();
    Stats {
        free: a.free_frames,
        total: a.total_frames,
        metadata: a.meta_frames,
    }
}

/// Number of free blocks of each order, for tests and inspection.
pub fn free_blocks() -> [u32; MAX_ORDER + 1] {
    let mut a = FRAMES.lock();
    let mut counts = [0; MAX_ORDER + 1];
    for (k, count) in counts.iter_mut().enumerate() {
        let mut f = a.heads[k];
        while f != NONE {
            *count += 1;
            f = a.meta()[f as usize].count;
        }
    }
    counts
}

/// Test hooks: the allocator's public behaviour, without handing raw frames
/// to safe code. Each call allocates and frees within itself.
pub mod selftest {
    use super::*;

    /// Allocates blocks of the given orders, checks alignment and that they
    /// do not overlap, frees them in reverse, checks that a double free is
    /// refused, and checks that free memory and the
    /// free-list shape return to where they were.
    pub fn alloc_free_roundtrip(orders: &[usize]) -> Result<(), &'static str> {
        // The list is allocated first: the heap may take a frame for it.
        let mut got = alloc::vec::Vec::with_capacity(orders.len());
        let before = (stats().free, free_blocks());
        for &order in orders {
            let phys = alloc_order(order).ok_or("allocation failed")?;
            if !phys.is_multiple_of(FRAME_SIZE << order) {
                return Err("block not aligned to its size");
            }
            got.push((phys, order));
        }
        for (i, &(a, ka)) in got.iter().enumerate() {
            for &(b, kb) in &got[i + 1..] {
                let (ea, eb) = (a + (FRAME_SIZE << ka), b + (FRAME_SIZE << kb));
                if a < eb && b < ea {
                    return Err("blocks overlap");
                }
            }
        }
        for &(phys, _) in got.iter().rev() {
            free(phys).map_err(|_| "free refused a block it handed out")?;
        }
        if free(got.first().map_or(0, |g| g.0)) != Err(FreeError::NotAllocated) {
            return Err("double free not detected");
        }
        if (stats().free, free_blocks()) != before {
            return Err("free memory or free-list shape changed");
        }
        Ok(())
    }

    /// Allocates `n` single frames, frees the even-numbered ones and then the
    /// odd ones, so every free has to find and merge a buddy freed earlier,
    /// and checks that the free-list shape returns to where it was.
    pub fn interleaved_free(n: usize) -> Result<(), &'static str> {
        let mut got = alloc::vec::Vec::with_capacity(n);
        let before = (stats().free, free_blocks());
        for _ in 0..n {
            got.push(alloc().ok_or("allocation failed")?);
        }
        for pass in [0, 1] {
            for &phys in got.iter().skip(pass).step_by(2) {
                free(phys).map_err(|_| "free refused a frame it handed out")?;
            }
        }
        if (stats().free, free_blocks()) != before {
            return Err("free memory or free-list shape changed");
        }
        Ok(())
    }
}
