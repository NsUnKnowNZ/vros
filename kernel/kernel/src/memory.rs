//! Memory objects and process address spaces (ARCHITECTURE.md §4.3–§4.4).
//!
//! A memory object (MO) is a resizable run of demand-zero pages. Its whole
//! size is committed to an account when it is created or grown, so a page
//! fault inside a mapping never fails for lack of memory: the limit is
//! enforced up front, where the caller can handle the error. Mappings
//! (areas) place a range of an MO into a process's address space with some
//! permissions; pages enter the page tables on first touch.

use crate::account::Account;
use crate::pci::MmioRegion;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use vros_abi::Error;
use vros_keel::frames::FRAME_SIZE;
use vros_keel::sync::SpinLock;
use vros_keel::user::{Perms, UserPage, UserSpace};

const PAGE: u64 = FRAME_SIZE;
/// Largest memory object (and mapping): 64 GiB.
pub const MAX_SIZE: u64 = 64 << 30;
/// Where `vm_map` places mappings without a fixed address.
const MAP_BASE: u64 = 0x0000_1000_0000_0000;
const MAP_END: u64 = 0x0000_7000_0000_0000;
/// Span of `vm_map`'s random starting point.
const MAP_SLIDE: u64 = 32 << 40;
/// End of the part of the user half fixed mappings may use.
const USER_END: u64 = 0x0000_7FFF_FFFF_F000;

struct MoState {
    size: u64,
    pages: BTreeMap<u64, Arc<UserPage>>,
    mappings: usize,
    /// A DMA buffer: every page exists and the size is fixed.
    pinned: bool,
}

/// A memory object.
pub struct MemoryObject {
    state: SpinLock<MoState>,
    /// Account its size is committed to.
    pub account: Arc<Account>,
    /// The making process's memory count, kept equal to its share.
    creator: Option<Arc<AtomicU64>>,
}

fn round_up(n: u64) -> Option<u64> {
    n.checked_next_multiple_of(PAGE)
}

impl MemoryObject {
    /// A demand-zero object of `size` bytes (rounded up to whole pages),
    /// committed to `account`.
    pub fn new(account: Arc<Account>, size: u64) -> Result<Arc<Self>, Error> {
        Self::made_by(account, size, None)
    }

    /// As [`new`](Self::new), also counted in `creator` (a process's
    /// memory count) while it exists.
    pub fn made_by(
        account: Arc<Account>,
        size: u64,
        creator: Option<Arc<AtomicU64>>,
    ) -> Result<Arc<Self>, Error> {
        let size = round_up(size)
            .filter(|&s| s <= MAX_SIZE)
            .ok_or(Error::InvalidArgument)?;
        account.commit(size)?;
        if let Some(c) = &creator {
            c.fetch_add(size, Ordering::Relaxed);
        }
        Ok(Arc::new(Self {
            state: SpinLock::new(MoState {
                size,
                pages: BTreeMap::new(),
                mappings: 0,
                pinned: false,
            }),
            account,
            creator,
        }))
    }

    /// Size in bytes.
    pub fn size(&self) -> u64 {
        self.state.lock().size
    }

    /// Changes the size. Growing commits the difference; shrinking is
    /// refused while the object is mapped (M2), and frees the pages beyond
    /// the new end.
    pub fn resize(&self, new: u64) -> Result<(), Error> {
        let new = round_up(new)
            .filter(|&s| s <= MAX_SIZE)
            .ok_or(Error::InvalidArgument)?;
        let dropped = {
            let mut s = self.state.lock();
            if s.pinned && new != s.size {
                return Err(Error::InvalidArgument);
            }
            if new > s.size {
                self.account.commit(new - s.size)?;
                if let Some(c) = &self.creator {
                    c.fetch_add(new - s.size, Ordering::Relaxed);
                }
                s.size = new;
                Vec::new()
            } else if new < s.size {
                if s.mappings != 0 {
                    return Err(Error::InvalidArgument);
                }
                let gone = s.pages.split_off(&(new / PAGE));
                self.account.uncommit(s.size - new);
                if let Some(c) = &self.creator {
                    c.fetch_sub(s.size - new, Ordering::Relaxed);
                }
                s.size = new;
                gone.into_values().collect()
            } else {
                Vec::new()
            }
        };
        drop(dropped);
        Ok(())
    }

