//! User address spaces, user memory pages, and checked access to user memory
//! (ARCHITECTURE.md §4).
//!
//! Memory safety rests on three rules:
//! - A user page ([`UserPage`]) is freed only when nothing references it: a
//!   mapping holds an `Arc` to it, and an unmapped page is kept (in
//!   `tlb`'s deferred list) until every CPU has flushed its TLB.
//! - A space's page tables are freed only when nothing references the space:
//!   each CPU keeps an `Arc` to the space it has loaded in CR3.
//! - Kernel copies to and from user memory take `&UserSpace` and changes to
//!   its mappings take `&mut UserSpace`, so a range checked before a copy
//!   stays mapped during the copy.

use crate::frames::{self, FRAME_SIZE};
use crate::gdt::SetupCell;
use crate::layout::{MAX_CPUS, PHYS_OFFSET, USER_TOP, selector};
use crate::paging::{AddressSpace, MapError, flags};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// Page permissions for user mappings. Write and execute together are refused (W^X).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Perms {
    /// Writable.
    pub write: bool,
    /// Executable.
    pub exec: bool,
}

impl Perms {
    fn bits(self) -> u64 {
        flags::USER
            | if self.write { flags::WRITABLE } else { 0 }
            | if self.exec { 0 } else { flags::NO_EXECUTE }
    }
}

/// A user pointer range that is not mapped with the needed permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadAddress;

fn user_range(virt: u64, len: u64) -> Option<u64> {
    let end = virt.checked_add(len)?;
    (end <= USER_TOP).then_some(end)
}

/// One 4 KiB page for user space: either memory (zeroed when allocated,
/// freed when the last reference goes) or a page of device registers
/// (mapped uncached and never executable, never freed, never copied by
/// the kernel).
#[derive(Debug)]
pub struct UserPage {
    phys: u64,
    device: bool,
}

/// Memory pages user space holds now (for the kernel's own share of RAM:
/// what is in use and not here).
static USER_PAGES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// How many memory pages (not device pages) user space holds.
pub fn user_pages() -> u64 {
    USER_PAGES.load(core::sync::atomic::Ordering::Relaxed)
}

impl UserPage {
    /// A fresh zeroed page.
    pub fn new() -> Option<Arc<Self>> {
        frames::alloc().map(|phys| {
            USER_PAGES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            Arc::new(Self {
                phys,
                device: false,
            })
        })
    }

    /// Page `index` of a device register range.
    pub fn device(range: &crate::mmio::DeviceRange, index: u64) -> Option<Arc<Self>> {
        let offset = index.checked_mul(FRAME_SIZE)?;
        (offset < range.len()).then(|| {
            Arc::new(Self {
                phys: range.phys() + offset,
                device: true,
            })
        })
    }

    /// Its physical address (for an IOMMU mapping of a DMA buffer).
    pub fn phys(&self) -> u64 {
        self.phys
    }

    /// Whether it is device registers rather than memory.
    pub fn is_device(&self) -> bool {
        self.device
    }

    fn bytes(&self, offset: usize, len: usize) -> Option<*mut u8> {
        (!self.device && offset.checked_add(len)? <= FRAME_SIZE as usize)
            .then(|| (PHYS_OFFSET + self.phys + offset as u64) as *mut u8)
    }

    /// Copies bytes out of the page. Returns `false` if the range does not
    /// fit in the page.
    pub fn read(&self, offset: usize, buf: &mut [u8]) -> bool {
        let Some(src) = self.bytes(offset, buf.len()) else {
            return false;
        };
        // SAFETY: the page is a frame this object owns (invariant 3), reached
        // through the direct map; it is untyped memory that no Rust reference
        // points into (invariant 5), and the range lies inside it.
        unsafe { core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), buf.len()) };
        true
    }

    /// Copies bytes into the page. Returns `false` if the range does not fit.
    pub fn write(&self, offset: usize, data: &[u8]) -> bool {
        let Some(dst) = self.bytes(offset, data.len()) else {
            return false;
        };
        // SAFETY: as in `read`.
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
        true
    }
}

impl Drop for UserPage {
    fn drop(&mut self) {
        if !self.device {
            USER_PAGES.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
            let _ = frames::free(self.phys);
        }
    }
}

/// Page tables and the pages they map; freed when the last reference goes
/// (the owning [`UserSpace`] and every CPU that has it loaded).
struct Root {
    space: core::cell::UnsafeCell<AddressSpace>,
    pages: core::cell::UnsafeCell<BTreeMap<u64, Arc<UserPage>>>,
    /// Its PCID (with PCIDs on and one free; else the shared one).
    pcid: Option<u16>,
}

/// PCIDs in use, one bit each: 0 is the kernel's, 4095 the shared one.
static PCIDS: crate::sync::SpinLock<[u64; 64]> = crate::sync::SpinLock::new({
    let mut used = [0u64; 64];
    used[0] = 1;
    used[63] = 1 << 63;
    used
});

