//! virtio 1.x over PCI, modern transport only (virtio spec v1.2 §4.1), and
//! split virtqueues (§2.7), for VROS drivers.
//!
//! Everything the device reads or writes lives in DMA buffers of the
//! driver's IOMMU domain; the device sees their device addresses only.
//! Shared memory is touched with volatile accesses (`sys::Registers`), and
//! a fence orders ring updates before the notification.
#![no_std]
#![forbid(unsafe_code)]

use core::sync::atomic::{Ordering, fence};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, pci, perm};

/// Device status bits (§2.1).
pub mod status {
    /// The guest noticed the device.
    pub const ACKNOWLEDGE: u8 = 1;
    /// The guest knows how to drive it.
    pub const DRIVER: u8 = 2;
    /// The driver is ready.
    pub const DRIVER_OK: u8 = 4;
    /// Feature negotiation is complete.
    pub const FEATURES_OK: u8 = 8;
    /// The device hit an error and needs a reset.
    pub const NEEDS_RESET: u8 = 64;
    /// The driver gave up.
    pub const FAILED: u8 = 128;
}

/// Feature bits every VROS driver needs.
pub mod feature {
    /// virtio 1.x (modern) device.
    pub const VERSION_1: u64 = 1 << 32;
    /// The device's DMA goes through the platform IOMMU.
    pub const ACCESS_PLATFORM: u64 = 1 << 33;
}

/// "No MSI-X vector" for `queue_msix_vector` and `config_msix_vector`.
pub const NO_VECTOR: u16 = 0xFFFF;

// Common configuration layout (§4.1.4.3).
const DEVICE_FEATURE_SELECT: usize = 0x00;
const DEVICE_FEATURE: usize = 0x04;
const DRIVER_FEATURE_SELECT: usize = 0x08;
const DRIVER_FEATURE: usize = 0x0C;
const CONFIG_MSIX_VECTOR: usize = 0x10;
const DEVICE_STATUS: usize = 0x14;
const QUEUE_SELECT: usize = 0x16;
const QUEUE_SIZE: usize = 0x18;
const QUEUE_MSIX_VECTOR: usize = 0x1A;
const QUEUE_ENABLE: usize = 0x1C;
const QUEUE_NOTIFY_OFF: usize = 0x1E;
const QUEUE_DESC: usize = 0x20;
const QUEUE_DRIVER: usize = 0x28;
const QUEUE_DEVICE: usize = 0x30;

/// A structure inside a BAR: (BAR, offset).
type Place = (usize, usize);

/// The modern PCI transport of one virtio function.
#[derive(Debug)]
pub struct Transport {
    bars: [Option<Registers>; 6],
    common: Place,
    notify: Place,
    notify_multiplier: u32,
    isr: Place,
    device: Option<Place>,
}

impl Transport {
    /// Finds the virtio capabilities of `device` (a `PciDevice` handle with
    /// `MANAGE`) and maps the BARs that hold them.
    pub fn new(device: Handle) -> Result<Self, Error> {
        let read = |at: u32, width: u32| sys::pci_config_read(device, at, width);
        let mut places: [Option<(Place, u32)>; 5] = [None; 5];
        let mut at = read(pci::CAPABILITIES, 1)? & 0xFC;
        for _ in 0..48 {
            if at < 0x40 {
                break;
            }
            let header = read(at, 4)?;
            if header & 0xFF == 0x09 {
                let kind = (header >> 24) as usize;
                let bar = read(at + 4, 1)? as usize;
                let offset = read(at + 8, 4)? as usize;
                // Notify: the multiplier follows the common fields.
                let extra = if kind == 2 { read(at + 16, 4)? } else { 0 };
                if (1..=4).contains(&kind) && bar < 6 && places[kind].is_none() {
                    places[kind] = Some(((bar, offset), extra));
                }
            }
            at = (header >> 8) & 0xFC;
        }
        let (common, _) = places[1].ok_or(Error::NotFound)?;
        let (notify, notify_multiplier) = places[2].ok_or(Error::NotFound)?;
        let (isr, _) = places[3].ok_or(Error::NotFound)?;
        let device_cfg = places[4].map(|(p, _)| p);
        let mut bars: [Option<Registers>; 6] = [const { None }; 6];
        for (bar, _) in [Some(common), Some(notify), Some(isr), device_cfg]
            .into_iter()
            .flatten()
        {
            if bars[bar].is_none() {
                let region = sys::pci_bar_get(device, bar as u32)?;
                let mapped = sys::mmio_map(region, perm::READ | perm::WRITE);
                sys::handle_close(region)?;
                bars[bar] = Some(mapped?);
            }
        }
        Ok(Self {
            bars,
            common,
            notify,
            notify_multiplier,
            isr,
            device: device_cfg,
        })
    }

