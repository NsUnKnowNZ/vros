//! Fixed virtual address layout (ARCHITECTURE.md §4.2).

pub use vros_bootinfo::PHYS_OFFSET;

/// Most CPUs the kernel will start.
pub const MAX_CPUS: usize = 16;

/// Where the boot framebuffer is mapped (write-through).
pub const FRAMEBUFFER_VIRT: u64 = 0xFFFF_E000_0000_0000;
/// Where the local APIC registers are mapped (uncached).
pub const LAPIC_VIRT: u64 = 0xFFFF_E100_0000_0000;
/// Start of the window for kernel mappings of device registers (`mmio`),
/// one PML4 entry (512 GiB) created at `init`.
pub const MMIO_VIRT: u64 = 0xFFFF_E200_0000_0000;
/// Size of that window.
pub const MMIO_WINDOW: u64 = 1 << 39;
/// First address above the user half.
pub const USER_TOP: u64 = 0x0000_8000_0000_0000;

/// GDT selectors. The order is fixed by `syscall`/`sysret`.
pub mod selector {
    /// Kernel code.
    pub const KERNEL_CODE: u16 = 0x08;
    /// Kernel data / stack.
    pub const KERNEL_DATA: u16 = 0x10;
    /// User data / stack (RPL 3).
    pub const USER_DATA: u16 = 0x18 | 3;
    /// User code (RPL 3).
    pub const USER_CODE: u16 = 0x20 | 3;
    /// Task state segment of CPU 0; CPU `i`'s is at `TSS + 16 * i`.
    pub const TSS: u16 = 0x28;
}
