//! Kernel objects, handles and rights (ARCHITECTURE.md §6.1).
//!
//! Every object is reference counted (`Arc`); a process reaches one only
//! through a handle in its own table, which carries a set of rights. A handle
//! value packs a slot index and a generation, so a closed and reused slot
//! does not answer to the old value.

use crate::account::Account;
use crate::channel::Endpoint;
use crate::intent::{Intent, IntentMint};
use crate::iommu::IommuDomain;
use crate::irq::Interrupt;
use crate::memory::MemoryObject;
use crate::pci::{IoPortRange, MmioRegion, PciDevice, PciRoot};
use crate::process::Process;
use crate::reserve::{Reservation, SchedControl};
use crate::sched::Thread;
use crate::wait::Signals;
use crate::wait::signal;
use crate::waitset::WaitSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use vros_abi::{Error, object_type, rights};

/// An event: nothing but user-settable signal bits.
pub struct Event {
    /// The event's signals (`signal::USER` bits are settable).
    pub signals: Signals,
}

/// A timer: `SIGNALED` once its deadline passes (ARCHITECTURE.md §5.3).
pub struct Timer {
    /// `SIGNALED` after expiry until re-armed or cancelled.
    pub signals: Signals,
    lock: vros_keel::sync::SpinLock<()>,
}

impl Timer {
    /// A disarmed timer.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            signals: Signals::new(),
            lock: vros_keel::sync::SpinLock::new(()),
        })
    }

    /// Arms the timer for TSC `deadline` with `slack` ticks of allowed
    /// lateness, or disarms it (`None`). Clears `SIGNALED` either way.
    pub fn set(self: &Arc<Self>, deadline: Option<u64>, slack: u64) {
        let _serial = self.lock.lock();
        crate::sched::cancel_timer(self);
        self.signals.clear(signal::SIGNALED);
        if let Some(deadline) = deadline {
            crate::sched::arm_timer(self, deadline, slack);
        }
    }

    /// Called by the scheduler when the deadline passes.
    pub fn fire(&self) {
        self.signals.set(signal::SIGNALED);
    }
}

/// A reference to some kernel object.
#[derive(Clone)]
pub enum Object {
    /// A process.
    Process(Arc<Process>),
    /// A thread.
    Thread(Arc<Thread>),
    /// An account.
    Account(Arc<Account>),
    /// An event.
    Event(Arc<Event>),
    /// A wait set.
    WaitSet(Arc<WaitSet>),
    /// A timer.
    Timer(Arc<Timer>),
    /// A memory object.
    Memory(Arc<MemoryObject>),
    /// One end of a channel.
    Channel(Arc<Endpoint>),
    /// PCI Express configuration space.
    PciRoot(Arc<PciRoot>),
    /// One PCI function.
    PciDevice(Arc<PciDevice>),
    /// Mappable device registers.
    MmioRegion(Arc<MmioRegion>),
    /// I/O ports.
    IoPortRange(Arc<IoPortRange>),
    /// A bound device interrupt.
    Interrupt(Arc<Interrupt>),
    /// A DMA address space.
    IommuDomain(Arc<IommuDomain>),
    /// The right to make CPU reservations.
    SchedControl(Arc<SchedControl>),
    /// A CPU reservation.
    Reservation(Arc<Reservation>),
    /// The right to mint intents.
    IntentMint(Arc<IntentMint>),
    /// A one-shot intent.
    Intent(Arc<Intent>),
    /// The right to bill CPU time to an account.
    Charge(Arc<crate::account::Charge>),
    /// The right to make memory executable.
    ExecGrant(Arc<crate::exec_grant::ExecGrant>),
}

impl Object {
    /// The `vros_abi::object_type` code.
    pub fn type_code(&self) -> u32 {
        match self {
            Object::Process(_) => object_type::PROCESS,
            Object::Thread(_) => object_type::THREAD,
            Object::Account(_) => object_type::ACCOUNT,
            Object::Event(_) => object_type::EVENT,
            Object::WaitSet(_) => object_type::WAITSET,
            Object::Timer(_) => object_type::TIMER,
            Object::Memory(_) => object_type::MEMORY,
            Object::Channel(_) => object_type::CHANNEL,
            Object::PciRoot(_) => object_type::PCI_ROOT,
            Object::PciDevice(_) => object_type::PCI_DEVICE,
            Object::MmioRegion(_) => object_type::MMIO_REGION,
            Object::IoPortRange(_) => object_type::IOPORT_RANGE,
            Object::Interrupt(_) => object_type::INTERRUPT,
            Object::IommuDomain(_) => object_type::IOMMU_DOMAIN,
            Object::SchedControl(_) => object_type::SCHED_CONTROL,
            Object::Reservation(_) => object_type::RESERVATION,
            Object::IntentMint(_) => object_type::INTENT_MINT,
            Object::Intent(_) => object_type::INTENT,
            Object::Charge(_) => object_type::CHARGE,
            Object::ExecGrant(_) => object_type::EXEC_GRANT,
        }
    }

