//! Execution contexts and the context switch (ARCHITECTURE.md §5.1).
//!
//! A [`Context`] is a saved kernel stack pointer plus the FPU/SSE state of one
//! thread, and owns that thread's kernel stack. The scheduler (safe Rust in
//! the kernel crate) decides *which* context runs; this module only performs
//! the switch, and guarantees that a context runs on at most one CPU at a time.

use crate::frames::{self, FRAME_SIZE};
use crate::gdt::SetupCell;
use crate::layout::{MAX_CPUS, PHYS_OFFSET};
use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Kernel stack size: 2^2 frames (16 KiB).
const STACK_ORDER: usize = 2;
const STACK_SIZE: u64 = FRAME_SIZE << STACK_ORDER;

/// A kernel stack: frames from the allocator, reached through the direct map.
struct KernelStack {
    phys: u64,
}

impl KernelStack {
    fn new() -> Option<Self> {
        frames::alloc_order(STACK_ORDER).map(|phys| Self { phys })
    }

    fn top(&self) -> u64 {
        PHYS_OFFSET + self.phys + STACK_SIZE
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        let _ = frames::free(self.phys);
    }
}

/// FXSAVE area: x87, MMX and SSE state.
#[repr(C, align(16))]
struct FxArea([u8; 512]);

impl FxArea {
    /// The state after FNINIT with default MXCSR (all SIMD exceptions masked).
    fn initial() -> Self {
        let mut area = [0u8; 512];
        area[0..2].copy_from_slice(&0x037Fu16.to_le_bytes()); // FCW
        area[24..28].copy_from_slice(&0x1F80u32.to_le_bytes()); // MXCSR
        area[28..32].copy_from_slice(&0xFFFFu32.to_le_bytes()); // MXCSR_MASK
        Self(area)
    }
}

/// One thread's saved kernel execution state.
pub struct Context {
    rsp: AtomicU64,
    /// Set while some CPU runs on this context's stack (from the moment a
    /// switch to it starts until a switch away from it has saved `rsp`).
    running: AtomicBool,
    fx: Box<UnsafeCell<FxArea>>,
    stack: Option<KernelStack>,
    /// The user-mode FS base (the thread pointer user code finds its
    /// thread-local data through); 0 until set.
    fs_base: AtomicU64,
}

const IA32_FS_BASE: u32 = 0xC000_0100;

/// Why a thread pointer was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadThreadPointer;

/// Sets the user-mode thread pointer (FS base) of the context running on
/// this CPU, now and whenever it runs again. It must be an address in the
/// user half (a non-canonical value would fault in the kernel).
pub fn set_thread_pointer(value: u64) -> Result<(), BadThreadPointer> {
    if value >= crate::layout::USER_TOP {
        return Err(BadThreadPointer);
    }
    let masked = !crate::arch::interrupts_enabled();
    crate::arch::cli();
    if let Some(ctx) = slots().current.as_ref() {
        ctx.fs_base.store(value, Ordering::Relaxed);
        // SAFETY: invariant 15. FS_BASE exists on every x86_64 CPU; the value is a
        // canonical user address (checked above) and the kernel never uses
        // FS, so only user code sees it.
        unsafe { crate::arch::wrmsr(IA32_FS_BASE, value) };
    }
    if !masked {
        // SAFETY: interrupts were enabled by the caller.
        unsafe { crate::arch::sti() };
    }
    Ok(())
}

// SAFETY: `fx` is only touched by the CPU that switches away from or to the
// context, and `running` (acquired with a compare-exchange before any switch
// to it) guarantees that is one CPU at a time.
unsafe impl Sync for Context {}
// SAFETY: as above; nothing in a context is tied to a particular CPU.
unsafe impl Send for Context {}

/// Why a context could not be created.
#[derive(Clone, Copy, Debug)]
pub struct OutOfMemory;

/// Function a new context starts in, with its argument. It runs with
/// interrupts masked and must never return.
pub type Entry = extern "C" fn(usize) -> !;

