//! The only `unsafe` code in `vros-boot`: turning freshly allocated pages into
//! slices, opening block devices without taking them from their drivers,
//! and the final exit from UEFI into the kernel.

use crate::{Never, VROS_MEMORY_TYPE, fill_regions};
use uefi::boot::{self, AllocateType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::media::block::BlockIO;
use vros_bootinfo::BootInfo;

/// Reads the time-stamp counter.
pub fn rdtsc() -> u64 {
    // SAFETY: RDTSC has no memory effects; UEFI on x86_64 runs at CPL 0 where it
    // is always permitted.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Opens the block I/O protocol on `handle` to read it, without taking it
/// from the drivers that use it (an exclusive open would disconnect the
/// boot partition's file system).
pub fn block_io(handle: uefi::Handle) -> Option<boot::ScopedProtocol<BlockIO>> {
    let params = OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: GET_PROTOCOL does not register vros-boot as a user, so the
    // interface stays valid only while no driver is connected or removed
    // on `handle`. vros-boot connects and disconnects nothing, only reads
    // through it, and drops every such scope before boot services end.
    unsafe { boot::open_protocol::<BlockIO>(params, OpenProtocolAttributes::GetProtocol) }.ok()
}

/// Allocates `count` zeroed pages that live forever (never freed), returning
/// their physical address and contents.
pub fn alloc_pages(count: usize) -> Result<(u64, &'static mut [u8]), &'static str> {
    let ptr = boot::allocate_pages(AllocateType::AnyPages, VROS_MEMORY_TYPE, count.max(1))
        .map_err(|_| "out of memory")?;
    let len = count.max(1) * 4096;
    // SAFETY: UEFI just gave us `len` bytes at `ptr`, exclusively ours, never
    // freed, and identity mapped while boot services run. The kernel inherits
    // them as `region::VROS_BOOT`, so they are never handed out again.
    let mem = unsafe { core::slice::from_raw_parts_mut(ptr.as_ptr(), len) };
    mem.fill(0);
    Ok((ptr.as_ptr() as u64, mem))
}

/// Allocates one zeroed page viewed as 512 page-table entries.
pub fn alloc_table() -> Result<(u64, &'static mut [u64]), &'static str> {
    let ptr = boot::allocate_pages(AllocateType::AnyPages, VROS_MEMORY_TYPE, 1)
        .map_err(|_| "out of memory")?;
    // SAFETY: as in `alloc_pages`; a page is 4096 bytes and page aligned, so it is
    // valid and aligned for 512 `u64`s.
    let table = unsafe { core::slice::from_raw_parts_mut(ptr.as_ptr().cast::<u64>(), 512) };
    table.fill(0);
    Ok((ptr.as_ptr() as u64, table))
}

/// Moves `value` into its own pages and returns their physical address and a
/// mutable reference to it.
pub fn place(value: BootInfo) -> Result<(u64, &'static mut BootInfo), &'static str> {
    let pages = size_of::<BootInfo>().div_ceil(4096);
    let ptr = boot::allocate_pages(AllocateType::AnyPages, VROS_MEMORY_TYPE, pages)
        .map_err(|_| "out of memory")?;
    let slot = ptr.as_ptr().cast::<BootInfo>();
    // SAFETY: the allocation is large enough and page aligned (more than
    // `BootInfo`'s alignment), exclusively ours, and never freed.
    unsafe { slot.write(value) };
    // SAFETY: `slot` was initialised just above and nothing else refers to it.
    let info = unsafe { &mut *slot };
    Ok((ptr.as_ptr() as u64, info))
}

/// Exits boot services, records the final memory map, switches to the new page
/// tables and stack, and jumps to the kernel entry point with `rdi = info_virt`.
pub fn exit_and_jump(
    info: &'static mut BootInfo,
    info_virt: u64,
    pml4: u64,
    stack_top: u64,
    entry: u64,
) -> Result<Never, &'static str> {
    // SAFETY: no UEFI protocol or boot-services allocation is used after this
    // point: the memory map is stored with our own memory type, `info` lives in
    // our own pages, and nothing below allocates.
    let map = unsafe { boot::exit_boot_services(Some(VROS_MEMORY_TYPE)) };
    fill_regions(info, &map);
    core::mem::forget(map);

    // SAFETY: `pml4` maps this code at its current (identity) address, the
    // direct map containing `stack_top` and `info_virt`, and the kernel image at
    // its link address including `entry`. Interrupts are disabled first so no
    // firmware handler runs on the new tables. The kernel entry point never
    // returns and takes its argument in `rdi` (SysV ABI).
    unsafe {
        core::arch::asm!(
            "cli",
            "mov cr3, {pml4}",
            "mov rsp, {stack}",
            "xor ebp, ebp",
            "jmp {entry}",
            pml4 = in(reg) pml4,
            stack = in(reg) stack_top,
            entry = in(reg) entry,
            in("rdi") info_virt,
            options(noreturn),
        )
    }
}
