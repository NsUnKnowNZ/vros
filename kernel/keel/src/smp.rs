//! Starting the other CPUs (ARCHITECTURE.md §5, SMP): the real-mode
//! trampoline, INIT-SIPI-SIPI, and per-CPU setup on each new CPU.
//!
//! The trampoline is copied to a page below 1 MiB (the start-up IPI can only
//! name such a page). It switches straight from real mode to long mode using
//! small page tables, also below 1 MiB, that identity-map the first 2 MiB and
//! share the kernel half, then jumps to [`vros_ap_entry`] in the kernel,
//! which loads the kernel's own page tables. Which CPUs exist is the
//! kernel's business (it reads the ACPI MADT with the safe `vros-acpi` crate).

use crate::arch::{rdmsr, read_cr3};
use crate::frames::{self, FRAME_SIZE};
use crate::layout::{MAX_CPUS, PHYS_OFFSET};
use crate::{cpu, gdt, interrupts, syscall};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use vros_bootinfo::{BootInfo, region};

const IA32_EFER: u32 = 0xC000_0080;

/// The function a started CPU runs once its per-CPU state is set up, with
/// its CPU index. Interrupts are masked; it must never return.
pub type ApEntry = fn(usize) -> !;

/// Why the other CPUs cannot be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmpError {
    /// No four free pages of usable memory below 1 MiB.
    NoLowMemory,
    /// No memory for a kernel stack.
    OutOfMemory,
}

// Offsets of the data fields at the start of the trampoline (after a 2-byte
// jump and padding); must match the layout in the assembly below.
const OFF_GDTR: usize = 0x20;
const OFF_CR3: usize = 0x28;
const OFF_CR4: usize = 0x30;
const OFF_EFER: usize = 0x38;
const OFF_KERNEL_CR3: usize = 0x40;
const OFF_ENTRY: usize = 0x48;
const OFF_STACK: usize = 0x50;
const OFF_ARG: usize = 0x58;
const OFF_FAR_JUMP: usize = 0x60;
const OFF_GDT: usize = 0x08;

core::arch::global_asm!(
    ".global vros_ap_trampoline",
    ".global vros_ap_trampoline_end",
    ".code16",
    "vros_ap_trampoline:",
    "jmp 2f",
    ".balign 8",
    // 0x08: temporary GDT: null, 64-bit code (0x08), data (0x10).
    ".quad 0",
    ".quad 0x00AF9A000000FFFF",
    ".quad 0x00CF92000000FFFF",
    // 0x20: GDTR (limit, 32-bit base patched in).
    ".word 23",
    ".long 0",
    ".balign 8",
    // 0x28 cr3 (trampoline tables), 0x30 cr4, 0x38 efer, 0x40 kernel cr3,
    // 0x48 entry, 0x50 stack top, 0x58 argument.
    ".quad 0, 0, 0, 0, 0, 0, 0",
    // 0x60: far pointer to the 64-bit code (32-bit offset patched in, selector 0x08).
    ".long 0",
    ".word 0x08",
    ".balign 16",
    "2:",
    "cli",
    "cld",
    "mov ax, cs",
    "mov ds, ax",
    "lgdt [0x20]",
    "mov eax, [0x30]",
    "mov cr4, eax",
    "mov eax, [0x28]",
    "mov cr3, eax",
    "mov ecx, 0xC0000080",
    "mov eax, [0x38]",
    "mov edx, [0x3C]",
    "wrmsr",
    // PG | WP | NE | ET | MP | PE; clears CD and NW, which INIT sets.
    "mov eax, 0x80010033",
    "mov cr0, eax",
    // jmp far dword [0x60] (m16:32), straight into the 64-bit code segment.
    ".byte 0x66, 0xFF, 0x2E",
    ".word 0x60",
    ".code64",
    // Long mode, still on the identity-mapped trampoline page.
    ".global vros_ap_trampoline_long",
    "vros_ap_trampoline_long:",
    "mov ax, 0x10",
    "mov ds, ax",
    "mov es, ax",
    "mov ss, ax",
    // RIP-relative loads: the copy keeps the layout, so these reach the
    // copy's own data fields.
    "mov rsp, [rip + vros_ap_trampoline + 0x50]",
    "mov rdi, [rip + vros_ap_trampoline + 0x58]",
    "mov rax, [rip + vros_ap_trampoline + 0x40]",
    "mov rbx, [rip + vros_ap_trampoline + 0x48]",
    "jmp rbx",
    "vros_ap_trampoline_end:",
    // In the kernel's own mapping: switch to the kernel's page tables and
    // call `ap_start(index)` on the stack the trampoline loaded.
    ".global vros_ap_entry",
    "vros_ap_entry:",
    "mov cr3, rax",
    "xor ebp, ebp",
    "call {start}",
    "ud2",
    start = sym ap_start,
);

