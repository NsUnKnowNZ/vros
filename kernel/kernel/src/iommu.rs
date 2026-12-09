//! The IOMMU: Intel VT-d (ARCHITECTURE.md §3.3).
//!
//! Once `init` has run, every device's DMA is translated: a function with
//! no context entry is blocked, and an attached function reaches only the
//! pages of its `IommuDomain`, which holds the driver's `DmaBuffer`s.
//! Interrupt remapping is on too, and compatibility-format interrupts are
//! blocked, so a device cannot raise a vector it was not given: `irq` asks
//! this module for a remapping entry per interrupt. Invalidations go
//! through the queued invalidation interface, and every change is waited
//! for before the tables it unlinks are freed (SAFETY.md invariant 17).
//!
//! Blocked DMA is reported by the fault event interrupt: each fault is
//! logged with the function, the address, and the pid of the process that
//! last made a buffer in the function's domain (its driver).

use crate::kprintln;
use crate::memory::MemoryObject;
use crate::pci::PciDevice;
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use vros_abi::Error;
use vros_acpi::{Dmar, find_table};
use vros_bootinfo::BootInfo;
use vros_keel::hwtable::HwTable;
use vros_keel::mmio::{self, Mmio};
use vros_keel::sync::SpinLock;
use vros_keel::user::UserPage;

// Register offsets.
const CAP: u64 = 0x08;
const ECAP: u64 = 0x10;
const GCMD: u64 = 0x18;
const GSTS: u64 = 0x1C;
const RTADDR: u64 = 0x20;
const FSTS: u64 = 0x34;
const FECTL: u64 = 0x38;
const FEDATA: u64 = 0x3C;
const FEADDR: u64 = 0x40;
const FEUADDR: u64 = 0x44;
const IQT: u64 = 0x88;
const IQA: u64 = 0x90;
const IRTA: u64 = 0xB8;

// Global command / status bits.
const TE: u32 = 1 << 31;
const SRTP: u32 = 1 << 30;
const QIE: u32 = 1 << 26;
const IRE: u32 = 1 << 25;
const SIRTP: u32 = 1 << 24;
/// Status bits that are not one-shot, carried into every command write.
const PERSISTENT: u32 = 0x96FF_FFFF;

/// Remapping table entries (one 4 KiB page of 16-byte entries).
const IRT_ENTRIES: usize = 256;
/// Invalidation queue slots (one 4 KiB page of 16-byte descriptors).
const QUEUE_SLOTS: usize = 256;
/// Where device addresses for DMA buffers start; 0 stays unmapped.
const IOVA_START: u64 = 1 << 20;

/// The remapping hardware unit.
struct Unit {
    regs: Mmio,
    /// Page-walk coherent: no cache flushes needed after table writes.
    coherent: bool,
    /// Second-level paging levels (3: 39-bit, 4: 48-bit addresses).
    levels: u32,
    /// Context entry address width code for `levels`.
    aw: u64,
    /// Highest device address + 1.
    iova_end: u64,
    domains: u32,
    root: HwTable,
    contexts: BTreeMap<u8, HwTable>,
    queue: HwTable,
    tail: usize,
    status: HwTable,
    sequence: u32,
    irt: Option<HwTable>,
    irte_used: [bool; IRT_ENTRIES],
    /// Fault recording registers: offset and count.
    faults: (u64, u64),
    /// Context entries in use: function (bus << 8 | devfn) to domain.
    attached: BTreeMap<u16, (u16, Weak<IommuDomain>, Weak<PciDevice>)>,
    next_domain: u16,
    free_domains: Vec<u16>,
}

static UNIT: SpinLock<Option<Unit>> = SpinLock::new(None);
/// Set once [`init`] has run (VT-d on, or found missing or broken).
static READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Starts [`init`] on a kernel thread of its own, so the kernel does not
/// wait for it before `init` (turning translation and remapping on takes
/// QEMU some 28 ms of VM exits under nested KVM). Nothing before the first
/// driver needs it; the system calls that do wait for it
/// ([`wait_ready`]). Runs it here if no thread can be made.
pub fn start(info: &'static BootInfo) {
    // Off the boot CPU when there is another (kernel threads are not
    // preempted, so sharing it would hold the boot up all the same).
    let others = crate::sched::online_mask() & !(1 << vros_keel::cpu::index());
    let spawned =
        crate::sched::spawn_kernel_on("iommu", (others != 0).then_some(others), move || {
            init(info);
            READY.store(true, core::sync::atomic::Ordering::Release);
        });
    if spawned.is_err() {
        init(info);
        READY.store(true, core::sync::atomic::Ordering::Release);
    }
}

