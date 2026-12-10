//! System call handlers (ARCHITECTURE.md §6.2).
//!
//! Every call that names a handle looks it up through [`Cx`], which checks
//! the object type and rights and records each refusal in the calling
//! process's recent-denials ring (ARCHITECTURE.md §6.2: "every denied call
//! is recorded"). Calls refused because a limit was hit are recorded too.

use crate::account::{self, Account};
use crate::channel::{Endpoint, Message, RecvError};
use crate::kprintln;
use crate::log::{self, Source};
use crate::memory::MemoryObject;
use crate::object::{self, Event, Handle, Object, Timer};
use crate::process::{self, Process};
use crate::sched::{self, Thread};
use crate::waitset::WaitSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use vros_abi::{
    AccountLimits, AccountStats, BootRecord, Denial, Error, MESSAGE_BYTES_MAX, MESSAGE_HANDLES_MAX,
    MessageArgs, ProcessRecord, ProvenanceRecord, REASON_MAX, RegionInfo, SPAWN_HANDLES_MAX,
    SpawnArgs, SystemStats, WaitResult, cause, nr, perm, rights, signal, topic,
};
use vros_keel::syscall::Call;
use vros_keel::user::Perms;
use vros_keel::{clock, cpu, qemu, serial};

/// Longest text accepted by one `log_write`.
const MAX_LOG_WRITE: usize = 4096;
/// Most entries returned by one `waitset_wait`.
const MAX_WAIT_RESULTS: usize = 64;
/// Most bytes returned by one `object_inspect`.
const MAX_INSPECT: usize = 16384;

/// Registers the handler with `keel`.
pub fn install() {
    vros_keel::syscall::set_handler(handle);
}

/// The calling thread and process, and the call being served.
struct Cx {
    nr: u32,
    thread: Arc<Thread>,
    process: Arc<Process>,
}

impl Cx {
    fn deny(&self, handle: u32, needed: u32, found: Option<&Handle>, error: Error) -> Error {
        self.process.record_denial(Denial {
            time_ns: clock::now_ns(),
            call: self.nr,
            handle,
            needed,
            held: found.map_or(0, |h| h.rights),
            error: error as u32,
            object_type: found.map_or(0, |h| h.object.type_code()),
        });
        error
    }

    /// The handle `raw`, of any type.
    fn lookup(&self, raw: u64, needed: u32) -> Result<Handle, Error> {
        let value = u32::try_from(raw).unwrap_or(0);
        self.process.handle(value).ok_or_else(|| {
            // A reserved value: the program says it lacks a capability.
            let error = if vros_abi::absent::contains(value) {
                Error::AccessDenied
            } else {
                Error::BadHandle
            };
            self.deny(value, needed, None, error)
        })
    }

    /// Refuses `h` unless it carries all of `needed`.
    fn require(&self, raw: u64, needed: u32, h: Handle) -> Result<Handle, Error> {
        if h.rights & needed == needed {
            Ok(h)
        } else {
            Err(self.deny(raw as u32, needed, Some(&h), Error::AccessDenied))
        }
    }

    /// The handle `raw`, which must carry all of `needed`.
    fn get(&self, raw: u64, needed: u32) -> Result<Handle, Error> {
        let h = self.lookup(raw, needed)?;
        self.require(raw, needed, h)
    }

    fn wrong_type(&self, raw: u64, needed: u32, h: &Handle) -> Error {
        self.deny(
            u32::try_from(raw).unwrap_or(0),
            needed,
            Some(h),
            Error::WrongType,
        )
    }

    fn add(&self, object: Object) -> Result<usize, Error> {
        let rights = object::default_rights(&object);
        self.process.add_handle(object, rights).map(|h| h as usize)
    }
}

/// Typed handle lookups: `cx.event(h, rights)` and so on. The type is
/// checked before the rights, so the error names the more basic mistake.
macro_rules! typed_get {
    ($($fn:ident => $variant:ident($ty:ty)),* $(,)?) => {
        impl Cx {
            $(
                fn $fn(&self, raw: u64, needed: u32) -> Result<Arc<$ty>, Error> {
                    let h = self.lookup(raw, needed)?;
                    let Object::$variant(x) = &h.object else {
                        return Err(self.wrong_type(raw, needed, &h));
                    };
                    let x = x.clone();
                    self.require(raw, needed, h).map(|_| x)
                }
            )*
        }
    };
}

typed_get! {
    process => Process(Process),
    account => Account(Account),
    memory => Memory(MemoryObject),
    channel => Channel(Endpoint),
    thread => Thread(Thread),
    event => Event(Event),
    waitset => WaitSet(WaitSet),
    timer => Timer(Timer),
    pci_root => PciRoot(crate::pci::PciRoot),
    pci_device => PciDevice(crate::pci::PciDevice),
    mmio_region => MmioRegion(crate::pci::MmioRegion),
    ioport_range => IoPortRange(crate::pci::IoPortRange),
    interrupt => Interrupt(crate::irq::Interrupt),
    iommu_domain => IommuDomain(crate::iommu::IommuDomain),
    sched_control => SchedControl(crate::reserve::SchedControl),
    reservation => Reservation(crate::reserve::Reservation),
    intent_mint => IntentMint(crate::intent::IntentMint),
    intent => Intent(crate::intent::Intent),
    charge => Charge(crate::account::Charge),
    exec_grant => ExecGrant(crate::exec_grant::ExecGrant),
}

fn handle(call: Call) -> u64 {
    let result = dispatch(call);
    sched::preempt_point();
    match result {
        Ok(value) => value as u64,
        Err(e) => e.to_raw() as u64,
    }
}

