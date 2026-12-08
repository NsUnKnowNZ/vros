//! User address spaces and checked access to user memory.

use crate::frames;
use crate::layout::{PHYS_OFFSET, USER_TOP, selector};
use crate::paging::{AddressSpace, MapError, flags};

/// A user process's address space under construction.
#[derive(Debug)]
pub struct UserSpace {
    space: AddressSpace,
}

/// Page permissions for user mappings. Write and execute together are refused (W^X).
#[derive(Clone, Copy, Debug)]
pub struct Perms {
    /// Writable.
    pub write: bool,
    /// Executable.
    pub exec: bool,
}

/// A user pointer range that is not mapped with the needed permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadAddress;

fn user_range(virt: u64, len: u64) -> Option<u64> {
    let end = virt.checked_add(len)?;
    (end <= USER_TOP).then_some(end)
}

impl UserSpace {
    /// A new space containing only the shared kernel half.
    pub fn new() -> Result<Self, MapError> {
        Ok(Self {
            space: AddressSpace::new_user()?,
        })
    }

    /// Maps `pages` fresh zeroed pages at `virt`.
    pub fn map_zeroed(&mut self, virt: u64, pages: u64, perms: Perms) -> Result<(), MapError> {
        if perms.write && perms.exec {
            return Err(MapError::BadAddress);
        }
        if !virt.is_multiple_of(4096) || user_range(virt, pages * 4096).is_none() || virt == 0 {
            return Err(MapError::BadAddress);
        }
        let bits = flags::USER
            | if perms.write { flags::WRITABLE } else { 0 }
            | if perms.exec { 0 } else { flags::NO_EXECUTE };
        for i in 0..pages {
            let frame = frames::alloc().ok_or(MapError::OutOfMemory)?;
            self.space.map_4k(virt + i * 4096, frame, bits)?;
        }
        Ok(())
    }

    /// Copies `data` into already-mapped user pages starting at `virt`.
    pub fn write(&mut self, virt: u64, data: &[u8]) -> Result<(), MapError> {
        user_range(virt, data.len() as u64).ok_or(MapError::BadAddress)?;
        let mut done = 0usize;
        while done < data.len() {
            let addr = virt + done as u64;
            let (phys, _) = self.space.translate(addr).ok_or(MapError::BadAddress)?;
            let chunk = (4096 - (addr % 4096) as usize).min(data.len() - done);
            let dst = (PHYS_OFFSET + phys) as *mut u8;
            // SAFETY: `phys` backs a user page of this (not yet running) space
            // that `map_zeroed` allocated; it is untyped memory the kernel holds
            // no references into, reachable via the direct map, and `chunk`
            // stays within the page.
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), dst, chunk) };
            done += chunk;
        }
        Ok(())
    }

    /// Switches to this space and starts running user code at `entry` with
    /// stack pointer `stack_top`, interrupts enabled. Never returns; the space
    /// stays alive for good.
    pub fn enter(self, entry: u64, stack_top: u64) -> ! {
        self.space.activate();
        // The space is never torn down: page tables are not freed in M1.
        // SAFETY: the iretq frame drops to CPL 3 with user selectors, so the user
        // code can only touch user pages. All general registers are cleared so no
        // kernel values leak. The kernel stack this runs on is never resumed.
        unsafe {
            core::arch::asm!(
                "push {ss}",
                "push {rsp}",
                "push {rflags}",
                "push {cs}",
                "push {rip}",
                "xor eax, eax", "xor ebx, ebx", "xor ecx, ecx", "xor edx, edx",
                "xor esi, esi", "xor edi, edi", "xor ebp, ebp",
                "xor r8d, r8d", "xor r9d, r9d", "xor r10d, r10d", "xor r11d, r11d",
                "xor r12d, r12d", "xor r13d, r13d", "xor r14d, r14d", "xor r15d, r15d",
                "iretq",
                ss = in(reg) u64::from(selector::USER_DATA),
                rsp = in(reg) stack_top,
                rflags = in(reg) 0x202u64,
                cs = in(reg) u64::from(selector::USER_CODE),
                rip = in(reg) entry,
                options(noreturn),
            )
        }
    }
}

impl UserSpace {
    /// Makes this the active address space on this CPU.
    pub fn activate(&self) {
        self.space.activate();
    }
}

