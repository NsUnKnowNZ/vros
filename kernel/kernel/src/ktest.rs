//! The in-kernel test suite, run before `init` when the boot configuration
//! sets `kernel_tests = true` (test images only).
//!
//! Output, one line per test, parsed by `cargo xtask test`:
//! `test: kernel::<name> ... ok` or `test: kernel::<name> ... FAILED: <why>`,
//! then `tests: kernel: <n> passed, <m> failed`.

use crate::kprintln;
use crate::object::{Event, Handle, HandleTable, Object};
use crate::sched;
use crate::wait::{Signals, WaitError, signal};
use crate::waitset::WaitSet;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use vros_keel::{clock, frames};

type Test = (&'static str, fn() -> Result<(), &'static str>);

const TESTS: &[Test] = &[
    ("frames::single_frame", || {
        frames::selftest::alloc_free_roundtrip(&[0])
    }),
    ("frames::mixed_orders", || {
        frames::selftest::alloc_free_roundtrip(&[0, 3, 0, 9, 1, 0, 5, 2, 0])
    }),
    ("frames::large_blocks", || {
        frames::selftest::alloc_free_roundtrip(&[10, 12])
    }),
    ("frames::buddies_merge", || {
        frames::selftest::interleaved_free(256)
    }),
    ("frames::order_for", order_for),
    ("frames::accounting", accounting),
    ("heap::large_allocation_returns_frames", heap_large),
    ("handles::stale_value_rejected", handles_generation),
    ("sched::threads_run_and_exit", threads_run),
    ("smp::threads_run_in_parallel", parallel),
    ("sched::sleep_wakes_on_time", sleep_on_time),
    ("sched::ping_pong", ping_pong),
    ("wait::deadline_times_out", wait_timeout),
    ("waitset::reports_ready_members", waitset_ready),
    (
        "irq::vectors_are_never_shared",
        crate::irq::ktest_vectors_unique,
    ),
];

fn order_for() -> Result<(), &'static str> {
    let cases = [
        (0, 0),
        (1, 0),
        (2, 1),
        (3, 2),
        (4, 2),
        (5, 3),
        (512, 9),
        (513, 10),
    ];
    cases
        .iter()
        .all(|&(n, k)| frames::order_for(n) == k)
        .then_some(())
        .ok_or("wrong order for a frame count")
}

fn accounting() -> Result<(), &'static str> {
    let s = frames::stats();
    let blocks = frames::free_blocks();
    let listed: u64 = blocks
        .iter()
        .enumerate()
        .map(|(k, &n)| u64::from(n) << k)
        .sum();
    if s.free > s.total || s.metadata == 0 {
        return Err("inconsistent totals");
    }
    // Metadata is 16 bytes per frame: at least total/256 frames of it.
    if s.metadata < s.total / 256 {
        return Err("metadata array smaller than 16 bytes per frame");
    }
    (listed == s.free)
        .then_some(())
        .ok_or("free lists disagree with the free count")
}

fn heap_large() -> Result<(), &'static str> {
    let before = frames::stats().free;
    let v: Vec<u8> = alloc::vec![7; 200 * 1024];
    if frames::stats().free >= before || v.iter().any(|&b| b != 7) {
        return Err("large allocation did not come from the frame allocator");
    }
    drop(v);
    (frames::stats().free == before)
        .then_some(())
        .ok_or("frames not returned when the allocation was dropped")
}

fn handles_generation() -> Result<(), &'static str> {
    let event = || {
        Object::Event(Arc::new(Event {
            signals: Signals::new(),
        }))
    };
    let mut table = HandleTable::new();
    let a = table
        .insert(Handle {
            object: event(),
            rights: 1,
        })
        .map_err(|_| "insert failed")?;
    if a == 0 || table.get(a).is_none() {
        return Err("fresh handle not found");
    }
    table.remove(a).ok_or("remove failed")?;
    let b = table
        .insert(Handle {
            object: event(),
            rights: 2,
        })
        .map_err(|_| "insert failed")?;
    if a == b || table.get(a).is_some() {
        return Err("closed handle value still answers after slot reuse");
    }
    (table.get(b).map(|h| h.rights) == Some(2) && table.len() == 1)
        .then_some(())
        .ok_or("reused slot holds the wrong handle")
}

fn wait_dead(t: &Arc<sched::Thread>) -> Result<(), &'static str> {
    let deadline = clock::raw_tsc() + sched::ns_to_tsc(5_000_000_000);
    t.signals
        .wait(signal::TERMINATED, Some(deadline))
        .map(|_| ())
        .map_err(|_| "thread did not exit within 5 s")
}