fn dispatch(call: Call) -> Result<usize, Error> {
    let thread = sched::current();
    let Some(process) = thread.process.clone() else {
        return Err(Error::UnknownCall);
    };
    let cx = Cx {
        nr: call.nr as u32,
        thread,
        process,
    };
    let [a0, a1, a2, a3, _a4] = call.args;
    let result = match call.nr as usize {
        nr::LOG_WRITE => log_write(&cx, a0, a1),
        nr::CLOCK_GET => Ok(match a0 {
            vros_abi::clock::WALL => {
                match WALL_AT_START.load(core::sync::atomic::Ordering::Relaxed) {
                    0 => 0,
                    w => w.saturating_add(clock::now_ns()) as usize,
                }
            }
            _ => clock::now_ns() as usize,
        }),
        nr::PROCESS_EXIT => process_exit(cx, a0 as i64),
        nr::RANDOM_GET => random_get(&cx, a0, a1),
        nr::THREAD_BILL_TO => {
            let to = match a0 {
                0 => None,
                h => Some(cx.charge(h, rights::READ)?.0.clone()),
            };
            sched::current().bill_to(to);
            Ok(0)
        }
        nr::CHARGE_CREATE => {
            let a = cx.account(a0, rights::READ)?;
            cx.add(Object::Charge(Arc::new(account::Charge(a))))
        }
        nr::CHARGE_REPORT => {
            cx.charge(a0, rights::READ)?.0.record_traffic(a1, a2);
            Ok(0)
        }
        nr::THREAD_SET_POINTER => vros_keel::task::set_thread_pointer(a0)
            .map(|()| 0)
            .map_err(|_| Error::InvalidArgument),
        nr::PROCESS_SPAWN => process_spawn(&cx, a0, a1),
        nr::PROCESS_KILL => {
            cx.process(a0, rights::MANAGE)?.kill(a1 as i64);
            Ok(0)
        }
        nr::HANDLE_CLOSE => handle_close(&cx, a0),
        nr::HANDLE_DUPLICATE => handle_duplicate(&cx, a0, a1),
        nr::HANDLE_INFO => cx
            .get(a0, 0)
            .map(|h| ((h.object.type_code() as usize) << 32) | h.rights as usize),
        nr::OBJECT_WAIT_ONE => object_wait_one(&cx, a0, a1, a2),
        nr::OBJECT_SIGNAL => object_signal(&cx, a0, a1, a2),
        nr::WAITSET_CREATE => cx.add(Object::WaitSet(WaitSet::new())),
        nr::WAITSET_ADD => waitset_add(&cx, a0, a1, a2, a3),
        nr::WAITSET_REMOVE => cx.waitset(a0, rights::WRITE)?.remove(a1).map(|()| 0),
        nr::WAITSET_WAIT => waitset_wait(&cx, a0, a1, a2, a3),
        nr::THREAD_CREATE => thread_create(&cx, a0, a1, a2),
        nr::THREAD_START => thread_start(&cx, a0),
        nr::THREAD_EXIT => thread_exit(cx, a0 as i64),
        nr::THREAD_SET_AFFINITY => thread_set_affinity(&cx, a0, a1),
        nr::THREAD_YIELD => {
            sched::yield_now();
            Ok(0)
        }
        nr::EVENT_CREATE => cx.add(Object::Event(Arc::new(Event {
            signals: crate::wait::Signals::new(),
        }))),
        nr::TIMER_CREATE => cx.add(Object::Timer(Timer::new())),
        nr::TIMER_SET => timer_set(&cx, a0, a1, a2),
        nr::OBJECT_INSPECT => object_inspect(&cx, a0, a1, a2, a3),
        nr::MO_CREATE => {
            MemoryObject::made_by(cx.process.account(), a0, Some(cx.process.memory.clone()))
                .and_then(|mo| cx.add(Object::Memory(mo)))
        }
        nr::MO_RESIZE => cx.memory(a0, rights::WRITE)?.resize(a1).map(|()| 0),
        nr::MO_READ => mo_read(&cx, a0, a1, a2, a3),
        nr::MO_WRITE => mo_write(&cx, a0, a1, a2, a3),
        nr::MO_COPY => mo_copy(&cx, a0, a1, a2),
        nr::VM_MAP => vm_map(&cx, a0, a1, a2, a3),
        nr::VM_UNMAP => vm_unmap(&cx, a0, a1),
        nr::VM_PROTECT => vm_protect(&cx, a0, a1, a2),
        nr::ACCOUNT_CREATE => account_create(&cx, a0, a1, a2),
        nr::CHANNEL_CREATE => channel_create(&cx, a0),
        nr::CHANNEL_SEND => channel_send(&cx, a0, a1, a2),
        nr::CHANNEL_RECV => channel_recv(&cx, a0, a1, a2, a3),
        nr::CHANNEL_CALL => channel_call(&cx, a0, a1, a2, a3),
        nr::CHANNEL_ORPHANS => channel_orphans(&cx, a0, a1, a2),
        nr::FUTEX_WAIT => {
            let expected = u32::try_from(a1).map_err(|_| Error::InvalidArgument)?;
            crate::futex::wait(&cx.process, a0, expected, deadline(a2)).map(|()| 0)
        }
        nr::FUTEX_WAKE => crate::futex::wake(&cx.process, a0, a1 as usize),
        nr::ACCOUNT_SET_LIMITS => account_set_limits(&cx, a0, a1, a2),
        nr::ACCOUNT_SUSPEND => {
            let target = cx.account(a0, rights::MANAGE)?;
            target.set_suspended(a1 != 0);
            sched::kick_all();
            Ok(0)
        }
        nr::ACCOUNT_KILL => {
            let target = cx.account(a0, rights::MANAGE)?;
            let n = process::kill_within(&target, a1 as i64, &cx.process);
            sched::kick_all();
            Ok(n)
        }
        nr::ACCOUNT_MOVE => {
            let target = cx.account(a0, rights::MANAGE)?;
            cx.process(a1, rights::MANAGE)?.move_to(&target).map(|()| 0)
        }
        nr::PCI_DEVICE_GET => {
            let root = cx.pci_root(a0, rights::MANAGE)?;
            let address = u32::try_from(a1).map_err(|_| Error::InvalidArgument)?;
            cx.add(Object::PciDevice(root.device(address)?))
        }
        nr::PCI_CONFIG_READ => cx
            .pci_device(a0, rights::READ)?
            .read(a1, a2)
            .map(|v| v as usize),
        nr::PCI_CONFIG_WRITE => {
            let device = cx.pci_device(a0, rights::WRITE)?;
            let value = u32::try_from(a3).map_err(|_| Error::InvalidArgument)?;
            device
                .write(a1, a2, value)
                .map(|()| 0)
                .map_err(|e| match e {
                    Error::AccessDenied => cx.deny(a0 as u32, 0, None, e),
                    e => e,
                })
        }
        nr::PCI_BAR_GET => {
            let bar = cx
                .pci_device(a0, rights::MANAGE)?
                .bar(a1)
                .map_err(|e| match e {
                    Error::AccessDenied => cx.deny(a0 as u32, 0, None, e),
                    e => e,
                })?;
            let object = match bar {
                crate::pci::BarObject::Memory(m) => Object::MmioRegion(Arc::new(m)),
                crate::pci::BarObject::Ports(p) => Object::IoPortRange(Arc::new(p)),
            };
            cx.add(object)
        }
        nr::MMIO_MAP => mmio_map(&cx, a0, a1),
        nr::INTERRUPT_BIND => {
            crate::iommu::wait_ready();
            let h = cx.lookup(a0, rights::MANAGE)?;
            let interrupt = match &h.object {
                Object::PciDevice(_) | Object::PciRoot(_) => {
                    let h = cx.require(a0, rights::MANAGE, h)?;
                    match &h.object {
                        Object::PciDevice(d) => crate::irq::bind_msix(d, a1),
                        _ => crate::irq::bind_isa(a1).map_err(|e| match e {
                            Error::AccessDenied => cx.deny(a0 as u32, 0, None, e),
                            e => e,
                        }),
                    }
                }
                _ => return Err(cx.wrong_type(a0, rights::MANAGE, &h)),
            }?;
            cx.add(Object::Interrupt(interrupt))
        }
        nr::IOMMU_DOMAIN_CREATE => {
            crate::iommu::wait_ready();
            cx.pci_root(a0, rights::MANAGE)?;
            let domain = crate::iommu::domain_create(cx.process.pid)?;
            cx.add(Object::IommuDomain(domain))
        }
        nr::IOMMU_ATTACH => {
            let domain = cx.iommu_domain(a0, rights::MANAGE)?;
            let device = cx.pci_device(a1, rights::MANAGE)?;
            domain.attach(&device).map(|()| 0)
        }
        nr::DMA_BUFFER_CREATE => {
            let domain = cx.iommu_domain(a0, rights::MANAGE)?;
            let mo =
                MemoryObject::made_by(cx.process.account(), a1, Some(cx.process.memory.clone()))?;
            let iova = domain.map_buffer(&mo, cx.process.pid)?;
            cx.process.vm().write(a2, &iova.to_le_bytes())?;
            cx.add(Object::Memory(mo))
        }
        nr::PCI_RESET => cx.pci_device(a0, rights::MANAGE)?.reset().map(|()| 0),
        nr::EXEC_GRANT => {
            cx.exec_grant(a0, rights::MANAGE)?;
            let src = cx.memory(a1, rights::READ)?;
            let dst = crate::exec_grant::copy_executable(
                &src,
                a2,
                a3,
                cx.process.account(),
                cx.process.memory.clone(),
                cx.process.pid,
            )?;
            // Never writable: what may run must not change.
            cx.process
                .add_handle(
                    Object::Memory(dst),
                    rights::READ
                        | rights::MAP
                        | rights::EXECUTE
                        | rights::DUPLICATE
                        | rights::TRANSFER
                        | rights::INSPECT,
                )
                .map(|h| h as usize)
        }
        nr::INTENT_MINT => {
            cx.intent_mint(a0, rights::MANAGE)?;
            cx.add(Object::Intent(crate::intent::Intent::mint()))
        }
        nr::INTENT_USE => {
            let intent = cx.intent(a0, rights::READ)?;
            let id = intent
                .take()
                .map_err(|e| cx.deny(a0 as u32, rights::READ, None, e))?;
            Ok(id as usize)
        }
        nr::RESERVATION_CREATE => {
            cx.sched_control(a0, rights::MANAGE)?;
            let cpu = usize::try_from(a1).map_err(|_| Error::InvalidArgument)?;
            // A refusal for the CPU's limit is recorded like other limits.
            let r = crate::reserve::Reservation::create(cpu, a2, a3).map_err(|e| match e {
                Error::LimitReached => cx.deny(a0 as u32, rights::MANAGE, None, e),
                e => e,
            })?;
            cx.add(Object::Reservation(r))
        }
        nr::THREAD_RESERVE => {
            let t = if a0 == 0 {
                cx.thread.clone()
            } else {
                cx.thread(a0, rights::MANAGE)?
            };
            let r = if a1 == 0 {
                None
            } else {
                Some(cx.reservation(a1, rights::WRITE)?)
            };
            sched::reserve(&t, r);
            Ok(0)
        }
        nr::INTERRUPT_ACK => cx.interrupt(a0, rights::WRITE)?.ack().map(|()| 0),
        nr::IOPORT_RANGE_CREATE => {
            let range = cx
                .pci_root(a0, rights::MANAGE)?
                .legacy_ports(a1, a2)
                .map_err(|e| match e {
                    Error::AccessDenied => cx.deny(a0 as u32, 0, None, e),
                    e => e,
                })?;
            cx.add(Object::IoPortRange(Arc::new(range)))
        }
        nr::IOPORT_READ => {
            let range = cx.ioport_range(a0, rights::READ)?;
            let (offset, width) = port_args(a1, a2)?;
            range
                .ports
                .read(offset, width)
                .map(|v| v as usize)
                .ok_or(Error::InvalidArgument)
        }
        nr::IOPORT_WRITE => {
            let range = cx.ioport_range(a0, rights::WRITE)?;
            let (offset, width) = port_args(a1, a2)?;
            let value = u32::try_from(a3).map_err(|_| Error::InvalidArgument)?;
            if width < 4 && value >> (8 * width) != 0 {
                return Err(Error::InvalidArgument);
            }
            range
                .ports
                .write(offset, width, value)
                .then_some(0)
                .ok_or(Error::InvalidArgument)
        }
        _ => Err(Error::UnknownCall),
    };
    if let Err(e @ (Error::LimitReached | Error::OutOfMemory)) = result {
        cx.deny(0, 0, None, e);
    }
    result
}

