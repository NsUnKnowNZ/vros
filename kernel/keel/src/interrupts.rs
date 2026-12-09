//! IDT, exception reporting, legacy PIC shutdown, PIT calibration and the
//! local APIC timer.

use crate::arch::{cpuid, inb, outb, rdmsr, rdtsc, wrmsr};
use crate::gdt::SetupCell;
use crate::layout::{LAPIC_VIRT, selector};
use crate::sync::SpinLock;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Vector of the LAPIC timer.
pub const TIMER_VECTOR: u8 = 0x20;
/// Vector of the inter-processor "look at your run queue" interrupt.
pub const WAKE_VECTOR: u8 = 0xF0;
const SPURIOUS_VECTOR: u8 = 0xFF;
/// Vectors for device interrupts (MSI-X and I/O APIC), handed out by the
/// kernel's interrupt objects.
pub const DEVICE_VECTORS: core::ops::Range<u8> = 0x30..0x70;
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

/// A CPU exception raised by user code.
#[derive(Clone, Copy, Debug)]
pub struct UserFault {
    /// Exception vector (14 = page fault).
    pub vector: u8,
    /// Error code, if the exception has one.
    pub error: u64,
    /// Faulting address (CR2) for page faults, else 0.
    pub addr: u64,
    /// Instruction pointer.
    pub rip: u64,
}

/// Called for exceptions raised in user mode, with interrupts masked, on the
/// faulting thread's kernel stack. Returning retries the instruction, so the
/// handler must either fix the cause (e.g. map a demand-zero page) or end
/// the thread.
pub type FaultHook = fn(UserFault);

static FAULT_HOOK: SpinLock<Option<FaultHook>> = SpinLock::new(None);

/// Registers the user exception handler.
pub fn set_user_fault_hook(hook: FaultHook) {
    *FAULT_HOOK.lock() = Some(hook);
}

/// Hands a user-mode exception to the kernel, or stops the machine for a
/// kernel-mode one (and for NMI, double fault and machine check).
fn exception(vector: usize, frame: &Frame, error: Option<u64>) {
    let hook = *FAULT_HOOK.lock();
    let user = frame.cs & 3 == 3 && !matches!(vector, 2 | 8 | 18);
    match hook {
        Some(hook) if user => {
            let addr = if vector == 14 {
                let cr2: u64;
                // SAFETY: reading CR2 has no side effects.
                unsafe {
                    core::arch::asm!("mov {}, cr2", out(reg) cr2, options(nomem, nostack, preserves_flags))
                };
                cr2
            } else {
                0
            };
            hook(UserFault {
                vector: vector as u8,
                error: error.unwrap_or(0),
                addr,
                rip: frame.rip,
            });
        }
        _ => fatal(vector, frame, error),
    }
}