/// Waits (sleeping, 1 ms at a time) until [`init`] has run. For system
/// calls that bind interrupts or make DMA domains; call with no lock held.
pub fn wait_ready() {
    while !READY.load(core::sync::atomic::Ordering::Acquire) {
        crate::sched::sleep_until(vros_keel::clock::raw_tsc() + crate::sched::ns_to_tsc(1_000_000));
    }
}

impl Unit {
    fn read32(&self, at: u64) -> u32 {
        self.regs.read::<u32>(at).unwrap_or(0)
    }

    fn read64(&self, at: u64) -> u64 {
        self.regs.read::<u64>(at).unwrap_or(0)
    }

    /// Sets a global command bit and waits for its status.
    fn command(&self, bit: u32) -> bool {
        let status = self.read32(GSTS) & PERSISTENT;
        self.regs.write::<u32>(GCMD, status | bit);
        spin_until(|| self.read32(GSTS) & bit != 0)
    }

    fn table_write(&self, table: &HwTable, index: usize, value: u64) {
        table.write(index, value);
        if !self.coherent {
            table.flush(index);
        }
    }

    /// Queues descriptors and a wait descriptor, and waits for it.
    fn invalidate(&mut self, descriptors: &[[u64; 2]]) -> bool {
        self.sequence = self.sequence.wrapping_add(1);
        let wait = [
            5 | (1 << 5) | (u64::from(self.sequence) << 32),
            self.status.phys(),
        ];
        for d in descriptors.iter().chain([&wait]) {
            self.queue.write(2 * self.tail, d[0]);
            self.queue.write(2 * self.tail + 1, d[1]);
            if !self.coherent {
                self.queue.flush(2 * self.tail);
            }
            self.tail = (self.tail + 1) % QUEUE_SLOTS;
        }
        self.regs.write::<u64>(IQT, (self.tail as u64) << 4);
        let done = spin_until(|| self.status.read(0) as u32 == self.sequence);
        if !done {
            kprintln!(
                "kernel: iommu: invalidation timed out (fault status {:#x})",
                self.read32(FSTS)
            );
        }
        done
    }

    /// Context-cache and IOTLB, both global.
    fn invalidate_translations(&mut self) -> bool {
        self.invalidate(&[[1 | (1 << 4), 0], [2 | (1 << 4) | (1 << 7) | (1 << 6), 0]])
    }

    fn context_table(&mut self, bus: u8) -> Result<&HwTable, Error> {
        if let alloc::collections::btree_map::Entry::Vacant(slot) = self.contexts.entry(bus) {
            let table = HwTable::new().ok_or(Error::OutOfMemory)?;
            let entry = table.phys() | 1;
            slot.insert(table);
            self.root.write(2 * usize::from(bus), entry);
            if !self.coherent {
                self.root.flush(2 * usize::from(bus));
            }
        }
        self.contexts.get(&bus).ok_or(Error::OutOfMemory)
    }

    /// Points function `sid` at a domain (or clears its entry).
    fn set_context(&mut self, sid: u16, domain: Option<(u16, u64)>) -> Result<(), Error> {
        let (bus, devfn) = ((sid >> 8) as u8, usize::from(sid & 0xFF));
        let aw = self.aw;
        let coherent = self.coherent;
        let table = self.context_table(bus)?;
        let put = |i: usize, v: u64| {
            table.write(i, v);
            if !coherent {
                table.flush(i);
            }
        };
        // Present bit last when setting, first when clearing.
        put(2 * devfn, 0);
        if let Some((did, root)) = domain {
            put(2 * devfn + 1, aw | (u64::from(did) << 8));
            put(2 * devfn, root | 1);
        } else {
            put(2 * devfn + 1, 0);
        }
        Ok(())
    }
}

/// Spins until `done`, for at most about 100 ms.
fn spin_until(mut done: impl FnMut() -> bool) -> bool {
    let end = vros_keel::clock::raw_tsc() + crate::sched::ns_to_tsc(100_000_000);
    while vros_keel::clock::raw_tsc() < end {
        if done() {
            return true;
        }
        core::hint::spin_loop();
    }
    done()
}