/// Converts a user deadline (`clock_get` nanoseconds, 0 = none) to a TSC
/// deadline.
fn deadline(ns: u64) -> Option<u64> {
    (ns != 0).then(|| clock::tsc_at_ns(ns))
}

fn log_write(cx: &Cx, ptr: u64, len: u64) -> Result<usize, Error> {
    let len = usize::try_from(len).map_err(|_| Error::InvalidArgument)?;
    if len > MAX_LOG_WRITE {
        return Err(Error::InvalidArgument);
    }
    let mut buf = [0u8; MAX_LOG_WRITE];
    cx.process.vm().read(ptr, &mut buf[..len])?;
    let text = core::str::from_utf8(&buf[..len]).map_err(|_| Error::NotUtf8)?;
    log::write(Source::User, format_args!("{text}"));
    Ok(len)
}

fn random_get(cx: &Cx, ptr: u64, len: u64) -> Result<usize, Error> {
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l <= vros_abi::RANDOM_MAX)
        .ok_or(Error::InvalidArgument)?;
    let mut buf = [0u8; crate::random::CHUNK];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(buf.len());
        crate::random::fill(&mut buf[..n]);
        cx.process
            .vm()
            .write(ptr.wrapping_add(done as u64), &buf[..n])?;
        done += n;
    }
    Ok(len)
}

