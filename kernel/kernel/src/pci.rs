//! PCI Express configuration space (ARCHITECTURE.md §8.2).
//!
//! The kernel maps the ECAM windows the ACPI MCFG lists and enumerates
//! nothing itself: `devmgr` holds the `PciRoot` and asks for each function
//! with `pci_device_get`, which makes (or finds) its `PciDevice`. A
//! `PciDevice` reads the whole 4 KiB configuration space; writes are
//! limited to registers that cannot move the function's resources or its
//! interrupts (`vros_abi::pci` lists them), and the bus master bit is
//! cleared when the function is first handed out and stays clear until it
//! is attached to an IOMMU domain.

use crate::kprintln;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use vros_abi::{Error, pci};
use vros_acpi::{Dmar, Ecam, find_table, mcfg};
use vros_bootinfo::BootInfo;
use vros_keel::mmio::{self, DeviceRange, Mmio};
use vros_keel::port::PortRange;
use vros_keel::sync::SpinLock;

/// All of PCI Express configuration space.
pub struct PciRoot {
    windows: Vec<(Ecam, Mmio)>,
    /// Functions that have a live `PciDevice`, by address, so each function
    /// has exactly one.
    devices: SpinLock<BTreeMap<u32, Weak<PciDevice>>>,
}

/// One PCI function's configuration space.
pub struct PciDevice {
    /// Its `vros_abi::pci::address`.
    address: u32,
    config: Mmio,
    /// Type 1 header (a bridge): no writes at all.
    bridge: bool,
    /// The MSI and MSI-X capabilities and the PCI Express device control
    /// register (its function level reset bit), as byte ranges: the
    /// kernel's.
    kernel_ranges: [(u16, u16); 3],
    /// Offset of the PCI Express capability, if any.
    pcie: Option<u64>,
    /// May set the bus master bit (attached to an IOMMU domain).
    dma_allowed: AtomicBool,
    /// Its base address registers, sized when the object was made.
    bars: [Option<Bar>; 6],
    /// Its MSI-X capability, if any.
    msix: Option<Msix>,
    /// MSI-X state: the mapped table once enabled, and bound entries.
    msix_state: SpinLock<MsixState>,
}

/// Where a function's MSI-X capability, table and pending bit array are.
#[derive(Clone, Copy, Debug)]
struct Msix {
    /// Offset of the capability in configuration space.
    cap: u64,
    /// Table entries.
    entries: u16,
    /// (BAR, offset) of the table.
    table: (u8, u64),
    /// (BAR, offset) of the pending bit array.
    pba: (u8, u64),
}

impl Msix {
    /// Page-aligned byte ranges of BAR `bar` holding the table or the
    /// pending bits: the kernel's, so never mapped for drivers.
    fn holes(&self, bar: u8) -> [(u64, u64); 2] {
        let page = |(b, offset): (u8, u64), len: u64| {
            if b == bar {
                (offset & !0xFFF, (offset + len).next_multiple_of(4096))
            } else {
                (0, 0)
            }
        };
        let entries = u64::from(self.entries);
        [
            page(self.table, entries * 16),
            page(self.pba, entries.div_ceil(64) * 8),
        ]
    }
}

#[derive(Default)]
struct MsixState {
    table: Option<Mmio>,
    bound: BTreeSet<u16>,
}

/// What a base address register decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    /// Memory at `base`, `len` bytes.
    Memory {
        /// Physical address.
        base: u64,
        /// Size in bytes (a power of two).
        len: u64,
        /// Prefetchable.
        prefetchable: bool,
    },
    /// I/O ports.
    Ports(u16, u16),
}

/// Device registers a driver may map (one memory BAR).
pub struct MmioRegion {
    /// The registers.
    pub range: DeviceRange,
    /// Prefetchable BAR.
    pub prefetchable: bool,
    /// Byte ranges (page aligned) the kernel keeps: the MSI-X table and
    /// pending bits. Touching them ends the thread.
    holes: [(u64, u64); 2],
    /// Keeps the function's object (and so its BAR sizes) alive.
    _device: Arc<PciDevice>,
}