/// Turns on DMA translation (everything blocked) and interrupt remapping
/// on the first remapping unit the DMAR lists. Logs why if it cannot.
fn init(info: &BootInfo) {
    let read = |phys: u64, len: usize| vros_keel::smp::firmware_bytes(info, phys, len);
    let Ok(dmar) = find_table(&read, info.rsdp, b"DMAR").and_then(Dmar::new) else {
        kprintln!("kernel: iommu: none; bus-mastering drivers will be refused");
        return;
    };
    if dmar.units().count() != 1 {
        kprintln!(
            "kernel: iommu: {} remapping units; only one is supported so far",
            dmar.units().count()
        );
        return;
    }
    let Some(base) = dmar.units().next().map(|u| u.base) else {
        return;
    };
    match start_unit(info, base) {
        Ok(unit) => {
            kprintln!(
                "kernel: iommu: VT-d on at {base:#x}: DMA translation ({}-level, {} domains), interrupt remapping {}",
                unit.levels,
                unit.domains,
                if unit.irt.is_some() { "on" } else { "off" }
            );
            *UNIT.lock() = Some(unit);
        }
        Err(why) => kprintln!("kernel: iommu: cannot start VT-d at {base:#x}: {why}"),
    }
}

fn start_unit(info: &BootInfo, base: u64) -> Result<Unit, &'static str> {
    let regs = mmio::map(info, base, 4096).map_err(|_| "cannot map its registers")?;
    let cap = regs.read::<u64>(CAP).unwrap_or(0);
    let ecap = regs.read::<u64>(ECAP).unwrap_or(0);
    if ecap & (1 << 1) == 0 {
        return Err("no queued invalidation");
    }
    let sagaw = (cap >> 8) & 0x1F;
    let (levels, aw, iova_end) = if sagaw & 0b100 != 0 {
        (4, 2, 1 << 48)
    } else if sagaw & 0b010 != 0 {
        (3, 1, 1 << 39)
    } else {
        return Err("no 39- or 48-bit second-level paging");
    };
    let table = || HwTable::new().ok_or("out of memory");
    let mut unit = Unit {
        regs,
        coherent: ecap & 1 != 0,
        levels,
        aw,
        iova_end,
        domains: 1 << (4 + 2 * (cap & 7)),
        root: table()?,
        contexts: BTreeMap::new(),
        queue: table()?,
        tail: 0,
        status: table()?,
        sequence: 0,
        irt: None,
        irte_used: [false; IRT_ENTRIES],
        faults: (((cap >> 24) & 0x3FF) * 16, ((cap >> 40) & 0xFF) + 1),
        attached: BTreeMap::new(),
        next_domain: 1,
        free_domains: Vec::new(),
    };
    if unit.read32(GSTS) & TE != 0 {
        return Err("firmware left translation on");
    }
    // Queued invalidation first: interrupt remapping needs it.
    unit.regs.write::<u64>(IQT, 0);
    unit.regs.write::<u64>(IQA, unit.queue.phys());
    if !unit.command(QIE) {
        return Err("queued invalidation did not start");
    }
    unit.regs.write::<u64>(RTADDR, unit.root.phys());
    if !unit.command(SRTP) {
        return Err("root table not taken");
    }
    if !unit.invalidate_translations() {
        return Err("invalidation failed");
    }
    // Fault events go to the boot CPU's fault vector.
    if let Some(vector) = crate::irq::kernel_vector(on_fault) {
        unit.regs.write::<u32>(FEDATA, u32::from(vector));
        unit.regs
            .write::<u32>(FEADDR, 0xFEE0_0000 | (crate::irq::target() << 12));
        unit.regs.write::<u32>(FEUADDR, 0);
        unit.regs.write::<u32>(FECTL, 0);
    }
    if !unit.command(TE) {
        return Err("translation did not turn on");
    }
    if ecap & (1 << 3) != 0 {
        let irt = table()?;
        // 256 entries (size field 7), xAPIC destinations.
        unit.regs.write::<u64>(IRTA, irt.phys() | 7);
        unit.irt = Some(irt);
        let ok = unit.command(SIRTP) && unit.invalidate(&[[4, 0]]) && unit.command(IRE);
        if !ok {
            return Err("interrupt remapping did not turn on");
        }
    }
    Ok(unit)
}