unsafe extern "C" {
    fn vros_ap_trampoline();
    fn vros_ap_trampoline_long();
    fn vros_ap_trampoline_end();
    fn vros_ap_entry();
}

/// Four pages below 1 MiB: trampoline, PML4, PDPT, PD.
#[derive(Clone, Copy, Debug)]
pub struct Trampoline {
    code: u64,
    pml4: u64,
}

static ENTRY: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
static STACK_TOPS: [AtomicUsize; MAX_CPUS] = [const { AtomicUsize::new(0) }; MAX_CPUS];

fn write_u64(phys: u64, value: u64) {
    let ptr = (PHYS_OFFSET + phys) as *mut u64;
    // SAFETY: callers only pass addresses inside the four low pages this
    // module took from usable memory below 1 MiB (never handed out by the
    // frame allocator, which starts at 1 MiB), reached through the direct
    // map (invariant 2); no Rust reference to that memory exists.
    unsafe { ptr.write_volatile(value) };
}

fn read_u64(phys: u64) -> u64 {
    let ptr = (PHYS_OFFSET + phys) as *const u64;
    // SAFETY: `phys` is a page-table page (the kernel's PML4) reached through
    // the direct map; reading a word of it has no side effects.
    unsafe { ptr.read_volatile() }
}

/// Copies the trampoline and builds its page tables in low memory.
pub fn prepare(info: &BootInfo) -> Result<Trampoline, SmpError> {
    let mut pages = [0u64; 4];
    let mut found = 0;
    for r in info.regions().iter().filter(|r| r.kind == region::USABLE) {
        let mut page = r.start.max(0x1000).next_multiple_of(FRAME_SIZE);
        while found < pages.len() && page + FRAME_SIZE <= r.end().min(0x10_0000) {
            pages[found] = page;
            found += 1;
            page += FRAME_SIZE;
        }
    }
    if found < pages.len() {
        return Err(SmpError::NoLowMemory);
    }
    let [code, pml4, pdpt, pd] = pages;

    let start = vros_ap_trampoline as *const () as usize;
    let len = vros_ap_trampoline_end as *const () as usize - start;
    debug_assert!(len <= FRAME_SIZE as usize);
    // SAFETY: the trampoline is `len` bytes of kernel text between the two
    // symbols above, mapped and never written.
    let bytes = unsafe { core::slice::from_raw_parts(start as *const u8, len) };
    let dst = (PHYS_OFFSET + code) as *mut u8;
    // SAFETY: `code` is one of the low pages taken above (see `write_u64`),
    // and `len` fits in one page.
    unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, len) };

    for i in 0..512 {
        write_u64(pml4 + 8 * i, 0);
        write_u64(pdpt + 8 * i, 0);
        write_u64(pd + 8 * i, 0);
    }
    const PRESENT_WRITABLE: u64 = 0b11;
    const HUGE: u64 = 1 << 7;
    write_u64(pml4, pdpt | PRESENT_WRITABLE);
    write_u64(pdpt, pd | PRESENT_WRITABLE);
    write_u64(pd, HUGE | PRESENT_WRITABLE); // 0..2 MiB, identity
    let kernel_pml4 = read_cr3() & 0x000F_FFFF_FFFF_F000;
    for i in 256..512 {
        write_u64(pml4 + 8 * i, read_u64(kernel_pml4 + 8 * i));
    }

    // GDTR base and far-jump target are physical (identity-mapped) addresses.
    let gdtr = (code + OFF_GDT as u64) << 16 | 23;
    write_u64(code + OFF_GDTR as u64, gdtr);
    let long = (vros_ap_trampoline_long as *const () as usize - start) as u64;
    write_u64(code + OFF_FAR_JUMP as u64, (0x08 << 32) | (code + long));
    write_u64(code + OFF_CR3 as u64, pml4);
    let mut cr4: u64;
    // SAFETY: reading CR4 has no side effects.
    unsafe {
        core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags))
    };
    // PCIDE cannot be set before long mode is active.
    write_u64(code + OFF_CR4 as u64, cr4 & !(1 << 17));
    // SAFETY: EFER exists on every x86_64 CPU; reading it has no side effects.
    let efer = unsafe { rdmsr(IA32_EFER) };
    write_u64(code + OFF_EFER as u64, efer & !(1 << 10)); // LMA is read-only
    write_u64(code + OFF_KERNEL_CR3 as u64, read_cr3());
    write_u64(code + OFF_ENTRY as u64, vros_ap_entry as *const () as u64);
    Ok(Trampoline { code, pml4 })
}

