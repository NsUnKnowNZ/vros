//! Physical frame allocator (Milestone 1: bump allocation over the usable
//! regions plus a free list; the buddy allocator arrives in Milestone 2).
//!
//! Only `region::USABLE` memory at or above 1 MiB is ever handed out, so
//! firmware, ACPI and everything `vros-boot` set up (`VROS_BOOT`) stay untouched.

use crate::layout::PHYS_OFFSET;
use crate::sync::SpinLock;
use vros_bootinfo::{BootInfo, region};

/// Size of a frame.
pub const FRAME_SIZE: u64 = 4096;
const MAX_RANGES: usize = 128;

struct Allocator {
    ranges: [(u64, u64); MAX_RANGES],
    count: usize,
    current: usize,
    next: u64,
    free_head: u64,
    free_pages: u64,
    total_pages: u64,
}

static FRAMES: SpinLock<Allocator> = SpinLock::new(Allocator {
    ranges: [(0, 0); MAX_RANGES],
    count: 0,
    current: 0,
    next: 0,
    free_head: 0,
    free_pages: 0,
    total_pages: 0,
});

/// Usage figures, in frames.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    /// Frames available for allocation.
    pub free: u64,
    /// Usable frames the allocator manages.
    pub total: u64,
}

/// Takes ownership of the usable memory described by the boot memory map.
pub(crate) fn init(info: &BootInfo) {
    let mut a = FRAMES.lock();
    for r in info.regions().iter().filter(|r| r.kind == region::USABLE) {
        let start = r.start.max(0x10_0000);
        let end = r.end();
        if start < end && a.count < MAX_RANGES {
            let i = a.count;
            a.ranges[i] = (start, end);
            a.count += 1;
            a.total_pages += (end - start) / FRAME_SIZE;
        }
    }
    a.free_pages = a.total_pages;
    a.next = a.ranges[0].0;
}

/// Zero-fills a frame through the direct map.
fn zero(phys: u64) {
    let ptr = (PHYS_OFFSET + phys) as *mut u8;
    // SAFETY: `phys` was just taken from the allocator, so no one else uses it;
    // usable memory is always covered by the direct map (bootloader tables
    // before `paging::init`, the kernel's own afterwards).
    unsafe { ptr.write_bytes(0, FRAME_SIZE as usize) };
}

fn bump(a: &mut Allocator, frames: u64) -> Option<u64> {
    while a.current < a.count {
        let (_, end) = a.ranges[a.current];
        if a.next + frames * FRAME_SIZE <= end {
            let phys = a.next;
            a.next += frames * FRAME_SIZE;
            return Some(phys);
        }
        a.current += 1;
        if a.current < a.count {
            a.next = a.ranges[a.current].0;
        }
    }
    None
}

/// Allocates one zeroed frame and returns its physical address.
pub(crate) fn alloc() -> Option<u64> {
    let phys = {
        let mut a = FRAMES.lock();
        let phys = if a.free_head != 0 {
            let head = a.free_head;
            let link = (PHYS_OFFSET + head) as *const u64;
            // SAFETY: free frames store the next free frame's address in their
            // first 8 bytes (written by `free`), and are reachable via the direct map.
            a.free_head = unsafe { link.read() };
            Some(head)
        } else {
            bump(&mut a, 1)
        }?;
        a.free_pages -= 1;
        phys
    };
    zero(phys);
    Some(phys)
}

/// Allocates `n` physically contiguous zeroed frames.
pub(crate) fn alloc_contiguous(n: u64) -> Option<u64> {
    let phys = {
        let mut a = FRAMES.lock();
        let phys = bump(&mut a, n)?;
        a.free_pages -= n;
        phys
    };
    for i in 0..n {
        zero(phys + i * FRAME_SIZE);
    }
    Some(phys)
}

/// Returns a frame to the allocator.
pub(crate) fn free(phys: u64) {
    let mut a = FRAMES.lock();
    let link = (PHYS_OFFSET + phys) as *mut u64;
    // SAFETY: the caller owned the frame and gives it up; it is ours to reuse
    // as a free-list node, reachable via the direct map.
    unsafe { link.write(a.free_head) };
    a.free_head = phys;
    a.free_pages += 1;
}

/// Current usage.
pub fn stats() -> Stats {
    let a = FRAMES.lock();
    Stats {
        free: a.free_pages,
        total: a.total_pages,
    }
}
