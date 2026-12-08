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
   (framebuffer write-through, local APIC uncached).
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
5. **User memory is untyped.** Pages mapped into user space come fresh from the
   frame allocator and are only ever copied to or from as bytes, never
   referenced as Rust values. Kernel access to user addresses goes through
   `user::read` / `user::write`, which first check that every page in the range
   is present and user-accessible (and writable for writes) in the active
   address space, and bracket the copy with `stac`/`clac` when SMAP is on.
   Milestone 1 runs one process on one CPU and user code cannot change its
   mappings, so a checked range stays valid for the copy.
6. **W^X for user mappings.** `UserSpace::map_zeroed` refuses writable and
   executable at once.
7. **Single CPU, setup before use.** `SetupCell` statics (GDT, TSS, IDT, per-CPU
   area, stacks) are written only during `init`, on the boot CPU, before any
   interrupt or user code can observe them.
8. **Interrupt handlers take no locks.** The timer handler only increments an
   atomic and writes the APIC EOI register, so it cannot deadlock against code
   holding a `SpinLock`.
9. **Port I/O is limited to legacy devices without DMA** (COM1, PIT, PIC, the
   PC speaker gate, and QEMU's debug-exit port in test images).
10. **The framebuffer slice is created once** (`framebuffer::take`), only if the
    framebuffer does not overlap usable RAM.