/// A free PCID, if PCIDs are on and one is left.
fn take_pcid() -> Option<u16> {
    if !crate::cpu::pcid() {
        return None;
    }
    let mut used = PCIDS.lock();
    let (i, word) = used.iter_mut().enumerate().find(|(_, w)| **w != u64::MAX)?;
    let bit = (!*word).trailing_zeros();
    *word |= 1 << bit;
    Some((i * 64) as u16 + bit as u16)
}

/// A space's page tables and PCID, kept until every CPU has flushed every
/// PCID (with PCIDs, a CPU keeps a space's translations after switching
/// away from it, so neither the tables nor the PCID can be reused before).
struct Retired {
    tables: Vec<u64>,
    pcid: Option<u16>,
}

impl Drop for Retired {
    fn drop(&mut self) {
        for &t in &self.tables {
            let _ = frames::free(t);
        }
        if let Some(p) = self.pcid {
            PCIDS.lock()[usize::from(p / 64)] &= !(1 << (p % 64));
        }
    }
}

// SAFETY: the cells are only accessed through the owning `UserSpace` (`&self`
// for reads, `&mut self` for changes); the per-CPU references only read the
// PML4 address, which never changes.
unsafe impl Sync for Root {}
// SAFETY: as above; nothing in a root is tied to a CPU.
unsafe impl Send for Root {}

impl Root {
    fn pml4(&self) -> u64 {
        // SAFETY: shared read of a field that is set at creation and never
        // written afterwards (see the `Sync` impl).
        unsafe { (*self.space.get()).root() }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // No CPU has this space loaded (each would hold a reference).
        let mut tables = self.space.get_mut().take_user_tables();
        tables.push(self.space.get_mut().root());
        let retired = Retired {
            tables,
            pcid: self.pcid,
        };
        if crate::cpu::pcid() {
            // CPUs that had it may still hold its translations.
            crate::tlb::release_after_flush(Box::new(retired));
        } else {
            // Every CPU that had it has loaded another CR3 since, which
            // dropped its translations; so the tables can go now.
            drop(retired);
        }
    }
}

/// The space each CPU has loaded (`None`: the kernel's own).
static LOADED: SetupCell<[Option<Arc<Root>>; MAX_CPUS]> =
    SetupCell::new([const { None }; MAX_CPUS]);

/// Loads `root` (or the kernel's space) on this CPU and keeps the previous
/// one alive until the load is done.
fn load(root: Option<Arc<Root>>) {
    let enabled = crate::arch::interrupts_enabled();
    crate::arch::cli();
    let i = crate::gdt::cpu_index();
    // SAFETY: entry `i` belongs to this CPU and is only touched here, with
    // interrupts masked, so no other reference to it is live.
    let loaded = unsafe { &mut (*LOADED.get())[i] };
    let same = match (&*loaded, &root) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    // Already loaded: nothing to switch (the `Arc` passed in drops).
    if !same {
        match &root {
            Some(r) => crate::tlb::load_space(r.pml4(), r.pcid),
            None => crate::tlb::load_space(AddressSpace::kernel().root(), Some(0)),
        }
        let previous = core::mem::replace(loaded, root);
        drop(previous);
    }
    if enabled {
        // SAFETY: interrupts were enabled on entry; this restores that.
        unsafe { crate::arch::sti() };
    }
}

/// Loads the kernel's own address space (no user half) on this CPU.
pub fn activate_kernel() {
    load(None);
}

/// A user process's address space.
pub struct UserSpace {
    root: Arc<Root>,
}

impl core::fmt::Debug for UserSpace {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "UserSpace({:#x})", self.root.pml4())
    }
}

impl UserSpace {
    /// A new space containing only the shared kernel half.
    pub fn new() -> Result<Self, MapError> {
        Ok(Self {
            root: Arc::new(Root {
                space: core::cell::UnsafeCell::new(AddressSpace::new_user()?),
                pages: core::cell::UnsafeCell::new(BTreeMap::new()),
                pcid: take_pcid(),
            }),
        })
    }

    fn space_mut(&mut self) -> &mut AddressSpace {
        // SAFETY: `&mut self` is the only way to reach the cell mutably, and
        // CPUs holding the root only read the PML4 address.
        unsafe { &mut *self.root.space.get() }
    }

    fn space(&self) -> &AddressSpace {
        // SAFETY: shared access; writers need `&mut self`.
        unsafe { &*self.root.space.get() }
    }

    fn pages_mut(&mut self) -> &mut BTreeMap<u64, Arc<UserPage>> {
        // SAFETY: as in `space_mut`.
        unsafe { &mut *self.root.pages.get() }
    }