    /// Removes the register mappings.
    pub fn unmap(self) -> Result<(), Error> {
        for regs in self.bars.into_iter().flatten() {
            regs.unmap()?;
        }
        Ok(())
    }

    fn regs(&self, (bar, _): Place) -> &Registers {
        // `new` mapped every BAR a place names.
        self.bars[bar].as_ref().unwrap_or_else(|| unreachable_bar())
    }

    fn common_read<T: sys::Register + Default>(&self, at: usize) -> T {
        self.regs(self.common)
            .read::<T>(self.common.1 + at)
            .unwrap_or_default()
    }

    fn common_write<T: sys::Register>(&self, at: usize, value: T) {
        self.regs(self.common).write::<T>(self.common.1 + at, value);
    }

    /// The device status.
    pub fn status(&self) -> u8 {
        self.common_read::<u8>(DEVICE_STATUS)
    }

    fn set_status(&self, bits: u8) {
        self.common_write::<u8>(DEVICE_STATUS, bits);
    }

    /// Resets the device and waits (up to ~1 s) until it reports status 0.
    pub fn reset(&self) -> Result<(), Error> {
        self.set_status(0);
        let end = vros_rt::clock_ns() + 1_000_000_000;
        while self.status() != 0 {
            if vros_rt::clock_ns() > end {
                return Err(Error::TimedOut);
            }
            sys::thread_yield();
        }
        Ok(())
    }

    /// Resets the device, says hello, and accepts the features in `wanted`
    /// that the device offers (`VERSION_1` and `ACCESS_PLATFORM` are
    /// required). Returns the accepted features.
    pub fn negotiate(&self, wanted: u64) -> Result<u64, Error> {
        self.reset()?;
        self.set_status(status::ACKNOWLEDGE);
        self.set_status(status::ACKNOWLEDGE | status::DRIVER);
        let mut offered = 0u64;
        for word in 0..2u32 {
            self.common_write::<u32>(DEVICE_FEATURE_SELECT, word);
            offered |= u64::from(self.common_read::<u32>(DEVICE_FEATURE)) << (32 * word);
        }
        let needed = feature::VERSION_1 | feature::ACCESS_PLATFORM;
        if offered & needed != needed {
            self.set_status(status::FAILED);
            return Err(Error::NotFound);
        }
        let accepted = offered & (wanted | needed);
        for word in 0..2u32 {
            self.common_write::<u32>(DRIVER_FEATURE_SELECT, word);
            self.common_write::<u32>(DRIVER_FEATURE, (accepted >> (32 * word)) as u32);
        }
        let s = status::ACKNOWLEDGE | status::DRIVER | status::FEATURES_OK;
        self.set_status(s);
        if self.status() & status::FEATURES_OK == 0 {
            self.set_status(status::FAILED);
            return Err(Error::InvalidArgument);
        }
        self.common_write::<u16>(CONFIG_MSIX_VECTOR, NO_VECTOR);
        Ok(accepted)
    }

    /// Signals configuration changes on MSI-X entry `vector`; false if the
    /// device refused it.
    pub fn config_vector(&self, vector: u16) -> bool {
        self.common_write::<u16>(CONFIG_MSIX_VECTOR, vector);
        self.common_read::<u16>(CONFIG_MSIX_VECTOR) == vector
    }

