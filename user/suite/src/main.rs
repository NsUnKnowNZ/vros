//! `suite`: the user-space test program of the suite image (runs in place of
//! `init`). Prints one line per test, `test: user::<name> ... ok` or
//! `test: user::<name> ... FAILED: <why>`, then `tests: user: <n> passed, <m>
//! failed`, and exits with 0 only if every test passed. Measurements are
//! printed as `measure: user::<name> <value>` for `cargo xtask test`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vros_rt::sys::{self, Handle, ThreadStack};
use vros_rt::{
    Denial, Error, WaitResult, clock_ns, nr, perm, println, rights, signal, startup, topic,
};

vros_rt::entry!(main);

mod control;
mod devices;
mod ipc;
mod procs;
mod random;
mod reserve;
mod tls;

type Outcome = Result<(), &'static str>;

/// Denials the capability tests provoked on purpose, in order.
struct Ctx {
    expected: [(u32, u32, Error); 64],
    count: usize,
}

impl Ctx {
    /// Checks that `result` is the error `want`, and remembers the denial
    /// the kernel should have recorded for it.
    fn denied<T>(
        &mut self,
        result: Result<T, Error>,
        call: usize,
        handle: Handle,
        want: Error,
    ) -> Outcome {
        match result {
            Err(e) if e == want => {
                if self.count < self.expected.len() {
                    self.expected[self.count] = (call as u32, handle, want);
                }
                self.count += 1;
                Ok(())
            }
            Err(_) => Err("refused with the wrong error"),
            Ok(_) => Err("call that should be refused succeeded"),
        }
    }
}

type Test = (&'static str, fn(&mut Ctx) -> Outcome);

const TESTS: &[Test] = &[
    ("caps::startup_handles", startup_handles),
    ("caps::bad_handle_refused", bad_handle),
    ("caps::missing_right_refused", missing_right),
    ("caps::no_right_escalation", no_escalation),
    ("caps::wrong_type_refused", wrong_type),
    ("caps::closed_handle_refused", closed_handle),
    ("memory::over_commit_refused", over_commit),
    ("memory::rights_limit_mappings", mapping_rights),
    ("memory::mapped_writes_reach_object", mapped_writes),
    ("memory::copies_keep_execute_never_write", mo_copies),
    ("memory::unmapped_access_ends_thread", unmapped_access),
    ("threads::create_start_exit", threads_run),
    ("threads::tls_keys_are_per_thread", tls::keys_are_per_thread),
    ("threads::rt_spawn_and_join", tls::rt_spawn_and_join),
    (
        "threads::rt_detached_stacks_are_freed",
        tls::rt_detached_stacks_are_freed,
    ),
    ("time::timer_fires_on_time", timer_on_time),
    ("wait::waitset_reports_ready", waitset_ready),
    ("sched::fair_share_between_equal_threads", fair_share),
    ("sched::reservation_admission", reserve::admission),
    (
        "sched::reserved_wakes_on_time_under_load",
        reserve::wakes_on_time,
    ),
    (
        "sched::reservation_budget_enforced",
        reserve::budget_enforced,
    ),
    ("accounts::create_and_limit", procs::accounts_and_limits),
    (
        "process::spawn_records_provenance",
        procs::spawn_records_provenance,
    ),
    ("process::spawn_needs_rights", procs::spawn_needs_rights),
    ("process::intents_are_one_shot", procs::intents_are_one_shot),
    (
        "process::exec_grant_makes_runnable_copies",
        procs::exec_grant_makes_runnable_copies,
    ),
    (
        "process::record_cpu_and_memory",
        procs::record_cpu_and_memory,
    ),
    (
        "process::kill_ends_every_thread",
        procs::kill_ends_every_thread,
    ),
    ("accounts::thread_limit", procs::thread_limit),
    ("accounts::process_limit", procs::process_limit),
    (
        "accounts::move_between_accounts",
        procs::move_between_accounts,
    ),
    ("accounts::commit_limit_64mib", procs::commit_limit),
    ("accounts::cpu_quota_20pct", procs::cpu_quota),
    (
        "sched::background_runs_when_fair_cannot",
        control::background_class,
    ),
    (
        "accounts::suspend_resume_and_kill",
        control::suspend_and_kill,
    ),
    (
        "accounts::charges_bill_the_client",
        control::charges_bill_the_client,
    ),
    ("accounts::accounts_topic", control::accounts_topic),
    ("ipc::bytes_and_handles", ipc::bytes_and_handles),
    ("ipc::bounded_and_charged", ipc::bounded_and_charged),
    ("ipc::recv_deadline_and_size", ipc::recv_deadline_and_size),
    ("ipc::call_billing_and_round_trip", ipc::call_and_benchmark),
    (
        "ipc::orphans_listed_and_answered",
        ipc::orphans_listed_and_answered,
    ),
    ("futex::wait_and_wake", ipc::futex_wait_wake),
    ("process::layout_is_randomised", procs::layout_is_randomised),
    ("random::random_bytes", random::random_bytes),
    ("devices::pci_config_access", devices::pci_config_access),
    ("devices::bars_and_ports", devices::bars_and_ports),
    ("devices::interrupts", devices::interrupts),
    ("devices::dma_through_iommu", devices::dma_through_iommu),
    ("devices::function_reset", devices::function_reset),
    // Last: every call refused above must be in the denials ring.
    ("caps::every_denial_recorded", denials_recorded),
];

static STACKS: [ThreadStack<16384>; 8] = [const { ThreadStack::new() }; 8];

fn stack() -> Result<usize, &'static str> {
    STACKS
        .iter()
        .find_map(|s| s.take())
        .ok_or("out of thread stacks")
}

