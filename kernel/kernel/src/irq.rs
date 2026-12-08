//! Device interrupts as objects (ARCHITECTURE.md §6.1, §8.2).
//!
//! An `Interrupt` owns one CPU vector from `interrupts::DEVICE_VECTORS` and
//! one source: an MSI-X table entry of a PCI function, or an I/O APIC pin
//! for a legacy ISA IRQ (the i8042's 1 and 12). When it fires, the kernel
//! masks the source (MSI-X entries and level-triggered pins; an edge on a
//! masked I/O APIC pin would be lost, so edge pins stay open) and sets
//! `SIGNALED`. The driver waits on the object, serves the device, and calls
//! `interrupt_ack`, which clears `SIGNALED` and unmasks the source.
//!
//! Every interrupt goes to the boot CPU. Messages use the compatibility
//! format until interrupt remapping is on (M4 step 5).

use crate::kprintln;
use crate::pci::PciDevice;
use crate::wait::{Signals, signal};
use alloc::collections::BTreeSet;
use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicU32, Ordering};
use vros_abi::Error;
use vros_acpi::{Madt, find_table};
use vros_bootinfo::BootInfo;
use vros_keel::interrupts::{self, DEVICE_VECTORS};
use vros_keel::mmio::{self, Mmio};
use vros_keel::sync::SpinLock;

/// ISA IRQs drivers may bind: the i8042 keyboard and mouse.
const ISA_IRQS: [u8; 2] = [1, 12];
const VECTOR_COUNT: usize = (DEVICE_VECTORS.end - DEVICE_VECTORS.start) as usize;

/// A bound device interrupt.
pub struct Interrupt {
    /// `SIGNALED` from firing until acknowledged.
    pub signals: Signals,
    vector: u8,
    source: Source,
}

enum Source {
    /// MSI-X entry `index` of `device` (`entry` is its 16 table bytes).
    Msix {
        device: Arc<PciDevice>,
        index: u64,
        entry: Mmio,
    },
    /// I/O APIC pin for a global system interrupt.
    Legacy { pin: u32, level: bool },
}

/// The I/O APIC handling GSIs `gsi_base..gsi_base + pins`.
struct IoApic {
    registers: Mmio,
    gsi_base: u32,
    pins: u32,
    /// (GSI, flags) of ISA IRQs 0-15 (MADT overrides applied).
    isa: [(u32, u16); 16],
    bound: BTreeSet<u32>,
}

static VECTORS: SpinLock<[Option<Weak<Interrupt>>; VECTOR_COUNT]> =
    SpinLock::new([const { None }; VECTOR_COUNT]);
static IOAPIC: SpinLock<Option<IoApic>> = SpinLock::new(None);
/// APIC ID of the CPU every device interrupt goes to.
static TARGET: AtomicU32 = AtomicU32::new(0);

impl IoApic {
    fn read(&self, register: u32) -> u32 {
        self.registers.write::<u32>(0, register);
        self.registers.read::<u32>(0x10).unwrap_or(0)
    }

    fn write(&self, register: u32, value: u32) {
        self.registers.write::<u32>(0, register);
        self.registers.write::<u32>(0x10, value);
    }

    /// Sets redirection entry `pin` (low word; the high word holds the
    /// destination).
    fn route(&self, pin: u32, low: u32, dest: u32) {
        self.write(0x10 + 2 * pin, low | MASKED);
        self.write(0x11 + 2 * pin, dest << 24);
        self.write(0x10 + 2 * pin, low);
    }

    fn set_mask(&self, pin: u32, masked: bool) {
        let low = self.read(0x10 + 2 * pin);
        self.write(
            0x10 + 2 * pin,
            if masked { low | MASKED } else { low & !MASKED },
        );
    }
}

/// Redirection entry bit: masked.
const MASKED: u32 = 1 << 16;

/// Finds the I/O APIC, masks all its pins, and installs the interrupt
/// hook. Runs on the boot CPU, which receives every device interrupt.
pub fn init(info: &BootInfo) {
    TARGET.store(interrupts::lapic_id(), Ordering::Relaxed);
    interrupts::set_device_hook(on_device);
    let read = |phys: u64, len: usize| vros_keel::smp::firmware_bytes(info, phys, len);
    let madt = match find_table(&read, info.rsdp, b"APIC").and_then(Madt::new) {
        Ok(m) => m,
        Err(e) => {
            kprintln!("kernel: irq: no usable MADT ({e:?}); no legacy interrupts");
            return;
        }
    };
    let Some(io) = madt.io_apics().next() else {
        kprintln!("kernel: irq: no I/O APIC; no legacy interrupts");
        return;
    };
    let registers = match mmio::map(info, io.address & !0xFFF, 4096)
        .ok()
        .and_then(|m| m.sub(io.address & 0xFFF, 0x20))
    {
        Some(m) => m,
        None => {
            kprintln!("kernel: irq: cannot map the I/O APIC at {:#x}", io.address);
            return;
        }
    };
    let mut isa = [(0, 0); 16];
    for (irq, slot) in isa.iter_mut().enumerate() {
        let r = madt.isa_irq(irq as u8);
        *slot = (r.gsi, r.flags);
    }
    let mut apic = IoApic {
        registers,
        gsi_base: io.gsi_base,
        pins: 0,
        isa,
        bound: BTreeSet::new(),
    };
    apic.pins = ((apic.read(1) >> 16) & 0xFF) + 1;
    for pin in 0..apic.pins {
        apic.set_mask(pin, true);
    }
    kprintln!(
        "kernel: irq: I/O APIC {} at {:#x}, GSIs {}-{}",
        io.id,
        io.address,
        io.gsi_base,
        io.gsi_base + apic.pins - 1
    );
    *IOAPIC.lock() = Some(apic);
}

