//! 4-level page tables (ARCHITECTURE.md §4.2).
//!
//! Page-table pages are typed kernel memory: never mapped to user space,
//! accessed only through the direct map, and only through an exclusively
//! borrowed [`AddressSpace`].

use crate::frames;
use crate::layout::{FRAMEBUFFER_VIRT, LAPIC_VIRT, MMIO_VIRT, PHYS_OFFSET};
use core::sync::atomic::{AtomicU64, Ordering};
use vros_bootinfo::{BootInfo, region};

/// Page-table entry bits.
pub mod flags {
    /// Mapping is present.
    pub const PRESENT: u64 = 1 << 0;
    /// Writable.
    pub const WRITABLE: u64 = 1 << 1;
    /// Reachable from user mode.
    pub const USER: u64 = 1 << 2;
    /// Write-through caching.
    pub const WRITE_THROUGH: u64 = 1 << 3;
    /// Caching disabled.
    pub const NO_CACHE: u64 = 1 << 4;
    /// Write-combining: `WRITE_THROUGH` alone selects PAT entry 1, which
    /// `cpu::set_pat` makes write-combining.
    pub const WRITE_COMBINING: u64 = WRITE_THROUGH;
    /// 2 MiB / 1 GiB page.
    pub const HUGE: u64 = 1 << 7;
    /// Not executable.
    pub const NO_EXECUTE: u64 = 1 << 63;
}
use flags::*;

const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

/// Why a mapping could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// No free frames for page tables.
    OutOfMemory,
    /// Something is already mapped there.
    AlreadyMapped,
    /// Address not aligned or outside the allowed half.
    BadAddress,
}

/// Physical address of the kernel's PML4, shared (upper half) by every space.
static KERNEL_PML4: AtomicU64 = AtomicU64::new(0);
/// Whether the CPU honours the NX bit (it is stripped otherwise).
static NX_MASK: AtomicU64 = AtomicU64::new(0);

/// One address space: a PML4 and the tables below it.
#[derive(Debug)]
pub struct AddressSpace {
    pml4: u64,
}

fn table_mut(_space: &mut AddressSpace, phys: u64) -> &mut [u64; 512] {
    let ptr = (PHYS_OFFSET + phys) as *mut [u64; 512];
    // SAFETY: `phys` is a page-table page of `_space` (reached by walking from
    // its PML4), typed kernel memory reachable through the direct map. The
    // returned borrow is tied to `&mut AddressSpace`, so no other reference to
    // the table exists while it lives. User spaces are only changed through
    // `&mut UserSpace` (the kernel keeps each behind a lock); the shared
    // kernel half is only modified during `init`, except the tables under
    // the device window, which only `mmio::map` changes, under its lock.
    unsafe { &mut *ptr }
}

fn table_ref(_space: &AddressSpace, phys: u64) -> &[u64; 512] {
    let ptr = (PHYS_OFFSET + phys) as *const [u64; 512];
    // SAFETY: as in `table_mut`; shared borrow of `_space` means no writer.
    unsafe { &*ptr }
}

impl AddressSpace {
    /// Allocates an empty PML4.
    pub(crate) fn new_empty() -> Result<Self, MapError> {
        Ok(Self {
            pml4: frames::alloc().ok_or(MapError::OutOfMemory)?,
        })
    }

    /// A user address space sharing the kernel half.
    pub(crate) fn new_user() -> Result<Self, MapError> {
        let mut space = Self::new_empty()?;
        let kernel = Self {
            pml4: KERNEL_PML4.load(Ordering::Relaxed),
        };
        let upper: [u64; 256] = table_ref(&kernel, kernel.pml4)[256..]
            .try_into()
            .unwrap_or([0; 256]);
        let pml4 = space.pml4;
        table_mut(&mut space, pml4)[256..].copy_from_slice(&upper);
        Ok(space)
    }

    fn walk_create(&mut self, virt: u64, depth: usize, user: bool) -> Result<&mut u64, MapError> {
        let mut table = self.pml4;
        for level in 0..depth {
            let shift = 39 - 9 * level;
            let index = ((virt >> shift) & 0x1FF) as usize;
            let entry = table_mut(self, table)[index];
            if entry & PRESENT == 0 {
                let child = frames::alloc().ok_or(MapError::OutOfMemory)?;
                let bits = PRESENT | WRITABLE | if user { USER } else { 0 };
                table_mut(self, table)[index] = child | bits;
                table = child;
            } else if entry & HUGE != 0 {
                return Err(MapError::AlreadyMapped);
            } else {
                table = entry & ADDR_MASK;
            }
        }
        let shift = 39 - 9 * depth;
        let index = ((virt >> shift) & 0x1FF) as usize;
        Ok(&mut table_mut(self, table)[index])
    }

