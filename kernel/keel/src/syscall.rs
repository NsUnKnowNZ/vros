//! `syscall` entry and dispatch (ARCHITECTURE.md §6.2).
//!
//! The entry stub switches to the trap stack using the per-CPU area reached
//! through `swapgs`, enables interrupts, and calls the handler the kernel
//! registered with [`set_handler`].

use crate::arch::wrmsr;
use crate::gdt::SetupCell;
use crate::layout::selector;
use crate::sync::SpinLock;

const IA32_STAR: u32 = 0xC000_0081;
const IA32_LSTAR: u32 = 0xC000_0082;
const IA32_FMASK: u32 = 0xC000_0084;
const IA32_GS_BASE: u32 = 0xC000_0101;
const IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;

/// Arguments of one system call.
#[derive(Clone, Copy, Debug)]
pub struct Call {
    /// Call number (`rax`).
    pub nr: u64,
    /// Arguments (`rdi, rsi, rdx, r10, r8`).
    pub args: [u64; 5],
}

/// A system call handler: returns the raw `rax` result.
pub type Handler = fn(Call) -> u64;

static HANDLER: SpinLock<Option<Handler>> = SpinLock::new(None);

/// Per-CPU data reached through GS after `swapgs` (offsets used by the stub).
#[repr(C)]
struct PerCpu {
    kernel_rsp: u64, // gs:[0]
    user_rsp: u64,   // gs:[8]
}

static PER_CPU: SetupCell<PerCpu> = SetupCell::new(PerCpu {
    kernel_rsp: 0,
    user_rsp: 0,
});

extern "C" fn dispatch(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> u64 {
    let handler = *HANDLER.lock();
    match handler {
        Some(h) => h(Call {
            nr,
            args: [a0, a1, a2, a3, a4],
        }),
        None => u64::MAX,
    }
}

core::arch::global_asm!(
    ".global vros_syscall_entry",
    "vros_syscall_entry:",
    "swapgs",
    "mov gs:[8], rsp",
    "mov rsp, gs:[0]",
    "push qword ptr gs:[8]",
    "push rcx",
    "push r11",
    "mov r9, r8",
    "mov r8, r10",
    "mov rcx, rdx",
    "mov rdx, rsi",
    "mov rsi, rdi",
    "mov rdi, rax",
    "sti",
    "sub rsp, 8",
    "call {dispatch}",
    "add rsp, 8",
    "cli",
    "pop r11",
    "pop rcx",
    "xor edi, edi",
    "xor esi, esi",
    "xor edx, edx",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "xor r10d, r10d",
    "pop rsp",
    "swapgs",
    "sysretq",
    dispatch = sym dispatch,
);

unsafe extern "C" {
    fn vros_syscall_entry();
}

/// Points `syscall` at the entry stub. Requires `gdt::init` first.
pub(crate) fn init() {
    let per_cpu = PER_CPU.get();
    // SAFETY: single-threaded setup; nothing reads the per-CPU area yet.
    unsafe { (*per_cpu).kernel_rsp = crate::gdt::trap_stack_top() };
    // `sysret` loads CS = STAR[63:48] + 16 and SS = STAR[63:48] + 8. Intel CPUs
    // force RPL 3 on both; AMD CPUs take SS's RPL from STAR as written, so the
    // base must carry RPL 3 or user code runs with SS = 0x18 and the next
    // `iretq` back to user mode faults (#GP(0x18), seen under KVM on AMD).
    let sysret_base = u64::from(selector::KERNEL_DATA) | 3;
    let star = (sysret_base << 48) | (u64::from(selector::KERNEL_CODE) << 32);
    // SAFETY: STAR holds the selectors `syscall`/`sysret` load; the GDT layout
    // matches (kernel code, kernel data, user data, user code).
    unsafe { wrmsr(IA32_STAR, star) };
    // SAFETY: LSTAR points at the entry stub above, which is valid kernel code.
    unsafe { wrmsr(IA32_LSTAR, vros_syscall_entry as *const () as u64) };
    // SAFETY: on entry, clear IF (no interrupts before the stack switch), TF,
    // DF and AC (no user-chosen SMAP override).
    unsafe { wrmsr(IA32_FMASK, 0x200 | 0x100 | 0x400 | 0x4_0000) };
    // SAFETY: while in the kernel GS base is 0 (unused); `swapgs` in the stub
    // exchanges it with KERNEL_GS_BASE, the per-CPU area.
    unsafe { wrmsr(IA32_GS_BASE, 0) };
    // SAFETY: as above.
    unsafe { wrmsr(IA32_KERNEL_GS_BASE, per_cpu as u64) };
}

/// Registers the kernel's system call handler.
pub fn set_handler(handler: Handler) {
    *HANDLER.lock() = Some(handler);
}