core::arch::global_asm!(
    // vros_switch(save_rsp: *mut u64 [rdi], new_rsp: u64 [rsi],
    //             running: *mut u8 [rdx], fx_save: *mut u8 [rcx],
    //             fx_load: *const u8 [r8])
    ".global vros_switch",
    "vros_switch:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "fxsave64 [rcx]",
    "mov [rdi], rsp",
    // From here on this stack is not touched again, so the old context may be
    // resumed by another CPU as soon as the flag is clear.
    "mov byte ptr [rdx], 0",
    "mov rsp, rsi",
    "fxrstor64 [r8]",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    // First switch to a new context lands here: r12 = argument, r13 = entry.
    ".global vros_context_start",
    "vros_context_start:",
    "mov rdi, r12",
    "mov rsi, r13",
    "call {start}",
    "ud2",
    start = sym context_start,
);

extern "C" fn context_start(arg: usize, entry: usize) -> ! {
    finish();
    // SAFETY: `Context::new` stored an `Entry` function pointer cast to an
    // integer in r13, which the stub passed here unchanged.
    let entry = unsafe { core::mem::transmute::<usize, Entry>(entry) };
    entry(arg)
}

unsafe extern "C" {
    fn vros_switch(
        save_rsp: *mut u64,
        new_rsp: u64,
        running: *mut u8,
        fx_save: *mut u8,
        fx_load: *const u8,
    );
    fn vros_context_start();
}

impl Context {
    /// A context for a new kernel thread that starts in `entry(arg)` on a
    /// fresh kernel stack.
    pub fn new(entry: Entry, arg: usize) -> Result<Self, OutOfMemory> {
        let stack = KernelStack::new().ok_or(OutOfMemory)?;
        // Initial frame popped by `vros_switch`: r15, r14, r13, r12, rbx, rbp,
        // then the return address, then two words of padding. The top is
        // 16-aligned, so after the 7 pops rsp = top - 16, and `call r13`
        // enters `entry` with rsp = 8 mod 16 like any called function.
        let top = stack.top();
        let frame: [u64; 9] = [
            0,
            0,
            entry as usize as u64,
            arg as u64,
            0,
            0,
            vros_context_start as *const () as u64,
            0,
            0,
        ];
        let rsp = top - (frame.len() as u64) * 8;
        let ptr = rsp as *mut [u64; 9];
        // SAFETY: the stack was just allocated and is exclusively ours; the
        // frame fits in its top 64 bytes, reached through the direct map.
        unsafe { ptr.write(frame) };
        Ok(Self {
            rsp: AtomicU64::new(rsp),
            running: AtomicBool::new(false),
            fx: Box::new(UnsafeCell::new(FxArea::initial())),
            stack: Some(stack),
            fs_base: AtomicU64::new(0),
        })
    }

    /// The context of the code calling this (a CPU's boot path), so it can be
    /// switched away from. It has no stack of its own and counts as running.
    pub fn current() -> Self {
        Self {
            rsp: AtomicU64::new(0),
            running: AtomicBool::new(true),
            fx: Box::new(UnsafeCell::new(FxArea::initial())),
            stack: None,
            fs_base: AtomicU64::new(0),
        }
    }

    /// Top of this context's kernel stack, if it owns one.
    pub fn stack_top(&self) -> Option<u64> {
        self.stack.as_ref().map(KernelStack::top)
    }

    /// Whether some CPU is running on this context right now.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // A running context's stack is in use; freeing it would be a
        // use-after-free, so this is a scheduler bug worth stopping for.
        assert!(!self.is_running(), "dropping a running context");
    }
}

/// The context each CPU runs, and the one it just left (kept alive until the
/// switch away from it has completed, then dropped by whichever context runs
/// next on that CPU). Only the owning CPU touches its slots, with interrupts
/// masked. Holding these here, not on a stack, means a context that never
/// resumes (an exited thread) leaves no references behind on its stack.
struct Slots {
    current: Option<Arc<Context>>,
    previous: Option<Arc<Context>>,
}