/// A remapping table entry for `vector` at APIC `dest`; `sid` (the PCI
/// function's requester ID) must match when given. Returns its handle, or
/// `None` without interrupt remapping (compatibility format then).
pub fn irte_alloc(vector: u8, dest: u32, level: bool, sid: Option<u16>) -> Option<u16> {
    let mut guard = UNIT.lock();
    let unit = guard.as_mut()?;
    let coherent = unit.coherent;
    let index = unit.irte_used.iter().position(|u| !u)?;
    let irt = unit.irt.as_ref()?;
    let high = sid.map_or(0, |s| u64::from(s) | (1 << 18));
    let low = 1
        | if level { 1 << 4 } else { 0 }
        | (u64::from(vector) << 16)
        | (u64::from(dest & 0xFF) << 40);
    for (i, v) in [(2 * index + 1, high), (2 * index, low)] {
        irt.write(i, v);
        if !coherent {
            irt.flush(i);
        }
    }
    unit.irte_used[index] = true;
    unit.invalidate(&[[4, 0]]);
    Some(index as u16)
}

/// Frees a remapping table entry.
pub fn irte_free(handle: u16) {
    let mut guard = UNIT.lock();
    let Some(unit) = guard.as_mut() else {
        return;
    };
    let index = usize::from(handle);
    if let Some(irt) = unit.irt.as_ref()
        && index < IRT_ENTRIES
    {
        irt.write(2 * index, 0);
        irt.write(2 * index + 1, 0);
        if !unit.coherent {
            irt.flush(2 * index);
        }
        unit.irte_used[index] = false;
        unit.invalidate(&[[4, 0]]);
    }
}

/// A DMA address space for one driver's devices.
pub struct IommuDomain {
    id: u16,
    /// Root of the second-level page tables.
    root: u64,
    inner: SpinLock<DomainInner>,
    /// Pid of the process that last made a buffer here (its driver).
    owner: AtomicU64,
    /// Blocked DMA from functions attached here.
    pub faults: AtomicU64,
}

struct DomainInner {
    /// Page-table pages by (level << 56 | address >> (12 + 9 * level)).
    tables: BTreeMap<u64, HwTable>,
    next_iova: u64,
    /// Pages mapped for DMA, kept alive while mapped.
    pages: Vec<Arc<UserPage>>,
}

/// Makes an empty domain (all DMA blocked until buffers are made).
pub fn domain_create(owner: u64) -> Result<Arc<IommuDomain>, Error> {
    let mut guard = UNIT.lock();
    let unit = guard.as_mut().ok_or(Error::NotFound)?;
    let id = match unit.free_domains.pop() {
        Some(id) => id,
        None => {
            if u32::from(unit.next_domain) >= unit.domains.min(u32::from(u16::MAX)) {
                return Err(Error::LimitReached);
            }
            unit.next_domain += 1;
            unit.next_domain - 1
        }
    };
    let root = HwTable::new().ok_or(Error::OutOfMemory)?;
    let root_phys = root.phys();
    let mut tables = BTreeMap::new();
    tables.insert(u64::from(unit.levels) << 56, root);
    Ok(Arc::new(IommuDomain {
        id,
        root: root_phys,
        inner: SpinLock::new(DomainInner {
            tables,
            next_iova: IOVA_START,
            pages: Vec::new(),
        }),
        owner: AtomicU64::new(owner),
        faults: AtomicU64::new(0),
    }))
}

impl IommuDomain {
    /// Attaches a PCI function: its DMA now goes through this domain, and
    /// it may master the bus.
    pub fn attach(self: &Arc<Self>, device: &Arc<PciDevice>) -> Result<(), Error> {
        let sid = device.requester_id().ok_or(Error::AccessDenied)?;
        let mut guard = UNIT.lock();
        let unit = guard.as_mut().ok_or(Error::NotFound)?;
        unit.set_context(sid, Some((self.id, self.root)))?;
        unit.attached
            .insert(sid, (self.id, Arc::downgrade(self), Arc::downgrade(device)));
        unit.invalidate_translations();
        device.set_dma_allowed(true);
        Ok(())
    }

    /// Makes a DMA buffer: `mo`'s pages, all created now, mapped
    /// read-write at a fresh device address, which is returned.
    pub fn map_buffer(&self, mo: &MemoryObject, owner: u64) -> Result<u64, Error> {
        let pages = mo.pin()?;
        let mut guard = UNIT.lock();
        let unit = guard.as_mut().ok_or(Error::NotFound)?;
        let mut inner = self.inner.lock();
        let len = pages.len() as u64 * 4096;
        let iova = inner.next_iova;
        // A guard page after each buffer.
        if iova + len + 4096 > unit.iova_end {
            return Err(Error::OutOfMemory);
        }
        for (i, page) in pages.iter().enumerate() {
            map_page(unit, &mut inner, iova + i as u64 * 4096, page.phys())?;
        }
        inner.next_iova = iova + len + 4096;
        inner.pages.extend(pages);
        drop(inner);
        // Caching-mode hardware (and any emulated unit) may cache absent
        // entries, so invalidate after adding.
        unit.invalidate(&[[2 | (1 << 4) | (1 << 7) | (1 << 6), 0]]);
        self.owner.store(owner, Ordering::Relaxed);
        Ok(iova)
    }