fn process_exit(cx: Cx, code: i64) -> ! {
    let p = cx.process.clone();
    drop(cx);
    p.kill(code);
    if p.pid == 1 && qemu::is_test_image() {
        // The harness takes its screenshot, then sends a byte. If the byte never
        // arrives (e.g. a host where QEMU's stdin is not wired up), exit anyway.
        kprintln!(
            "measure: kernel::console_write_worst_us {}",
            crate::console::worst_write_us()
        );
        kprintln!("kernel: test image: waiting for the harness");
        if serial::read_byte_timeout(10_000_000_000).is_none() {
            kprintln!("kernel: no reply from the harness after 10 s; exiting");
        }
        qemu::exit(code == 0);
        cpu::halt_forever();
    }
    drop(p);
    sched::exit_current(code)
}

/// Copies a fixed-size record from user memory.
fn read_record<const N: usize>(cx: &Cx, ptr: u64, len: u64) -> Result<[u8; N], Error> {
    if len != N as u64 {
        return Err(Error::InvalidArgument);
    }
    let mut bytes = [0u8; N];
    cx.process.vm().read(ptr, &mut bytes)?;
    Ok(bytes)
}

fn process_spawn(cx: &Cx, ptr: u64, len: u64) -> Result<usize, Error> {
    let args = SpawnArgs::decode(&read_record::<{ SpawnArgs::SIZE }>(cx, ptr, len)?);
    let count = args.handle_count as usize;
    let reason_len = args.reason_len as usize;
    if count > SPAWN_HANDLES_MAX || reason_len > REASON_MAX {
        return Err(Error::InvalidArgument);
    }
    let image = cx.memory(u64::from(args.image), rights::READ | rights::EXECUTE)?;
    let account = cx.account(u64::from(args.account), rights::MANAGE)?;
    // Check every passed handle before anything is created.
    let mut passed = Vec::with_capacity(count);
    for &(value, wanted) in &args.handles[..count] {
        let h = cx.get(u64::from(value), rights::TRANSFER)?;
        if wanted & !h.rights != 0 {
            return Err(cx.deny(value, wanted, Some(&h), Error::AccessDenied));
        }
        passed.push((h.object, wanted));
    }
    // An intent makes the cause `UserIntent`. It is used up once the
    // arguments and handles have passed their checks.
    let intent = match args.intent {
        0 => None,
        h => Some(cx.intent(u64::from(h), rights::READ)?),
    };
    let name_len = args.name.iter().position(|&b| b == 0).unwrap_or(16);
    let mut origin = process::Origin {
        parent: cx.process.pid,
        cause: cause::SPAWNED,
        reason: &args.reason[..reason_len],
        intent: 0,
    };
    if let Some(intent) = intent {
        origin.intent = intent
            .take()
            .map_err(|e| cx.deny(args.intent, rights::READ, None, e))?;
        origin.cause = cause::USER_INTENT;
    }
    let (p, t) = process::create(
        &args.name[..name_len],
        image,
        args.image_len,
        &account,
        &origin,
        args.arg,
    )?;
    let started = passed
        .into_iter()
        .try_for_each(|(object, rights)| p.add_handle(object, rights).map(|_| ()))
        .and_then(|()| p.start_thread(&t));
    if let Err(e) = started {
        p.abandon();
        return Err(e);
    }
    cx.process
        .add_handle(Object::Process(p), rights::ALL)
        .map(|h| h as usize)
}

/// Longest account name.
const ACCOUNT_NAME_MAX: usize = 32;

fn account_create(cx: &Cx, parent: u64, name: u64, name_len: u64) -> Result<usize, Error> {
    let parent = cx.account(parent, rights::MANAGE)?;
    let len = usize::try_from(name_len)
        .ok()
        .filter(|&l| l <= ACCOUNT_NAME_MAX)
        .ok_or(Error::InvalidArgument)?;
    let mut bytes = [0u8; ACCOUNT_NAME_MAX];
    cx.process.vm().read(name, &mut bytes[..len])?;
    let name = core::str::from_utf8(&bytes[..len]).map_err(|_| Error::NotUtf8)?;
    let account = Account::new_child(Some(parent), name);
    cx.process
        .add_handle(Object::Account(account), rights::ALL)
        .map(|h| h as usize)
}