    /// Maps one 4 KiB page.
    pub(crate) fn map_4k(&mut self, virt: u64, phys: u64, bits: u64) -> Result<(), MapError> {
        if !virt.is_multiple_of(4096) || !phys.is_multiple_of(4096) {
            return Err(MapError::BadAddress);
        }
        let nx = NX_MASK.load(Ordering::Relaxed);
        let entry = self.walk_create(virt, 3, bits & USER != 0)?;
        if *entry & PRESENT != 0 {
            return Err(MapError::AlreadyMapped);
        }
        *entry = phys | PRESENT | (bits & !NO_EXECUTE) | (bits & nx);
        Ok(())
    }

    /// Maps one 2 MiB page.
    pub(crate) fn map_2m(&mut self, virt: u64, phys: u64, bits: u64) -> Result<(), MapError> {
        if !virt.is_multiple_of(2 << 20) || !phys.is_multiple_of(2 << 20) {
            return Err(MapError::BadAddress);
        }
        let nx = NX_MASK.load(Ordering::Relaxed);
        let entry = self.walk_create(virt, 2, bits & USER != 0)?;
        if *entry & PRESENT != 0 {
            return Err(MapError::AlreadyMapped);
        }
        *entry = phys | PRESENT | HUGE | (bits & !NO_EXECUTE) | (bits & nx);
        Ok(())
    }

    /// Maps `[phys, phys + len)` at `virt`, using 2 MiB pages where possible.
    pub(crate) fn map_range(
        &mut self,
        virt: u64,
        phys: u64,
        len: u64,
        bits: u64,
    ) -> Result<(), MapError> {
        let mut off = 0;
        while off < len {
            let (v, p) = (virt + off, phys + off);
            if v.is_multiple_of(2 << 20) && p.is_multiple_of(2 << 20) && len - off >= 2 << 20 {
                self.map_2m(v, p, bits)?;
                off += 2 << 20;
            } else {
                self.map_4k(v, p, bits)?;
                off += 4096;
            }
        }
        Ok(())
    }

    /// Looks up `virt`: the physical address and the effective permission bits
    /// (USER and WRITABLE only if every level allows them).
    pub(crate) fn translate(&self, virt: u64) -> Option<(u64, u64)> {
        let mut table = self.pml4;
        let mut allowed = USER | WRITABLE;
        for level in 0..4 {
            let shift = 39 - 9 * level;
            let entry = table_ref(self, table)[((virt >> shift) & 0x1FF) as usize];
            if entry & PRESENT == 0 {
                return None;
            }
            allowed &= entry;
            let page_mask = (1u64 << shift) - 1;
            if level == 3 || (level > 0 && entry & HUGE != 0) {
                let base = entry & ADDR_MASK & !page_mask;
                return Some((base + (virt & page_mask), allowed));
            }
            table = entry & ADDR_MASK;
        }
        None
    }

    /// Removes the 4 KiB mapping at `virt`, returning the physical page it
    /// pointed to. The caller must flush TLBs before reusing that page.
    pub(crate) fn unmap_4k(&mut self, virt: u64) -> Option<u64> {
        let mut table = self.pml4;
        for level in 0..3 {
            let shift = 39 - 9 * level;
            let entry = table_ref(self, table)[((virt >> shift) & 0x1FF) as usize];
            if entry & PRESENT == 0 || entry & HUGE != 0 {
                return None;
            }
            table = entry & ADDR_MASK;
        }
        let index = ((virt >> 12) & 0x1FF) as usize;
        let slot = &mut table_mut(self, table)[index];
        if *slot & PRESENT == 0 {
            return None;
        }
        let phys = *slot & ADDR_MASK;
        *slot = 0;
        Some(phys)
    }

    /// Changes the permission bits (`WRITABLE`, `NO_EXECUTE`) of the 4 KiB
    /// mapping at `virt`. Returns whether a mapping was there.
    pub(crate) fn protect_4k(&mut self, virt: u64, bits: u64) -> bool {
        let mut table = self.pml4;
        for level in 0..3 {
            let shift = 39 - 9 * level;
            let entry = table_ref(self, table)[((virt >> shift) & 0x1FF) as usize];
            if entry & PRESENT == 0 || entry & HUGE != 0 {
                return false;
            }
            table = entry & ADDR_MASK;
        }
        let nx = NX_MASK.load(Ordering::Relaxed);
        let slot = &mut table_mut(self, table)[((virt >> 12) & 0x1FF) as usize];
        if *slot & PRESENT == 0 {
            return false;
        }
        let keep = *slot & !(WRITABLE | NO_EXECUTE);
        *slot = keep | (bits & WRITABLE) | (bits & NO_EXECUTE & nx);
        true
    }