fn threads_run() -> Result<(), &'static str> {
    let counter = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();
    for i in 0..8u64 {
        let c = counter.clone();
        let t = sched::spawn_kernel("ktest-worker", move || {
            c.fetch_add(i + 1, Ordering::SeqCst);
        })
        .map_err(|_| "out of memory")?;
        threads.push(t);
    }
    for t in &threads {
        wait_dead(t)?;
        if !t.is_dead() {
            return Err("TERMINATED set on a live thread");
        }
    }
    (counter.load(Ordering::SeqCst) == 36)
        .then_some(())
        .ok_or("not every thread ran exactly once")
}

/// One kernel thread per CPU, each spinning until all have arrived: only
/// possible if they really run at the same time on different CPUs.
fn parallel() -> Result<(), &'static str> {
    let n = sched::online_count();
    kprintln!("measure: kernel::cpus_online {n}");
    let arrived = Arc::new(AtomicU64::new(0));
    let all_met = Arc::new(AtomicU64::new(0));
    let mut threads = Vec::new();
    for _ in 0..n {
        let (a, m) = (arrived.clone(), all_met.clone());
        let t = sched::spawn_kernel("ktest-parallel", move || {
            a.fetch_add(1, Ordering::SeqCst);
            let give_up = clock::raw_tsc() + sched::ns_to_tsc(2_000_000_000);
            while a.load(Ordering::SeqCst) < n as u64 && clock::raw_tsc() < give_up {
                core::hint::spin_loop();
            }
            if a.load(Ordering::SeqCst) == n as u64 {
                m.fetch_add(1, Ordering::SeqCst);
            }
        })
        .map_err(|_| "out of memory")?;
        threads.push(t);
    }
    for t in &threads {
        wait_dead(t)?;
    }
    (all_met.load(Ordering::SeqCst) == n as u64)
        .then_some(())
        .ok_or("the threads did not all run at the same time")
}

fn sleep_on_time() -> Result<(), &'static str> {
    let mut worst = 0;
    for _ in 0..5 {
        let start = clock::raw_tsc();
        sched::sleep_until(start + sched::ns_to_tsc(5_000_000));
        let us = clock::ns_since_tsc(start) / 1000;
        if us < 5_000 {
            return Err("woke before the deadline");
        }
        worst = worst.max(us);
    }
    kprintln!("measure: kernel::sleep_5ms_worst_us {worst}");
    // The tight bound is checked by `cargo xtask test`, which knows whether
    // the emulator has hardware acceleration.
    (worst < 100_000)
        .then_some(())
        .ok_or("a 5 ms sleep took over 100 ms")
}

fn ping_pong() -> Result<(), &'static str> {
    const ROUNDS: u64 = 2000;
    let ping = Arc::new(Event {
        signals: Signals::new(),
    });
    let pong = Arc::new(Event {
        signals: Signals::new(),
    });
    let (p2, q2) = (ping.clone(), pong.clone());
    let t = sched::spawn_kernel("ktest-pong", move || {
        for _ in 0..ROUNDS {
            if p2.signals.wait(signal::SIGNALED, None).is_err() {
                return;
            }
            p2.signals.clear(signal::SIGNALED);
            q2.signals.set(signal::SIGNALED);
        }
    })
    .map_err(|_| "out of memory")?;
    let arms = vros_keel::interrupts::arm_count();
    let one_cpu = sched::online_count() == 1;
    if one_cpu {
        sched::profile(true);
    }
    let start = clock::raw_tsc();
    for _ in 0..ROUNDS {
        ping.signals.set(signal::SIGNALED);
        let deadline = clock::raw_tsc() + sched::ns_to_tsc(1_000_000_000);
        pong.signals
            .wait(signal::SIGNALED, Some(deadline))
            .map_err(|_| "no answer within 1 s")?;
        pong.signals.clear(signal::SIGNALED);
    }
    let ns = clock::ns_since_tsc(start) / ROUNDS;
    kprintln!("measure: kernel::event_round_trip_ns {ns}");
    if one_cpu {
        let [choose, switch, after, wake, n] = sched::profile(false);
        let per = |v: u64| v / n.max(1);
        kprintln!(
            "measure: kernel::switch_profile_ns choose {} switch {} after {} wake {} ({n} switches)",
            per(choose),
            per(switch),
            per(after),
            wake / (2 * ROUNDS)
        );
    }
    let arms = vros_keel::interrupts::arm_count() - arms;
    kprintln!("measure: kernel::event_round_trip_timer_writes {arms} in {ROUNDS} round trips");
    costs()?;
    wait_dead(&t)
}