    /// Largest size queue `index` supports (0: no such queue).
    pub fn queue_max(&self, index: u16) -> u16 {
        self.common_write::<u16>(QUEUE_SELECT, index);
        self.common_read::<u16>(QUEUE_SIZE)
    }

    /// Hands `queue` to the device as queue `index`, interrupting through
    /// MSI-X entry `vector` (or [`NO_VECTOR`]).
    /// The queue may not be larger than [`Transport::queue_max`]: QEMU 11
    /// marks a device given a larger one as broken (QEMU 8 let it pass).
    pub fn queue_enable(&self, index: u16, queue: &mut Queue, vector: u16) -> Result<(), Error> {
        let max = self.queue_max(index);
        if queue.size > max {
            return Err(Error::InvalidArgument);
        }
        self.common_write::<u16>(QUEUE_SELECT, index);
        self.common_write::<u16>(QUEUE_SIZE, queue.size);
        self.common_write::<u16>(QUEUE_MSIX_VECTOR, vector);
        if vector != NO_VECTOR && self.common_read::<u16>(QUEUE_MSIX_VECTOR) != vector {
            return Err(Error::InvalidArgument);
        }
        for (at, addr) in [
            (QUEUE_DESC, queue.iova),
            (QUEUE_DRIVER, queue.iova + AVAIL),
            (QUEUE_DEVICE, queue.iova + USED),
        ] {
            self.common_write::<u32>(at, addr as u32);
            self.common_write::<u32>(at + 4, (addr >> 32) as u32);
        }
        queue.index = index;
        queue.notify_off = self.common_read::<u16>(QUEUE_NOTIFY_OFF);
        self.common_write::<u16>(QUEUE_ENABLE, 1);
        Ok(())
    }

    /// Sets `DRIVER_OK`: the device may start.
    pub fn driver_ok(&self) {
        self.set_status(self.status() | status::DRIVER_OK);
    }

    /// Tells the device `queue` has new buffers.
    pub fn notify(&self, queue: &Queue) {
        fence(Ordering::SeqCst);
        let at = self.notify.1 + usize::from(queue.notify_off) * self.notify_multiplier as usize;
        self.regs(self.notify).write::<u16>(at, queue.index);
    }

    /// Reads (and so clears) the ISR status byte.
    pub fn isr(&self) -> u8 {
        self.regs(self.isr).read::<u8>(self.isr.1).unwrap_or(0)
    }

    /// Reads a device-specific configuration field.
    pub fn config<T: sys::Register + Default>(&self, at: usize) -> T {
        self.device
            .and_then(|p| self.regs(p).read::<T>(p.1 + at))
            .unwrap_or_default()
    }

    /// Writes a device-specific configuration field.
    pub fn config_write<T: sys::Register>(&self, at: usize, value: T) {
        if let Some(p) = self.device {
            self.regs(p).write::<T>(p.1 + at, value);
        }
    }
}

#[cold]
fn unreachable_bar() -> ! {
    vros_rt::abort()
}

/// Where the available ring starts in a queue's buffer.
const AVAIL: u64 = 4096;
/// Where the used ring starts.
const USED: u64 = 8192;
/// Largest queue size this crate makes (the descriptor table fills a page).
pub const QUEUE_MAX: u16 = 256;

/// Descriptor flags.
const NEXT: u16 = 1;
const WRITE: u16 = 2;

/// One buffer of a request: device address, length, and whether the device
/// writes it (else it reads it).
#[derive(Clone, Copy, Debug)]
pub struct Part {
    /// Device address.
    pub addr: u64,
    /// Length in bytes.
    pub len: u32,
    /// The device writes this part.
    pub device_writes: bool,
}

/// A split virtqueue in one three-page DMA buffer: descriptors, then the
/// available ring, then the used ring.
#[derive(Debug)]
pub struct Queue {
    mem: Registers,
    iova: u64,
    size: u16,
    index: u16,
    notify_off: u16,
    /// Free descriptors (bit set = free).
    free: [u64; 4],
    avail_idx: u16,
    last_used: u16,
}