/// Drops to user mode at `entry` with stack pointer `stack_top` and `rdi` =
/// `arg`, interrupts enabled, in the address space already active on this
/// CPU. Used by a thread's first entry to user mode; its kernel stack is
/// reused from the top on the next system call or interrupt.
pub fn enter(entry: u64, stack_top: u64, arg: u64) -> ! {
    // SAFETY: as in `UserSpace::enter`: the iretq frame drops to CPL 3 with
    // user selectors, so user code can only touch user pages; registers other
    // than `rdi` are cleared so no kernel values leak.
    unsafe {
        core::arch::asm!(
            "push {ss}",
            "push {rsp}",
            "push {rflags}",
            "push {cs}",
            "push {rip}",
            "xor eax, eax", "xor ebx, ebx", "xor ecx, ecx", "xor edx, edx",
            "xor esi, esi", "xor ebp, ebp",
            "xor r8d, r8d", "xor r9d, r9d", "xor r10d, r10d", "xor r11d, r11d",
            "xor r12d, r12d", "xor r13d, r13d", "xor r14d, r14d", "xor r15d, r15d",
            "iretq",
            ss = in(reg) u64::from(selector::USER_DATA),
            rsp = in(reg) stack_top,
            rflags = in(reg) 0x202u64,
            cs = in(reg) u64::from(selector::USER_CODE),
            rip = in(reg) entry,
            in("rdi") arg,
            options(noreturn),
        )
    }
}

/// Checks that every page of `[addr, addr + len)` is user-accessible in the
/// current address space (and writable if `write`).
fn check(addr: u64, len: usize, write: bool) -> Result<(), BadAddress> {
    let end = user_range(addr, len as u64).ok_or(BadAddress)?;
    let space = AddressSpace::current();
    let mut page = addr & !0xFFF;
    while page < end {
        let (_, bits) = space.translate(page).ok_or(BadAddress)?;
        if bits & flags::USER == 0 || (write && bits & flags::WRITABLE == 0) {
            return Err(BadAddress);
        }
        page += 4096;
    }
    Ok(())
}

fn with_user_access(f: impl FnOnce()) {
    let smap = crate::cpu::smap_enabled();
    if smap {
        // SAFETY: STAC only allows kernel access to user pages until CLAC below.
        unsafe { core::arch::asm!("stac", options(nostack)) };
    }
    f();
    if smap {
        // SAFETY: restores SMAP protection.
        unsafe { core::arch::asm!("clac", options(nostack)) };
    }
}

/// Copies `buf.len()` bytes from user address `addr` in the current space.
pub fn read(addr: u64, buf: &mut [u8]) -> Result<(), BadAddress> {
    check(addr, buf.len(), false)?;
    with_user_access(|| {
        let src = addr as *const u8;
        // SAFETY: `check` verified the whole range is mapped and user-readable in
        // the active space; only this CPU runs and the user cannot unmap pages in
        // M1, so the range stays valid during the copy. User memory is untyped,
        // so copying its bytes is always sound.
        unsafe { core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), buf.len()) };
    });
    Ok(())
}

/// Copies `data` to user address `addr` in the current space.
pub fn write(addr: u64, data: &[u8]) -> Result<(), BadAddress> {
    check(addr, data.len(), true)?;
    with_user_access(|| {
        let dst = addr as *mut u8;
        // SAFETY: as in `read`, and `check` also verified the range is writable.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
    });
    Ok(())
}

/// Reads bytes of a boot-provided file (`region::VROS_BOOT` memory) by
/// physical address, e.g. the init image.
pub fn boot_file(info: &vros_bootinfo::BootInfo, phys: u64, len: u64) -> Option<&'static [u8]> {
    let end = phys.checked_add(len)?;
    let inside = info
        .regions()
        .iter()
        .any(|r| r.kind == vros_bootinfo::region::VROS_BOOT && r.start <= phys && end <= r.end());
    if !inside {
        return None;
    }
    let ptr = (PHYS_OFFSET + phys) as *const u8;
    // SAFETY: the range lies inside memory `vros-boot` allocated for the kernel
    // (`VROS_BOOT`), which the frame allocator never hands out and the kernel
    // never writes, and it is covered by the direct map.
    Some(unsafe { core::slice::from_raw_parts(ptr, len as usize) })
}
