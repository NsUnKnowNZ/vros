//! Milestone 7 step 1-2 tests: the Background class, pausing and ending
//! an account's subtree, and charges (billing work done for a client).

use crate::procs::{new_account, spawn, wait_exit};
use crate::{Ctx, Outcome, ms_from_now, ok_or};
use vros_rt::sys::{self, Handle};
use vros_rt::{class, clock_ns, println, signal};

fn sleep(ms: u64) -> Outcome {
    let t = ok_or(sys::timer_create(), "timer_create failed")?;
    ok_or(sys::timer_set(t, ms_from_now(ms), 0), "timer_set failed")?;
    ok_or(
        sys::object_wait_one(t, signal::SIGNALED, ms_from_now(ms + 5000)),
        "timer did not fire",
    )?;
    ok_or(sys::handle_close(t), "close failed")
}

/// CPU share (thousandths) of `accounts` over `ms`.
fn shares<const N: usize>(accounts: [Handle; N], ms: u64) -> Result<[u64; N], &'static str> {
    let read = || -> Result<[u64; N], &'static str> {
        let mut out = [0; N];
        for (o, &a) in out.iter_mut().zip(&accounts) {
            *o = ok_or(sys::account_stats(a), "stats")?.cpu_ns;
        }
        Ok(out)
    };
    let (c0, t0) = (read()?, clock_ns());
    sleep(ms)?;
    let (c1, t1) = (read()?, clock_ns());
    let mut out = [0; N];
    for i in 0..N {
        out[i] = (c1[i] - c0[i]) * 1000 / (t1 - t0).max(1);
    }
    Ok(out)
}

/// A Background spinner gets (almost) nothing next to a Fair one on the
/// same CPU, and the CPU once alone.
pub fn background_class(_: &mut Ctx) -> Outcome {
    let fair = new_account("test-fair", |l| l.affinity = 1)?;
    let bg = new_account("test-bg", |l| {
        l.affinity = 1;
        l.class = class::BACKGROUND;
    })?;
    let pb = spawn(bg, crate::procs::role::SPIN, 1)?;
    let pf = spawn(fair, crate::procs::role::SPIN, 1)?;
    sleep(200)?;
    let [f, b] = shares([fair, bg], 2000)?;
    println!("measure: user::background_next_to_fair_permille fair {f} background {b}");
    ok_or(sys::process_kill(pf, 0), "process_kill failed")?;
    wait_exit(pf, 2000)?;
    sleep(100)?;
    let [alone] = shares([bg], 1000)?;
    println!("measure: user::background_alone_permille {alone}");
    ok_or(sys::process_kill(pb, 0), "process_kill failed")?;
    wait_exit(pb, 2000)?;
    for h in [pf, pb, fair, bg] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    if b > 20 {
        return Err("a Background thread ran next to a runnable Fair thread");
    }
    if f < 700 || alone < 700 {
        return Err("the Fair thread, or the Background one alone, did not get the CPU");
    }
    Ok(())
}

