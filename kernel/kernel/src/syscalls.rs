//! System call handlers (ARCHITECTURE.md §6.2).
//!
//! Every call that names a handle looks it up through [`Cx`], which checks
//! the object type and rights and records each refusal in the calling
//! process's recent-denials ring (ARCHITECTURE.md §6.2: "every denied call
//! is recorded"). Calls refused because a limit was hit are recorded too.

use crate::kprintln;
use crate::log::{self, Source};
use crate::memory::MemoryObject;
use crate::object::{self, Event, Handle, Object, Timer};
use crate::process::{self, Process};
use crate::sched::{self, Thread};
use crate::waitset::WaitSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use vros_abi::{Denial, Error, ProcessRecord, WaitResult, nr, perm, rights, signal, topic};
use vros_keel::syscall::Call;
use vros_keel::user::Perms;
use vros_keel::{clock, cpu, qemu, serial};

/// Longest text accepted by one `log_write`.
const MAX_LOG_WRITE: usize = 4096;
/// Most records returned by one `process_list`.
const MAX_RECORDS: usize = 64;
/// Most entries returned by one `waitset_wait`.
const MAX_WAIT_RESULTS: usize = 64;
/// Most bytes returned by one `object_inspect`.
const MAX_INSPECT: usize = 4096;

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
        self.process
            .handle(value)
            .ok_or_else(|| self.deny(value, needed, None, Error::BadHandle))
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
    memory => Memory(MemoryObject),
    thread => Thread(Thread),
    event => Event(Event),
    waitset => WaitSet(WaitSet),
    timer => Timer(Timer),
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
        nr::CLOCK_GET => Ok(clock::now_ns() as usize),
        nr::PROCESS_LIST => process_list(&cx, a0, a1),
        nr::PROCESS_EXIT => process_exit(cx, a0 as i64),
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
            MemoryObject::new(cx.process.account(), a0).and_then(|mo| cx.add(Object::Memory(mo)))
        }
        nr::MO_RESIZE => cx.memory(a0, rights::WRITE)?.resize(a1).map(|()| 0),
        nr::MO_READ => mo_read(&cx, a0, a1, a2, a3),
        nr::MO_WRITE => mo_write(&cx, a0, a1, a2, a3),
        nr::VM_MAP => vm_map(&cx, a0, a1, a2, a3),
        nr::VM_UNMAP => vm_unmap(&cx, a0, a1),
        nr::VM_PROTECT => vm_protect(&cx, a0, a1, a2),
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

fn process_list(cx: &Cx, ptr: u64, capacity: u64) -> Result<usize, Error> {
    let capacity = usize::try_from(capacity)
        .map_err(|_| Error::InvalidArgument)?
        .min(MAX_RECORDS);
    let records = process::records();
    let mut bytes = [0u8; MAX_RECORDS * ProcessRecord::SIZE];
    let count = records.len().min(capacity);
    for (record, chunk) in records
        .iter()
        .take(count)
        .zip(bytes.as_chunks_mut::<{ ProcessRecord::SIZE }>().0)
    {
        record.encode(chunk);
    }
    cx.process
        .vm()
        .write(ptr, &bytes[..count * ProcessRecord::SIZE])?;
    Ok(records.len())
}

fn process_exit(cx: Cx, code: i64) -> ! {
    let p = cx.process.clone();
    drop(cx);
    p.set_exit_code(code);
    let ms = clock::now_ns() / 1_000_000;
    let record = p.record();
    kprintln!(
        "kernel: {} exited (code {code}) at {ms} ms",
        record.name_str()
    );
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
    let allowed = t.account.affinity() & sched::online_mask();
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

fn object_inspect(cx: &Cx, h: u64, which: u64, buf: u64, cap: u64) -> Result<usize, Error> {
    let handle = cx.lookup(h, rights::INSPECT)?;
    let which = u32::try_from(which).map_err(|_| Error::InvalidArgument)?;
    let fits = matches!(
        (which, &handle.object),
        (topic::DENIALS, Object::Process(_)) | (topic::THREAD_CPU, Object::Thread(_))
    );
    if !fits && matches!(which, topic::DENIALS | topic::THREAD_CPU) {
        return Err(cx.wrong_type(h, rights::INSPECT, &handle));
    }
    let handle = cx.require(h, rights::INSPECT, handle)?;
    let bytes: Vec<u8> = match (which, &handle.object) {
        (topic::DENIALS, Object::Process(p)) => {
            let mut out = Vec::new();
            for d in p.denials() {
                let mut chunk = [0; Denial::SIZE];
                d.encode(&mut chunk);
                out.extend_from_slice(&chunk);
            }
            out
        }
        (topic::THREAD_CPU, Object::Thread(t)) => t.cpu_time_ns().to_le_bytes().to_vec(),
        _ => return Err(Error::InvalidArgument),
    };
    let cap = usize::try_from(cap).map_err(|_| Error::InvalidArgument)?;
    let len = bytes.len().min(cap).min(MAX_INSPECT);
    cx.process.vm().write(buf, &bytes[..len])?;
    Ok(bytes.len())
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