    /// Maps `page` at `virt` with `perms`.
    pub fn map(&mut self, virt: u64, page: Arc<UserPage>, perms: Perms) -> Result<(), MapError> {
        if perms.write && perms.exec || page.device && perms.exec {
            return Err(MapError::BadAddress);
        }
        if !virt.is_multiple_of(FRAME_SIZE) || virt == 0 || user_range(virt, FRAME_SIZE).is_none() {
            return Err(MapError::BadAddress);
        }
        if self.pages_mut().contains_key(&virt) {
            return Err(MapError::AlreadyMapped);
        }
        // Device registers: uncached (PAT entry 3), as in the kernel's
        // window (invariant 16).
        let cache = if page.device {
            flags::NO_CACHE | flags::WRITE_THROUGH
        } else {
            0
        };
        self.space_mut()
            .map_4k(virt, page.phys, perms.bits() | cache)?;
        self.pages_mut().insert(virt, page);
        Ok(())
    }

    /// Whether a page is mapped at `virt` (page aligned).
    pub fn is_mapped(&self, virt: u64) -> bool {
        // SAFETY: shared read; writers need `&mut self`.
        unsafe { (*self.root.pages.get()).contains_key(&virt) }
    }

    /// Unmaps every page in `[start, start + len)`. The pages stay allocated
    /// until every CPU has flushed its TLB. Returns the flush generation to
    /// [`crate::tlb::wait`] for before telling user code the range is gone.
    pub fn unmap(&mut self, start: u64, len: u64) -> u64 {
        let end = start.saturating_add(len);
        let virts: Vec<u64> = self
            .pages_mut()
            .range(start..end)
            .map(|(&v, _)| v)
            .collect();
        if virts.is_empty() {
            return crate::tlb::generation();
        }
        let mut released = Vec::with_capacity(virts.len());
        for v in virts {
            self.space_mut().unmap_4k(v);
            if let Some(p) = self.pages_mut().remove(&v) {
                released.push(p);
            }
        }
        crate::tlb::release_after_flush(Box::new(released))
    }

    /// Changes the permissions of every mapped page in `[start, start + len)`.
    /// Returns a TLB flush generation to [`crate::tlb::wait`] for before
    /// relying on the new permissions, or an error for W+X.
    pub fn protect(&mut self, start: u64, len: u64, perms: Perms) -> Result<u64, MapError> {
        if perms.write && perms.exec {
            return Err(MapError::BadAddress);
        }
        let end = start.saturating_add(len);
        let mut device = false;
        let virts: Vec<u64> = self
            .pages_mut()
            .range(start..end)
            .inspect(|(_, p)| device |= p.device)
            .map(|(&v, _)| v)
            .collect();
        if device && perms.exec {
            return Err(MapError::BadAddress);
        }
        for v in virts {
            self.space_mut().protect_4k(v, perms.bits());
        }
        Ok(crate::tlb::request())
    }

    /// Makes this the active address space on this CPU.
    pub fn activate(&self) {
        load(Some(self.root.clone()));
    }

    fn is_active(&self) -> bool {
        crate::arch::read_cr3() & 0x000F_FFFF_FFFF_F000 == self.root.pml4()
    }

    /// Checks that every page of `[addr, addr + len)` is mapped
    /// user-accessible (and writable if `write`) in this space.
    fn check(&self, addr: u64, len: usize, write: bool) -> Result<(), BadAddress> {
        let end = user_range(addr, len as u64).ok_or(BadAddress)?;
        let mut page = addr & !0xFFF;
        while page < end {
            let (_, bits) = self.space().translate(page).ok_or(BadAddress)?;
            if bits & flags::USER == 0 || (write && bits & flags::WRITABLE == 0) {
                return Err(BadAddress);
            }
            page += 4096;
        }
        Ok(())
    }

    /// Copies `buf.len()` bytes from user address `addr`. The space must be
    /// the active one on this CPU.
    pub fn read(&self, addr: u64, buf: &mut [u8]) -> Result<(), BadAddress> {
        if !self.is_active() {
            return Err(BadAddress);
        }
        self.check(addr, buf.len(), false)?;
        with_user_access(|| {
            let src = addr as *const u8;
            // SAFETY: `check` verified the whole range is mapped and
            // user-readable in this space, which is active on this CPU;
            // mappings change only through `&mut self`, so the range stays
            // mapped during the copy. User memory is untyped (invariant 5),
            // so copying its bytes is always sound.
            unsafe { core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), buf.len()) };
        });
        Ok(())
    }

    /// Copies `data` to user address `addr`. The space must be active.
    pub fn write(&self, addr: u64, data: &[u8]) -> Result<(), BadAddress> {
        if !self.is_active() {
            return Err(BadAddress);
        }
        self.check(addr, data.len(), true)?;
        with_user_access(|| {
            let dst = addr as *mut u8;
            // SAFETY: as in `read`, and `check` also verified the range is
            // writable.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
        });
        Ok(())
    }
}

/// Drops to user mode at `entry` with stack pointer `stack_top` and `rdi` =
/// `arg`, interrupts enabled, in the address space already active on this
/// CPU. Used by a thread's first entry to user mode; its kernel stack is
/// reused from the top on the next system call or interrupt.
pub fn enter(entry: u64, stack_top: u64, arg: u64) -> ! {
    // SAFETY: the iretq frame drops to CPL 3 with user selectors, so user code
    // can only touch user pages; registers other than `rdi` are cleared so no
    // kernel values leak.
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