fn account_set_limits(cx: &Cx, h: u64, ptr: u64, len: u64) -> Result<usize, Error> {
    let target = cx.account(h, rights::MANAGE)?;
    let limits = AccountLimits::decode(&read_record::<{ AccountLimits::SIZE }>(cx, ptr, len)?);
    if !account::valid(&limits) {
        return Err(Error::InvalidArgument);
    }
    target.set_limits(limits);
    // A class change takes effect at once.
    sched::kick_all();
    Ok(0)
}

fn handle_close(cx: &Cx, h: u64) -> Result<usize, Error> {
    cx.get(h, 0)?;
    let closed = cx.process.take_handle(h as u32);
    drop(closed);
    Ok(0)
}

fn handle_duplicate(cx: &Cx, h: u64, wanted: u64) -> Result<usize, Error> {
    let wanted = u32::try_from(wanted).map_err(|_| Error::InvalidArgument)?;
    let original = cx.get(h, rights::DUPLICATE)?;
    if wanted & !original.rights != 0 {
        return Err(cx.deny(h as u32, wanted, Some(&original), Error::AccessDenied));
    }
    cx.process
        .add_handle(original.object, wanted)
        .map(|v| v as usize)
}

/// Handle `h` to an object with signals, with `WAIT`.
fn waitable(cx: &Cx, h: u64) -> Result<Handle, Error> {
    let handle = cx.lookup(h, rights::WAIT)?;
    if handle.object.signals().is_none() {
        return Err(cx.wrong_type(h, rights::WAIT, &handle));
    }
    cx.require(h, rights::WAIT, handle)
}

fn object_wait_one(cx: &Cx, h: u64, mask: u64, deadline_ns: u64) -> Result<usize, Error> {
    let handle = waitable(cx, h)?;
    let Some(signals) = handle.object.signals() else {
        return Err(Error::WrongType);
    };
    let mask = u32::try_from(mask).map_err(|_| Error::InvalidArgument)?;
    signals
        .wait(mask, deadline(deadline_ns))
        .map(|bits| bits as usize)
        .map_err(|_| Error::TimedOut)
}

fn object_signal(cx: &Cx, h: u64, clear: u64, set: u64) -> Result<usize, Error> {
    let event = cx.event(h, rights::SIGNAL)?;
    let clear = u32::try_from(clear).map_err(|_| Error::InvalidArgument)?;
    let set = u32::try_from(set).map_err(|_| Error::InvalidArgument)?;
    if (clear | set) & !signal::USER != 0 {
        return Err(Error::InvalidArgument);
    }
    event.signals.update(clear, set);
    Ok(0)
}

fn waitset_add(cx: &Cx, ws: u64, h: u64, mask: u64, key: u64) -> Result<usize, Error> {
    let set = cx.waitset(ws, rights::WRITE)?;
    let member = waitable(cx, h)?;
    let mask = u32::try_from(mask).map_err(|_| Error::InvalidArgument)?;
    set.add(member.object, mask, key).map(|()| 0)
}

fn waitset_wait(cx: &Cx, ws: u64, buf: u64, cap: u64, deadline_ns: u64) -> Result<usize, Error> {
    let set = cx.waitset(ws, rights::WAIT)?;
    let cap = usize::try_from(cap)
        .map_err(|_| Error::InvalidArgument)?
        .min(MAX_WAIT_RESULTS);
    if cap == 0 {
        return Err(Error::BufferTooSmall);
    }
    let results = set.wait(cap, deadline(deadline_ns))?;
    let mut bytes = Vec::with_capacity(results.len() * WaitResult::SIZE);
    for r in &results {
        let mut chunk = [0; WaitResult::SIZE];
        r.encode(&mut chunk);
        bytes.extend_from_slice(&chunk);
    }
    cx.process.vm().write(buf, &bytes)?;
    Ok(results.len())
}

fn thread_create(cx: &Cx, entry: u64, stack: u64, arg: u64) -> Result<usize, Error> {
    let t = cx.process.create_thread("thread", entry, stack, arg)?;
    cx.add(Object::Thread(t))
}

fn thread_start(cx: &Cx, h: u64) -> Result<usize, Error> {
    let t = cx.thread(h, rights::MANAGE)?;
    let same = t
        .process
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, &cx.process));
    if !same {
        return Err(Error::InvalidArgument);
    }
    cx.process.start_thread(&t).map(|()| 0)
}

fn thread_exit(cx: Cx, code: i64) -> ! {
    drop(cx);
    sched::exit_current(code)
}

fn thread_set_affinity(cx: &Cx, h: u64, mask: u64) -> Result<usize, Error> {
    let t = cx.thread(h, rights::MANAGE)?;
    // A reserved thread stays on its reservation's CPU.
    if sched::reservation_of(&t).is_some() {
        return Err(Error::InvalidArgument);
    }
    let allowed = t.account().affinity() & sched::online_mask();
    if mask & allowed == 0 {
        return Err(Error::InvalidArgument);
    }
    t.set_affinity(mask & allowed);
    if Arc::ptr_eq(&t, &cx.thread) {
        sched::yield_now();
    }
    Ok(0)
}

fn timer_set(cx: &Cx, h: u64, deadline_ns: u64, slack_ns: u64) -> Result<usize, Error> {
    let timer = cx.timer(h, rights::WRITE)?;
    timer.set(deadline(deadline_ns), sched::ns_to_tsc(slack_ns));
    Ok(0)
}

/// Encodes `records` back to back.
/// What the bootloader started (`topic::BOOT`), set once at boot.
/// Unix time in nanoseconds when the kernel's clock read 0; 0 = unknown.
pub static WALL_AT_START: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub static BOOT_RECORD: vros_keel::sync::SpinLock<BootRecord> =
    vros_keel::sync::SpinLock::new(BootRecord::EMPTY);

