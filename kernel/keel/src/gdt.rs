//! GDT and TSS. Selector order is fixed by `syscall`/`sysret`
//! (see `layout::selector`).

use crate::layout::selector;
use core::arch::asm;
use core::cell::UnsafeCell;

/// A static that is only written during single-threaded setup.
pub(crate) struct SetupCell<T>(UnsafeCell<T>);
// SAFETY: written only by `init` functions that run once on the boot CPU before
// anything else can observe them; afterwards only the CPU reads them.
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

/// Stack used when an interrupt or system call enters the kernel from user mode.
pub(crate) static TRAP_STACK: SetupCell<Stack<{ 32 * 1024 }>> =
    SetupCell::new(Stack([0; 32 * 1024]));
/// Separate stack for double faults (IST 1), so a kernel stack overflow is reported.
static DOUBLE_FAULT_STACK: SetupCell<Stack<{ 16 * 1024 }>> = SetupCell::new(Stack([0; 16 * 1024]));

static TSS: SetupCell<Tss> = SetupCell::new(Tss {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: size_of::<Tss>() as u16,
});

static GDT: SetupCell<[u64; 7]> = SetupCell::new([
    0,
    0x00AF_9A00_0000_FFFF, // 0x08 kernel code, 64-bit
    0x00CF_9200_0000_FFFF, // 0x10 kernel data
    0x00CF_F200_0000_FFFF, // 0x18 user data, DPL 3
    0x00AF_FA00_0000_FFFF, // 0x20 user code, 64-bit, DPL 3
    0,                     // 0x28 TSS (low), filled in by `init`
    0,                     // 0x30 TSS (high)
]);

/// Top of the trap stack.
pub(crate) fn trap_stack_top() -> u64 {
    TRAP_STACK.get() as u64 + 32 * 1024
}

/// Loads the GDT and TSS and reloads every segment register.
pub(crate) fn init() {
    let tss = TSS.get();
    let df_top = DOUBLE_FAULT_STACK.get() as u64 + 16 * 1024;
    // SAFETY: single-threaded setup; nothing else references the TSS yet.
    unsafe {
        (*tss).rsp[0] = trap_stack_top();
    }
    // SAFETY: as above.
    unsafe {
        (*tss).ist[0] = df_top;
    }
    let base = tss as u64;
    let limit = size_of::<Tss>() as u64 - 1;
    let low = (limit & 0xFFFF)
        | ((base & 0xFF_FFFF) << 16)
        | (0x89 << 40)
        | ((limit >> 16) & 0xF) << 48
        | ((base >> 24) & 0xFF) << 56;
    let gdt = GDT.get();
    // SAFETY: single-threaded setup; the GDT is not loaded yet.
    unsafe {
        (*gdt)[5] = low;
    }
    // SAFETY: as above.
    unsafe {
        (*gdt)[6] = base >> 32;
    }

    #[repr(C, packed)]
    struct Pointer {
        limit: u16,
        base: u64,
    }
    let ptr = Pointer {
        limit: (size_of::<[u64; 7]>() - 1) as u16,
        base: gdt as u64,
    };
    // SAFETY: the GDT above is valid and 'static. The far return reloads CS with
    // the kernel code selector; data selectors get the kernel data selector, and
    // FS/GS get the null selector (their bases are set later through MSRs).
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
            tss = in(reg) u64::from(selector::TSS),
            tmp = out(reg) _,
        );
    }
}
