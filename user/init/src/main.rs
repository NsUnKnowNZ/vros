//! `init`, the first user process (Milestone 1).
//!
//! Proves the system works end to end: it runs at CPL 3, measures the kernel
//! clock, prints the process table, and exits.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use vros_rt::{ProcessRecord, clock_ns, init_arg, println, signal, startup, state, sys};

vros_rt::entry!(main);

fn main() -> i32 {
    if vros_rt::startup_arg() & init_arg::IDLE_CHECK != 0 {
        return idle_check();
    }
    println!(
        "init: running at CPL {}",
        vros_rt::current_privilege_level()
    );

    // The harness times these two lines against the host clock to check that
    // kernel time advances at the right rate.
    let start = vros_rt::clock_ns();
    println!("init: clock start");
    while vros_rt::clock_ns() - start < 1_000_000_000 {
        core::hint::spin_loop();
    }
    println!(
        "init: clock end ({} ms)",
        (vros_rt::clock_ns() - start) / 1_000_000
    );

    let mut records = [ProcessRecord::default(); 16];
    let total = match vros_rt::sys::account_processes(startup::ACCOUNT, &mut records) {
        Ok(n) => n,
        Err(e) => {
            println!("init: listing processes failed: {e:?}");
            return 1;
        }
    };
    println!(
        "init: process table ({total} process{})",
        if total == 1 { "" } else { "es" }
    );
    println!("PID  NAME  STATE    PARENT");
    for p in records.iter().take(total.min(records.len())) {
        let state = match p.state {
            state::RUNNING => "running",
            state::EXITED => "exited",
            _ => "unknown",
        };
        let parent = if p.parent == 0 { "kernel" } else { "?" };
        println!(
            "{:>3}  {:<4}  {:<7}  {}",
            p.pid,
            p.name_str(),
            state,
            parent
        );
    }
    println!("init: done");
    0
}

/// Test images only: measures the idle system for `cargo xtask test`
/// (ROADMAP.md M2: whole-system wake-ups at most 5/s over 60 s with only
/// `init` running, idle). `init` sleeps on its own 60 s deadline, the only
/// timer in the system, then reads the kernel's counters.
fn idle_check() -> i32 {
    const SECONDS: u64 = 60;
    let stats = || {
        Some((
            sys::system_stats(startup::ACCOUNT).ok()?,
            sys::account_stats(startup::ACCOUNT).ok()?,
        ))
    };
    let Ok(event) = sys::event_create() else {
        println!("init: idle check: cannot create an event");
        return 1;
    };
    println!("init: idle check: sleeping {SECONDS} s");
    let Some((s0, a0)) = stats() else {
        println!("init: idle check: no statistics");
        return 1;
    };
    // Nothing signals the event: the wait ends at its deadline.
    let _ = sys::object_wait_one(
        event,
        signal::SIGNALED,
        clock_ns() + SECONDS * 1_000_000_000,
    );
    let Some((s1, a1)) = stats() else {
        println!("init: idle check: no statistics");
        return 1;
    };
    let ns = (s1.uptime_ns - s0.uptime_ns).max(1);
    let interrupts = s1.interrupts - s0.interrupts;
    let wakeups = s1.wakeups - s0.wakeups;
    let per_s_x100 = interrupts * 100_000_000_000 / ns;
    println!(
        "measure: idle::wakeups_per_s {}.{:02} ({interrupts} interrupts, {wakeups} thread wake-ups in {} ms, {} CPUs)",
        per_s_x100 / 100,
        per_s_x100 % 100,
        ns / 1_000_000,
        s1.cpus
    );
    // Thread time of the whole system (the root account) as a share of
    // every CPU's time, in thousandths of a percent.
    let busy_ns = a1.cpu_ns - a0.cpu_ns;
    let pct_x1000 = busy_ns * 100_000 / (ns * s1.cpus.max(1));
    println!(
        "measure: idle::cpu_use_pct {}.{:03} ({busy_ns} ns of thread time)",
        pct_x1000 / 1000,
        pct_x1000 % 1000
    );
    println!(
        "measure: footprint::memory_used_kib {} of {} (committed {} KiB)",
        (s1.memory_total - s1.memory_free) / 1024,
        s1.memory_total / 1024,
        s1.committed / 1024
    );
    0
}