/// Takes a free vector for `interrupt`.
fn claim_vector(interrupt: &Weak<Interrupt>) -> Result<u8, Error> {
    let mut table = VECTORS.lock();
    let slot = table
        .iter()
        .position(|v| v.as_ref().is_none_or(|w| w.strong_count() == 0))
        .ok_or(Error::LimitReached)?;
    table[slot] = Some(interrupt.clone());
    Ok(DEVICE_VECTORS.start + slot as u8)
}

fn release_vector(vector: u8) {
    if let Some(slot) = VECTORS
        .lock()
        .get_mut(usize::from(vector - DEVICE_VECTORS.start))
    {
        *slot = None;
    }
}

/// Binds MSI-X entry `index` of `device`.
pub fn bind_msix(device: &Arc<PciDevice>, index: u64) -> Result<Arc<Interrupt>, Error> {
    let entry = device.msix_claim(index)?;
    let mut failed = None;
    let interrupt = Arc::new_cyclic(|me| {
        let vector = claim_vector(me).unwrap_or_else(|e| {
            failed = Some(e);
            0
        });
        Interrupt {
            signals: Signals::new(),
            vector,
            source: Source::Msix {
                device: device.clone(),
                index,
                entry,
            },
        }
    });
    if let Some(e) = failed {
        return Err(e); // Drop releases the entry.
    }
    // Compatibility format: fixed delivery, edge, physical destination.
    let target = TARGET.load(Ordering::Relaxed);
    entry.write::<u32>(0, 0xFEE0_0000 | (target << 12));
    entry.write::<u32>(4, 0);
    entry.write::<u32>(8, u32::from(interrupt.vector));
    entry.write::<u32>(12, 0);
    Ok(interrupt)
}

/// Binds ISA IRQ `irq` (only the i8042's) through the I/O APIC.
pub fn bind_isa(irq: u64) -> Result<Arc<Interrupt>, Error> {
    let irq = u8::try_from(irq)
        .ok()
        .filter(|i| ISA_IRQS.contains(i))
        .ok_or(Error::AccessDenied)?;
    let mut guard = IOAPIC.lock();
    let apic = guard.as_mut().ok_or(Error::NotFound)?;
    let (gsi, flags) = apic.isa[usize::from(irq)];
    let pin = gsi
        .checked_sub(apic.gsi_base)
        .filter(|&p| p < apic.pins)
        .ok_or(Error::NotFound)?;
    if apic.bound.contains(&pin) {
        return Err(Error::InvalidArgument);
    }
    // ISA defaults: active high, edge.
    let low_active = flags & 0b11 == 0b11;
    let level = (flags >> 2) & 0b11 == 0b11;
    let mut failed = None;
    let interrupt = Arc::new_cyclic(|me| {
        let vector = claim_vector(me).unwrap_or_else(|e| {
            failed = Some(e);
            0
        });
        Interrupt {
            signals: Signals::new(),
            vector,
            source: Source::Legacy { pin, level },
        }
    });
    if let Some(e) = failed {
        // Not yet bound: forget it before Drop masks the pin.
        drop(guard);
        drop(interrupt);
        return Err(e);
    }
    apic.bound.insert(pin);
    let low = u32::from(interrupt.vector)
        | if low_active { 1 << 13 } else { 0 }
        | if level { 1 << 15 } else { 0 };
    apic.route(pin, low, TARGET.load(Ordering::Relaxed));
    Ok(interrupt)
}

impl Interrupt {
    /// Called from the interrupt handler.
    fn fire(&self) {
        match &self.source {
            Source::Msix { entry, .. } => {
                entry.write::<u32>(12, 1);
            }
            Source::Legacy { pin, level: true } => {
                if let Some(apic) = IOAPIC.lock().as_ref() {
                    apic.set_mask(*pin, true);
                }
            }
            Source::Legacy { level: false, .. } => {}
        }
        self.signals.set(signal::SIGNALED);
    }

    /// The driver has served the device: clear `SIGNALED`, unmask.
    pub fn ack(&self) -> Result<(), Error> {
        self.signals.clear(signal::SIGNALED);
        match &self.source {
            Source::Msix { entry, .. } => {
                entry.write::<u32>(12, 0);
            }
            Source::Legacy { pin, level: true } => {
                if let Some(apic) = IOAPIC.lock().as_ref() {
                    apic.set_mask(*pin, false);
                }
            }
            Source::Legacy { level: false, .. } => {}
        }
        Ok(())
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        match &self.source {
            Source::Msix {
                device,
                index,
                entry,
            } => device.msix_release(entry, *index),
            Source::Legacy { pin, .. } => {
                if let Some(apic) = IOAPIC.lock().as_mut()
                    && apic.bound.remove(pin)
                {
                    apic.set_mask(*pin, true);
                }
            }
        }
        if DEVICE_VECTORS.contains(&self.vector) {
            release_vector(self.vector);
        }
    }
}

/// The device interrupt hook.
fn on_device(vector: u8, from_user: bool) {
    let interrupt = VECTORS
        .lock()
        .get(usize::from(vector.wrapping_sub(DEVICE_VECTORS.start)))
        .and_then(|w| w.as_ref()?.upgrade());
    if let Some(i) = interrupt {
        i.fire();
    }
    crate::sched::after_device_interrupt(from_user);
}