    /// Creates every page and fixes the size (a DMA buffer); returns the
    /// pages in order.
    pub fn pin(&self) -> Result<Vec<Arc<UserPage>>, Error> {
        let count = self.size() / PAGE;
        let pages = (0..count)
            .map(|i| self.page(i))
            .collect::<Result<Vec<_>, Error>>()?;
        self.state.lock().pinned = true;
        Ok(pages)
    }

    /// The page at `index`, created (zeroed) on first use.
    fn page(&self, index: u64) -> Result<Arc<UserPage>, Error> {
        let mut s = self.state.lock();
        if index >= s.size / PAGE {
            return Err(Error::InvalidArgument);
        }
        if let Some(p) = s.pages.get(&index) {
            return Ok(p.clone());
        }
        // Committed already, so this only fails if the system limit was set
        // above the memory actually free.
        let p = UserPage::new().ok_or(Error::OutOfMemory)?;
        s.pages.insert(index, p.clone());
        Ok(p)
    }

    fn check_range(&self, offset: u64, len: usize) -> Result<(), Error> {
        let end = offset
            .checked_add(len as u64)
            .ok_or(Error::InvalidArgument)?;
        (end <= self.size())
            .then_some(())
            .ok_or(Error::InvalidArgument)
    }

    /// Copies bytes out of the object (never-touched pages read as zeros).
    pub fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.check_range(offset, buf.len())?;
        let mut done = 0;
        while done < buf.len() {
            let at = offset + done as u64;
            let in_page = (at % PAGE) as usize;
            let n = (PAGE as usize - in_page).min(buf.len() - done);
            let page = self.state.lock().pages.get(&(at / PAGE)).cloned();
            match page {
                Some(p) => {
                    p.read(in_page, &mut buf[done..done + n]);
                }
                None => buf[done..done + n].fill(0),
            }
            done += n;
        }
        Ok(())
    }

    /// Copies bytes into the object.
    pub fn write(&self, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.check_range(offset, data.len())?;
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let in_page = (at % PAGE) as usize;
            let n = (PAGE as usize - in_page).min(data.len() - done);
            self.page(at / PAGE)?.write(in_page, &data[done..done + n]);
            done += n;
        }
        Ok(())
    }
}

impl Drop for MemoryObject {
    fn drop(&mut self) {
        let size = self.state.get_mut().size;
        self.account.uncommit(size);
        if let Some(c) = &self.creator {
            c.fetch_sub(size, Ordering::Relaxed);
        }
    }
}

/// What a mapping shows.
enum Backing {
    /// Part of a memory object.
    Memory(Arc<MemoryObject>),
    /// Device registers (`mmio_map`).
    Device(Arc<MmioRegion>),
}

/// One mapping of part of a memory object or of device registers.
struct Area {
    start: u64,
    len: u64,
    backing: Backing,
    offset: u64,
    perms: Perms,
    /// Most permissive `perms` the mapping may be changed to (from the
    /// rights of the handle it was mapped through).
    max: Perms,
}

impl Area {
    fn end(&self) -> u64 {
        self.start + self.len
    }

    /// Page `index` of what the area shows.
    fn page(&self, index: u64) -> Result<Arc<UserPage>, Error> {
        match &self.backing {
            Backing::Memory(mo) => mo.page(index),
            Backing::Device(region) => {
                if !region.page_allowed(index) {
                    return Err(Error::AccessDenied);
                }
                UserPage::device(&region.range, index).ok_or(Error::BadAddress)
            }
        }
    }

    /// Forgets the mapping in the memory object's count.
    fn release(&self) {
        if let Backing::Memory(mo) = &self.backing {
            mo.state.lock().mappings -= 1;
        }
    }
}

/// A process's address space: page tables plus the mappings behind them.
pub struct Vm {
    space: UserSpace,
    areas: Vec<Area>,
    /// Where `vm_map` starts looking for room: a random page in the first
    /// 32 TiB of the mapping range (ARCHITECTURE.md §4.2).
    map_start: u64,
}

