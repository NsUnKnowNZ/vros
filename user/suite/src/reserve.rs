//! The Reserved scheduling class (ARCHITECTURE.md §5.2): admission control,
//! on-time wake-ups under load, and budget enforcement.

use crate::{Ctx, Outcome, ms_from_now, ok_or};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, clock_ns, nr, println, signal, startup, thread};

static STOP: AtomicBool = AtomicBool::new(false);
/// Worst wake-up lateness seen by `periodic`, in ns.
static WORST_NS: AtomicU64 = AtomicU64::new(0);
/// Wake-ups `periodic` made.
static WAKES: AtomicU64 = AtomicU64::new(0);
/// Each wake-up's lateness, ns.
static LATE: [AtomicU64; 30] = [const { AtomicU64::new(0) }; 30];

const PERIOD_NS: u64 = 10_000_000;
const BUDGET_NS: u64 = 2_000_000;

fn spin(_: usize) {
    while !STOP.load(Ordering::Relaxed) {
        core::hint::spin_loop();
    }
}

/// Joins reservation `arg` (0: stays Fair), then 30 times: sleeps to the
/// next 10 ms mark, records how late it woke, works for 1 ms.
fn periodic(arg: usize) {
    if arg != 0 && sys::thread_reserve(0, arg as Handle).is_err() {
        WAKES.store(u64::MAX, Ordering::Relaxed);
        return;
    }
    let start = clock_ns().next_multiple_of(PERIOD_NS) + PERIOD_NS;
    for k in 0..30 {
        let target = start + k * PERIOD_NS;
        thread::sleep_until(target);
        let late = clock_ns() - target;
        WORST_NS.fetch_max(late, Ordering::Relaxed);
        LATE[k as usize].store(late, Ordering::Relaxed);
        WAKES.fetch_add(1, Ordering::Relaxed);
        let until = clock_ns() + 1_000_000;
        while clock_ns() < until {
            core::hint::spin_loop();
        }
    }
}

/// Joins reservation `arg`, then spins like the others.
fn reserved_spin(arg: usize) {
    if sys::thread_reserve(0, arg as Handle).is_ok() {
        spin(0);
    }
}

/// Starts `n` Fair spinners pinned to CPU 0.
fn spinners<const N: usize>() -> Result<[thread::Thread; N], &'static str> {
    STOP.store(false, Ordering::Relaxed);
    let mut out: [Option<thread::Thread>; N] = [const { None }; N];
    for slot in &mut out {
        let t = ok_or(thread::spawn(0, spin, 0), "spawn failed")?;
        ok_or(
            sys::thread_set_affinity(t.handle(), 1),
            "set_affinity failed",
        )?;
        *slot = Some(t);
    }
    Ok(out.map(|t| t.expect("filled above")))
}

fn stop<const N: usize>(threads: [thread::Thread; N]) -> Outcome {
    STOP.store(true, Ordering::Relaxed);
    for t in threads {
        ok_or(t.join(), "a spinner did not end")?;
    }
    Ok(())
}

pub fn admission(cx: &mut Ctx) -> Outcome {
    let control = startup::SCHED_CONTROL;
    let make = |pct: u64| sys::reservation_create(control, 0, pct * 100_000, 10_000_000);
    let a = ok_or(make(40), "40% refused")?;
    let b = ok_or(make(30), "a further 30% refused")?;
    // 70% of CPU 0 is reserved: 1% more is over the limit (and recorded).
    cx.denied(
        make(1),
        nr::RESERVATION_CREATE,
        control,
        Error::LimitReached,
    )?;
    // Another CPU, if there is one, is untouched.
    if thread::cpus() > 1 {
        let c = ok_or(
            sys::reservation_create(control, 1, 5_000_000, 10_000_000),
            "50% of CPU 1 refused",
        )?;
        ok_or(sys::handle_close(c), "close failed")?;
    }
    // Closing a reservation gives its share back.
    ok_or(sys::handle_close(b), "close failed")?;
    let b = ok_or(make(30), "30% refused after another was closed")?;
    for (budget, period) in [
        (0, 10_000_000),
        (20_000_000, 10_000_000),
        (100_000, 500_000),
    ] {
        if sys::reservation_create(control, 0, budget, period) != Err(Error::InvalidArgument) {
            return Err("a reservation with bad budget or period was not refused");
        }
    }
    if sys::reservation_create(control, 64, 1_000_000, 10_000_000) != Err(Error::InvalidArgument) {
        return Err("a reservation on a missing CPU was not refused");
    }
    let mut stats = [0u8; vros_rt::ReservationStats::SIZE];
    ok_or(
        sys::object_inspect(a, vros_rt::topic::RESERVATION, &mut stats),
        "cannot inspect the reservation",
    )?;
    let s = vros_rt::ReservationStats::decode(&stats);
    if (s.budget_ns, s.period_ns, s.cpu, s.threads) != (4_000_000, 10_000_000, 0, 0) {
        return Err("reservation inspection is wrong");
    }
    for h in [a, b] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// Runs `periodic` on CPU 0 next to four Fair spinners, in a reservation
/// (`reserved`) or not; returns the worst lateness in ns.
fn periodic_under_load(reserved: bool) -> Result<u64, &'static str> {
    let load = spinners::<4>()?;
    let r = if reserved {
        ok_or(
            sys::reservation_create(startup::SCHED_CONTROL, 0, BUDGET_NS, PERIOD_NS),
            "reservation refused",
        )?
    } else {
        0
    };
    WORST_NS.store(0, Ordering::Relaxed);
    WAKES.store(0, Ordering::Relaxed);
    let t = ok_or(thread::spawn(0, periodic, r as usize), "spawn failed")?;
    if !reserved {
        ok_or(
            sys::thread_set_affinity(t.handle(), 1),
            "set_affinity failed",
        )?;
    }
    ok_or(
        sys::object_wait_one(t.handle(), signal::TERMINATED, ms_from_now(10_000)),
        "the periodic thread did not finish",
    )?;
    ok_or(t.join(), "join failed")?;
    stop(load)?;
    if r != 0 {
        ok_or(sys::handle_close(r), "close failed")?;
    }
    match WAKES.load(Ordering::Relaxed) {
        30 => Ok(WORST_NS.load(Ordering::Relaxed)),
        u64::MAX => Err("thread_reserve failed"),
        _ => Err("the periodic thread missed wake-ups"),
    }
}

