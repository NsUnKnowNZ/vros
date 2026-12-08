//! Raw x86_64 instructions. Private to `keel`: callers use the safe modules.

use core::arch::asm;

/// Writes a byte to an I/O port.
///
/// # Safety
/// The port write must not violate memory safety (e.g. by programming a DMA
/// device); callers in `keel` only touch legacy devices with no DMA.
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: the caller upholds this function's contract.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags))
    }
}

/// Reads a byte from an I/O port.
///
/// # Safety
/// As [`outb`]: reads from the ports `keel` uses have no memory effects.
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: the caller upholds this function's contract.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags))
    };
    value
}

/// Reads a model-specific register.
///
/// # Safety
/// `msr` must exist on this CPU.
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: the caller guarantees the MSR exists, so RDMSR cannot fault.
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags))
    };
    (u64::from(hi) << 32) | u64::from(lo)
}

/// Writes a model-specific register.
///
/// # Safety
/// `msr` must exist and the new value must not break the kernel's invariants.
pub unsafe fn wrmsr(msr: u32, value: u64) {
    // SAFETY: the caller upholds this function's contract.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nostack, preserves_flags))
    }
}

/// Reads the time-stamp counter.
pub fn rdtsc() -> u64 {
    // SAFETY: RDTSC only reads a counter; the kernel runs at CPL 0.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Reads CR3 (physical address of the active PML4, plus flags).
pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 has no side effects at CPL 0.
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// CPUID.
pub fn cpuid(leaf: u32, subleaf: u32) -> core::arch::x86_64::CpuidResult {
    core::arch::x86_64::__cpuid_count(leaf, subleaf)
}

/// Halts until the next interrupt.
pub fn hlt() {
    // SAFETY: HLT only waits for an interrupt.
    unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) }
}

/// Disables interrupts.
pub fn cli() {
    // SAFETY: masking interrupts cannot break memory safety.
    unsafe { asm!("cli", options(nomem, nostack)) }
}

/// Enables interrupts.
///
/// # Safety
/// The IDT must be loaded and every enabled interrupt source must have a handler.
pub unsafe fn sti() {
    // SAFETY: the caller upholds this function's contract.
    unsafe { asm!("sti", options(nomem, nostack)) }
}

/// Whether interrupts are enabled (RFLAGS.IF).
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    // SAFETY: reading RFLAGS through the stack has no side effects.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & 0x200 != 0
}

/// Enables interrupts and halts in one step, so an interrupt that arrives
/// between the two still wakes the CPU (STI's one-instruction shadow).
///
/// # Safety
/// As [`sti`].
pub unsafe fn sti_hlt() {
    // SAFETY: the caller upholds this function's contract.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) }
}

/// The task register's selector (identifies this CPU's TSS).
pub fn task_register() -> u16 {
    let sel: u16;
    // SAFETY: STR only reads the task register.
    unsafe { asm!("str {:x}", out(reg) sel, options(nomem, nostack, preserves_flags)) };
    sel
}