impl Vm {
    /// An empty address space.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            space: UserSpace::new().map_err(|_| Error::OutOfMemory)?,
            areas: Vec::new(),
            map_start: MAP_BASE + crate::random::below(MAP_SLIDE / PAGE) * PAGE,
        })
    }

    /// Makes this the active address space on this CPU.
    pub fn activate(&self) {
        self.space.activate();
    }

    fn overlaps(&self, start: u64, len: u64) -> bool {
        self.areas
            .iter()
            .any(|a| start < a.end() && a.start < start + len)
    }

    /// Room for `len` bytes: first-fit from the random start, then from the
    /// bottom of the range.
    fn find_free(&self, len: u64) -> Option<u64> {
        self.find_free_in(self.map_start, MAP_END, len)
            .or_else(|| self.find_free_in(MAP_BASE, MAP_END, len))
    }

    /// Lowest free range of `len` bytes in `from..to` with an unmapped
    /// guard page on each side, so that running off either end of a mapping
    /// (a thread overflowing its stack, say) faults instead of reaching the
    /// next one.
    fn find_free_in(&self, from: u64, to: u64, len: u64) -> Option<u64> {
        let mut at = from;
        for a in self.areas.iter().filter(|a| a.end() + PAGE > from) {
            if a.start >= at + len + PAGE {
                break;
            }
            at = at.max(a.end().next_multiple_of(PAGE) + PAGE);
        }
        (at + len <= to).then_some(at)
    }

    /// Maps `len` bytes of `mo` from `offset` at `at` (or wherever there is
    /// room). Returns the address.
    pub fn map(
        &mut self,
        mo: Arc<MemoryObject>,
        offset: u64,
        len: u64,
        perms: Perms,
        max: Perms,
        at: Option<u64>,
    ) -> Result<u64, Error> {
        let size = mo.size();
        self.map_backing(Backing::Memory(mo), size, offset, len, perms, max, at)
    }

    /// Maps all of a device register range (never executable). Returns the
    /// address.
    pub fn map_device(
        &mut self,
        region: Arc<MmioRegion>,
        perms: Perms,
        max: Perms,
    ) -> Result<u64, Error> {
        if perms.exec || max.exec {
            return Err(Error::InvalidArgument);
        }
        let len = region.range.len();
        self.map_backing(Backing::Device(region), len, 0, len, perms, max, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn map_backing(
        &mut self,
        backing: Backing,
        size: u64,
        offset: u64,
        len: u64,
        perms: Perms,
        max: Perms,
        at: Option<u64>,
    ) -> Result<u64, Error> {
        if len == 0
            || !offset.is_multiple_of(PAGE)
            || (perms.write && perms.exec)
            || (perms.write && !max.write)
            || (perms.exec && !max.exec)
        {
            return Err(Error::InvalidArgument);
        }
        let len = round_up(len).ok_or(Error::InvalidArgument)?;
        let end = offset.checked_add(len).ok_or(Error::InvalidArgument)?;
        if end > size {
            return Err(Error::InvalidArgument);
        }
        let start = match at {
            Some(a) => {
                if !a.is_multiple_of(PAGE)
                    || a == 0
                    || a.checked_add(len).is_none_or(|e| e > USER_END)
                {
                    return Err(Error::InvalidArgument);
                }
                if self.overlaps(a, len) {
                    return Err(Error::InvalidArgument);
                }
                a
            }
            None => self.find_free(len).ok_or(Error::OutOfMemory)?,
        };
        if let Backing::Memory(mo) = &backing {
            mo.state.lock().mappings += 1;
        }
        let i = self.areas.partition_point(|a| a.start < start);
        self.areas.insert(
            i,
            Area {
                start,
                len,
                backing,
                offset,
                perms,
                max,
            },
        );
        Ok(start)
    }

    fn area_exact(&self, start: u64, len: u64) -> Result<usize, Error> {
        let len = round_up(len).ok_or(Error::InvalidArgument)?;
        self.areas
            .iter()
            .position(|a| a.start == start && a.len == len)
            .ok_or(Error::NotFound)
    }

    /// Removes the mapping that starts at `start` and is `len` long (whole
    /// mappings only in M2).
    /// Returns the TLB flush generation to wait for.
    pub fn unmap(&mut self, start: u64, len: u64) -> Result<u64, Error> {
        let i = self.area_exact(start, len)?;
        let area = self.areas.remove(i);
        let generation = self.space.unmap(area.start, area.len);
        area.release();
        Ok(generation)
    }

    /// Changes the permissions of a whole mapping; returns the TLB flush
    /// generation to wait for.
    pub fn protect(&mut self, start: u64, len: u64, perms: Perms) -> Result<u64, Error> {
        let i = self.area_exact(start, len)?;
        let a = &mut self.areas[i];
        if (perms.write && !a.max.write)
            || (perms.exec && !a.max.exec)
            || (perms.write && perms.exec)
        {
            return Err(Error::AccessDenied);
        }
        a.perms = perms;
        let (s, l) = (a.start, a.len);
        self.space
            .protect(s, l, perms)
            .map_err(|_| Error::InvalidArgument)
    }

    /// Brings in the page containing `addr` for an access (`write`, `exec`)
    /// that faulted because it was not present. Returns whether the access
    /// is allowed (and now possible).
    pub fn fault(&mut self, addr: u64, write: bool, exec: bool) -> bool {
        let page_addr = addr & !(PAGE - 1);
        let Some(a) = self
            .areas
            .iter()
            .find(|a| a.start <= addr && addr < a.end())
        else {
            return false;
        };
        if (write && !a.perms.write) || (exec && !a.perms.exec) {
            return false;
        }
        if self.space.is_mapped(page_addr) {
            // Another thread of the process faulted on the same page on
            // another CPU and brought it in first (this fault was taken
            // before that, the check above says the access is allowed):
            // retry the access.
            return true;
        }
        let index = (a.offset + (page_addr - a.start)) / PAGE;
        let perms = a.perms;
        let Ok(page) = a.page(index) else {
            return false;
        };
        self.space.map(page_addr, page, perms).is_ok()
    }

    /// Makes `[addr, addr + len)` present for a kernel copy (`write`: the
    /// kernel will write it).
    fn ensure(&mut self, addr: u64, len: usize, write: bool) -> Result<(), Error> {
        if len == 0 {
            return Ok(());
        }
        let end = addr.checked_add(len as u64).ok_or(Error::BadAddress)?;
        let mut page = addr & !(PAGE - 1);
        while page < end {
            if !self.space.is_mapped(page) && !self.fault(page, write, false) {
                return Err(Error::BadAddress);
            }
            page += PAGE;
        }
        Ok(())
    }

    /// Copies from user memory (this space must be active on this CPU).
    pub fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), Error> {
        if buf.is_empty() {
            return Ok(()); // nothing to copy, whatever the address
        }
        // Usually every page is present: copy at once, and fault pages in
        // only if that fails (one page-table walk instead of two).
        if self.space.read(addr, buf).is_ok() {
            return Ok(());
        }
        self.ensure(addr, buf.len(), false)?;
        self.space.read(addr, buf).map_err(|_| Error::BadAddress)
    }

    /// Copies to user memory (this space must be active on this CPU).
    pub fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(()); // nothing to copy, whatever the address
        }
        if self.space.write(addr, data).is_ok() {
            return Ok(());
        }
        self.ensure(addr, data.len(), true)?;
        self.space.write(addr, data).map_err(|_| Error::BadAddress)
    }

    /// The memory object and offset behind user address `addr` (futexes
    /// are named by these, so they work across processes sharing memory).
    pub fn futex_key(&self, addr: u64) -> Result<(usize, u64), Error> {
        let a = self
            .areas
            .iter()
            .find(|a| a.start <= addr && addr < a.end())
            .ok_or(Error::BadAddress)?;
        let Backing::Memory(mo) = &a.backing else {
            return Err(Error::InvalidArgument);
        };
        Ok((Arc::as_ptr(mo) as usize, a.offset + (addr - a.start)))
    }

    /// Removes every mapping (process exit).
    pub fn clear(&mut self) {
        for a in self.areas.drain(..) {
            let _ = self.space.unmap(a.start, a.len);
            a.release();
        }
    }
}
