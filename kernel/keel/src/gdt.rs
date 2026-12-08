//! GDT and per-CPU TSSs. Selector order is fixed by `syscall`/`sysret`
//! (see `layout::selector`); CPU `i`'s TSS descriptor sits at
//! `selector::TSS + 16 * i`, so the task register also identifies the CPU.

use crate::layout::{MAX_CPUS, selector};
use core::arch::asm;
use core::cell::UnsafeCell;

/// A static that is only written during single-threaded setup.
pub(crate) struct SetupCell<T>(UnsafeCell<T>);
// SAFETY: written only by `init` functions that run once, before anything else
// can observe them, or (per-CPU entries) only by the CPU that owns the entry
// with interrupts masked; see each user.
unsafe impl<T> Sync for SetupCell<T> {}
impl<T> SetupCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }
    pub(crate) fn get(&self) -> *mut T {
        self.0.get()
    }
}

#[repr(C, align(16))]
pub(crate) struct Stack<const N: usize>(pub(crate) [u8; N]);

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

const TSS_INIT: Tss = Tss {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: size_of::<Tss>() as u16,
};

const BOOT_STACK_SIZE: usize = 32 * 1024;
const DF_STACK_SIZE: usize = 16 * 1024;

/// Kernel stack used on the boot CPU before the first thread switch, for
/// interrupts from user mode and system calls.
static BOOT_STACK: SetupCell<Stack<BOOT_STACK_SIZE>> = SetupCell::new(Stack([0; BOOT_STACK_SIZE]));
/// Separate stacks for double faults (IST 1), one per CPU, so a kernel stack
/// overflow is reported.
static DOUBLE_FAULT_STACKS: SetupCell<[Stack<DF_STACK_SIZE>; MAX_CPUS]> =
    SetupCell::new([const { Stack([0; DF_STACK_SIZE]) }; MAX_CPUS]);

static TSS: SetupCell<[Tss; MAX_CPUS]> = SetupCell::new([TSS_INIT; MAX_CPUS]);

const GDT_ENTRIES: usize = 5 + 2 * MAX_CPUS;
static GDT: SetupCell<[u64; GDT_ENTRIES]> = SetupCell::new({
    let mut gdt = [0u64; GDT_ENTRIES];
    gdt[1] = 0x00AF_9A00_0000_FFFF; // 0x08 kernel code, 64-bit
    gdt[2] = 0x00CF_9200_0000_FFFF; // 0x10 kernel data
    gdt[3] = 0x00CF_F200_0000_FFFF; // 0x18 user data, DPL 3
    gdt[4] = 0x00AF_FA00_0000_FFFF; // 0x20 user code, 64-bit, DPL 3
    gdt // 0x28 + 16 * i: TSS of CPU i, filled in by `init_cpu`
});

/// Top of the boot CPU's initial kernel stack.
pub(crate) fn boot_stack_top() -> u64 {
    BOOT_STACK.get() as u64 + BOOT_STACK_SIZE as u64
}

/// This CPU's index, from its task register (valid after `init_cpu`).
pub(crate) fn cpu_index() -> usize {
    usize::from(crate::arch::task_register().saturating_sub(selector::TSS) / 16)
}

/// Sets the stack the CPU switches to on an interrupt from user mode.
/// Interrupts must be masked so the caller stays on this CPU.
pub(crate) fn set_rsp0(top: u64) {
    let tss = TSS.get();
    let i = cpu_index();
    // SAFETY: entry `i` belongs to this CPU, which is the only writer of its
    // own TSS (interrupts are masked by the caller, so nothing else on this
    // CPU runs concurrently); the CPU reads `rsp0` only on a privilege change.
    unsafe { (*tss)[i].rsp[0] = top };
}

/// Fills in CPU `index`'s TSS and descriptor, loads the GDT, reloads every
/// segment register and the task register. `rsp0` is the CPU's first kernel
/// stack for interrupts from user mode.
pub(crate) fn init_cpu(index: usize, rsp0: u64) {
    assert!(index < MAX_CPUS, "CPU index out of range");
    let tss = TSS.get();
    let df_top = DOUBLE_FAULT_STACKS.get() as u64 + ((index + 1) * DF_STACK_SIZE) as u64;
    // SAFETY: entry `index` is only written here, once, by the CPU being set
    // up, before it loads the task register; no other CPU uses it.
    unsafe {
        (*tss)[index].rsp[0] = rsp0;
    }
    // SAFETY: as above.
    unsafe {
        (*tss)[index].ist[0] = df_top;
    }
    // SAFETY: as above; only the address is taken.
    let base = unsafe { &raw const (*tss)[index] } as u64;
    let limit = size_of::<Tss>() as u64 - 1;
    let low = (limit & 0xFFFF)
        | ((base & 0xFF_FFFF) << 16)
        | (0x89 << 40)
        | ((limit >> 16) & 0xF) << 48
        | ((base >> 24) & 0xFF) << 56;
    let gdt = GDT.get();
    let slot = 5 + 2 * index;
    // SAFETY: descriptor slots `slot` and `slot + 1` belong to CPU `index` and
    // are written once, here, before that CPU loads its task register. The
    // CPU only reads a TSS descriptor at `ltr`.
    unsafe {
        (*gdt)[slot] = low;
    }
    // SAFETY: as above.
    unsafe {
        (*gdt)[slot + 1] = base >> 32;
    }

    #[repr(C, packed)]
    struct Pointer {
        limit: u16,
        base: u64,
    }
    let ptr = Pointer {
        limit: (size_of::<[u64; GDT_ENTRIES]>() - 1) as u16,
        base: gdt as u64,
    };
    let tss_selector = selector::TSS + 16 * index as u16;
    // SAFETY: the GDT above is valid and 'static. The far return reloads CS with
    // the kernel code selector; data selectors get the kernel data selector, and
    // FS/GS get the null selector (the GS base is set later through MSRs).
    unsafe {
        asm!(
            "lgdt [{ptr}]",
            "push {code}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ds, {data:x}",
            "mov es, {data:x}",
            "mov ss, {data:x}",
            "xor {tmp:e}, {tmp:e}",
            "mov fs, {tmp:x}",
            "mov gs, {tmp:x}",
            "ltr {tss:x}",
            ptr = in(reg) &raw const ptr,
            code = in(reg) u64::from(selector::KERNEL_CODE),
            data = in(reg) u64::from(selector::KERNEL_DATA),
            tss = in(reg) u64::from(tss_selector),
            tmp = out(reg) _,
        );
    }
}
