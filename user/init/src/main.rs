//! `init`, the first user process (Milestone 1).
//!
//! Proves the system works end to end: it runs at CPL 3, measures the kernel
//! clock, prints the process table, and exits.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use vros_rt::{ProcessRecord, println, startup, state};

vros_rt::entry!(main);

fn main() -> i32 {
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