/// I/O ports a driver may use.
pub struct IoPortRange {
    /// The ports.
    pub ports: PortRange,
    /// The function whose BAR they are, if any (kept alive).
    _device: Option<Arc<PciDevice>>,
}

static ROOT: SpinLock<Option<Arc<PciRoot>>> = SpinLock::new(None);
/// MSI-X message control: every vector masked.
const MSIX_FUNCTION_MASK: u16 = 1 << 14;
/// PCI Express device capabilities: function level reset supported.
const PCIE_FLR_CAPABLE: u32 = 1 << 28;
/// PCI Express device control: initiate function level reset.
const PCIE_INITIATE_FLR: u16 = 1 << 15;
/// The boot information, for checking BAR ranges against the memory map.
static INFO: SpinLock<Option<&'static BootInfo>> = SpinLock::new(None);

/// Legacy port ranges `ioport_range_create` hands out: the i8042 keyboard
/// controller's data and command/status ports.
const LEGACY_PORTS: [(u16, u16); 2] = [(0x60, 1), (0x64, 1)];

/// Maps the ECAM windows from the MCFG and logs what the DMAR says about
/// the IOMMU. Without an MCFG the root has no windows.
pub fn init(info: &'static BootInfo) {
    *INFO.lock() = Some(info);
    let read = |phys: u64, len: usize| vros_keel::smp::firmware_bytes(info, phys, len);
    let mut windows = Vec::new();
    match find_table(&read, info.rsdp, b"MCFG").and_then(mcfg) {
        Ok(list) => {
            for e in list {
                if e.start_bus > e.end_bus {
                    continue;
                }
                match mmio::map(info, e.first_bus_address(), e.len()) {
                    Ok(m) => {
                        kprintln!(
                            "kernel: pci: segment {} buses {}-{} at {:#x}",
                            e.segment,
                            e.start_bus,
                            e.end_bus,
                            e.first_bus_address()
                        );
                        windows.push((e, m));
                    }
                    Err(err) => kprintln!(
                        "kernel: pci: cannot map ECAM at {:#x} ({err:?})",
                        e.first_bus_address()
                    ),
                }
            }
        }
        Err(e) => kprintln!("kernel: pci: no usable MCFG ({e:?}); no PCI devices"),
    }
    match find_table(&read, info.rsdp, b"DMAR").and_then(Dmar::new) {
        Ok(d) => {
            let units = d.units().count();
            let first = d.units().next().map_or(0, |u| u.base);
            kprintln!(
                "kernel: iommu: DMAR lists {units} remapping unit(s) (first at {first:#x}), {}-bit addresses, interrupt remapping {}",
                d.address_width(),
                if d.intr_remap() { "on" } else { "off" }
            );
        }
        Err(e) => kprintln!("kernel: iommu: no usable DMAR ({e:?})"),
    }
    *ROOT.lock() = Some(Arc::new(PciRoot {
        windows,
        devices: SpinLock::new(BTreeMap::new()),
    }));
}

/// The root, once `init` ran.
pub fn root() -> Option<Arc<PciRoot>> {
    ROOT.lock().clone()
}