/// `account_suspend` stops a subtree's CPU use and resume restores it; a
/// paused process can still be ended; `account_kill` ends a subtree.
pub fn suspend_and_kill(_: &mut Ctx) -> Outcome {
    let a = new_account("test-pause", |_| {})?;
    let child = ok_or(
        sys::account_create(a, "test-pause-child"),
        "account_create failed",
    )?;
    let p1 = spawn(a, crate::procs::role::SPIN, 1)?;
    let p2 = spawn(child, crate::procs::role::SPIN, 1)?;
    sleep(200)?;
    let [running] = shares([a], 500)?;
    ok_or(sys::account_suspend(a, true), "account_suspend failed")?;
    if ok_or(sys::account_stats(child), "stats")?.suspended != 1 {
        return Err("a child account of a paused one does not say it is paused");
    }
    sleep(50)?;
    let [paused] = shares([a], 1000)?;
    ok_or(sys::account_suspend(a, false), "account_suspend failed")?;
    sleep(50)?;
    let [resumed] = shares([a], 500)?;
    println!("measure: user::suspend_permille running {running} paused {paused} resumed {resumed}");
    // Pause again, then end the subtree: paused threads still exit.
    ok_or(sys::account_suspend(a, true), "account_suspend failed")?;
    let n = ok_or(sys::account_kill(a, 9), "account_kill failed")?;
    let c1 = wait_exit(p1, 3000)?;
    let c2 = wait_exit(p2, 3000)?;
    for h in [p1, p2, child, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    if running < 300 || resumed < 300 {
        return Err("the spinners did not run before the pause or after resuming");
    }
    if paused > 5 {
        return Err("a paused account still used the CPU");
    }
    if n != 2 || c1 != 9 || c2 != 9 {
        return Err("account_kill did not end both processes with its code");
    }
    Ok(())
}

/// Work billed through a charge counts for the client (in its CPU time,
/// against its quota) and as done for others by the worker; the worker is
/// not held when the client's quota (10% here) is used up.
pub fn charges_bill_the_client(cx: &mut Ctx) -> Outcome {
    let client = new_account("test-client", |l| {
        l.cpu_budget_ns = 10_000_000;
        l.cpu_period_ns = 100_000_000;
    })?;
    let charge = ok_or(sys::charge_create(client), "charge_create failed")?;
    let me0 = ok_or(sys::account_stats(vros_rt::startup::ACCOUNT), "stats")?;
    ok_or(sys::thread_bill_to(charge), "thread_bill_to failed")?;
    let end = clock_ns() + 200_000_000;
    while clock_ns() < end {
        core::hint::spin_loop();
    }
    ok_or(sys::thread_bill_to(0), "thread_bill_to(0) failed")?;
    let c = ok_or(sys::account_stats(client), "stats")?;
    let me1 = ok_or(sys::account_stats(vros_rt::startup::ACCOUNT), "stats")?;
    let others = me1.cpu_for_others_ns - me0.cpu_for_others_ns;
    println!(
        "measure: user::billed_ms client {} (billed {}) worker for others {}",
        c.cpu_ns / 1_000_000,
        c.billed_cpu_ns / 1_000_000,
        others / 1_000_000
    );
    // A charge is not an account: it cannot be used to manage one.
    cx.denied(
        sys::account_suspend(charge, true),
        vros_rt::nr::ACCOUNT_SUSPEND,
        charge,
        vros_rt::Error::WrongType,
    )?;
    for h in [charge, client] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    if c.cpu_ns < 150_000_000 || c.billed_cpu_ns < 150_000_000 || others < 150_000_000 {
        return Err("billed time is missing, or the worker was held by the client's quota");
    }
    Ok(())
}

/// The accounts topic lists the accounts between a view and each live
/// process, parents first (the monitor groups by them).
pub fn accounts_topic(_: &mut Ctx) -> Outcome {
    let a = new_account("test-tree", |_| {})?;
    let child = ok_or(sys::account_create(a, "test-leaf"), "account_create failed")?;
    let p = spawn(child, crate::procs::role::SPIN, 1)?;
    let mut list = [vros_rt::AccountStats::default(); 64];
    let n = ok_or(sys::account_list(a, &mut list), "account_list failed")?;
    println!(
        "measure: user::accounts_topic {n} account(s): {} {}",
        list[0].name_str(),
        list[1].name_str()
    );
    let ok = n == 2
        && list[0].name_str() == "test-tree"
        && list[1].name_str() == "test-leaf"
        && list[1].parent == list[0].id
        && list[1].processes == 1;
    ok_or(sys::process_kill(p, 0), "process_kill failed")?;
    wait_exit(p, 2000)?;
    let n = ok_or(sys::account_list(a, &mut list), "account_list failed")?;
    for h in [p, child, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    if !ok {
        return Err("the accounts topic did not list the subtree parents first");
    }
    if n != 0 {
        return Err("an account without live processes was listed");
    }
    Ok(())
}