fn ms_from_now(ms: u64) -> u64 {
    clock_ns() + ms * 1_000_000
}

fn ok_or<T>(r: Result<T, Error>, why: &'static str) -> Result<T, &'static str> {
    r.map_err(|_| why)
}

fn startup_handles(_: &mut Ctx) -> Outcome {
    let (kind, r) = ok_or(sys::handle_info(startup::PROCESS), "no process handle")?;
    if kind != vros_rt::object_type::PROCESS || r != rights::ALL {
        return Err("start-up process handle has the wrong type or rights");
    }
    let (kind, _) = ok_or(sys::handle_info(startup::ACCOUNT), "no account handle")?;
    (kind == vros_rt::object_type::ACCOUNT)
        .then_some(())
        .ok_or("start-up account handle has the wrong type")
}

fn bad_handle(cx: &mut Ctx) -> Outcome {
    cx.denied(
        sys::handle_info(0x0BAD),
        nr::HANDLE_INFO,
        0x0BAD,
        Error::BadHandle,
    )?;
    cx.denied(
        sys::object_signal(0, 0, signal::SIGNALED),
        nr::OBJECT_SIGNAL,
        0,
        Error::BadHandle,
    )
}

fn missing_right(cx: &mut Ctx) -> Outcome {
    let e = ok_or(sys::event_create(), "event_create failed")?;
    let wait_only = ok_or(sys::handle_duplicate(e, rights::WAIT), "duplicate failed")?;
    cx.denied(
        sys::object_signal(wait_only, 0, signal::SIGNALED),
        nr::OBJECT_SIGNAL,
        wait_only,
        Error::AccessDenied,
    )?;
    // The original still works.
    ok_or(
        sys::object_signal(e, 0, signal::SIGNALED),
        "full handle refused",
    )?;
    ok_or(sys::handle_close(wait_only), "close failed")?;
    ok_or(sys::handle_close(e), "close failed")
}

fn no_escalation(cx: &mut Ctx) -> Outcome {
    let e = ok_or(sys::event_create(), "event_create failed")?;
    let weak = ok_or(
        sys::handle_duplicate(e, rights::WAIT | rights::DUPLICATE),
        "duplicate failed",
    )?;
    cx.denied(
        sys::handle_duplicate(weak, rights::WAIT | rights::SIGNAL),
        nr::HANDLE_DUPLICATE,
        weak,
        Error::AccessDenied,
    )?;
    let no_dup = ok_or(sys::handle_duplicate(e, rights::WAIT), "duplicate failed")?;
    cx.denied(
        sys::handle_duplicate(no_dup, rights::WAIT),
        nr::HANDLE_DUPLICATE,
        no_dup,
        Error::AccessDenied,
    )?;
    for h in [no_dup, weak, e] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

fn wrong_type(cx: &mut Ctx) -> Outcome {
    let e = ok_or(sys::event_create(), "event_create failed")?;
    cx.denied(
        sys::timer_set(e, ms_from_now(1), 0),
        nr::TIMER_SET,
        e,
        Error::WrongType,
    )?;
    cx.denied(sys::thread_start(e), nr::THREAD_START, e, Error::WrongType)?;
    ok_or(sys::handle_close(e), "close failed")
}

fn closed_handle(cx: &mut Ctx) -> Outcome {
    let e = ok_or(sys::event_create(), "event_create failed")?;
    ok_or(sys::handle_close(e), "close failed")?;
    cx.denied(
        sys::object_signal(e, 0, signal::SIGNALED),
        nr::OBJECT_SIGNAL,
        e,
        Error::BadHandle,
    )?;
    // A new handle may reuse the slot but must not answer to the old value.
    let e2 = ok_or(sys::event_create(), "event_create failed")?;
    if e2 == e {
        return Err("closed handle value handed out again");
    }
    cx.denied(sys::handle_close(e), nr::HANDLE_CLOSE, e, Error::BadHandle)?;
    ok_or(sys::handle_close(e2), "close failed")
}

fn denials_recorded(cx: &mut Ctx) -> Outcome {
    let mut buf = [0u8; 64 * Denial::SIZE];
    let len = ok_or(
        sys::object_inspect(startup::PROCESS, topic::DENIALS, &mut buf),
        "cannot read the denials ring",
    )?;
    let n = len / Denial::SIZE;
    println!("measure: user::denials_expected {}", cx.count);
    println!("measure: user::denials_recorded {n}");
    if n != cx.count || cx.count > cx.expected.len() {
        return Err("denials ring does not hold exactly the refused calls");
    }
    for (bytes, &(call, handle, error)) in buf
        .as_chunks::<{ Denial::SIZE }>()
        .0
        .iter()
        .zip(&cx.expected[..n])
    {
        let d = Denial::decode(bytes);
        if d.call != call || d.handle != handle || d.error != error as u32 || d.time_ns == 0 {
            return Err("a denial record does not match the refused call");
        }
    }
    Ok(())
}

fn over_commit(cx: &mut Ctx) -> Outcome {
    // 60 GiB: within the size limit, far beyond any test machine's memory.
    cx.denied(
        sys::mo_create(60 << 30),
        nr::MO_CREATE,
        0,
        Error::OutOfMemory,
    )
}

fn mapping_rights(cx: &mut Ctx) -> Outcome {
    let mo = ok_or(sys::mo_create(4096), "mo_create failed")?;
    let (kind, r) = ok_or(sys::handle_info(mo), "handle_info failed")?;
    if kind != vros_rt::object_type::MEMORY || r & rights::EXECUTE != 0 {
        return Err("a new memory object came with EXECUTE");
    }
    cx.denied(
        sys::vm_map(mo, 0, 4096, perm::READ | perm::EXECUTE),
        nr::VM_MAP,
        mo,
        Error::AccessDenied,
    )?;
    let ro = ok_or(
        sys::handle_duplicate(mo, rights::READ | rights::MAP),
        "duplicate failed",
    )?;
    cx.denied(
        sys::vm_map(ro, 0, 4096, perm::READ | perm::WRITE),
        nr::VM_MAP,
        ro,
        Error::AccessDenied,
    )?;
    let mut m = ok_or(sys::vm_map(ro, 0, 4096, perm::READ), "read-only map failed")?;
    if m.protect(perm::READ | perm::WRITE) != Err(Error::AccessDenied) {
        return Err("read-only mapping could be made writable");
    }
    if m.bytes()[0] != 0 {
        return Err("fresh memory is not zero");
    }
    ok_or(m.unmap(), "unmap failed")?;
    ok_or(sys::handle_close(ro), "close failed")?;
    ok_or(sys::handle_close(mo), "close failed")
}

/// `mo_copy`: a copy of an executable object (the program's own image) is
/// executable and read-only; a copy of a plain object is plain.
fn mo_copies(cx: &mut Ctx) -> Outcome {
    let exec = ok_or(
        sys::mo_copy(startup::IMAGE, 0, 4096),
        "copy of the image failed",
    )?;
    let (_, r) = ok_or(sys::handle_info(exec), "handle_info failed")?;
    if r & rights::EXECUTE == 0 || r & rights::WRITE != 0 {
        return Err("a copy of executable memory is not execute-only");
    }
    let mut head = [0u8; 4];
    ok_or(sys::mo_read(exec, 0, &mut head), "mo_read failed")?;
    if head != *b"\x7fELF" {
        return Err("the copy does not hold the image's bytes");
    }
    cx.denied(
        sys::mo_write(exec, 0, b"x"),
        nr::MO_WRITE,
        exec,
        Error::AccessDenied,
    )
    .map_err(|_| "an executable copy was writable")?;
    let plain = ok_or(sys::mo_create(8192), "mo_create failed")?;
    ok_or(sys::mo_write(plain, 4000, b"data"), "mo_write failed")?;
    let copy = ok_or(sys::mo_copy(plain, 4000, 4), "copy failed")?;
    let (_, r) = ok_or(sys::handle_info(copy), "handle_info failed")?;
    ok_or(sys::mo_read(copy, 0, &mut head), "mo_read failed")?;
    if r & rights::EXECUTE != 0 || head != *b"data" {
        return Err("a plain copy is executable or wrong");
    }
    if sys::mo_copy(plain, 8000, 4096).is_ok() {
        return Err("a copy past the end was allowed");
    }
    for h in [exec, plain, copy] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

fn mapped_writes(_: &mut Ctx) -> Outcome {
    let mo = ok_or(sys::mo_create(3 * 4096), "mo_create failed")?;
    let mut m = ok_or(
        sys::vm_map(mo, 0, 3 * 4096, perm::READ | perm::WRITE),
        "map failed",
    )?;
    m.bytes_mut()[0] = 0xA5;
    m.bytes_mut()[4100] = 0x5A;
    let mut b = [0u8; 2];
    ok_or(sys::mo_read(mo, 0, &mut b[..1]), "mo_read failed")?;
    ok_or(sys::mo_read(mo, 4100, &mut b[1..]), "mo_read failed")?;
    if b != [0xA5, 0x5A] {
        return Err("writes through a mapping did not reach the object");
    }
    ok_or(sys::mo_write(mo, 8200, b"vros"), "mo_write failed")?;
    if &m.bytes()[8200..8204] != b"vros" {
        return Err("mo_write is not visible through the mapping");
    }
    // A second mapping of the same object shares its pages.
    let other = ok_or(sys::vm_map(mo, 4096, 4096, perm::READ), "second map failed")?;
    if other.bytes()[4] != 0x5A {
        return Err("second mapping does not share the object's pages");
    }
    // Mappings never touch: an unmapped guard page lies between them.
    let (a, b) = (m.addr(), other.addr());
    if (b > a && b < a + 4 * 4096) || (a > b && a < b + 2 * 4096) {
        return Err("two mappings have no guard page between them");
    }
    ok_or(other.unmap(), "unmap failed")?;
    ok_or(m.unmap(), "unmap failed")?;
    if sys::mo_resize(mo, 4096).is_err() {
        return Err("unmapped object cannot shrink");
    }
    ok_or(sys::handle_close(mo), "close failed")
}

static VICTIM_ADDR: AtomicU64 = AtomicU64::new(0);
static VICTIM_READS: AtomicU64 = AtomicU64::new(0);
static UNMAPPED: AtomicBool = AtomicBool::new(false);
static VICTIM_SURVIVED: AtomicBool = AtomicBool::new(false);

/// Maps a page and keeps reading it (so its CPU holds the translation)
/// until told the page is gone; one more read must then fault.
extern "C" fn victim(_: usize) -> ! {
    let Ok(mo) = sys::mo_create(4096) else {
        sys::thread_exit(1)
    };
    let Ok(m) = sys::vm_map(mo, 0, 4096, perm::READ) else {
        sys::thread_exit(1)
    };
    VICTIM_ADDR.store(m.addr() as u64, Ordering::SeqCst);
    loop {
        let v = core::hint::black_box(m.bytes())[0];
        VICTIM_READS.fetch_add(1 + u64::from(v), Ordering::SeqCst);
        if UNMAPPED.load(Ordering::SeqCst) {
            let v = core::hint::black_box(m.bytes())[0];
            VICTIM_SURVIVED.store(true, Ordering::SeqCst);
            sys::thread_exit(i32::from(v))
        }
    }
}

fn unmapped_access(_: &mut Ctx) -> Outcome {
    let t = ok_or(
        sys::thread_create(victim, stack()?, 0),
        "thread_create failed",
    )?;
    // On several CPUs, keep the victim on the last one, spinning, so the
    // unmap has to reach another CPU's TLB.
    let _ = sys::thread_set_affinity(t, 1 << 3);
    ok_or(sys::thread_start(t), "thread_start failed")?;
    let deadline = ms_from_now(5000);
    while VICTIM_READS.load(Ordering::SeqCst) < 1000 {
        if clock_ns() > deadline {
            return Err("victim did not start reading");
        }
        sys::thread_yield();
    }
    let addr = VICTIM_ADDR.load(Ordering::SeqCst) as usize;
    ok_or(sys::vm_unmap(addr, 4096), "vm_unmap failed")?;
    UNMAPPED.store(true, Ordering::SeqCst);
    ok_or(
        sys::object_wait_one(t, signal::TERMINATED, ms_from_now(5000)),
        "victim did not end",
    )?;
    if VICTIM_SURVIVED.load(Ordering::SeqCst) {
        return Err("a page was still readable after vm_unmap returned");
    }
    ok_or(sys::handle_close(t), "close failed")
}

extern "C" fn signal_and_exit(event: usize) -> ! {
    let _ = sys::object_signal(event as Handle, 0, signal::SIGNALED);
    sys::thread_exit(7)
}

fn threads_run(_: &mut Ctx) -> Outcome {
    let e = ok_or(sys::event_create(), "event_create failed")?;
    let t = ok_or(
        sys::thread_create(signal_and_exit, stack()?, e as usize),
        "thread_create failed",
    )?;
    ok_or(sys::thread_start(t), "thread_start failed")?;
    if sys::thread_start(t) != Err(Error::InvalidArgument) {
        return Err("a thread could be started twice");
    }
    ok_or(
        sys::object_wait_one(e, signal::SIGNALED, ms_from_now(5000)),
        "thread did not signal within 5 s",
    )?;
    ok_or(
        sys::object_wait_one(t, signal::TERMINATED, ms_from_now(5000)),
        "thread did not exit within 5 s",
    )?;
    ok_or(sys::handle_close(t), "close failed")?;
    ok_or(sys::handle_close(e), "close failed")
}

fn timer_on_time(_: &mut Ctx) -> Outcome {
    let t = ok_or(sys::timer_create(), "timer_create failed")?;
    let mut worst = 0;
    for _ in 0..5 {
        let deadline = ms_from_now(5);
        ok_or(sys::timer_set(t, deadline, 0), "timer_set failed")?;
        ok_or(
            sys::object_wait_one(t, signal::SIGNALED, ms_from_now(5000)),
            "timer did not fire within 5 s",
        )?;
        let now = clock_ns();
        if now < deadline {
            return Err("timer fired early");
        }
        worst = worst.max((now - deadline) / 1000);
    }
    println!("measure: user::timer_5ms_late_us {worst}");
    // A deadline that has passed with no wait at all must time out at once.
    ok_or(sys::timer_set(t, 0, 0), "timer cancel failed")?;
    if sys::object_wait_one(t, signal::SIGNALED, ms_from_now(2)) != Err(Error::TimedOut) {
        return Err("cancelled timer fired");
    }
    ok_or(sys::handle_close(t), "close failed")
}

fn waitset_ready(_: &mut Ctx) -> Outcome {
    let ws = ok_or(sys::waitset_create(), "waitset_create failed")?;
    let a = ok_or(sys::event_create(), "event_create failed")?;
    let b = ok_or(sys::event_create(), "event_create failed")?;
    let t = ok_or(sys::timer_create(), "timer_create failed")?;
    ok_or(sys::waitset_add(ws, a, signal::SIGNALED, 1), "add failed")?;
    ok_or(sys::waitset_add(ws, b, signal::SIGNALED, 2), "add failed")?;
    ok_or(sys::waitset_add(ws, t, signal::SIGNALED, 3), "add failed")?;
    let mut out = [WaitResult::default(); 4];
    if sys::waitset_wait(ws, &mut out, ms_from_now(2)) != Err(Error::TimedOut) {
        return Err("empty wait set did not time out");
    }
    ok_or(sys::object_signal(b, 0, signal::SIGNALED), "signal failed")?;
    let n = ok_or(
        sys::waitset_wait(ws, &mut out, ms_from_now(1000)),
        "no result",
    )?;
    if n != 1 || out[0].key != 2 {
        return Err("wrong member reported for an event");
    }
    ok_or(sys::object_signal(b, signal::SIGNALED, 0), "clear failed")?;
    ok_or(sys::timer_set(t, ms_from_now(3), 0), "timer_set failed")?;
    let n = ok_or(
        sys::waitset_wait(ws, &mut out, ms_from_now(1000)),
        "timer not reported",
    )?;
    if n != 1 || out[0].key != 3 {
        return Err("wrong member reported for a timer");
    }
    for h in [t, b, a, ws] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn spin(_: usize) -> ! {
    while !STOP.load(Ordering::Relaxed) {
        core::hint::spin_loop();
    }
    sys::thread_exit(0)
}

fn fair_share(_: &mut Ctx) -> Outcome {
    let mut threads = [0; 2];
    for (i, t) in threads.iter_mut().enumerate() {
        *t = ok_or(
            sys::thread_create(spin, stack()?, i),
            "thread_create failed",
        )?;
        ok_or(sys::thread_set_affinity(*t, 1), "set_affinity failed")?;
    }
    for &t in &threads {
        ok_or(sys::thread_start(t), "thread_start failed")?;
    }
    // Measure over a window that starts once both spinners have run, so
    // start-up order does not count.
    let cpu_now = |t| ok_or(sys::thread_cpu_ns(t), "cannot read thread CPU time");
    let timer = ok_or(sys::timer_create(), "timer_create failed")?;
    ok_or(
        sys::timer_set(timer, clock_ns() + 20_000_000, 0),
        "timer_set failed",
    )?;
    ok_or(
        sys::object_wait_one(timer, signal::SIGNALED, ms_from_now(10_000)),
        "timer did not fire",
    )?;
    let before = [cpu_now(threads[0])?, cpu_now(threads[1])?];
    let start = clock_ns();
    ok_or(
        sys::timer_set(timer, start + 300_000_000, 0),
        "timer_set failed",
    )?;
    ok_or(
        sys::object_wait_one(timer, signal::SIGNALED, ms_from_now(10_000)),
        "timer did not fire",
    )?;
    let after = [cpu_now(threads[0])?, cpu_now(threads[1])?];
    let window_ms = (clock_ns() - start) / 1_000_000;
    STOP.store(true, Ordering::Relaxed);
    for &t in &threads {
        ok_or(
            sys::object_wait_one(t, signal::TERMINATED, ms_from_now(5000)),
            "spinner did not stop",
        )?;
        ok_or(sys::handle_close(t), "close failed")?;
    }
    ok_or(sys::handle_close(timer), "close failed")?;
    let cpu = [after[0] - before[0], after[1] - before[1]];
    let ratio_permille = cpu[0].max(cpu[1]) * 1000 / cpu[0].min(cpu[1]).max(1);
    println!(
        "measure: user::fair_share_cpu_ms {} {} over {window_ms} ms (ratio {}.{:03})",
        cpu[0] / 1_000_000,
        cpu[1] / 1_000_000,
        ratio_permille / 1000,
        ratio_permille % 1000
    );
    if cpu[0] < 50_000_000 || cpu[1] < 50_000_000 {
        return Err("a spinner got under 50 ms of a 300 ms run");
    }
    (ratio_permille <= 1250)
        .then_some(())
        .ok_or("CPU time of equal threads differs by more than 25%")
}

fn main() -> i32 {
    let arg = vros_rt::startup_arg();
    if arg != 0 {
        return procs::child_main(arg);
    }
    let mut cx = Ctx {
        expected: [(0, 0, Error::UnknownCall); 64],
        count: 0,
    };
    let mut failed = 0;
    for (name, test) in TESTS {
        match test(&mut cx) {
            Ok(()) => println!("test: user::{name} ... ok"),
            Err(why) => {
                failed += 1;
                println!("test: user::{name} ... FAILED: {why}");
            }
        }
    }
    println!(
        "tests: user: {} passed, {failed} failed",
        TESTS.len() - failed
    );
    i32::from(failed != 0)
}