macro_rules! exceptions {
    ($($vector:literal => $name:ident $(, $code:ident)?;)*) => {
        $(
            extern "x86-interrupt" fn $name(frame: Frame $(, $code: u64)?) {
                exception($vector, &frame, exceptions!(@code $($code)?));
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

/// Called after the timer or wake interrupt is acknowledged, with interrupts
/// masked, on the interrupted thread's kernel stack. The argument says
/// whether user code was interrupted (the handler may switch threads then;
/// the kernel is not preemptible, so it must not when kernel code was).
pub type Hook = fn(from_user: bool);

static TIMER_HOOK: SpinLock<Option<Hook>> = SpinLock::new(None);
static WAKE_HOOK: SpinLock<Option<Hook>> = SpinLock::new(None);

extern "x86-interrupt" fn timer(frame: Frame) {
    TICKS.fetch_add(1, Ordering::Relaxed);
    lapic_write(0xB0, 0); // EOI
    let hook = *TIMER_HOOK.lock();
    if let Some(hook) = hook {
        hook(frame.cs & 3 == 3);
    }
}

extern "x86-interrupt" fn wake(frame: Frame) {
    lapic_write(0xB0, 0); // EOI
    let hook = *WAKE_HOOK.lock();
    if let Some(hook) = hook {
        hook(frame.cs & 3 == 3);
    }
}

/// Called on every device interrupt with its vector and whether user code
/// was interrupted, after the end of interrupt was signalled.
pub type DeviceHook = fn(vector: u8, from_user: bool);

static DEVICE_HOOK: SpinLock<Option<DeviceHook>> = SpinLock::new(None);

extern "x86-interrupt" fn device<const V: u8>(frame: Frame) {
    // End of interrupt first: the hook may switch threads, and an
    // unacknowledged vector would block every lower-priority one meanwhile.
    lapic_write(0xB0, 0);
    let hook = *DEVICE_HOOK.lock();
    if let Some(hook) = hook {
        hook(V, frame.cs & 3 == 3);
    }
}

type Handler = extern "x86-interrupt" fn(Frame);

/// One handler per device vector, so each knows its vector.
const DEVICE_HANDLERS: [Handler; 64] = [
    device::<0x30>,
    device::<0x31>,
    device::<0x32>,
    device::<0x33>,
    device::<0x34>,
    device::<0x35>,
    device::<0x36>,
    device::<0x37>,
    device::<0x38>,
    device::<0x39>,
    device::<0x3a>,
    device::<0x3b>,
    device::<0x3c>,
    device::<0x3d>,
    device::<0x3e>,
    device::<0x3f>,
    device::<0x40>,
    device::<0x41>,
    device::<0x42>,
    device::<0x43>,
    device::<0x44>,
    device::<0x45>,
    device::<0x46>,
    device::<0x47>,
    device::<0x48>,
    device::<0x49>,
    device::<0x4a>,
    device::<0x4b>,
    device::<0x4c>,
    device::<0x4d>,
    device::<0x4e>,
    device::<0x4f>,
    device::<0x50>,
    device::<0x51>,
    device::<0x52>,
    device::<0x53>,
    device::<0x54>,
    device::<0x55>,
    device::<0x56>,
    device::<0x57>,
    device::<0x58>,
    device::<0x59>,
    device::<0x5a>,
    device::<0x5b>,
    device::<0x5c>,
    device::<0x5d>,
    device::<0x5e>,
    device::<0x5f>,
    device::<0x60>,
    device::<0x61>,
    device::<0x62>,
    device::<0x63>,
    device::<0x64>,
    device::<0x65>,
    device::<0x66>,
    device::<0x67>,
    device::<0x68>,
    device::<0x69>,
    device::<0x6a>,
    device::<0x6b>,
    device::<0x6c>,
    device::<0x6d>,
    device::<0x6e>,
    device::<0x6f>,
];

/// Registers the function run on every device interrupt.
pub fn set_device_hook(hook: DeviceHook) {
    *DEVICE_HOOK.lock() = Some(hook);
}

extern "x86-interrupt" fn tlb_flush(_frame: Frame) {
    lapic_write(0xB0, 0); // EOI
    crate::tlb::flush_local();
}

/// Registers the function run on every timer interrupt.
pub fn set_timer_hook(hook: Hook) {
    *TIMER_HOOK.lock() = Some(hook);
}

/// Registers the function run on every wake IPI.
pub fn set_wake_hook(hook: Hook) {
    *WAKE_HOOK.lock() = Some(hook);
}

extern "x86-interrupt" fn ignore(_frame: Frame) {}

/// Loads the IDT (filled in by `init` on the boot CPU) on this CPU.
pub(crate) fn load_idt() {
    #[repr(C, packed)]
    struct Pointer {
        limit: u16,
        base: u64,
    }
    let ptr = Pointer {
        limit: (size_of::<[Gate; 256]>() - 1) as u16,
        base: IDT.get() as u64,
    };
    // SAFETY: the IDT is 'static and every gate points at a handler with the
    // matching signature; it is complete before any CPU loads it, and the
    // caller has interrupts disabled.
    unsafe {
        core::arch::asm!("lidt [{}]", in(reg) &raw const ptr, options(readonly, nostack, preserves_flags))
    };
}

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
    let wake_gate = Gate::new(wake as *const () as u64, 0);
    // SAFETY: as above.
    unsafe { (*idt)[WAKE_VECTOR as usize] = wake_gate };
    let flush_gate = Gate::new(tlb_flush as *const () as u64, 0);
    // SAFETY: as above.
    unsafe { (*idt)[crate::tlb::FLUSH_VECTOR as usize] = flush_gate };
    for (vector, handler) in DEVICE_VECTORS.zip(DEVICE_HANDLERS) {
        let gate = Gate::new(handler as *const () as u64, 0);
        // SAFETY: as above.
        unsafe { (*idt)[vector as usize] = gate };
    }

    load_idt();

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
    /// Whether the one-shot timer uses TSC-deadline mode (else LAPIC
    /// one-shot mode).
    pub tsc_deadline: bool,
    /// Whether the rates were stated by the hypervisor (else measured).
    pub stated: bool,
}

/// The TSC and LAPIC timer rates (the timer divided by 16) when a
/// hypervisor states them (CPUID 0x40000010: KVM with an invariant TSC,
/// VMware), which spares the PIT measurement.
fn known_frequencies() -> Option<(u64, u64)> {
    use crate::arch::cpuid;
    if cpuid(1, 0).ecx & (1 << 31) == 0 || cpuid(0x4000_0000, 0).eax < 0x4000_0010 {
        return None;
    }
    let leaf = cpuid(0x4000_0010, 0);
    let (tsc_khz, bus_khz) = (u64::from(leaf.eax), u64::from(leaf.ebx));
    (tsc_khz != 0 && bus_khz != 0).then(|| (tsc_khz * 1000, bus_khz * 1000 / 16))
}

/// Measures the TSC and LAPIC timer against a 10 ms PIT interval (one
/// PIT tick, 0.84 µs, is under 0.01% of it; M13 step 6 cut it from 50 ms).
fn calibrate() -> (u64, u64) {
    const PIT_HZ: u64 = 1_193_182;
    const PER_S: u64 = 100;
    const COUNT: u64 = PIT_HZ / PER_S; // 10 ms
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
    // The interval is COUNT ticks exactly, slightly over 1 / PER_S s.
    let scale = |v: u64| v * PIT_HZ / COUNT;
    (scale(tsc1 - tsc0), scale(lapic_elapsed))
}

/// Enables the boot CPU's local APIC, calibrates the TSC and LAPIC timer,
/// and puts the timer in one-shot mode (see [`oneshot_mode`]). Nothing fires
/// until [`arm`] is called.
pub fn start_timer() -> TimerInfo {
    lapic_write(0x80, 0); // accept all priorities
    lapic_write(0xF0, 0x100 | u32::from(SPURIOUS_VECTOR)); // software enable
    let stated = known_frequencies();
    let (tsc_hz, lapic_hz) = stated.unwrap_or_else(calibrate);
    crate::clock::init(tsc_hz);
    LAPIC_HZ.store(lapic_hz, Ordering::Relaxed);
    oneshot_mode();
    TimerInfo {
        tsc_hz,
        lapic_hz,
        tsc_deadline: uses_tsc_deadline(),
        stated: stated.is_some(),
    }
}

/// Enables this (non-boot) CPU's local APIC and puts its timer in one-shot
/// mode; calibration from the boot CPU applies (same clock on every CPU).
pub(crate) fn start_timer_ap() {
    lapic_write(0x80, 0); // accept all priorities
    lapic_write(0xF0, 0x100 | u32::from(SPURIOUS_VECTOR)); // software enable
    oneshot_mode();
}

/// Timer interrupts received so far.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

const IA32_TSC_DEADLINE: u32 = 0x6E0;
static TSC_DEADLINE: AtomicBool = AtomicBool::new(false);
static LAPIC_HZ: AtomicU64 = AtomicU64::new(0);

/// Switches this CPU's timer to one-shot use with [`arm`]: TSC-deadline mode
/// when the CPU has it, else LAPIC one-shot mode. Nothing fires until
/// [`arm`] is called. Requires `start_timer` (calibration) on the boot CPU.
pub fn oneshot_mode() {
    let deadline = cpuid(1, 0).ecx & (1 << 24) != 0;
    TSC_DEADLINE.store(deadline, Ordering::Relaxed);
    lapic_write(0x380, 0); // stop any periodic count
    lapic_write(0x3E0, 0x3); // divide by 16
    let mode = if deadline { 0b10 << 17 } else { 0 };
    lapic_write(0x320, mode | u32::from(TIMER_VECTOR));
}

/// Whether the timer uses TSC-deadline mode.
pub fn uses_tsc_deadline() -> bool {
    TSC_DEADLINE.load(Ordering::Relaxed)
}

/// Timer programmings since boot (each a VM exit under a hypervisor), for
/// the kernel's measurements.
static ARMS: AtomicU64 = AtomicU64::new(0);

/// How many times [`arm`] has run on any CPU.
pub fn arm_count() -> u64 {
    ARMS.load(Ordering::Relaxed)
}

/// Programs this CPU's timer to interrupt once at TSC value `deadline`
/// (immediately if it has passed). Replaces any earlier deadline.
pub fn arm(deadline: u64) {
    ARMS.fetch_add(1, Ordering::Relaxed);
    if TSC_DEADLINE.load(Ordering::Relaxed) {
        // SAFETY: IA32_TSC_DEADLINE exists when CPUID says TSC-deadline is
        // supported, which `oneshot_mode` checked; writing it only schedules
        // the timer interrupt, whose handler is installed.
        unsafe { wrmsr(IA32_TSC_DEADLINE, deadline.max(1)) };
    } else {
        let now = rdtsc();
        let tsc_hz = crate::clock::tsc_hz().max(1);
        let lapic_hz = LAPIC_HZ.load(Ordering::Relaxed);
        let ticks =
            u128::from(deadline.saturating_sub(now)) * u128::from(lapic_hz) / u128::from(tsc_hz);
        lapic_write(0x380, ticks.clamp(1, u128::from(u32::MAX)) as u32);
    }
}

/// Cancels this CPU's pending timer interrupt.
pub fn disarm() {
    if TSC_DEADLINE.load(Ordering::Relaxed) {
        // SAFETY: as in `arm`; zero disarms the deadline.
        unsafe { wrmsr(IA32_TSC_DEADLINE, 0) };
    } else {
        lapic_write(0x380, 0);
    }
}

/// This CPU's local APIC ID.
pub fn lapic_id() -> u32 {
    lapic_read(0x20) >> 24
}

/// Writes the interrupt command register: `low` to the low word, aimed at
/// `apic_id`. The two writes are not split by an interrupt handler that
/// sends an IPI of its own.
fn send_ipi(apic_id: u32, low: u32) {
    let enabled = crate::arch::interrupts_enabled();
    crate::arch::cli();
    while lapic_read(0x300) & (1 << 12) != 0 {
        core::hint::spin_loop(); // previous IPI still being delivered
    }
    lapic_write(0x310, apic_id << 24);
    lapic_write(0x300, low);
    if enabled {
        // SAFETY: interrupts were enabled on entry, so the IDT is installed;
        // this restores the caller's state.
        unsafe { crate::arch::sti() };
    }
}

/// Sends a fixed-delivery IPI with `vector` to a CPU.
pub(crate) fn send_ipi_vector(apic_id: u32, vector: u8) {
    send_ipi(apic_id, u32::from(vector));
}

/// Sends INIT to a CPU (first step of starting it).
pub(crate) fn send_init(apic_id: u32) {
    send_ipi(apic_id, 0x4500); // INIT, level assert
}

/// Sends a start-up IPI: the CPU starts in real mode at `page << 12`.
pub(crate) fn send_startup(apic_id: u32, page: u8) {
    send_ipi(apic_id, 0x4600 | u32::from(page));
}

/// Sends the wake IPI to the CPU with local APIC ID `apic_id`.
pub fn send_wake(apic_id: u32) {
    send_ipi(apic_id, u32::from(WAKE_VECTOR)); // fixed delivery, assert
}