fn encode_all<T, const N: usize>(records: &[T], encode: impl Fn(&T, &mut [u8; N])) -> Vec<u8> {
    let mut out = alloc::vec![0u8; records.len() * N];
    for (r, chunk) in records.iter().zip(out.as_chunks_mut::<N>().0) {
        encode(r, chunk);
    }
    out
}

fn object_inspect(cx: &Cx, h: u64, which: u64, buf: u64, cap: u64) -> Result<usize, Error> {
    let handle = cx.get(h, rights::INSPECT)?;
    let which = u32::try_from(which).map_err(|_| Error::InvalidArgument)?;
    if matches!(
        which,
        topic::THREAD_CPU | topic::ACCOUNT_STATS | topic::SYSTEM
    ) {
        sched::charge_running();
    }
    let bytes: Vec<u8> = match (which, &handle.object) {
        (topic::DENIALS, Object::Process(p)) => encode_all(&p.denials(), Denial::encode),
        (topic::PROVENANCE, Object::Process(p)) => {
            encode_all(&[p.provenance], ProvenanceRecord::encode)
        }
        (topic::PROCESS, Object::Process(p)) => encode_all(&[p.record()], ProcessRecord::encode),
        (topic::THREAD_CPU, Object::Thread(t)) => t.cpu_time_ns().to_le_bytes().to_vec(),
        (topic::CPUS, Object::Process(_)) => (sched::online_count() as u64).to_le_bytes().to_vec(),
        (topic::BOOT, Object::Process(_)) => encode_all(&[*BOOT_RECORD.lock()], BootRecord::encode),
        (topic::REGION, Object::MmioRegion(m)) => encode_all(
            &[RegionInfo {
                kind: RegionInfo::MEMORY,
                flags: if m.prefetchable {
                    RegionInfo::PREFETCHABLE
                } else {
                    0
                },
                base: m.range.phys(),
                len: m.range.len(),
            }],
            RegionInfo::encode,
        ),
        (topic::RESERVATION, Object::Reservation(r)) => {
            encode_all(&[r.stats()], vros_abi::ReservationStats::encode)
        }
        (topic::DMA_FAULTS, Object::IommuDomain(d)) => d
            .faults
            .load(core::sync::atomic::Ordering::Relaxed)
            .to_le_bytes()
            .to_vec(),
        (topic::REGION, Object::IoPortRange(p)) => encode_all(
            &[RegionInfo {
                kind: RegionInfo::PORTS,
                flags: 0,
                base: u64::from(p.ports.base()),
                len: u64::from(p.ports.len()),
            }],
            RegionInfo::encode,
        ),
        (topic::ACCOUNT_STATS, Object::Account(a)) => {
            encode_all(&[a.stats()], AccountStats::encode)
        }
        (topic::PROCESSES, Object::Account(a)) => {
            encode_all(&process::records(a), ProcessRecord::encode)
        }
        (topic::PROVENANCES, Object::Account(a)) => {
            encode_all(&process::provenances(a), ProvenanceRecord::encode)
        }
        (topic::ACCOUNTS, Object::Account(a)) => {
            encode_all(&process::accounts(a), AccountStats::encode)
        }
        (topic::SYSTEM, Object::Account(a)) => {
            if a.parent.is_some() {
                return Err(cx.deny(
                    h as u32,
                    rights::INSPECT,
                    Some(&handle),
                    Error::AccessDenied,
                ));
            }
            encode_all(&[system_stats(a)], SystemStats::encode)
        }
        (topic::REFUSALS, Object::Account(a)) => {
            encode_all(&account::refusals(a), vros_abi::Refusal::encode)
        }
        (
            topic::DENIALS
            | topic::PROVENANCE
            | topic::PROCESS
            | topic::CPUS
            | topic::BOOT
            | topic::THREAD_CPU
            | topic::ACCOUNT_STATS
            | topic::PROCESSES
            | topic::PROVENANCES
            | topic::ACCOUNTS
            | topic::SYSTEM
            | topic::REFUSALS
            | topic::REGION
            | topic::DMA_FAULTS
            | topic::RESERVATION,
            _,
        ) => return Err(cx.wrong_type(h, rights::INSPECT, &handle)),
        _ => return Err(Error::InvalidArgument),
    };
    let cap = usize::try_from(cap).map_err(|_| Error::InvalidArgument)?;
    let len = bytes.len().min(cap).min(MAX_INSPECT);
    cx.process.vm().write(buf, &bytes[..len])?;
    Ok(bytes.len())
}

fn system_stats(root: &Account) -> SystemStats {
    let frames = vros_keel::frames::stats();
    let stats = root.stats();
    SystemStats {
        uptime_ns: clock::now_ns(),
        cpus: sched::online_count() as u64,
        memory_total: frames.total * 4096,
        memory_free: frames.free * 4096,
        commit_limit: stats.limits.memory_commit,
        committed: stats.committed,
        processes: stats.processes,
        threads: stats.threads,
        interrupts: sched::interrupt_count(),
        wakeups: stats.wakeups,
        kernel_bytes: (frames.total - frames.free)
            .saturating_sub(vros_keel::user::user_pages())
            .saturating_add(frames.metadata)
            * 4096,
    }
}

/// Most bytes one `mo_read` / `mo_write` copies.
const MAX_MO_COPY: usize = 64 * 1024;

fn mo_read(cx: &Cx, h: u64, offset: u64, buf: u64, len: u64) -> Result<usize, Error> {
    let mo = cx.memory(h, rights::READ)?;
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l <= MAX_MO_COPY)
        .ok_or(Error::InvalidArgument)?;
    let mut bytes = alloc::vec![0u8; len];
    mo.read(offset, &mut bytes)?;
    cx.process.vm().write(buf, &bytes)?;
    Ok(len)
}

