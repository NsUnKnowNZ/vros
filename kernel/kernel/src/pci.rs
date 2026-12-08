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
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use vros_abi::{Error, pci};
use vros_acpi::{Dmar, Ecam, find_table, mcfg};
use vros_bootinfo::BootInfo;
use vros_keel::mmio::{self, Mmio};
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
    config: Mmio,
    /// Type 1 header (a bridge): no writes at all.
    bridge: bool,
    /// The MSI and MSI-X capabilities, as byte ranges: the kernel's.
    kernel_ranges: [(u16, u16); 2],
    /// May set the bus master bit (attached to an IOMMU domain).
    dma_allowed: AtomicBool,
}

static ROOT: SpinLock<Option<Arc<PciRoot>>> = SpinLock::new(None);

/// Maps the ECAM windows from the MCFG and logs what the DMAR says about
/// the IOMMU. Without an MCFG the root has no windows.
pub fn init(info: &BootInfo) {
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
        let d = Arc::new(PciDevice {
            config,
            bridge: header & 0x7F != 0,
            kernel_ranges: kernel_ranges(&config),
            dma_allowed: AtomicBool::new(false),
        });
        devices.retain(|_, w| w.strong_count() > 0);
        devices.insert(address, Arc::downgrade(&d));
        Ok(d)
    }
}

/// The byte ranges of the MSI and MSI-X capabilities (empty if absent).
fn kernel_ranges(config: &Mmio) -> [(u16, u16); 2] {
    let mut ranges = [(0, 0); 2];
    let status = config.read::<u16>(u64::from(pci::STATUS)).unwrap_or(0);
    if status & (1 << 4) == 0 {
        return ranges;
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
            pci::CAP_MSIX => ranges[1] = (start, (start + 12).min(0x100)),
            _ => {}
        }
        at = config.read::<u8>(u64::from(at) + 1).unwrap_or(0) & 0xFC;
    }
    ranges
}

/// Checks a configuration access: width 1, 2 or 4, naturally aligned,
/// inside the 4 KiB space.
fn access(offset: u64, width: u64) -> Result<(), Error> {
    let ok = matches!(width, 1 | 2 | 4)
        && offset.is_multiple_of(width)
        && offset + width <= u64::from(pci::CONFIG_SIZE);
    ok.then_some(()).ok_or(Error::InvalidArgument)
}

impl PciDevice {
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