fn wait_timeout() -> Result<(), &'static str> {
    let e = Event {
        signals: Signals::new(),
    };
    let start = clock::raw_tsc();
    let deadline = start + sched::ns_to_tsc(2_000_000);
    match e.signals.wait(signal::SIGNALED, Some(deadline)) {
        Err(WaitError::TimedOut) if clock::raw_tsc() >= deadline => Ok(()),
        Err(WaitError::TimedOut) => Err("timed out before the deadline"),
        Err(WaitError::Stopped) => Err("a kernel thread was stopped"),
        Ok(_) => Err("wait succeeded with no signal set"),
    }
}

fn waitset_ready() -> Result<(), &'static str> {
    let events: Vec<Arc<Event>> = (0..3)
        .map(|_| {
            Arc::new(Event {
                signals: Signals::new(),
            })
        })
        .collect();
    let ws = WaitSet::new();
    for (key, e) in events.iter().enumerate() {
        ws.add(Object::Event(e.clone()), signal::SIGNALED, key as u64 + 10)
            .map_err(|_| "add failed")?;
    }
    let deadline = || Some(clock::raw_tsc() + sched::ns_to_tsc(2_000_000));
    if ws.wait(8, deadline()) != Err(vros_abi::Error::TimedOut) {
        return Err("empty wait set did not time out");
    }
    events[0].signals.set(signal::SIGNALED);
    events[2].signals.set(signal::SIGNALED);
    let mut keys: Vec<u64> = ws
        .wait(8, deadline())
        .map_err(|_| "ready members not reported")?
        .iter()
        .map(|r| r.key)
        .collect();
    keys.sort_unstable();
    if keys != [10, 12] {
        return Err("wrong members reported");
    }
    // Level-triggered: still set, so reported again.
    let again = ws
        .wait(8, deadline())
        .map_err(|_| "level-triggered report missing")?;
    if again.len() != 2 {
        return Err("set signals not reported again");
    }
    events[0].signals.clear(signal::SIGNALED);
    events[2].signals.clear(signal::SIGNALED);
    ws.remove(10).map_err(|_| "remove failed")?;
    events[0].signals.set(signal::SIGNALED);
    if ws.wait(8, deadline()) != Err(vros_abi::Error::TimedOut) {
        return Err("removed member still reported");
    }
    Ok(())
}

/// Runs every test and returns whether all passed.
pub fn run() -> bool {
    let mut failed = 0;
    for (name, test) in TESTS {
        match test() {
            Ok(()) => kprintln!("test: kernel::{name} ... ok"),
            Err(why) => {
                failed += 1;
                kprintln!("test: kernel::{name} ... FAILED: {why}");
            }
        }
    }
    kprintln!(
        "tests: kernel: {} passed, {failed} failed",
        TESTS.len() - failed
    );
    failed == 0
}

/// What the pieces of a thread switch cost here (M13 step 6: where the
/// IPC round trip goes): reading the TSC, a spin lock, an `Arc` clone,
/// `sched::current`, a timer programming, and (one CPU only) a switch
/// between two kernel threads that yield to each other.
fn costs() -> Result<(), &'static str> {
    const N: u64 = 2000;
    let per = |start: u64| clock::ns_since_tsc(start) / N;
    let start = clock::raw_tsc();
    let mut x = 0u64;
    for _ in 0..N {
        x = x.wrapping_add(clock::raw_tsc());
    }
    let tsc = per(start);
    let lock = vros_keel::sync::SpinLock::new(0u64);
    let start = clock::raw_tsc();
    for _ in 0..N {
        *lock.lock() += 1;
    }
    let locked = per(start);
    let shared = Arc::new(0u64);
    let start = clock::raw_tsc();
    for _ in 0..N {
        x = x.wrapping_add(*core::hint::black_box(shared.clone()));
    }
    let arc = per(start);
    let start = clock::raw_tsc();
    for _ in 0..N {
        x = x.wrapping_add(core::hint::black_box(sched::current()).id);
    }
    let current = per(start);
    let arm = sched::arm_cost_ns(200);
    let switch = if sched::online_count() == 1 {
        let done = Arc::new(AtomicU64::new(0));
        let d2 = done.clone();
        let t = sched::spawn_kernel("ktest-yield", move || {
            for _ in 0..N {
                sched::yield_now();
            }
            d2.store(1, Ordering::Release);
        })
        .map_err(|_| "out of memory")?;
        let start = clock::raw_tsc();
        let mut switches = 0u64;
        while done.load(Ordering::Acquire) == 0 {
            sched::yield_now();
            switches += 1;
        }
        let ns = clock::ns_since_tsc(start) / (2 * switches.max(1));
        wait_dead(&t)?;
        alloc::format!("{ns}")
    } else {
        alloc::string::String::from("-")
    };
    core::hint::black_box(x);
    kprintln!(
        "measure: kernel::costs_ns tsc {tsc} lock {locked} arc {arc} current {current} timer-write {arm} yield-switch {switch}"
    );
    Ok(())
}
