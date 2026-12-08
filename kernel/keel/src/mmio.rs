//! Kernel mappings of device registers (ARCHITECTURE.md §8): PCIe
//! configuration space (ECAM), and later the IOMMU and I/O APIC.
//!
//! A mapping is uncached (PAT entry 3), never executable and never removed,
//! in a window of the kernel half whose PML4 entry exists from `init` on, so
//! every address space sees mappings made later. Only physical ranges that
//! hold no RAM (and are not the framebuffer or local APIC) are accepted, so
//! no memory is ever reachable through two mappings with different cache
//! types (invariant 16).

use crate::layout::{MMIO_VIRT, MMIO_WINDOW};
use crate::paging::{self, AddressSpace, MapError, flags};
use crate::sync::SpinLock;
use vros_bootinfo::BootInfo;

/// Why a range could not be mapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmioError {
    /// Empty, unaligned or overflowing range, or it overlaps RAM, the
    /// framebuffer or the local APIC.
    BadRange,
    /// The kernel's device window is full.
    WindowFull,
    /// No memory for page tables.
    OutOfMemory,
}

/// Next free address in the window.
static NEXT: SpinLock<u64> = SpinLock::new(MMIO_VIRT);

/// Some mapped device registers, accessed with volatile loads and stores of
/// naturally aligned 1, 2, 4 or 8 bytes. Clones share the mapping, which is
/// never removed.
#[derive(Clone, Copy, Debug)]
pub struct Mmio {
    virt: u64,
    len: u64,
}

/// A page-aligned physical range that holds device registers only: no RAM,
/// not the framebuffer, not the local APIC (invariant 16).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceRange {
    phys: u64,
    len: u64,
}

impl DeviceRange {
    /// Checks `[phys, phys + len)` (both page aligned) against the boot
    /// memory map.
    pub fn new(info: &BootInfo, phys: u64, len: u64) -> Result<Self, MmioError> {
        let end = phys.checked_add(len).ok_or(MmioError::BadRange)?;
        if len == 0 || !phys.is_multiple_of(4096) || !len.is_multiple_of(4096) {
            return Err(MmioError::BadRange);
        }
        let overlaps = |start: u64, size: u64| start < end && phys < start.saturating_add(size);
        let ram = info
            .regions()
            .iter()
            .any(|r| paging::is_direct_mapped(r.kind) && overlaps(r.start, r.pages * 4096));
        let fb = info.framebuffer;
        if ram
            || (fb.size > 0 && overlaps(fb.phys & !0xFFF, fb.size + (fb.phys & 0xFFF)))
            || overlaps(crate::interrupts::lapic_phys(), 4096)
        {
            return Err(MmioError::BadRange);
        }
        Ok(Self { phys, len })
    }

    /// First physical address.
    pub fn phys(&self) -> u64 {
        self.phys
    }

    /// Length in bytes (a multiple of 4096).
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Never true: ranges are never empty.
    pub fn is_empty(&self) -> bool {
        false
    }
}

/// Maps `len` bytes of device memory at `phys` (both page aligned) into
/// the kernel's device window.
pub fn map(info: &BootInfo, phys: u64, len: u64) -> Result<Mmio, MmioError> {
    DeviceRange::new(info, phys, len)?;
    // 2 MiB alignment when both allow it, so large windows use big pages.
    let align = if phys.is_multiple_of(2 << 20) && len >= 2 << 20 {
        2 << 20
    } else {
        4096
    };
    let mut next = NEXT.lock();
    let virt = next.next_multiple_of(align);
    if virt + len > MMIO_VIRT + MMIO_WINDOW {
        return Err(MmioError::WindowFull);
    }
    let bits = flags::WRITABLE | flags::NO_EXECUTE | flags::NO_CACHE | flags::WRITE_THROUGH;
    // The window's tables are only changed here, under `NEXT`'s lock, and
    // the addresses are fresh, so no TLB holds them.
    AddressSpace::kernel()
        .map_range(virt, phys, len, bits)
        .map_err(|e| match e {
            MapError::OutOfMemory => MmioError::OutOfMemory,
            _ => MmioError::BadRange,
        })?;
    *next = virt + len;
    Ok(Mmio { virt, len })
}

impl Mmio {
    /// Length in bytes.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Always false: mappings are never empty.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The part `[offset, offset + len)`, if inside.
    pub fn sub(&self, offset: u64, len: u64) -> Option<Mmio> {
        (offset.checked_add(len)? <= self.len && len > 0).then_some(Mmio {
            virt: self.virt + offset,
            len,
        })
    }

    fn ptr<T>(&self, offset: u64) -> Option<*mut T> {
        let size = core::mem::size_of::<T>() as u64;
        (offset.is_multiple_of(size) && offset.checked_add(size)? <= self.len)
            .then_some((self.virt + offset) as *mut T)
    }

    /// Reads the register at `offset`; `None` if out of range or unaligned.
    pub fn read<T: Register>(&self, offset: u64) -> Option<T> {
        let p = self.ptr::<T>(offset)?;
        // SAFETY: `p` is naturally aligned and inside this mapping (checked
        // by `ptr`), which `map` made uncached over device memory and never
        // removes (invariant 16). `T` is a plain integer (`Register`), so any
        // bits read are a valid value.
        Some(unsafe { p.read_volatile() })
    }

    /// Writes the register at `offset`; false if out of range or unaligned.
    pub fn write<T: Register>(&self, offset: u64, value: T) -> bool {
        let Some(p) = self.ptr::<T>(offset) else {
            return false;
        };
        // SAFETY: as in `read`; the memory is device registers, never Rust
        // values, so the store affects only the device.
        unsafe { p.write_volatile(value) };
        true
    }
}

/// Integer types a register access may use.
pub trait Register: Copy + sealed::Sealed {}
impl Register for u8 {}
impl Register for u16 {}
impl Register for u32 {}
impl Register for u64 {}

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
}