impl PciRoot {
    /// The function at `address`: the existing object if there is one.
    pub fn device(&self, address: u32) -> Result<Arc<PciDevice>, Error> {
        let segment = (address >> 16) as u16;
        let (bus, device, function) = (
            (address >> 8) as u8,
            (address >> 3 & 31) as u8,
            (address & 7) as u8,
        );
        let config = self
            .windows
            .iter()
            .find_map(|(e, m)| {
                let phys =
                    (e.segment == segment).then(|| e.function_address(bus, device, function))??;
                m.sub(phys - e.first_bus_address(), u64::from(pci::CONFIG_SIZE))
            })
            .ok_or(Error::NotFound)?;
        let mut devices = self.devices.lock();
        if let Some(d) = devices.get(&address).and_then(Weak::upgrade) {
            return Ok(d);
        }
        if config.read::<u16>(u64::from(pci::VENDOR_ID)) == Some(0xFFFF) {
            return Err(Error::NotFound);
        }
        let header = config.read::<u8>(u64::from(pci::HEADER_TYPE)).unwrap_or(0);
        let class = config
            .read::<u8>(u64::from(pci::CLASS_REVISION) + 3)
            .unwrap_or(0);
        // Firmware may have left bus mastering on. A function handed out
        // without an IOMMU domain must not master the bus, so turn it off
        // (not for bridges, which forward their buses' DMA).
        if header & 0x7F == 0 && class != 0x06 {
            let command = u64::from(pci::COMMAND);
            let bits = config.read::<u16>(command).unwrap_or(0);
            if bits & pci::COMMAND_BUS_MASTER != 0 {
                config.write::<u16>(command, bits & !pci::COMMAND_BUS_MASTER);
            }
        }
        let bars = if header & 0x7F == 0 && class != 0x06 {
            size_bars(&config)
        } else {
            [None; 6]
        };
        let (kernel_ranges, msix, pcie) = capabilities(&config);
        let d = Arc::new(PciDevice {
            address,
            config,
            bridge: header & 0x7F != 0,
            kernel_ranges,
            pcie,
            dma_allowed: AtomicBool::new(false),
            bars,
            msix: if header & 0x7F == 0 { msix } else { None },
            msix_state: SpinLock::new(MsixState::default()),
        });
        devices.retain(|_, w| w.strong_count() > 0);
        devices.insert(address, Arc::downgrade(&d));
        Ok(d)
    }
}

/// Sizes the six BARs of a type 0 header, with decoding off meanwhile
/// (writing all ones would otherwise move the BAR for a moment).
fn size_bars(config: &Mmio) -> [Option<Bar>; 6] {
    let mut bars = [None; 6];
    let command = u64::from(pci::COMMAND);
    let saved = config.read::<u16>(command).unwrap_or(0);
    config.write::<u16>(command, saved & !0b11);
    let probe = |at: u64| {
        let original = config.read::<u32>(at).unwrap_or(0);
        config.write::<u32>(at, u32::MAX);
        let mask = config.read::<u32>(at).unwrap_or(0);
        config.write::<u32>(at, original);
        (original, mask)
    };
    let mut i = 0;
    while i < 6 {
        let at = u64::from(pci::BAR0) + 4 * i as u64;
        let (low, low_mask) = probe(at);
        if low_mask == 0 {
            i += 1;
            continue;
        }
        if low & 1 != 0 {
            // I/O: 16-bit decoders may read the upper half as zero.
            let mask = low_mask & !0b11;
            let mask = if mask >> 16 == 0 {
                mask | 0xFFFF_0000
            } else {
                mask
            };
            let len = (!mask).wrapping_add(1);
            let base = low & !0b11;
            if base != 0 && len != 0 && u64::from(base) + u64::from(len) <= 0x1_0000 {
                bars[i] = Some(Bar::Ports(base as u16, len as u16));
            }
            i += 1;
            continue;
        }
        let wide = (low >> 1) & 0b11 == 0b10 && i < 5;
        let (high, high_mask) = if wide { probe(at + 4) } else { (0, u32::MAX) };
        let mask = (u64::from(high_mask) << 32) | u64::from(low_mask & !0xF);
        let len = (!mask).wrapping_add(1);
        let base = (u64::from(high) << 32) | u64::from(low & !0xF);
        if base != 0 && len != 0 {
            bars[i] = Some(Bar::Memory {
                base,
                len,
                prefetchable: low & 0x8 != 0,
            });
        }
        i += if wide { 2 } else { 1 };
    }
    config.write::<u16>(command, saved);
    bars
}