    /// Pid of the process that last made a buffer here.
    pub fn owner(&self) -> u64 {
        self.owner.load(Ordering::Relaxed)
    }
}

/// Maps one page at `iova` in a domain's tables.
fn map_page(unit: &Unit, inner: &mut DomainInner, iova: u64, phys: u64) -> Result<(), Error> {
    let mut level = u64::from(unit.levels);
    while level > 1 {
        let key = (level << 56) | (iova >> (12 + 9 * level));
        let child_key = ((level - 1) << 56) | (iova >> (12 + 9 * (level - 1)));
        let index = ((iova >> (12 + 9 * (level - 1))) & 0x1FF) as usize;
        if let alloc::collections::btree_map::Entry::Vacant(slot) = inner.tables.entry(child_key) {
            let child = HwTable::new().ok_or(Error::OutOfMemory)?;
            let entry = child.phys() | 0b11;
            slot.insert(child);
            let table = inner.tables.get(&key).ok_or(Error::OutOfMemory)?;
            unit.table_write(table, index, entry);
        }
        level -= 1;
    }
    let key = (1 << 56) | (iova >> 21);
    let table = inner.tables.get(&key).ok_or(Error::OutOfMemory)?;
    unit.table_write(table, ((iova >> 12) & 0x1FF) as usize, phys | 0b11);
    Ok(())
}

impl Drop for IommuDomain {
    fn drop(&mut self) {
        let mut guard = UNIT.lock();
        let Some(unit) = guard.as_mut() else {
            return;
        };
        // Detach every function still pointing here, then wait for the
        // invalidation before the tables and pages go (invariant 17).
        let mine: Vec<(u16, Weak<PciDevice>)> = unit
            .attached
            .iter()
            .filter(|(_, (did, _, _))| *did == self.id)
            .map(|(&sid, (_, _, d))| (sid, d.clone()))
            .collect();
        for (sid, device) in &mine {
            unit.attached.remove(sid);
            let _ = unit.set_context(*sid, None);
            if let Some(d) = device.upgrade() {
                d.set_dma_allowed(false);
            }
        }
        if !unit.invalidate_translations() {
            // The hardware may still walk these tables: keep them forever
            // rather than free memory a device could reach.
            let inner = core::mem::replace(
                &mut *self.inner.lock(),
                DomainInner {
                    tables: BTreeMap::new(),
                    next_iova: 0,
                    pages: Vec::new(),
                },
            );
            core::mem::forget(inner);
            return;
        }
        unit.free_domains.push(self.id);
    }
}

/// The fault event handler: logs and clears every recorded fault.
fn on_fault() {
    let mut guard = UNIT.lock();
    let Some(unit) = guard.as_mut() else {
        return;
    };
    let (offset, count) = unit.faults;
    for i in 0..count {
        let at = offset + 16 * i;
        let high = unit.read64(at + 8);
        if high & (1 << 63) == 0 {
            continue;
        }
        let address = unit.read64(at) & !0xFFF;
        let sid = high as u16;
        let reason = (high >> 32) as u8;
        let read = high & (1 << 62) != 0;
        unit.regs.write::<u32>(at + 12, 1 << 31);
        let domain = unit.attached.get(&sid).and_then(|(_, d, _)| d.upgrade());
        if let Some(d) = &domain {
            d.faults.fetch_add(1, Ordering::Relaxed);
        }
        kprintln!(
            "kernel: iommu: blocked DMA {} {address:#x} by {:02x}:{:02x}.{} (reason {reason:#x}){}",
            if read { "read of" } else { "write to" },
            sid >> 8,
            (sid >> 3) & 31,
            sid & 7,
            match &domain {
                Some(d) => alloc::format!("; domain {} of pid {}", d.id, d.owner()),
                None => alloc::string::String::from("; no domain"),
            }
        );
    }
    // Clear overflow and pending status (write 1 to clear).
    let status = unit.read32(FSTS);
    unit.regs.write::<u32>(FSTS, status & 0x7F);
}