pub fn wakes_on_time(_: &mut Ctx) -> Outcome {
    let reserved = periodic_under_load(true)?;
    // Which wake-ups were late, for the record: (lateness in us, wake-up).
    let mut late: [(u64, usize); 30] =
        core::array::from_fn(|k| (LATE[k].load(Ordering::Relaxed) / 1000, k));
    late.sort_unstable_by(|a, b| b.cmp(a));
    let over = late.iter().filter(|(us, _)| *us > 1000).count();
    println!(
        "measure: user::reserved_wake_late_worst_us {:?} ({over} of 30 over 1 ms; (us, wake-up))",
        &late[..5]
    );
    let fair = periodic_under_load(false)?;
    println!(
        "measure: user::reserved_wake_late_max_us {} (Fair, same load: {})",
        reserved / 1000,
        fair / 1000
    );
    // A reserved thread preempts Fair ones as soon as it wakes; a Fair one
    // waits for the running slice (3 ms) or longer. The 1 ms bound is
    // checked by the harness with hardware acceleration only (timing under
    // pure emulation is too coarse: on a busy Windows CI host, TCG vCPUs
    // were seen 56 ms late); here only a thread that does not wake counts.
    if reserved > 1_000_000_000 {
        return Err("a reserved thread woke more than 1 s late under load");
    }
    Ok(())
}

pub fn budget_enforced(_: &mut Ctx) -> Outcome {
    let load = spinners::<1>()?;
    let r = ok_or(
        sys::reservation_create(startup::SCHED_CONTROL, 0, BUDGET_NS, PERIOD_NS),
        "reservation refused",
    )?;
    let hog = ok_or(thread::spawn(0, reserved_spin, r as usize), "spawn failed")?;
    let cpu = |t: &thread::Thread| ok_or(sys::thread_cpu_ns(t.handle()), "no CPU time");
    thread::sleep_until(clock_ns() + 30_000_000);
    let before = [cpu(&hog)?, cpu(&load[0])?];
    let start = clock_ns();
    thread::sleep_until(start + 300_000_000);
    let after = [cpu(&hog)?, cpu(&load[0])?];
    let window = clock_ns() - start;
    let mut stats = [0u8; vros_rt::ReservationStats::SIZE];
    ok_or(
        sys::object_inspect(r, vros_rt::topic::RESERVATION, &mut stats),
        "cannot inspect the reservation",
    )?;
    let s = vros_rt::ReservationStats::decode(&stats);
    STOP.store(true, Ordering::Relaxed);
    ok_or(hog.join(), "the reserved spinner did not end")?;
    stop(load)?;
    ok_or(sys::handle_close(r), "close failed")?;
    let pct = |i: usize| (after[i] - before[i]) * 100 / window;
    println!(
        "measure: user::reserved_overrun_share_pct {} (Fair spinner {}; {} periods, {} overruns)",
        pct(0),
        pct(1),
        s.periods,
        s.overruns
    );
    // 20% reserved plus half of the other 80% as a Fair thread: about 60%
    // against 40% (29% seen under TCG on a busy CI host). Unenforced, the
    // reserved spinner would take it all.
    if pct(1) < 20 {
        return Err("the Fair thread got under 20%: the budget was not enforced");
    }
    if pct(0) < 50 {
        return Err("the reserved thread got under 50% (budget plus Fair share)");
    }
    if s.overruns == 0 || s.threads != 1 {
        return Err("overruns or threads not counted");
    }
    Ok(())
}