static SLOTS: SetupCell<[Slots; MAX_CPUS]> = SetupCell::new(
    [const {
        Slots {
            current: None,
            previous: None,
        }
    }; MAX_CPUS],
);

fn slots() -> &'static mut Slots {
    debug_assert!(!crate::arch::interrupts_enabled());
    let i = crate::gdt::cpu_index();
    // SAFETY: entry `i` belongs to this CPU and is only touched by this CPU
    // with interrupts masked (all callers mask them first), so no other
    // reference to it is live; each caller uses the borrow briefly and does
    // not hold it across a switch.
    unsafe { &mut (*SLOTS.get())[i] }
}

/// Makes `ctx` (from [`Context::current`]) the context this CPU is running.
/// Called once per CPU, before its first [`switch_to`].
pub fn adopt(ctx: Arc<Context>) {
    let masked = !crate::arch::interrupts_enabled();
    crate::arch::cli();
    slots().current = Some(ctx);
    if !masked {
        // SAFETY: interrupts were enabled by the caller, so the IDT is set up.
        unsafe { crate::arch::sti() };
    }
}

/// Drops the context this CPU just switched away from. Runs right after every
/// switch, in the context switched to.
fn finish() {
    let previous = slots().previous.take();
    drop(previous);
}

/// Why a switch was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchError {
    /// This CPU has no current context (`adopt` was not called).
    NoCurrent,
}

/// Saves the current CPU state into this CPU's current context and resumes
/// `next`, spinning first while another CPU is still switching away from it.
/// Returns when some CPU later switches back to the current context.
/// Interrupts must be masked (they stay masked across the switch; the resumed
/// context restores its own state). Also points this CPU's kernel stack for
/// interrupts and system calls at `next`'s stack.
pub fn switch_to(next: Arc<Context>) -> Result<(), SwitchError> {
    debug_assert!(!crate::arch::interrupts_enabled());
    let s = slots();
    let Some(from) = s.current.take() else {
        return Err(SwitchError::NoCurrent);
    };
    if Arc::ptr_eq(&from, &next) {
        s.current = Some(from);
        return Ok(());
    }
    while next
        .running
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop(); // still being saved by the CPU that ran it
    }
    if let Some(top) = next.stack_top() {
        crate::gdt::set_rsp0(top);
        crate::syscall::set_kernel_rsp(top);
    }
    // User code can only make its FS base 0 (by loading a selector), so
    // when both threads want 0 it already is.
    let fs = next.fs_base.load(Ordering::Relaxed);
    if fs != 0 || from.fs_base.load(Ordering::Relaxed) != 0 {
        // SAFETY: invariant 15, as in `set_thread_pointer`: only checked user addresses
        // are stored, and the kernel does not use FS.
        unsafe { crate::arch::wrmsr(IA32_FS_BASE, fs) };
    }
    // Raw pointers into both contexts, taken while we still hold the Arcs;
    // the contexts live in the heap and do not move.
    let save_rsp = from.rsp.as_ptr();
    let running = from.running.as_ptr().cast::<u8>();
    let fx_save = from.fx.get().cast::<u8>();
    let new_rsp = next.rsp.load(Ordering::Relaxed);
    let fx_load = next.fx.get().cast::<u8>().cast_const();
    s.current = Some(next);
    s.previous = Some(from);
    // SAFETY: both contexts are kept alive by this CPU's slots until `finish`
    // runs after the switch, so the raw pointers stay valid. `next` was
    // claimed above, so no other CPU runs on it, and its `rsp` was saved by a
    // previous `vros_switch` or built by `Context::new` on a stack it owns.
    // `from` is the context this CPU runs on; its `rsp` slot and FX area are
    // written before its flag is cleared, after which this CPU no longer
    // touches its stack. Interrupts are masked, so nothing else runs on this
    // CPU mid-switch.
    unsafe { vros_switch(save_rsp, new_rsp, running, fx_save, fx_load) };
    finish();
    Ok(())
}
