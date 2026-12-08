//! IDT, exception reporting, legacy PIC shutdown, PIT calibration and the
//! local APIC timer.

use crate::arch::{inb, outb, rdmsr, rdtsc};
use crate::gdt::SetupCell;
use crate::layout::{LAPIC_VIRT, selector};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Vector of the LAPIC timer.
pub const TIMER_VECTOR: u8 = 0x20;
const SPURIOUS_VECTOR: u8 = 0xFF;
const PIC_BASE: u8 = 0xE0;

static TICKS: AtomicU64 = AtomicU64::new(0);
static READY: AtomicBool = AtomicBool::new(false);

/// What the CPU pushes on an interrupt.
#[repr(C)]
#[derive(Debug)]
pub struct Frame {
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    offset_low: u16,
    selector: u16,
    ist: u8,
    attributes: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

impl Gate {
    const EMPTY: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        attributes: 0,
        offset_mid: 0,
        offset_high: 0,
        reserved: 0,
    };

    fn new(handler: u64, ist: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector: selector::KERNEL_CODE,
            ist,
            attributes: 0x8E, // present, DPL 0, 64-bit interrupt gate
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

static IDT: SetupCell<[Gate; 256]> = SetupCell::new([Gate::EMPTY; 256]);

const NAMES: [&str; 32] = [
    "divide error",
    "debug",
    "NMI",
    "breakpoint",
    "overflow",
    "bound range",
    "invalid opcode",
    "device not available",
    "double fault",
    "coprocessor overrun",
    "invalid TSS",
    "segment not present",
    "stack fault",
    "general protection",
    "page fault",
    "reserved",
    "x87 error",
    "alignment check",
    "machine check",
    "SIMD error",
    "virtualization",
    "control protection",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "hypervisor injection",
    "VMM communication",
    "security",
    "reserved",
];

fn fatal(vector: usize, frame: &Frame, error: Option<u64>) -> ! {
    let mut out = crate::serial::Writer;
    let cr2: u64;
    // SAFETY: reading CR2 has no side effects.
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags))
    };
    let mode = if frame.cs & 3 == 3 { "user" } else { "kernel" };
    let _ = write!(
        out,
        "\nkernel: FATAL {} ({vector}) in {mode} mode at rip={:#x} rsp={:#x} error={:#x} cr2={:#x}\n",
        NAMES[vector],
        frame.rip,
        frame.rsp,
        error.unwrap_or(0),
        cr2
    );
    crate::qemu::exit(false);
    crate::cpu::halt_forever()
}

macro_rules! exceptions {
    ($($vector:literal => $name:ident $(, $code:ident)?;)*) => {
        $(
            extern "x86-interrupt" fn $name(frame: Frame $(, $code: u64)?) {
                fatal($vector, &frame, exceptions!(@code $($code)?));
            }
        )*
        fn install_exceptions(idt: *mut [Gate; 256]) {
            $(
                let ist = if $vector == 8 { 1 } else { 0 };
                let gate = Gate::new($name as *const () as u64, ist);
                // SAFETY: single-threaded setup before the IDT is loaded.
                unsafe { (*idt)[$vector] = gate; }
            )*
        }
    };
    (@code $code:ident) => { Some($code) };
    (@code) => { None };
}

exceptions! {
    0 => divide_error;
    1 => debug;
    2 => nmi;
    3 => breakpoint;
    4 => overflow;
    5 => bound_range;
    6 => invalid_opcode;
    7 => device_not_available;
    8 => double_fault, code;
    10 => invalid_tss, code;
    11 => segment_not_present, code;
    12 => stack_fault, code;
    13 => general_protection, code;
    14 => page_fault, code;
    16 => x87_error;
    17 => alignment_check, code;
    18 => machine_check;
    19 => simd_error;
    20 => virtualization;
    21 => control_protection, code;
}

extern "x86-interrupt" fn timer(_frame: Frame) {
    TICKS.fetch_add(1, Ordering::Relaxed);
    lapic_write(0xB0, 0); // EOI
}

extern "x86-interrupt" fn ignore(_frame: Frame) {}

