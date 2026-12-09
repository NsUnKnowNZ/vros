//! CPU feature setup: protection bits in CR0/CR4/EFER.

use crate::arch::{cpuid, rdmsr, wrmsr};
use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

const IA32_EFER: u32 = 0xC000_0080;
const EFER_SCE: u64 = 1 << 0;
const EFER_NXE: u64 = 1 << 11;

static SMAP: AtomicBool = AtomicBool::new(false);
static PCID: AtomicBool = AtomicBool::new(false);

/// Which protections ended up enabled.
#[derive(Clone, Copy, Debug)]
pub struct Protections {
    /// No-execute pages.
    pub nx: bool,
    /// Supervisor-mode execution prevention.
    pub smep: bool,
    /// Supervisor-mode access prevention.
    pub smap: bool,
    /// User-mode instruction prevention.
    pub umip: bool,
    /// Process-context identifiers: switching address spaces keeps each
    /// space's TLB entries (filled in by `init` after `enable_pcid`).
    pub pcid: bool,
}

/// Whether SMAP is on (user-memory access then needs `stac`/`clac`).
pub(crate) fn smap_enabled() -> bool {
    SMAP.load(Ordering::Relaxed)
}

/// Enables NX and `syscall` in EFER and write protection in CR0. Must run
/// before any page table with NX bits is loaded.
pub(crate) fn enable_efer_and_wp() -> bool {
    let nx = cpuid(0x8000_0001, 0).edx & (1 << 20) != 0;
    // SAFETY: EFER exists on every x86_64 CPU. Setting SCE enables `syscall`
    // (handled once `syscall::init` sets LSTAR), and NXE only adds the meaning
    // of bit 63 in page tables, which `keel` sets deliberately.
    let efer = unsafe { rdmsr(IA32_EFER) };
    let new = efer | EFER_SCE | if nx { EFER_NXE } else { 0 };
    // SAFETY: as above.
    unsafe { wrmsr(IA32_EFER, new) };
    let mut cr0: u64;
    // SAFETY: reading CR0 has no side effects.
    unsafe { asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags)) };
    cr0 |= 1 << 16; // WP: honour read-only pages in the kernel too.
    // SAFETY: setting WP only makes the CPU stricter about writes.
    unsafe { asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags)) };
    nx
}

const IA32_PAT: u32 = 0x277;
/// The power-on PAT (WB, WT, UC-, UC, twice) with entry 1 changed from
/// write-through to write-combining (`0x01`). Mappings with only
/// `WRITE_THROUGH` set select entry 1, so they become write-combining.
const PAT_VALUE: u64 = 0x0007_0406_0007_0106;

/// Makes PAT entry 1 write-combining (for the framebuffer). Must run on every
/// CPU before it touches a mapping that selects entry 1, with the same value
/// everywhere.
pub(crate) fn set_pat() {
    if cpuid(1, 0).edx & (1 << 16) == 0 {
        return; // No PAT: entry 1 stays write-through.
    }
    // SAFETY: the PAT MSR exists (checked above). Only entry 1 changes, and
    // no CPU has accessed memory through entry 1 yet (only the framebuffer
    // mapping uses it, and nothing draws before `set_pat` ran on that CPU).
    unsafe { wrmsr(IA32_PAT, PAT_VALUE) };
}

/// Enables SMEP, SMAP and UMIP where supported. Must run after the kernel's
/// own page tables are active (the bootloader's mark everything as kernel).
pub(crate) fn enable_cr4_protections(nx: bool) -> Protections {
    let leaf7 = cpuid(7, 0);
    let smep = leaf7.ebx & (1 << 7) != 0;
    let smap = leaf7.ebx & (1 << 20) != 0;
    let umip = leaf7.ecx & (1 << 2) != 0;
    let mut cr4: u64;
    // SAFETY: reading CR4 has no side effects.
    unsafe { asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags)) };
    if smep {
        cr4 |= 1 << 20;
    }
    if smap {
        cr4 |= 1 << 21;
    }
    if umip {
        cr4 |= 1 << 11;
    }
    // SAFETY: these bits only forbid things: executing or touching user pages
    // from the kernel (except inside `user`'s stac/clac windows), and user-mode
    // use of SGDT/SIDT-style instructions.
    unsafe { asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags)) };
    SMAP.store(smap, Ordering::Relaxed);
    Protections {
        nx,
        smep,
        smap,
        umip,
        pcid: false,
    }
}

/// Whether CR3 loads carry a PCID (CR4.PCIDE is set on every CPU).
pub(crate) fn pcid() -> bool {
    PCID.load(Ordering::Relaxed)
}

/// Turns on PCIDs on this CPU: on the boot CPU (`boot`) if the CPU has
/// both PCID and INVPCID (needed to flush every context at once), on the
/// others if the boot CPU did. Runs in long mode with CR3's PCID bits 0
/// (the kernel's tables, loaded without one), before any user space.
pub(crate) fn enable_pcid(boot: bool) -> bool {
    if boot {
        let has = cpuid(1, 0).ecx & (1 << 17) != 0 && cpuid(7, 0).ebx & (1 << 10) != 0;
        PCID.store(has, Ordering::Relaxed);
    }
    if !pcid() {
        return false;
    }
    let mut cr4: u64;
    // SAFETY: reading CR4 has no side effects.
    unsafe { asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags)) };
    // SAFETY: the CPU supports PCIDs (checked on the boot CPU; VROS assumes
    // CPUs alike), it is in long mode and CR3[11:0] is 0, as setting PCIDE
    // requires. Every TLB entry so far is tagged PCID 0, the kernel's.
    unsafe { asm!("mov cr4, {}", in(reg) cr4 | (1 << 17), options(nostack, preserves_flags)) };
    true
}

/// Stops this CPU for good.
pub fn halt_forever() -> ! {
    loop {
        crate::arch::cli();
        crate::arch::hlt();
    }
}

/// Waits for interrupts forever with interrupts enabled.
pub fn idle_forever() -> ! {
    // SAFETY: only called after `interrupts::init`, which installs handlers for
    // every enabled source.
    unsafe { crate::arch::sti() };
    loop {
        crate::arch::hlt();
    }
}

/// This CPU's index (0 for the boot CPU), from its task register.
pub fn index() -> usize {
    crate::gdt::cpu_index()
}

/// Masks interrupts on this CPU.
pub fn disable_interrupts() {
    crate::arch::cli();
}

/// Whether interrupts are enabled on this CPU.
pub fn interrupts_enabled() -> bool {
    crate::arch::interrupts_enabled()
}

/// Waits for the next interrupt with interrupts enabled, then masks them
/// again. Enabling and halting are one step, so an interrupt pending when
/// this is called still ends the wait.
pub fn wait_for_interrupt() {
    // SAFETY: only called after `interrupts::init`, which installs handlers
    // for every enabled source.
    unsafe { crate::arch::sti_hlt() };
    crate::arch::cli();
}