fn mo_copy(cx: &Cx, h: u64, offset: u64, len: u64) -> Result<usize, Error> {
    let src = cx.memory(h, rights::READ)?;
    let executable = cx.get(h, rights::READ)?.rights & rights::EXECUTE != 0;
    if offset.checked_add(len).is_none_or(|end| end > src.size()) || len == 0 {
        return Err(Error::InvalidArgument);
    }
    let dst = MemoryObject::made_by(cx.process.account(), len, Some(cx.process.memory.clone()))?;
    let mut page = alloc::vec![0u8; 4096];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(4096) as usize;
        src.read(offset + done, &mut page[..n])?;
        dst.write(done, &page[..n])?;
        done += n as u64;
    }
    let object = Object::Memory(dst);
    let rights = if executable {
        // Never writable: what may run must not change.
        rights::READ
            | rights::MAP
            | rights::EXECUTE
            | rights::DUPLICATE
            | rights::TRANSFER
            | rights::INSPECT
    } else {
        object::default_rights(&object)
    };
    cx.process.add_handle(object, rights).map(|v| v as usize)
}

fn mo_write(cx: &Cx, h: u64, offset: u64, buf: u64, len: u64) -> Result<usize, Error> {
    let mo = cx.memory(h, rights::WRITE)?;
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l <= MAX_MO_COPY)
        .ok_or(Error::InvalidArgument)?;
    let mut bytes = alloc::vec![0u8; len];
    cx.process.vm().read(buf, &mut bytes)?;
    mo.write(offset, &bytes)?;
    Ok(len)
}

fn perms(bits: u64) -> Result<Perms, Error> {
    if bits & !(perm::READ | perm::WRITE | perm::EXECUTE) != 0 || bits & perm::READ == 0 {
        return Err(Error::InvalidArgument);
    }
    Ok(Perms {
        write: bits & perm::WRITE != 0,
        exec: bits & perm::EXECUTE != 0,
    })
}

fn vm_map(cx: &Cx, h: u64, offset: u64, len: u64, bits: u64) -> Result<usize, Error> {
    let wanted = perms(bits)?;
    let needed = rights::MAP
        | rights::READ
        | if wanted.write { rights::WRITE } else { 0 }
        | if wanted.exec { rights::EXECUTE } else { 0 };
    let mo = cx.memory(h, needed)?;
    // Later `vm_protect` may go up to what the handle allowed.
    let held = cx.get(h, needed)?.rights;
    let max = Perms {
        write: held & rights::WRITE != 0,
        exec: held & rights::EXECUTE != 0,
    };
    cx.process
        .vm()
        .map(mo, offset, len, wanted, max, None)
        .map(|addr| addr as usize)
}

fn port_args(offset: u64, width: u64) -> Result<(u16, u16), Error> {
    Ok((
        u16::try_from(offset).map_err(|_| Error::InvalidArgument)?,
        u16::try_from(width).map_err(|_| Error::InvalidArgument)?,
    ))
}

fn mmio_map(cx: &Cx, h: u64, bits: u64) -> Result<usize, Error> {
    let wanted = perms(bits)?;
    if wanted.exec {
        return Err(Error::InvalidArgument);
    }
    let needed = rights::MAP | rights::READ | if wanted.write { rights::WRITE } else { 0 };
    let region = cx.mmio_region(h, needed)?;
    let held = cx.get(h, needed)?.rights;
    let max = Perms {
        write: held & rights::WRITE != 0,
        exec: false,
    };
    cx.process
        .vm()
        .map_device(region, wanted, max)
        .map(|addr| addr as usize)
}

fn vm_unmap(cx: &Cx, addr: u64, len: u64) -> Result<usize, Error> {
    let generation = cx.process.vm().unmap(addr, len)?;
    // When this returns, no thread of the process can reach the old pages,
    // so the range can be reused at once.
    vros_keel::tlb::wait(generation);
    Ok(0)
}

fn vm_protect(cx: &Cx, addr: u64, len: u64, bits: u64) -> Result<usize, Error> {
    let wanted = perms(bits)?;
    let generation = cx.process.vm().protect(addr, len, wanted)?;
    // Other CPUs may still hold the old permissions until they flush.
    vros_keel::tlb::wait(generation);
    Ok(0)
}

fn channel_create(cx: &Cx, out: u64) -> Result<usize, Error> {
    let (a, b) = Endpoint::pair();
    let ha = cx.add(Object::Channel(a))? as u32;
    let hb = match cx.add(Object::Channel(b)) {
        Ok(h) => h as u32,
        Err(e) => {
            drop(cx.process.take_handle(ha));
            return Err(e);
        }
    };
    let mut bytes = [0u8; 8];
    bytes[..4].copy_from_slice(&ha.to_le_bytes());
    bytes[4..].copy_from_slice(&hb.to_le_bytes());
    if let Err(e) = cx.process.vm().write(out, &bytes) {
        drop((cx.process.take_handle(ha), cx.process.take_handle(hb)));
        return Err(e);
    }
    Ok(0)
}

/// Builds the message `args` describes: copies its bytes and moves its
/// handles out of the caller's table (they are consumed even if sending
/// then fails). Each handle needs `TRANSFER`; neither end of `through`'s
/// channel may be sent through it.
fn build_message(cx: &Cx, through: &Endpoint, args: &MessageArgs) -> Result<Message, Error> {
    let len = args.bytes_len as usize;
    let count = args.handles_len as usize;
    if len > MESSAGE_BYTES_MAX || count > MESSAGE_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| Error::OutOfMemory)?;
    bytes.resize(len, 0);
    cx.process.vm().read(args.bytes, &mut bytes)?;
    let mut raw = [0u8; 4 * MESSAGE_HANDLES_MAX];
    cx.process.vm().read(args.handles, &mut raw[..4 * count])?;
    let values: Vec<u32> = raw[..4 * count]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    for (i, &v) in values.iter().enumerate() {
        let h = cx.get(u64::from(v), rights::TRANSFER)?;
        let loops = matches!(&h.object, Object::Channel(e) if e.same_channel(through));
        if loops || values[..i].contains(&v) {
            return Err(Error::InvalidArgument);
        }
    }
    let handles: Vec<Handle> = values
        .iter()
        .filter_map(|&v| cx.process.take_handle(v))
        .collect();
    Message::new(bytes, handles, cx.process.pid, cx.process.account())
}