/// The byte ranges of the MSI and MSI-X capabilities and of the PCI
/// Express device control register (empty if absent), where MSI-X keeps
/// its table, and where the PCI Express capability is.
fn capabilities(config: &Mmio) -> ([(u16, u16); 3], Option<Msix>, Option<u64>) {
    let mut ranges = [(0, 0); 3];
    let mut msix = None;
    let mut pcie = None;
    let status = config.read::<u16>(u64::from(pci::STATUS)).unwrap_or(0);
    if status & (1 << 4) == 0 {
        return (ranges, msix, pcie);
    }
    let mut at = config.read::<u8>(u64::from(pci::CAPABILITIES)).unwrap_or(0) & 0xFC;
    // At most 48 capabilities fit in 0x40-0xFF; a loop in the list ends here.
    for _ in 0..48 {
        if at < 0x40 {
            break;
        }
        let id = config.read::<u8>(u64::from(at)).unwrap_or(0);
        let control = config.read::<u16>(u64::from(at) + 2).unwrap_or(0);
        let start = u16::from(at);
        match id {
            pci::CAP_MSI => {
                // 64-bit address adds 4 bytes, per-vector masking adds 10.
                let len = 10
                    + if control & (1 << 7) != 0 { 4 } else { 0 }
                    + if control & (1 << 8) != 0 { 10 } else { 0 };
                ranges[0] = (start, (start + len).min(0x100));
            }
            pci::CAP_MSIX => {
                ranges[1] = (start, (start + 12).min(0x100));
                let table = config.read::<u32>(u64::from(at) + 4).unwrap_or(0);
                let pba = config.read::<u32>(u64::from(at) + 8).unwrap_or(0);
                msix = Some(Msix {
                    cap: u64::from(at),
                    entries: (control & 0x7FF) + 1,
                    table: ((table & 7) as u8, u64::from(table & !7)),
                    pba: ((pba & 7) as u8, u64::from(pba & !7)),
                });
            }
            pci::CAP_PCIE => {
                ranges[2] = (start + 8, start + 10);
                pcie = Some(u64::from(at));
            }
            _ => {}
        }
        at = config.read::<u8>(u64::from(at) + 1).unwrap_or(0) & 0xFC;
    }
    (ranges, msix, pcie)
}

/// Checks a configuration access: width 1, 2 or 4, naturally aligned,
/// inside the 4 KiB space.
fn access(offset: u64, width: u64) -> Result<(), Error> {
    let ok = matches!(width, 1 | 2 | 4)
        && offset.is_multiple_of(width)
        && offset + width <= u64::from(pci::CONFIG_SIZE);
    ok.then_some(()).ok_or(Error::InvalidArgument)
}

impl PciRoot {
    /// A legacy port range (only the i8042's ports).
    pub fn legacy_ports(&self, base: u64, len: u64) -> Result<IoPortRange, Error> {
        let (base, len) = (
            u16::try_from(base).map_err(|_| Error::InvalidArgument)?,
            u16::try_from(len).map_err(|_| Error::InvalidArgument)?,
        );
        if !LEGACY_PORTS.contains(&(base, len)) {
            return Err(Error::AccessDenied);
        }
        Ok(IoPortRange {
            ports: PortRange::new(base, len).ok_or(Error::AccessDenied)?,
            _device: None,
        })
    }
}

impl MmioRegion {
    /// Whether page `index` may be mapped for the driver.
    pub fn page_allowed(&self, index: u64) -> bool {
        let at = index * 4096;
        !self.holes.iter().any(|&(a, b)| (a..b).contains(&at))
    }
}

/// Kernel mappings of MSI-X tables, by physical address, so a function
/// that is handed out again reuses its mapping.
static TABLES: SpinLock<BTreeMap<u64, Mmio>> = SpinLock::new(BTreeMap::new());

/// An `MmioRegion` or `IoPortRange` for a BAR.
pub enum BarObject {
    /// Memory BAR.
    Memory(MmioRegion),
    /// I/O BAR.
    Ports(IoPortRange),
}

impl PciDevice {
    /// BAR `index` as an object for a driver.
    pub fn bar(self: &Arc<Self>, index: u64) -> Result<BarObject, Error> {
        let bar = usize::try_from(index)
            .ok()
            .and_then(|i| self.bars.get(i).copied())
            .ok_or(Error::InvalidArgument)?
            .ok_or(Error::NotFound)?;
        match bar {
            Bar::Memory {
                base,
                len,
                prefetchable,
            } => {
                let info = INFO.lock().ok_or(Error::NotFound)?;
                let range =
                    DeviceRange::new(info, base, len).map_err(|_| Error::InvalidArgument)?;
                let holes = self.msix.map_or([(0, 0); 2], |m| m.holes(index as u8));
                let kept: u64 = holes.iter().map(|&(a, b)| b - a).sum();
                if kept >= len {
                    // Nothing in it but the MSI-X table and pending bits.
                    return Err(Error::AccessDenied);
                }
                Ok(BarObject::Memory(MmioRegion {
                    range,
                    prefetchable,
                    holes,
                    _device: self.clone(),
                }))
            }
            Bar::Ports(base, len) => Ok(BarObject::Ports(IoPortRange {
                ports: PortRange::new(base, len).ok_or(Error::AccessDenied)?,
                _device: Some(self.clone()),
            })),
        }
    }

