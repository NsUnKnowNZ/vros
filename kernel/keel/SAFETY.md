# `keel` safety invariants

`keel` is the only kernel crate allowed to use `unsafe` (ARCHITECTURE.md §3).
Every `unsafe` block names the invariant it relies on; this file lists them in
one place. A change that weakens one of these needs review of every block that
cites it.

1. **Boot memory is never reused.** Everything `vros-boot` allocates for the
   kernel (kernel image, boot page tables, boot stack, `BootInfo`, the init
   image) has the UEFI memory type `0x80005652` and arrives as
   `region::VROS_BOOT`. The frame allocator only takes `region::USABLE` memory
   at or above 1 MiB, so references into boot memory stay valid forever.
2. **The direct map covers all RAM.** Every RAM region of the boot memory map
   (usable, ACPI, firmware runtime, VROS boot) is mapped at
   `PHYS_OFFSET + phys`, writable and non-executable. Device memory is never in
   the direct map; it is mapped separately with the right cache attributes
   (framebuffer write-combining, local APIC and `mmio` uncached).
3. **Frames have one owner.** A block from `frames::alloc*` belongs to its
   caller until passed to `frames::free`. Free-list links live in the frame
   metadata array, not in the frames; `free` refuses an address that does not
   head an allocated block, so a double free is caught rather than corrupting
   the lists. The metadata array is carved from usable memory once, at
   `frames::init`, and is never handed out.
4. **Page-table pages are typed kernel memory.** They are never mapped into user
   space, and are only accessed through an exclusively borrowed
   `AddressSpace`. Every address space maps the kernel half identically (the
   kernel's own, or a copy of its upper 256 PML4 entries), so switching CR3
   never unmaps running kernel code, data or stacks.
5. **User memory is untyped.** Pages mapped into user space (`UserPage`) come
   fresh and zeroed from the frame allocator and are only ever copied to or
   from as bytes, never referenced as Rust values. Kernel access to user
   addresses goes through `UserSpace::read` / `UserSpace::write`, which require
   the space to be active on this CPU, check that every page in the range is
   present and user-accessible (and writable for writes), and bracket the copy
   with `stac`/`clac` when SMAP is on. Mappings change only through
   `&mut UserSpace` (`map`, `unmap`, `protect`), so a range checked through
   `&UserSpace` stays mapped for the copy.
6. **W^X for user mappings.** `UserSpace::map` and `UserSpace::protect` refuse
   writable and executable at once.
7. **Per-CPU entries belong to their CPU.** `SetupCell` statics (GDT, TSS,
   IDT, stacks) are written during `init` on the boot CPU before any interrupt
   or user code can observe them, except for per-CPU entries (TSS `rsp0`, the
   `syscall` per-CPU area, the context slots in `task`), which only their own
   CPU touches, with interrupts masked. A CPU finds its entry by its task
   register (`gdt::cpu_index`), never by a value user code can change (GS is
   only swapped for the four instructions of the `syscall` stub).
8. **Locks mask interrupts.** `SpinLock` masks interrupts on the local CPU
   while held, so an interrupt handler that takes a lock (the scheduler's
   timer and wake hooks do) cannot deadlock against the code it interrupted.
   Handlers copy their hook out of its lock before calling it. No lock is held
   across a context switch.
9. **Port I/O never reaches memory behind the IOMMU's back.** `keel` itself
   drives only legacy devices without DMA (COM1, PIT, PIC, the PC speaker
   gate, and QEMU's debug-exit port in test images). Drivers reach ports only
   through `port::PortRange`, which refuses those ports and the ISA DMA
   controllers, DMA page registers, CMOS/NMI and PCI configuration ports. A
   PCI function that masters the bus does so only through its IOMMU domain
   (bus mastering is gated by the kernel's `pci` module).
10. **The framebuffer slice is created once** (`framebuffer::take`), only if the
    framebuffer does not overlap usable RAM. It is mapped write-combining
    (PAT entry 1, set identically on every CPU before it can draw).
11. **A context runs on one CPU at a time.** `task::switch_to` claims the
    target context's `running` flag before loading its stack, and
    `vros_switch` clears the old context's flag only after its last write to
    that stack. A context, and so its kernel stack, is dropped only after the
    switch away from it has completed (`Slots::previous`), and dropping a
    running context panics.
12. **Low memory for CPU start-up.** `smp::prepare` takes four pages of
    usable memory below 1 MiB, which the frame allocator never hands out, for
    the start-up trampoline and its page tables, and writes them only through
    the direct map. CPUs are started one at a time, so the trampoline's data
    fields are never shared by two starting CPUs.
13. **Nothing a TLB may still cache is freed early.** A page removed from a
    user mapping stays allocated (the mapping's `Arc<UserPage>` moves to the
    `tlb` deferred list) until every started CPU has flushed at or after the
    generation of that removal; a CPU counts as flushed when it takes the
    flush IPI or reloads CR3 for any reason. Page tables and the PML4 of a
    user space are freed only when its `Root` is dropped, which needs every
    CPU's `LOADED` reference gone, and each CPU drops that reference only
    after loading another CR3 (which discards the old translations and
    paging-structure caches; no global pages or PCIDs are used for user
    memory). Callers that tell user code a range is gone or has fewer rights
    (`vm_unmap`, `vm_protect`) first wait for their generation.
14. **User faults are handed to the kernel, kernel faults stop the machine.**
    A page fault or exception taken from CPL 3 goes to the hook registered
    with `interrupts::set_user_fault_hook`, which resolves it (demand paging)
    or ends the thread; NMI, double fault and machine check, and every fault
    taken in kernel mode, stay fatal.
15. **FS belongs to user code.** The kernel never addresses memory through
    FS. A context's FS base (`task::set_thread_pointer`) only ever holds an
    address in the user half, so loading it into `IA32_FS_BASE` cannot
    fault, and `switch_to` restores it for the thread that runs next.
16. **Device registers have one mapping.** `mmio::map` maps only page-aligned
    physical ranges that overlap no direct-mapped RAM region, the framebuffer
    or the local APIC page, uncached (PAT entry 3) and non-executable, in the
    device window `layout::MMIO_VIRT`, whose PML4 entry exists from `init`
    on (so every address space shares it). Window addresses are handed out
    once and never unmapped, so an `Mmio` stays valid forever. The window's
    page tables change only inside `mmio::map`, under its lock.
17. **Hardware tables are words, not values.** `hwtable::HwTable` pages
    (IOMMU root, context, page and interrupt remapping tables, and its
    invalidation queue) are frames the kernel owns, never mapped into user
    space, and reached only by aligned 64-bit volatile loads and stores
    through the direct map. The kernel frees one only after the hardware can
    no longer reach it: a page table or context table is unlinked and the
    IOMMU's caches invalidated (and that invalidation waited for) before its
    `HwTable` is dropped.