fn read_message_args(cx: &Cx, ptr: u64, len: u64) -> Result<MessageArgs, Error> {
    read_record::<{ MessageArgs::SIZE }>(cx, ptr, len).map(|b| MessageArgs::decode(&b))
}

fn write_message_args(cx: &Cx, ptr: u64, args: &MessageArgs) -> Result<(), Error> {
    let mut b = [0u8; MessageArgs::SIZE];
    args.encode(&mut b);
    cx.process.vm().write(ptr, &b)
}

fn channel_send(cx: &Cx, h: u64, ptr: u64, len: u64) -> Result<usize, Error> {
    let ep = cx.channel(h, rights::WRITE)?;
    let args = read_message_args(cx, ptr, len)?;
    if args.reply_to != 0 {
        reply(cx, &ep, &args)?;
    } else {
        ep.send(build_message(cx, &ep, &args)?, false)?;
    }
    Ok(0)
}

/// Answers call `args.reply_to` with the message `args` describes.
fn reply(cx: &Cx, ep: &Endpoint, args: &MessageArgs) -> Result<(), Error> {
    let msg = build_message(cx, ep, args)?;
    // Answering a call ends the billing to its caller.
    cx.thread.end_donation();
    ep.reply(args.reply_to, msg)
}

/// Hands a received message to the caller: bytes and handle values into
/// the buffers, kernel-stamped sender ids into the output fields. A call
/// bills this thread to the caller until it replies.
fn deliver(cx: &Cx, ptr: u64, mut args: MessageArgs, msg: Message) -> Result<usize, Error> {
    args.call_id = msg.call_id;
    args.sender_pid = msg.sender_pid;
    args.sender_account = msg.sender_account.id;
    args.actual_bytes = msg.bytes.len() as u32;
    args.actual_handles = msg.handles.len() as u32;
    cx.process.vm().write(args.bytes, &msg.bytes)?;
    let mut values = [0u8; 4 * MESSAGE_HANDLES_MAX];
    let mut placed = 0;
    let mut result = Ok(());
    for h in &msg.handles {
        match cx.process.add_handle(h.object.clone(), h.rights) {
            Ok(v) => {
                values[4 * placed..4 * placed + 4].copy_from_slice(&v.to_le_bytes());
                placed += 1;
            }
            Err(e) => {
                // The rest are closed; the receiver hit its handle limit.
                result = Err(e);
                break;
            }
        }
    }
    args.actual_handles = placed as u32;
    cx.process.vm().write(args.handles, &values[..4 * placed])?;
    if msg.call_id != 0 {
        cx.thread.take_donation(msg.sender_account.clone());
    }
    write_message_args(cx, ptr, &args)?;
    result.map(|()| msg.bytes.len())
}

fn too_small(cx: &Cx, ptr: u64, mut args: MessageArgs, bytes: usize, handles: usize) -> Error {
    args.actual_bytes = bytes as u32;
    args.actual_handles = handles as u32;
    match write_message_args(cx, ptr, &args) {
        Ok(()) => Error::BufferTooSmall,
        Err(e) => e,
    }
}

fn channel_recv(cx: &Cx, h: u64, ptr: u64, len: u64, deadline_ns: u64) -> Result<usize, Error> {
    let args = read_message_args(cx, ptr, len)?;
    // Replying first (a server's reply and next receive in one call) also
    // needs the right to send.
    let needed = if args.reply_to != 0 {
        rights::READ | rights::WRITE
    } else {
        rights::READ
    };
    let ep = cx.channel(h, needed)?;
    if args.reply_to != 0 {
        reply(cx, &ep, &args)?;
    }
    let max_bytes = (args.bytes_cap as usize).min(MESSAGE_BYTES_MAX);
    let max_handles = (args.handles_cap as usize).min(MESSAGE_HANDLES_MAX);
    match ep.recv(max_bytes, max_handles, deadline(deadline_ns)) {
        Ok(msg) => deliver(cx, ptr, args, msg),
        Err(RecvError::TooSmall(b, n)) => Err(too_small(cx, ptr, args, b, n)),
        Err(RecvError::Failed(e)) => Err(e),
    }
}

/// Most call ids one `channel_orphans` writes.
const ORPHANS_MAX: usize = 256;

fn channel_orphans(cx: &Cx, h: u64, out: u64, cap: u64) -> Result<usize, Error> {
    let ep = cx.channel(h, rights::READ | rights::WRITE)?;
    let ids = ep.orphans();
    let n = ids.len().min(cap as usize).min(ORPHANS_MAX);
    let mut bytes = Vec::with_capacity(8 * n);
    for id in &ids[..n] {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    cx.process.vm().write(out, &bytes)?;
    Ok(ids.len())
}

fn channel_call(cx: &Cx, h: u64, ptr: u64, len: u64, deadline_ns: u64) -> Result<usize, Error> {
    let ep = cx.channel(h, rights::READ | rights::WRITE)?;
    let args = read_message_args(cx, ptr, len)?;
    if args.reply_to != 0 {
        return Err(Error::InvalidArgument);
    }
    let msg = build_message(cx, &ep, &args)?;
    let reply = ep.call(msg, deadline(deadline_ns))?;
    let fits = reply.bytes.len() <= (args.bytes_cap as usize).min(MESSAGE_BYTES_MAX)
        && reply.handles.len() <= (args.handles_cap as usize).min(MESSAGE_HANDLES_MAX);
    if !fits {
        // The reply is dropped: callers size their buffers for it.
        return Err(too_small(
            cx,
            ptr,
            args,
            reply.bytes.len(),
            reply.handles.len(),
        ));
    }
    deliver(cx, ptr, args, reply)
}