/// Installs the IDT and silences the legacy 8259 PICs.
pub(crate) fn init() {
    let idt = IDT.get();
    install_exceptions(idt);
    for vector in PIC_BASE..=PIC_BASE + 15 {
        let gate = Gate::new(ignore as *const () as u64, 0);
        // SAFETY: single-threaded setup before the IDT is loaded.
        unsafe { (*idt)[vector as usize] = gate };
    }
    let spurious = Gate::new(ignore as *const () as u64, 0);
    // SAFETY: as above.
    unsafe { (*idt)[SPURIOUS_VECTOR as usize] = spurious };
    let timer_gate = Gate::new(timer as *const () as u64, 0);
    // SAFETY: as above.
    unsafe { (*idt)[TIMER_VECTOR as usize] = timer_gate };

    #[repr(C, packed)]
    struct Pointer {
        limit: u16,
        base: u64,
    }
    let ptr = Pointer {
        limit: (size_of::<[Gate; 256]>() - 1) as u16,
        base: idt as u64,
    };
    // SAFETY: the IDT is 'static and every gate points at a handler with the
    // matching signature; interrupts are still disabled.
    unsafe {
        core::arch::asm!("lidt [{}]", in(reg) &raw const ptr, options(readonly, nostack, preserves_flags))
    };

    // Remap the PICs away from exception vectors, then mask every line.
    for (port, value) in [
        (0x20, 0x11),
        (0xA0, 0x11),
        (0x21, PIC_BASE),
        (0xA1, PIC_BASE + 8),
        (0x21, 4),
        (0xA1, 2),
        (0x21, 1),
        (0xA1, 1),
        (0x21, 0xFF),
        (0xA1, 0xFF),
    ] {
        // SAFETY: legacy PIC programming; no memory effects.
        unsafe { outb(port, value) };
    }
    READY.store(true, Ordering::Release);
}

/// Enables interrupts on this CPU.
pub fn enable() {
    if READY.load(Ordering::Acquire) {
        // SAFETY: the IDT is loaded with handlers for every source that can fire
        // (exceptions, the timer, spurious and remapped PIC vectors).
        unsafe { crate::arch::sti() };
    }
}

fn lapic_write(reg: u64, value: u32) {
    let ptr = (LAPIC_VIRT + reg) as *mut u32;
    // SAFETY: `paging::init` mapped the local APIC page uncached at LAPIC_VIRT,
    // and `reg` is one of the register offsets used in this module.
    unsafe { ptr.write_volatile(value) };
}

fn lapic_read(reg: u64) -> u32 {
    let ptr = (LAPIC_VIRT + reg) as *const u32;
    // SAFETY: as in `lapic_write`.
    unsafe { ptr.read_volatile() }
}

/// Physical address of the local APIC (from IA32_APIC_BASE).
pub(crate) fn lapic_phys() -> u64 {
    // SAFETY: IA32_APIC_BASE exists on every x86_64 CPU.
    unsafe { rdmsr(0x1B) & 0x000F_FFFF_FFFF_F000 }
}

/// Result of timer calibration.
#[derive(Clone, Copy, Debug)]
pub struct TimerInfo {
    /// TSC frequency.
    pub tsc_hz: u64,
    /// LAPIC timer frequency after the divide-by-16 prescaler.
    pub lapic_hz: u64,
    /// Timer interrupts per second.
    pub tick_hz: u64,
}

/// Measures the TSC and LAPIC timer against a 50 ms PIT interval.
fn calibrate() -> (u64, u64) {
    const PIT_HZ: u64 = 1_193_182;
    const COUNT: u64 = PIT_HZ / 20; // 50 ms
    lapic_write(0x3E0, 0x3); // divide by 16
    lapic_write(0x320, 1 << 16); // timer masked, one-shot
    // SAFETY: PIT channel 2 and the speaker gate (port 0x61) are legacy timer
    // ports with no memory effects; this applies to every port access below.
    let gate = unsafe { inb(0x61) } & !0x02;
    // SAFETY: see above.
    unsafe { outb(0x61, gate & !0x01) };
    // SAFETY: see above.
    unsafe { outb(0x43, 0xB0) }; // channel 2, lo/hi byte, mode 0
    // SAFETY: see above.
    unsafe { outb(0x42, COUNT as u8) };
    // SAFETY: see above.
    unsafe { outb(0x42, (COUNT >> 8) as u8) };
    lapic_write(0x380, u32::MAX);
    let tsc0 = rdtsc();
    // SAFETY: see above. Raising the gate starts the countdown.
    unsafe { outb(0x61, gate | 0x01) };
    // SAFETY: see above.
    while unsafe { inb(0x61) } & 0x20 == 0 {
        core::hint::spin_loop();
    }
    let tsc1 = rdtsc();
    let lapic_elapsed = u64::from(u32::MAX - lapic_read(0x390));
    lapic_write(0x380, 0);
    ((tsc1 - tsc0) * 20, lapic_elapsed * 20)
}

/// Enables the local APIC, calibrates, and starts a periodic timer at `hz`.
pub fn start_timer(hz: u64) -> TimerInfo {
    lapic_write(0x80, 0); // accept all priorities
    lapic_write(0xF0, 0x100 | u32::from(SPURIOUS_VECTOR)); // software enable
    let (tsc_hz, lapic_hz) = calibrate();
    crate::clock::init(tsc_hz);
    lapic_write(0x3E0, 0x3);
    lapic_write(0x320, (1 << 17) | u32::from(TIMER_VECTOR)); // periodic
    lapic_write(0x380, (lapic_hz / hz).max(1) as u32);
    TimerInfo {
        tsc_hz,
        lapic_hz,
        tick_hz: hz,
    }
}

/// Timer interrupts received so far.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}