    /// Reads `width` bytes at `offset`.
    pub fn read(&self, offset: u64, width: u64) -> Result<u32, Error> {
        access(offset, width)?;
        let value = match width {
            1 => self.config.read::<u8>(offset).map(u32::from),
            2 => self.config.read::<u16>(offset).map(u32::from),
            _ => self.config.read::<u32>(offset),
        };
        value.ok_or(Error::InvalidArgument)
    }

    /// Writes `width` bytes at `offset`, if the register is the driver's.
    pub fn write(&self, offset: u64, width: u64, value: u32) -> Result<(), Error> {
        access(offset, width)?;
        if width < 4 && value >> (8 * width) != 0 {
            return Err(Error::InvalidArgument);
        }
        for byte in offset..offset + width {
            if !self.writable(byte as u16) {
                return Err(Error::AccessDenied);
            }
        }
        let command = u64::from(pci::COMMAND);
        if (offset..offset + width).contains(&command) {
            let low = value >> (8 * (command - offset));
            if low & u32::from(pci::COMMAND_BUS_MASTER) != 0
                && !self.dma_allowed.load(Ordering::Acquire)
            {
                return Err(Error::AccessDenied);
            }
        }
        let done = match width {
            1 => self.config.write::<u8>(offset, value as u8),
            2 => self.config.write::<u16>(offset, value as u16),
            _ => self.config.write::<u32>(offset, value),
        };
        done.then_some(()).ok_or(Error::InvalidArgument)
    }

    /// Claims MSI-X table entry `index` (enabling MSI-X on first use) and
    /// returns that entry's 16 bytes, masked.
    pub fn msix_claim(&self, index: u64) -> Result<Mmio, Error> {
        let msix = self.msix.ok_or(Error::NotFound)?;
        let index = u16::try_from(index)
            .ok()
            .filter(|&i| i < msix.entries)
            .ok_or(Error::InvalidArgument)?;
        let mut state = self.msix_state.lock();
        if state.bound.contains(&index) {
            return Err(Error::InvalidArgument);
        }
        // A function level reset turns MSI-X off again: enable it anew.
        let enabled = self.config.read::<u16>(msix.cap + 2).unwrap_or(0) & pci::MSIX_ENABLE != 0;
        let table = match state.table {
            Some(t) if enabled => t,
            _ => {
                let t = self.msix_enable(&msix)?;
                state.table = Some(t);
                t
            }
        };
        let entry = table
            .sub(u64::from(index) * 16, 16)
            .ok_or(Error::InvalidArgument)?;
        entry.write::<u32>(12, 1);
        state.bound.insert(index);
        Ok(entry)
    }

    /// Releases a claimed entry (masking it).
    pub fn msix_release(&self, entry: &Mmio, index: u64) {
        entry.write::<u32>(12, 1);
        if let Ok(i) = u16::try_from(index) {
            self.msix_state.lock().bound.remove(&i);
        }
    }