impl Queue {
    /// A queue of `size` entries (a power of two, at most [`QUEUE_MAX`]) in
    /// `domain`.
    pub fn new(domain: Handle, size: u16) -> Result<Self, Error> {
        if !size.is_power_of_two() || size > QUEUE_MAX {
            return Err(Error::InvalidArgument);
        }
        let (mo, iova) = sys::dma_buffer_create(domain, 3 * 4096)?;
        let mapping = sys::vm_map(mo, 0, 3 * 4096, perm::READ | perm::WRITE);
        sys::handle_close(mo)?;
        let mut free = [0u64; 4];
        for i in 0..usize::from(size) {
            free[i / 64] |= 1 << (i % 64);
        }
        Ok(Self {
            mem: Registers::from_mapping(mapping?),
            iova,
            size,
            index: 0,
            notify_off: 0,
            free,
            avail_idx: 0,
            last_used: 0,
        })
    }

    /// Entries.
    pub fn size(&self) -> u16 {
        self.size
    }

    fn take_free(&mut self) -> Option<u16> {
        let word = self.free.iter().position(|w| *w != 0)?;
        let bit = self.free[word].trailing_zeros() as usize;
        self.free[word] &= !(1 << bit);
        Some((word * 64 + bit) as u16)
    }

    fn put_free(&mut self, d: u16) {
        self.free[usize::from(d) / 64] |= 1 << (d % 64);
    }

    /// Free descriptors.
    pub fn free_count(&self) -> u32 {
        self.free.iter().map(|w| w.count_ones()).sum()
    }

    /// Queues a request made of `parts` (device-read parts first). Returns
    /// its head descriptor, or `None` if too few descriptors are free.
    /// Call [`Transport::notify`] afterwards.
    pub fn submit(&mut self, parts: &[Part]) -> Option<u16> {
        if parts.is_empty() || self.free_count() < parts.len() as u32 {
            return None;
        }
        let ids: [u16; 16] = core::array::from_fn(|i| {
            if i < parts.len() {
                self.take_free().unwrap_or(0)
            } else {
                0
            }
        });
        if parts.len() > ids.len() {
            return None;
        }
        for (i, p) in parts.iter().enumerate() {
            let at = usize::from(ids[i]) * 16;
            let mut flags = if p.device_writes { WRITE } else { 0 };
            let next = if i + 1 < parts.len() {
                flags |= NEXT;
                ids[i + 1]
            } else {
                0
            };
            self.mem.write::<u64>(at, p.addr);
            self.mem.write::<u32>(at + 8, p.len);
            self.mem.write::<u16>(at + 12, flags);
            self.mem.write::<u16>(at + 14, next);
        }
        let head = ids[0];
        let slot = usize::from(self.avail_idx % self.size);
        self.mem.write::<u16>(AVAIL as usize + 4 + 2 * slot, head);
        fence(Ordering::SeqCst);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        self.mem.write::<u16>(AVAIL as usize + 2, self.avail_idx);
        Some(head)
    }

    /// The next completed request: its head descriptor and the bytes the
    /// device wrote. Its descriptors are free again.
    pub fn take_used(&mut self) -> Option<(u16, u32)> {
        let used_idx = self.mem.read::<u16>(USED as usize + 2)?;
        if used_idx == self.last_used {
            return None;
        }
        fence(Ordering::SeqCst);
        let slot = usize::from(self.last_used % self.size);
        let at = USED as usize + 4 + 8 * slot;
        let head = self.mem.read::<u32>(at)? as u16;
        let len = self.mem.read::<u32>(at + 4)?;
        self.last_used = self.last_used.wrapping_add(1);
        // Free the chain.
        let mut d = head;
        for _ in 0..self.size {
            let flags = self.mem.read::<u16>(usize::from(d) * 16 + 12).unwrap_or(0);
            let next = self.mem.read::<u16>(usize::from(d) * 16 + 14).unwrap_or(0);
            self.put_free(d);
            if flags & NEXT == 0 {
                break;
            }
            d = next;
        }
        Some((head, len))
    }
}
