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
use vros_rt::{Denial, Error, WaitResult, clock_ns, nr, println, rights, signal, startup, topic};

vros_rt::entry!(main);

type Outcome = Result<(), &'static str>;

/// Denials the capability tests provoked on purpose, in order.
struct Ctx {
    expected: [(u32, u32, Error); 32],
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
    ("caps::every_denial_recorded", denials_recorded),
    ("threads::create_start_exit", threads_run),
    ("time::timer_fires_on_time", timer_on_time),
    ("wait::waitset_reports_ready", waitset_ready),
    ("sched::fair_share_between_equal_threads", fair_share),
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
static SPINS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

extern "C" fn spin(i: usize) -> ! {
    while !STOP.load(Ordering::Relaxed) {
        SPINS[i & 1].fetch_add(1, Ordering::Relaxed);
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
    let timer = ok_or(sys::timer_create(), "timer_create failed")?;
    let start = clock_ns();
    ok_or(
        sys::timer_set(timer, start + 300_000_000, 0),
        "timer_set failed",
    )?;
    ok_or(
        sys::object_wait_one(timer, signal::SIGNALED, ms_from_now(10_000)),
        "timer did not fire",
    )?;
    let woke_ms = (clock_ns() - start) / 1_000_000;
    STOP.store(true, Ordering::Relaxed);
    println!(
        "measure: user::fair_share_window_ms {woke_ms} spins {} {}",
        SPINS[0].load(Ordering::Relaxed),
        SPINS[1].load(Ordering::Relaxed)
    );
    let mut cpu = [0u64; 2];
    for (i, &t) in threads.iter().enumerate() {
        ok_or(
            sys::object_wait_one(t, signal::TERMINATED, ms_from_now(5000)),
            "spinner did not stop",
        )?;
        cpu[i] = ok_or(sys::thread_cpu_ns(t), "cannot read thread CPU time")?;
        ok_or(sys::handle_close(t), "close failed")?;
    }
    ok_or(sys::handle_close(timer), "close failed")?;
    let ratio_permille = cpu[0].max(cpu[1]) * 1000 / cpu[0].min(cpu[1]).max(1);
    println!(
        "measure: user::fair_share_cpu_ms {} {} (ratio {}.{:03})",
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
    let mut cx = Ctx {
        expected: [(0, 0, Error::UnknownCall); 32],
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