fn wait_us(us: u64) {
    let end = crate::clock::raw_tsc() + crate::clock::tsc_hz() / 1_000_000 * us;
    while crate::clock::raw_tsc() < end {
        core::hint::spin_loop();
    }
}

impl Trampoline {
    /// Starts the CPU with local APIC ID `apic_id` as CPU `index`; it sets
    /// itself up and calls `entry(index)`. Returns whether it came up within
    /// 100 ms. CPUs must be started one at a time.
    pub fn start(&self, apic_id: u32, index: usize, entry: ApEntry) -> Result<bool, SmpError> {
        assert!(index > 0 && index < MAX_CPUS, "CPU index out of range");
        let stack = frames::alloc_order(2).ok_or(SmpError::OutOfMemory)?;
        // The stack stays allocated for good: the CPU's first thread runs on it.
        let top = PHYS_OFFSET + stack + (FRAME_SIZE << 2);
        STACK_TOPS[index].store(top as usize, Ordering::Release);
        ENTRY.store(entry as usize, Ordering::Release);
        STARTED.store(false, Ordering::Release);
        write_u64(self.code + OFF_STACK as u64, top);
        write_u64(self.code + OFF_ARG as u64, index as u64);
        let _ = self.pml4;

        interrupts::send_init(apic_id);
        // The 10 ms INIT wait is for old CPUs; modern ones (Intel family 6
        // and later, AMD family 10h and later) and virtual CPUs need none,
        // as Linux does it (`smp_quirk_init_udelay`).
        wait_us(if modern_cpu() { 10 } else { 10_000 });
        let vector = (self.code >> 12) as u8;
        for _ in 0..2 {
            interrupts::send_startup(apic_id, vector);
            wait_us(200);
            if STARTED.load(Ordering::Acquire) {
                return Ok(true);
            }
        }
        for _ in 0..1000 {
            if STARTED.load(Ordering::Acquire) {
                return Ok(true);
            }
            wait_us(100);
        }
        Ok(false)
    }
}

/// First Rust code on a started CPU: the same per-CPU setup the boot CPU got
/// in `init`, then the kernel's entry function.
extern "C" fn ap_start(index: usize) -> ! {
    let top = STACK_TOPS[index].load(Ordering::Acquire) as u64;
    gdt::init_cpu(index, top);
    let nx = cpu::enable_efer_and_wp();
    cpu::set_pat();
    interrupts::load_idt();
    cpu::enable_cr4_protections(nx);
    cpu::enable_pcid(false);
    syscall::init_cpu(top);
    interrupts::start_timer_ap();
    crate::tlb::cpu_started(index, interrupts::lapic_id());
    let raw = ENTRY.load(Ordering::Acquire);
    STARTED.store(true, Ordering::Release);
    // SAFETY: the only value stored in ENTRY is an `ApEntry` function
    // pointer cast to `usize` by `Trampoline::start`.
    let entry = unsafe { core::mem::transmute::<usize, ApEntry>(raw) };
    entry(index)
}

/// Reads `len` bytes of ACPI tables (or other firmware-provided RAM) at
/// physical address `phys`, if the range lies in memory the direct map
/// covers and the kernel never hands out.
pub fn firmware_bytes(info: &BootInfo, phys: u64, len: usize) -> Option<&'static [u8]> {
    let end = phys.checked_add(len as u64)?;
    let inside = info.regions().iter().any(|r| {
        matches!(
            r.kind,
            region::ACPI_RECLAIM | region::ACPI_NVS | region::FIRMWARE_RUNTIME
        ) && r.start <= phys
            && end <= r.end()
    });
    if !inside {
        return None;
    }
    // SAFETY: the range lies in ACPI or firmware runtime memory, which the
    // direct map covers (invariant 2) and the frame allocator never hands
    // out, so it stays valid and is never written by the kernel.
    Some(unsafe { core::slice::from_raw_parts((PHYS_OFFSET + phys) as *const u8, len) })
}

/// Whether the CPU needs no wait after INIT: a hypervisor's, or Intel
/// family 6+ or AMD family 10h+.
fn modern_cpu() -> bool {
    let v = crate::arch::cpuid(0, 0);
    let intel = (v.ebx, v.edx, v.ecx) == (0x756E_6547, 0x4965_6E69, 0x6C65_746E);
    let amd = (v.ebx, v.edx, v.ecx) == (0x6874_7541, 0x6974_6E65, 0x444D_4163);
    let f = crate::arch::cpuid(1, 0);
    let family = match (f.eax >> 8) & 0xF {
        0xF => 0xF + ((f.eax >> 20) & 0xFF),
        x => x,
    };
    f.ecx & (1 << 31) != 0 || (intel && family >= 6) || (amd && family >= 0x10)
}
