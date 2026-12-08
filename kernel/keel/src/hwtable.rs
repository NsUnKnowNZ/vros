//! Pages of tables that hardware reads from RAM: the IOMMU's root, context,
//! second-level page and interrupt remapping tables, and its invalidation
//! queue (ARCHITECTURE.md §3.3).
//!
//! A `HwTable` is a zeroed frame that belongs to the kernel, is never
//! mapped into user space, and is reached only as 64-bit words through the
//! direct map (invariant 17). Each store is one aligned 64-bit write, so the
//! hardware never sees half an entry; entries wider than that are written
//! in the order the hardware's specification asks (present bit last).

use crate::frames;
use crate::frames::FRAME_SIZE;
use crate::layout::PHYS_OFFSET;

/// Words in one table page.
pub const WORDS: usize = (FRAME_SIZE / 8) as usize;

/// One zeroed 4 KiB table page; freed on drop.
#[derive(Debug)]
pub struct HwTable {
    phys: u64,
}

impl HwTable {
    /// A fresh zeroed page.
    pub fn new() -> Option<Self> {
        frames::alloc().map(|phys| Self { phys })
    }

    /// Its physical address (what the hardware is told).
    pub fn phys(&self) -> u64 {
        self.phys
    }

    fn word(&self, index: usize) -> Option<*mut u64> {
        (index < WORDS).then(|| (PHYS_OFFSET + self.phys + 8 * index as u64) as *mut u64)
    }

    /// Reads word `index` (0 if out of range).
    pub fn read(&self, index: usize) -> u64 {
        self.word(index).map_or(0, |p| {
            // SAFETY: `p` is an aligned word inside a frame this object owns
            // (invariant 3), reached through the direct map, and no Rust
            // reference points into it (invariant 17); hardware may write
            // it, hence the volatile load.
            unsafe { p.read_volatile() }
        })
    }

    /// Writes word `index` (ignored if out of range).
    pub fn write(&self, index: usize, value: u64) {
        if let Some(p) = self.word(index) {
            // SAFETY: as in `read`; one aligned 64-bit store.
            unsafe { p.write_volatile(value) };
        }
    }

    /// Writes the cache line holding word `index` back to memory, for
    /// hardware that does not snoop CPU caches when it walks tables.
    pub fn flush(&self, index: usize) {
        if let Some(p) = self.word(index) {
            // SAFETY: `clflush` of an address in a frame this object owns;
            // it changes no data, only where the data is held.
            unsafe {
                core::arch::asm!("clflush [{}]", in(reg) p, options(nostack, preserves_flags))
            };
        }
    }
}

impl Drop for HwTable {
    fn drop(&mut self) {
        let _ = frames::free(self.phys);
    }
}