    /// The object's signals, if it can be waited on.
    pub fn signals(&self) -> Option<&Signals> {
        match self {
            Object::Process(p) => Some(&p.signals),
            Object::Thread(t) => Some(&t.signals),
            Object::Event(e) => Some(&e.signals),
            Object::WaitSet(w) => Some(&w.signals),
            Object::Timer(t) => Some(&t.signals),
            Object::Channel(c) => Some(c.signals()),
            Object::Interrupt(i) => Some(&i.signals),
            Object::Account(_)
            | Object::Memory(_)
            | Object::PciRoot(_)
            | Object::PciDevice(_)
            | Object::MmioRegion(_)
            | Object::IoPortRange(_)
            | Object::IommuDomain(_)
            | Object::SchedControl(_)
            | Object::Reservation(_)
            | Object::IntentMint(_)
            | Object::Intent(_)
            | Object::Charge(_)
            | Object::ExecGrant(_) => None,
        }
    }
}

/// Rights a fresh handle to a newly created object of each kind gets.
pub fn default_rights(object: &Object) -> u32 {
    let base = rights::DUPLICATE | rights::TRANSFER | rights::INSPECT;
    base | match object {
        Object::Process(_) => rights::WAIT | rights::MANAGE,
        Object::Thread(_) => rights::WAIT | rights::MANAGE,
        Object::Account(_) => rights::READ | rights::MANAGE,
        Object::Event(_) => rights::WAIT | rights::SIGNAL,
        Object::WaitSet(_) => rights::WAIT | rights::WRITE,
        Object::Timer(_) => rights::WAIT | rights::WRITE,
        // No EXECUTE: only executables the kernel loaded may be mapped
        // executable, so a process cannot write code and then run it.
        Object::Memory(_) => rights::READ | rights::WRITE | rights::MAP,
        Object::Channel(_) => rights::READ | rights::WRITE | rights::WAIT,
        Object::PciRoot(_) => rights::READ | rights::MANAGE,
        Object::PciDevice(_) => rights::READ | rights::WRITE | rights::MANAGE,
        Object::MmioRegion(_) => rights::READ | rights::WRITE | rights::MAP,
        Object::IoPortRange(_) => rights::READ | rights::WRITE,
        Object::Interrupt(_) => rights::WAIT | rights::WRITE,
        Object::IommuDomain(_) => rights::MANAGE,
        Object::SchedControl(_) => rights::MANAGE,
        Object::Reservation(_) => rights::READ | rights::WRITE,
        Object::IntentMint(_) => rights::MANAGE,
        Object::Intent(_) => rights::READ,
        Object::Charge(_) => rights::READ,
        Object::ExecGrant(_) => rights::MANAGE,
    }
}

/// A handle table entry.
#[derive(Clone)]
pub struct Handle {
    /// The object.
    pub object: Object,
    /// Rights this handle grants (`vros_abi::rights`).
    pub rights: u32,
}

struct Slot {
    generation: u32,
    entry: Option<Handle>,
}

const INDEX_BITS: u32 = 20;
const INDEX_MASK: u32 = (1 << INDEX_BITS) - 1;
const GENERATION_MASK: u32 = (1 << (31 - INDEX_BITS)) - 1;
/// Most handles one table can hold.
pub const MAX_HANDLES: usize = (INDEX_MASK - 1) as usize;

/// One process's handles. Values are `generation << 20 | (index + 1)`, so 0
/// is never valid and values stay below 2^31.
#[derive(Default)]
pub struct HandleTable {
    slots: Vec<Slot>,
    free: Vec<u32>,
    count: usize,
}

impl HandleTable {
    /// An empty table.
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            count: 0,
        }
    }

    /// Number of live handles.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Adds a handle and returns its value.
    pub fn insert(&mut self, handle: Handle) -> Result<u32, Error> {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                if self.slots.len() >= MAX_HANDLES {
                    return Err(Error::LimitReached);
                }
                self.slots.push(Slot {
                    generation: 0,
                    entry: None,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.entry = Some(handle);
        self.count += 1;
        Ok((slot.generation << INDEX_BITS) | (index + 1))
    }

    fn slot(&self, value: u32) -> Option<(usize, &Slot)> {
        let index = (value & INDEX_MASK).checked_sub(1)? as usize;
        let slot = self.slots.get(index)?;
        (value >> INDEX_BITS == slot.generation && slot.entry.is_some()).then_some((index, slot))
    }

    /// The handle with this value.
    pub fn get(&self, value: u32) -> Option<&Handle> {
        self.slot(value).and_then(|(_, s)| s.entry.as_ref())
    }

    /// Removes and returns a handle.
    pub fn remove(&mut self, value: u32) -> Option<Handle> {
        let (index, _) = self.slot(value)?;
        let slot = &mut self.slots[index];
        let entry = slot.entry.take();
        slot.generation = (slot.generation + 1) & GENERATION_MASK;
        self.free.push(index as u32);
        self.count -= 1;
        entry
    }

    /// Removes every handle (process exit), returning them so the caller can
    /// drop them outside its locks.
    pub fn drain(&mut self) -> Vec<Handle> {
        self.free.clear();
        self.count = 0;
        self.slots.drain(..).filter_map(|s| s.entry).collect()
    }
}