    /// Clears the lower (user) half and returns the page-table pages that
    /// held it, for the caller to free once no CPU can still use them.
    pub(crate) fn take_user_tables(&mut self) -> alloc::vec::Vec<u64> {
        let mut tables = alloc::vec::Vec::new();
        let pml4 = self.pml4;
        for i in 0..256 {
            let e4 = table_ref(self, pml4)[i];
            if e4 & PRESENT == 0 {
                continue;
            }
            let pdpt = e4 & ADDR_MASK;
            for j in 0..512 {
                let e3 = table_ref(self, pdpt)[j];
                if e3 & PRESENT == 0 || e3 & HUGE != 0 {
                    continue;
                }
                let pd = e3 & ADDR_MASK;
                for k in 0..512 {
                    let e2 = table_ref(self, pd)[k];
                    if e2 & PRESENT != 0 && e2 & HUGE == 0 {
                        tables.push(e2 & ADDR_MASK);
                    }
                }
                tables.push(pd);
            }
            tables.push(pdpt);
            table_mut(self, pml4)[i] = 0;
        }
        tables
    }

    /// The PML4's physical address.
    pub(crate) fn root(&self) -> u64 {
        self.pml4
    }

    /// Loads this space into CR3.
    pub(crate) fn activate(&self) {
        let generation = crate::tlb::generation();
        // SAFETY: every `AddressSpace` maps the kernel half identically: either
        // it is the kernel's (built in `init`) or it copied the kernel's upper
        // entries (`new_user`). So the code, stack and data in use stay mapped.
        unsafe {
            core::arch::asm!("mov cr3, {}", in(reg) self.pml4, options(nostack, preserves_flags))
        };
        crate::tlb::note_flushed(generation);
    }

    /// The space with PML4 at `pml4` (only to load it).
    pub(crate) fn from_root(pml4: u64) -> Self {
        Self { pml4 }
    }

    /// The kernel's own space (no user half).
    pub(crate) fn kernel() -> Self {
        Self {
            pml4: KERNEL_PML4.load(Ordering::Relaxed),
        }
    }
}

unsafe extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __kernel_end: u8;
}

/// Whether memory of this boot region kind is RAM, mapped in the direct map.
pub(crate) fn is_direct_mapped(kind: u32) -> bool {
    matches!(
        kind,
        region::USABLE
            | region::ACPI_RECLAIM
            | region::ACPI_NVS
            | region::FIRMWARE_RUNTIME
            | region::VROS_BOOT
    )
}

/// Builds the kernel's own page tables and switches to them.
pub(crate) fn init(info: &BootInfo, nx: bool, lapic_phys: u64) -> Result<(), MapError> {
    NX_MASK.store(if nx { NO_EXECUTE } else { 0 }, Ordering::Relaxed);
    let mut space = AddressSpace::new_empty()?;

    let sections = [
        (
            &raw const __text_start as u64,
            &raw const __text_end as u64,
            0,
        ),
        (
            &raw const __rodata_start as u64,
            &raw const __rodata_end as u64,
            NO_EXECUTE,
        ),
        (
            &raw const __data_start as u64,
            &raw const __kernel_end as u64,
            WRITABLE | NO_EXECUTE,
        ),
    ];
    for (start, end, bits) in sections {
        let start = start & !0xFFF;
        for virt in (start..end).step_by(4096) {
            let phys = info.kernel_phys + (virt - info.kernel_virt);
            space.map_4k(virt, phys, bits)?;
        }
    }

    // Direct map of RAM (never MMIO or reserved ranges).
    for r in info.regions() {
        if is_direct_mapped(r.kind) {
            space.map_range(
                PHYS_OFFSET + r.start,
                r.start,
                r.pages * 4096,
                WRITABLE | NO_EXECUTE,
            )?;
        }
    }

    let fb = info.framebuffer;
    if fb.size > 0 {
        let len = fb.size.next_multiple_of(4096);
        space.map_range(
            FRAMEBUFFER_VIRT,
            fb.phys & !0xFFF,
            len,
            WRITABLE | NO_EXECUTE | WRITE_COMBINING,
        )?;
    }
    space.map_4k(
        LAPIC_VIRT,
        lapic_phys,
        WRITABLE | NO_EXECUTE | WRITE_THROUGH | NO_CACHE,
    )?;

    // The device window's PML4 entry, so user spaces created from now on
    // share every mapping `mmio::map` adds below it.
    space.walk_create(MMIO_VIRT, 1, false)?;

    KERNEL_PML4.store(space.pml4, Ordering::Relaxed);
    space.activate();
    Ok(())
}