    /// Maps the table, masks every entry and turns MSI-X on (and INTx off).
    fn msix_enable(&self, msix: &Msix) -> Result<Mmio, Error> {
        let Some(Bar::Memory { base, len, .. }) = self.bars[usize::from(msix.table.0).min(5)]
        else {
            return Err(Error::NotFound);
        };
        let bytes = u64::from(msix.entries) * 16;
        if msix.table.1 + bytes > len {
            return Err(Error::NotFound);
        }
        let phys = base + msix.table.1;
        let page = phys & !0xFFF;
        let span = (phys + bytes).next_multiple_of(4096) - page;
        let mapped = {
            let mut tables = TABLES.lock();
            match tables.get(&page) {
                Some(&m) if m.len() >= span => m,
                _ => {
                    let info = INFO.lock().ok_or(Error::NotFound)?;
                    let m = mmio::map(info, page, span).map_err(|_| Error::OutOfMemory)?;
                    tables.insert(page, m);
                    m
                }
            }
        };
        let table = mapped.sub(phys - page, bytes).ok_or(Error::NotFound)?;
        let control = msix.cap + 2;
        let bits = self.config.read::<u16>(control).unwrap_or(0);
        // Function mask while the entries are masked one by one.
        self.config
            .write::<u16>(control, bits | pci::MSIX_ENABLE | MSIX_FUNCTION_MASK);
        for i in 0..u64::from(msix.entries) {
            table.write::<u32>(i * 16 + 12, 1);
        }
        self.config
            .write::<u16>(control, (bits | pci::MSIX_ENABLE) & !MSIX_FUNCTION_MASK);
        let command = u64::from(pci::COMMAND);
        let cmd = self.config.read::<u16>(command).unwrap_or(0);
        self.config
            .write::<u16>(command, cmd | pci::COMMAND_INTX_DISABLE);
        Ok(table)
    }

    /// Its requester ID (bus << 8 | device << 3 | function), as the IOMMU
    /// sees it; `None` for bridges and other segments (not supported yet).
    pub fn requester_id(&self) -> Option<u16> {
        (!self.bridge && self.address >> 16 == 0).then_some(self.address as u16)
    }

    /// Function level reset (PCI Express), for `devmgr` between driver
    /// instances: stops decoding and DMA, resets the function, waits the
    /// 100 ms the specification asks for, then restores the BARs (the
    /// kernel's record of them stays true) and the interrupt line. MSI-X is
    /// enabled again by the next `msix_claim`. `NotFound` if the function
    /// cannot do it.
    pub fn reset(&self) -> Result<(), Error> {
        let cap = self.pcie.ok_or(Error::NotFound)?;
        let device_caps = self.config.read::<u32>(cap + 4).unwrap_or(0);
        if self.bridge || device_caps & PCIE_FLR_CAPABLE == 0 {
            return Err(Error::NotFound);
        }
        let bars: [u32; 6] = core::array::from_fn(|i| {
            self.config
                .read::<u32>(u64::from(pci::BAR0) + 4 * i as u64)
                .unwrap_or(0)
        });
        let line = self.config.read::<u8>(0x3C).unwrap_or(0);
        self.config.write::<u16>(u64::from(pci::COMMAND), 0);
        let control = self.config.read::<u16>(cap + 8).unwrap_or(0);
        self.config
            .write::<u16>(cap + 8, control | PCIE_INITIATE_FLR);
        crate::sched::sleep_until(
            vros_keel::clock::raw_tsc() + crate::sched::ns_to_tsc(100_000_000),
        );
        // A function may answer with "retry" for a while after the reset.
        for _ in 0..10 {
            if self.config.read::<u16>(u64::from(pci::VENDOR_ID)) != Some(0xFFFF) {
                break;
            }
            crate::sched::sleep_until(
                vros_keel::clock::raw_tsc() + crate::sched::ns_to_tsc(10_000_000),
            );
        }
        for (i, bar) in bars.iter().enumerate() {
            self.config
                .write::<u32>(u64::from(pci::BAR0) + 4 * i as u64, *bar);
        }
        self.config.write::<u8>(0x3C, line);
        Ok(())
    }

    /// Allows bus mastering (attached to an IOMMU domain), or forbids it
    /// and turns it off.
    pub fn set_dma_allowed(&self, allowed: bool) {
        self.dma_allowed.store(allowed, Ordering::Release);
        if !allowed {
            let command = u64::from(pci::COMMAND);
            let bits = self.config.read::<u16>(command).unwrap_or(0);
            self.config
                .write::<u16>(command, bits & !pci::COMMAND_BUS_MASTER);
        }
    }

    /// Whether a driver may write configuration byte `at`.
    fn writable(&self, at: u16) -> bool {
        if self.bridge {
            return false;
        }
        match at {
            // Command, status, cache line size, latency timer, interrupt line.
            0x04..=0x07 | 0x0C | 0x0D | 0x3C => true,
            0x40..=0xFF => !self
                .kernel_ranges
                .iter()
                .any(|&(start, end)| (start..end).contains(&at)),
            _ => false,
        }
    }
}
