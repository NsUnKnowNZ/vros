//! `keel`: the unsafe core of the VROS kernel (ARCHITECTURE.md §3).
//!
//! Every hardware access, raw pointer and `asm!` in the kernel lives here, behind
//! safe interfaces. The rest of the kernel is `#![forbid(unsafe_code)]`.
//! Invariants this crate relies on are listed in `SAFETY.md`.
#![no_std]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod arch;
pub mod clock;
pub mod cpu;
pub mod entropy;
pub mod framebuffer;
pub mod frames;
mod gdt;
mod heap;
pub mod hwtable;
pub mod interrupts;
pub mod layout;
pub mod mmio;
pub mod paging;
pub mod port;
pub mod qemu;
pub mod serial;
pub mod smp;
pub mod sync;
pub mod syscall;
pub mod task;
pub mod tlb;
pub mod user;

use vros_bootinfo::{BOOTINFO_VERSION, BootInfo};

pub use heap::KernelHeap;

/// Turns the address the bootloader passed in `rdi` into a reference.
///
/// Returns `None` if the address is not in the direct map or the structure has
/// the wrong version.
pub fn boot_info(addr: u64) -> Option<&'static BootInfo> {
    if addr < layout::PHYS_OFFSET || !addr.is_multiple_of(8) {
        return None;
    }
    let ptr = addr as *const BootInfo;
    // SAFETY: `vros-boot` places the `BootInfo` in pages of its own memory type
    // (`region::VROS_BOOT`), maps them in the direct map, and never frees them;
    // the kernel never writes to `VROS_BOOT` memory (see `frames`), so a shared
    // `'static` reference is valid. The address was checked to be aligned.
    let info = unsafe { &*ptr };
    (info.version == BOOTINFO_VERSION).then_some(info)
}

/// Why `init` failed.
#[derive(Clone, Copy, Debug)]
pub enum InitError {
    /// The frame allocator could not be set up.
    Frames(frames::InitError),
    /// The kernel's page tables could not be built.
    Paging(paging::MapError),
}

/// What `init` set up, for the boot log.
#[derive(Clone, Copy, Debug)]
pub struct InitReport {
    /// Protections enabled on this CPU.
    pub protections: cpu::Protections,
    /// Usable memory handed to the frame allocator.
    pub frames: frames::Stats,
}

/// Brings the CPU from the bootloader's state to the kernel's: segments, NX,
/// frame allocator, the kernel's own page tables, SMEP/SMAP/UMIP, the IDT and
/// `syscall`. Interrupts stay disabled; call `interrupts::start_timer` and
/// `interrupts::enable` next.
pub fn init(info: &BootInfo) -> Result<InitReport, InitError> {
    gdt::init_cpu(0, gdt::boot_stack_top());
    let nx = cpu::enable_efer_and_wp();
    cpu::set_pat();
    frames::init(info).map_err(InitError::Frames)?;
    paging::init(info, nx, interrupts::lapic_phys()).map_err(InitError::Paging)?;
    let mut protections = cpu::enable_cr4_protections(nx);
    protections.pcid = cpu::enable_pcid(true);
    interrupts::init();
    syscall::init_cpu(gdt::boot_stack_top());
    tlb::cpu_started(0, interrupts::lapic_id());
    Ok(InitReport {
        protections,
        frames: frames::stats(),
    })
}
