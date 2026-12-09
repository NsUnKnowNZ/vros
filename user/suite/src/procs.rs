//! Milestone 2 step 7 tests: accounts, limits, `process_spawn`,
//! `process_kill`, provenance, and the CPU quota and memory commit exit
//! criteria. Child processes are this same program, started again from its
//! own image with a role in the spawn argument ([`child_main`]).

use crate::{Ctx, Outcome, ms_from_now, ok_or, stack};
use core::sync::atomic::{AtomicU64, Ordering};
use vros_rt::sys::{self, Handle};
use vros_rt::{
    AccountLimits, Error, INTENT_LIFETIME_NS, SpawnArgs, cause, clock_ns, nr, object_type, perm,
    println, rights, signal, startup, state,
};

/// Child roles (low byte of the spawn argument; the rest is a parameter).
pub mod role {
    /// Exit at once with the parameter as the exit code.
    pub const EXIT: u64 = 1;
    /// Start `parameter` spinning threads, then sleep until killed.
    pub const SPIN: u64 = 2;
    /// Start threads until refused; exit with how many were started.
    pub const THREADS: u64 = 3;
    /// Commit 1 MiB objects until refused, checking the refusal comes at
    /// exactly the allocation that crosses the account's limit.
    pub const COMMIT: u64 = 4;
    /// Answer channel calls on the first passed handle (`ipc::server_main`).
    pub const IPC_SERVER: u64 = 5;
    /// Send this process's code, stack and mapping addresses on the first
    /// passed handle (`layout_is_randomised`).
    pub const ADDRESSES: u64 = 6;
}

const MIB: u64 = 1 << 20;

/// Exit codes of the commit child.
mod commit_result {
    pub const OK: i32 = 0;
    pub const REFUSED_EARLY: i32 = 10;
    pub const WRONG_ERROR: i32 = 11;
    pub const NEVER_REFUSED: i32 = 12;
    pub const NO_STATS: i32 = 13;
    pub const OTHER_CALLS_FAILED: i32 = 14;
}

/// Runs a child role; returns its exit code.
pub fn child_main(arg: u64) -> i32 {
    let parameter = arg >> 8;
    match arg & 0xFF {
        role::EXIT => parameter as i32,
        role::SPIN => {
            for _ in 0..parameter {
                let Ok(sp) = stack() else { return 1 };
                let Ok(t) = sys::thread_create(spin_forever, sp, 0) else {
                    return 2;
                };
                if sys::thread_start(t).is_err() {
                    return 3;
                }
            }
            // Sleep (blocked in the kernel) until killed.
            let Ok(e) = sys::event_create() else { return 4 };
            let _ = sys::object_wait_one(e, signal::SIGNALED, 0);
            5
        }
        role::THREADS => {
            let mut started = 0;
            loop {
                let Ok(sp) = stack() else { return 100 };
                let Ok(t) = sys::thread_create(sleep_forever, sp, 0) else {
                    return 101;
                };
                match sys::thread_start(t) {
                    Ok(()) => started += 1,
                    Err(Error::LimitReached) => return started,
                    Err(_) => return 102,
                }
            }
        }
        role::COMMIT => commit_child(parameter),
        role::IPC_SERVER => crate::ipc::server_main(),
        role::ADDRESSES => match addresses() {
            Ok(a) => {
                let mut msg = [0u8; 24];
                for (chunk, v) in msg.as_chunks_mut::<8>().0.iter_mut().zip(a) {
                    *chunk = v.to_le_bytes();
                }
                i32::from(sys::channel_send(startup::FIRST_PASSED, &msg, &[]).is_err())
            }
            Err(_) => 2,
        },
        _ => 99,
    }
}

static SPINS: AtomicU64 = AtomicU64::new(0);

extern "C" fn spin_forever(_: usize) -> ! {
    loop {
        SPINS.fetch_add(1, Ordering::Relaxed);
    }
}

extern "C" fn sleep_forever(_: usize) -> ! {
    if let Ok(e) = sys::event_create() {
        let _ = sys::object_wait_one(e, signal::SIGNALED, 0);
    }
    sys::thread_exit(0)
}

/// Commits 1 MiB at a time against an account limited to `limit` bytes.
/// Every allocation must succeed while it fits, and the first refusal must
/// be `OutOfMemory` at the allocation that would cross the limit. After it,
/// the process must still work: a small allocation that fits succeeds.
fn commit_child(limit: u64) -> i32 {
    let committed = || sys::account_stats(startup::ACCOUNT).map(|s| s.committed);
    for _ in 0..(limit / MIB + 4) {
        let Ok(before) = committed() else {
            return commit_result::NO_STATS;
        };
        let fits = before + MIB <= limit;
        match sys::mo_create(MIB) {
            Ok(_) if fits => {}
            Ok(_) => return commit_result::NEVER_REFUSED,
            Err(_) if fits => return commit_result::REFUSED_EARLY,
            Err(Error::OutOfMemory) => {
                let Ok(after) = committed() else {
                    return commit_result::NO_STATS;
                };
                let room = limit - after;
                // Nothing else is affected: the refused call charged
                // nothing, and what still fits can be had.
                let small_ok = after == before
                    && (room < 4096 || sys::mo_create(4096).is_ok())
                    && sys::event_create().is_ok();
                if !small_ok {
                    return commit_result::OTHER_CALLS_FAILED;
                }
                println!("measure: user::commit_refused_at_bytes {before} of {limit}");
                return commit_result::OK;
            }
            Err(_) => return commit_result::WRONG_ERROR,
        }
    }
    commit_result::NEVER_REFUSED
}

/// This program's own image and length (from its provenance record).
fn own_image() -> Result<(u64, [u8; 32]), &'static str> {
    let p = ok_or(
        sys::provenance(startup::PROCESS),
        "cannot read own provenance",
    )?;
    Ok((p.image_len, p.image))
}

fn spawn_args(account: Handle, role: u64, parameter: u64, reason: &str) -> SpawnArgs {
    let (image_len, _) = own_image().unwrap_or((0, [0; 32]));
    let mut a = SpawnArgs {
        image: startup::IMAGE,
        account,
        image_len,
        arg: role | parameter << 8,
        name: [0; 16],
        reason_len: reason.len() as u32,
        handle_count: 0,
        reason: [0; vros_rt::REASON_MAX],
        handles: [(0, 0); vros_rt::SPAWN_HANDLES_MAX],
        intent: 0,
    };
    a.name[..5].copy_from_slice(b"child");
    a.reason[..reason.len()].copy_from_slice(reason.as_bytes());
    a
}

pub fn spawn(account: Handle, role: u64, parameter: u64) -> Result<Handle, &'static str> {
    spawn_with(account, role, parameter, &[])
}

/// Spawns a child passing `handles` (value, rights) to it.
pub fn spawn_with(
    account: Handle,
    role: u64,
    parameter: u64,
    handles: &[(Handle, u32)],
) -> Result<Handle, &'static str> {
    let mut args = spawn_args(account, role, parameter, "suite test");
    args.handles[..handles.len()].copy_from_slice(handles);
    args.handle_count = handles.len() as u32;
    ok_or(sys::process_spawn(&args), "process_spawn failed")
}

/// Waits for a process to end; returns its exit code.
pub fn wait_exit(p: Handle, ms: u64) -> Result<i64, &'static str> {
    ok_or(
        sys::object_wait_one(p, signal::TERMINATED, ms_from_now(ms)),
        "process did not end in time",
    )?;
    let r = ok_or(sys::process_record(p), "cannot read the process record")?;
    if r.state != state::EXITED {
        return Err("process signalled TERMINATED but is not exited");
    }
    Ok(r.exit_code)
}

pub fn new_account(
    name: &str,
    limits: impl FnOnce(&mut AccountLimits),
) -> Result<Handle, &'static str> {
    let a = ok_or(
        sys::account_create(startup::ACCOUNT, name),
        "account_create failed",
    )?;
    let mut l = ok_or(sys::account_stats(a), "cannot read account stats")?.limits;
    limits(&mut l);
    ok_or(sys::account_set_limits(a, &l), "account_set_limits failed")?;
    Ok(a)
}

pub fn accounts_and_limits(cx: &mut Ctx) -> Outcome {
    let a = new_account("test-a", |l| l.processes = 3)?;
    let s = ok_or(sys::account_stats(a), "cannot read account stats")?;
    let me = ok_or(
        sys::account_stats(startup::ACCOUNT),
        "cannot read own account",
    )?;
    if s.name_str() != "test-a" || s.parent != me.id || s.limits.processes != 3 {
        return Err("new account has the wrong name, parent or limits");
    }
    let mut bad = s.limits;
    bad.cpu_weight = 0;
    if sys::account_set_limits(a, &bad) != Err(Error::InvalidArgument) {
        return Err("a zero CPU weight was accepted");
    }
    // Without MANAGE, limits cannot be changed.
    let ro = ok_or(
        sys::handle_duplicate(a, rights::INSPECT),
        "duplicate failed",
    )?;
    cx.denied(
        sys::account_set_limits(ro, &s.limits),
        nr::ACCOUNT_SET_LIMITS,
        ro,
        Error::AccessDenied,
    )?;
    ok_or(sys::handle_close(ro), "close failed")?;
    ok_or(sys::handle_close(a), "close failed")
}

pub fn spawn_records_provenance(_: &mut Ctx) -> Outcome {
    let a = new_account("test-spawn", |_| {})?;
    let args = spawn_args(a, role::EXIT, 42, "provenance test");
    let p = ok_or(sys::process_spawn(&args), "process_spawn failed")?;
    let code = wait_exit(p, 5000)?;
    if code != 42 {
        return Err("child's exit code did not come through");
    }
    let prov = ok_or(sys::provenance(p), "cannot read child's provenance")?;
    let mine = ok_or(
        sys::provenance(startup::PROCESS),
        "cannot read own provenance",
    )?;
    let account = ok_or(sys::account_stats(a), "cannot read account stats")?;
    if prov.parent != mine.pid || prov.account != account.id {
        return Err("provenance has the wrong parent or account");
    }
    if prov.cause != cause::SPAWNED || mine.cause != cause::BOOT {
        return Err("provenance has the wrong cause");
    }
    if prov.image != mine.image || prov.image_len != mine.image_len {
        return Err("child's image id differs from the image it was started from");
    }
    if prov.reason_str() != "provenance test" {
        return Err("provenance lost the spawner's reason");
    }
    if account.processes != 0 || account.threads != 0 || account.committed != 0 {
        return Err("an exited child still counts against its account");
    }
    ok_or(sys::handle_close(p), "close failed")?;
    ok_or(sys::handle_close(a), "close failed")
}

/// A spawn with an intent has cause `UserIntent` and the intent's id; the
/// intent cannot be used twice, nor after `INTENT_LIFETIME_NS`.
pub fn intents_are_one_shot(cx: &mut Ctx) -> Outcome {
    let a = new_account("test-intent", |_| {})?;
    let started = |intent: Handle| -> Result<Handle, Error> {
        let mut args = spawn_args(a, role::EXIT, 0, "intent test");
        args.intent = intent;
        sys::process_spawn(&args)
    };
    let i1 = ok_or(sys::intent_mint(startup::INTENT_MINT), "intent_mint failed")?;
    let i2 = ok_or(sys::intent_mint(startup::INTENT_MINT), "intent_mint failed")?;
    if sys::handle_info(i1).map(|(t, _)| t) != Ok(object_type::INTENT) {
        return Err("a minted intent has the wrong type");
    }
    let p = ok_or(started(i1), "spawn with a fresh intent failed")?;
    wait_exit(p, 5000)?;
    let prov = ok_or(sys::provenance(p), "cannot read child's provenance")?;
    ok_or(sys::handle_close(p), "close failed")?;
    if prov.cause != cause::USER_INTENT || prov.intent == 0 {
        return Err("a spawn with an intent is not recorded as UserIntent");
    }
    // Used once: refused, and recorded as a denial.
    cx.denied(started(i1), nr::PROCESS_SPAWN, i1, Error::AccessDenied)?;
    // Without an intent the cause stays Spawned.
    let p = ok_or(started(0), "spawn without an intent failed")?;
    wait_exit(p, 5000)?;
    let plain = ok_or(sys::provenance(p), "cannot read child's provenance")?;
    ok_or(sys::handle_close(p), "close failed")?;
    if plain.cause != cause::SPAWNED || plain.intent != 0 {
        return Err("a spawn without an intent claims one");
    }
    // Expired: unused, but older than its lifetime.
    vros_rt::thread::sleep_until(clock_ns() + INTENT_LIFETIME_NS + 100_000_000);
    cx.denied(started(i2), nr::PROCESS_SPAWN, i2, Error::AccessDenied)?;
    // Only MANAGE on the mint may mint.
    let ro = ok_or(
        sys::handle_duplicate(startup::INTENT_MINT, rights::INSPECT),
        "duplicate failed",
    )?;
    cx.denied(
        sys::intent_mint(ro),
        nr::INTENT_MINT,
        ro,
        Error::AccessDenied,
    )?;
    // intent_use takes one without spawning: once, then refused; and the
    // one used by intent_use cannot start a process afterwards.
    let i3 = ok_or(sys::intent_mint(startup::INTENT_MINT), "intent_mint failed")?;
    let id = ok_or(sys::intent_use(i3), "intent_use of a fresh intent failed")?;
    if id <= prov.intent {
        return Err("intent ids do not increase");
    }
    cx.denied(sys::intent_use(i3), nr::INTENT_USE, i3, Error::AccessDenied)?;
    cx.denied(started(i3), nr::PROCESS_SPAWN, i3, Error::AccessDenied)?;
    cx.denied(sys::intent_use(i2), nr::INTENT_USE, i2, Error::AccessDenied)?;
    for h in [i1, i2, i3, ro, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// Only the `ExecGrant` makes memory executable (M14, D1): ordinary memory
/// cannot be mapped executable; a granted copy can, has the same bytes and
/// can never be written; without `MANAGE` on the grant, or with a range
/// outside the object, the call is refused.
pub fn exec_grant_makes_runnable_copies(cx: &mut Ctx) -> Outcome {
    let data: [u8; 64] = core::array::from_fn(|i| (i as u8).wrapping_mul(7) ^ 0xc3);
    let mo = ok_or(sys::mo_create(8192), "mo_create failed")?;
    ok_or(sys::mo_write(mo, 4096, &data), "mo_write failed")?;
    cx.denied(
        sys::vm_map(mo, 0, 8192, perm::READ | perm::EXECUTE),
        nr::VM_MAP,
        mo,
        Error::AccessDenied,
    )?;
    let code = ok_or(
        sys::exec_grant(startup::EXEC_GRANT, mo, 4096, 4096),
        "exec_grant failed",
    )?;
    let (kind, held) = ok_or(sys::handle_info(code), "handle_info failed")?;
    if kind != object_type::MEMORY || held & rights::EXECUTE == 0 || held & rights::WRITE != 0 {
        return Err("a granted copy is not executable-only memory");
    }
    cx.denied(
        sys::mo_write(code, 0, &data),
        nr::MO_WRITE,
        code,
        Error::AccessDenied,
    )?;
    let m = ok_or(
        sys::vm_map(code, 0, 4096, perm::READ | perm::EXECUTE),
        "a granted copy cannot be mapped executable",
    )?;
    let same = m.bytes()[..64] == data;
    ok_or(m.unmap(), "unmap failed")?;
    if !same {
        return Err("a granted copy holds other bytes");
    }
    if sys::exec_grant(startup::EXEC_GRANT, mo, 4096, 8192) != Err(Error::InvalidArgument) {
        return Err("a range past the object's end was granted");
    }
    let ro = ok_or(
        sys::handle_duplicate(startup::EXEC_GRANT, rights::INSPECT),
        "duplicate failed",
    )?;
    cx.denied(
        sys::exec_grant(ro, mo, 0, 4096),
        nr::EXEC_GRANT,
        ro,
        Error::AccessDenied,
    )?;
    for h in [code, ro, mo] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// A process's row counts its CPU time and the memory objects it made.
pub fn record_cpu_and_memory(_: &mut Ctx) -> Outcome {
    let before = ok_or(sys::process_record(startup::PROCESS), "no own record")?;
    if before.cause != cause::BOOT || before.cpu_ns == 0 {
        return Err("own record has the wrong cause or no CPU time");
    }
    let mo = ok_or(sys::mo_create(1 << 20), "mo_create failed")?;
    let with = ok_or(sys::process_record(startup::PROCESS), "no own record")?;
    ok_or(sys::handle_close(mo), "close failed")?;
    let after = ok_or(sys::process_record(startup::PROCESS), "no own record")?;
    println!(
        "measure: user::process_memory_bytes before {} with 1 MiB {} after {}",
        before.memory, with.memory, after.memory
    );
    if with.memory != before.memory + (1 << 20) || after.memory != before.memory {
        return Err("a 1 MiB object is not counted in the process's memory while it exists");
    }
    if after.cpu_ns < before.cpu_ns {
        return Err("CPU time went backwards");
    }
    Ok(())
}

pub fn spawn_needs_rights(cx: &mut Ctx) -> Outcome {
    let a = new_account("test-rights", |_| {})?;
    // A memory object the process made itself carries no EXECUTE.
    let mo = ok_or(sys::mo_create(4096), "mo_create failed")?;
    let mut args = spawn_args(a, role::EXIT, 0, "");
    args.image = mo;
    cx.denied(
        sys::process_spawn(&args),
        nr::PROCESS_SPAWN,
        mo,
        Error::AccessDenied,
    )?;
    // Starting a process in an account needs MANAGE on it.
    let ro = ok_or(
        sys::handle_duplicate(a, rights::INSPECT),
        "duplicate failed",
    )?;
    cx.denied(
        sys::process_spawn(&spawn_args(ro, role::EXIT, 0, "")),
        nr::PROCESS_SPAWN,
        ro,
        Error::AccessDenied,
    )?;
    for h in [mo, ro, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

pub fn kill_ends_every_thread(_: &mut Ctx) -> Outcome {
    let a = new_account("test-kill", |_| {})?;
    let p = spawn(a, role::SPIN, 3)?;
    // Wait until the main thread and its three spinners all run.
    let deadline = ms_from_now(5000);
    while ok_or(sys::account_stats(a), "cannot read account stats")?.threads < 4 {
        if clock_ns() > deadline {
            return Err("child's threads did not start");
        }
        sys::thread_yield();
    }
    let killed_at = clock_ns();
    ok_or(sys::process_kill(p, 7), "process_kill failed")?;
    let code = wait_exit(p, 2000)?;
    let ms = (clock_ns() - killed_at) / 1_000_000;
    println!("measure: user::kill_to_exit_ms {ms}");
    let s = ok_or(sys::account_stats(a), "cannot read account stats")?;
    if code != 7 {
        return Err("killed process has the wrong exit code");
    }
    if s.threads != 0 || s.processes != 0 || s.handles != 0 {
        return Err("killed process still counts against its account");
    }
    ok_or(sys::handle_close(p), "close failed")?;
    ok_or(sys::handle_close(a), "close failed")
}

pub fn thread_limit(_: &mut Ctx) -> Outcome {
    let a = new_account("test-threads", |l| l.threads = 3)?;
    let p = spawn(a, role::THREADS, 0)?;
    // The main thread counts too: two more fit.
    let code = wait_exit(p, 5000)?;
    if code != 2 {
        return Err("thread limit was not enforced at the right count");
    }
    let refused = ok_or(sys::denials(p), "cannot read the child's denials")?;
    if !refused
        .iter()
        .any(|d| d.call == nr::THREAD_START as u32 && d.error == Error::LimitReached as u32)
    {
        return Err("the refused thread_start is not in the child's denials ring");
    }
    ok_or(sys::handle_close(p), "close failed")?;
    ok_or(sys::handle_close(a), "close failed")
}

pub fn process_limit(cx: &mut Ctx) -> Outcome {
    let a = new_account("test-procs", |l| l.processes = 1)?;
    let first = spawn(a, role::SPIN, 0)?;
    cx.denied(
        sys::process_spawn(&spawn_args(a, role::EXIT, 0, "")),
        nr::PROCESS_SPAWN,
        0,
        Error::LimitReached,
    )?;
    ok_or(sys::process_kill(first, 0), "process_kill failed")?;
    wait_exit(first, 2000)?;
    // Room again once the first one has gone.
    let second = spawn(a, role::EXIT, 0)?;
    wait_exit(second, 5000)?;
    for h in [first, second, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

pub fn move_between_accounts(_: &mut Ctx) -> Outcome {
    let a = new_account("test-move-a", |_| {})?;
    let b = new_account("test-move-b", |_| {})?;
    let p = spawn(a, role::SPIN, 1)?;
    let deadline = ms_from_now(5000);
    while ok_or(sys::account_stats(a), "cannot read account stats")?.threads < 2 {
        if clock_ns() > deadline {
            return Err("child's threads did not start");
        }
        sys::thread_yield();
    }
    ok_or(sys::account_move(b, p), "account_move failed")?;
    let (sa, sb) = (
        ok_or(sys::account_stats(a), "stats")?,
        ok_or(sys::account_stats(b), "stats")?,
    );
    if sa.processes != 0 || sa.threads != 0 || sb.processes != 1 || sb.threads != 2 {
        return Err("counts did not move with the process");
    }
    let record = ok_or(sys::process_record(p), "cannot read the process record")?;
    if record.account != sb.id {
        return Err("process record names the old account");
    }
    // CPU time is billed to the new account from now on.
    let cpu_a = sa.cpu_ns;
    let cpu_b = sb.cpu_ns;
    let t = ok_or(sys::timer_create(), "timer_create failed")?;
    ok_or(sys::timer_set(t, ms_from_now(50), 0), "timer_set failed")?;
    ok_or(
        sys::object_wait_one(t, signal::SIGNALED, ms_from_now(5000)),
        "timer did not fire",
    )?;
    let (sa, sb) = (
        ok_or(sys::account_stats(a), "stats")?,
        ok_or(sys::account_stats(b), "stats")?,
    );
    // Up to one charge per CPU may still land on the old account.
    if sb.cpu_ns - cpu_b < 10_000_000 || sa.cpu_ns - cpu_a > 5_000_000 {
        return Err("CPU time is not billed to the new account");
    }
    ok_or(sys::process_kill(p, 0), "process_kill failed")?;
    wait_exit(p, 2000)?;
    for h in [t, p, a, b] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// Exit criterion: an account limited to 20% CPU measures 19–21% over 10 s.
pub fn cpu_quota(_: &mut Ctx) -> Outcome {
    let a = new_account("test-quota", |l| {
        l.cpu_budget_ns = 20_000_000;
        l.cpu_period_ns = 100_000_000;
    })?;
    // Two spinning threads plus the sleeping main thread, so the quota is
    // shared across CPUs where there are several.
    let p = spawn(a, role::SPIN, 2)?;
    let t = ok_or(sys::timer_create(), "timer_create failed")?;
    let sleep = |ms: u64| -> Outcome {
        ok_or(sys::timer_set(t, ms_from_now(ms), 0), "timer_set failed")?;
        ok_or(
            sys::object_wait_one(t, signal::SIGNALED, ms_from_now(ms + 5000)),
            "timer did not fire",
        )
        .map(|_| ())
    };
    sleep(300)?;
    let (cpu0, t0) = (ok_or(sys::account_stats(a), "stats")?.cpu_ns, clock_ns());
    sleep(10_000)?;
    let (cpu1, t1) = (ok_or(sys::account_stats(a), "stats")?.cpu_ns, clock_ns());
    ok_or(sys::process_kill(p, 0), "process_kill failed")?;
    wait_exit(p, 2000)?;
    let permille = (cpu1 - cpu0) * 1000 / (t1 - t0);
    println!(
        "measure: user::cpu_quota_20pct_measured {}.{}% over {} ms",
        permille / 10,
        permille % 10,
        (t1 - t0) / 1_000_000
    );
    for h in [t, p, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    (190..=210)
        .contains(&permille)
        .then_some(())
        .ok_or("CPU use of the limited account is outside 19-21%")
}

/// Exit criterion: a 64 MiB commit limit gives `OutOfMemory` at the
/// allocation that crosses it, and nothing else is affected.
pub fn commit_limit(_: &mut Ctx) -> Outcome {
    let limit = 64 * MIB;
    let a = new_account("test-commit", |l| l.memory_commit = limit)?;
    let p = spawn(a, role::COMMIT, limit)?;
    let code = wait_exit(p, 10_000)?;
    let denials = ok_or(sys::denials(p), "cannot read the child's denials")?;
    let s = ok_or(sys::account_stats(a), "stats")?;
    for h in [p, a] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    match code as i32 {
        commit_result::OK => {}
        commit_result::REFUSED_EARLY => return Err("an allocation below the limit was refused"),
        commit_result::NEVER_REFUSED => return Err("the limit was crossed without a refusal"),
        commit_result::WRONG_ERROR => return Err("the refusal was not OutOfMemory"),
        commit_result::OTHER_CALLS_FAILED => {
            return Err("after the refusal, calls that fit failed or the refusal charged memory");
        }
        _ => return Err("commit child failed"),
    }
    if !denials
        .iter()
        .any(|d| d.call == nr::MO_CREATE as u32 && d.error == Error::OutOfMemory as u32)
    {
        return Err("the refused mo_create is not in the child's denials ring");
    }
    if s.committed != 0 {
        return Err("memory is still committed to the account after its process exited");
    }
    // The rest of the system is unaffected: this process can still commit.
    let mo = ok_or(sys::mo_create(16 * MIB), "parent cannot allocate any more")?;
    ok_or(sys::handle_close(mo), "close failed")
}

/// This process's code address (a function), stack address (a local) and
/// the address `vm_map` picked for a new 4 KiB object.
fn addresses() -> Result<[u64; 3], Error> {
    let local = 0u8;
    let mo = sys::mo_create(4096)?;
    let m = sys::vm_map(mo, 0, 4096, perm::READ)?;
    Ok([
        child_main as *const () as u64,
        core::ptr::from_ref(&local) as u64,
        m.addr() as u64,
    ])
}

/// Address-space layout randomisation (ARCHITECTURE.md §4.2): two processes
/// started from the same image get different code, stack and mapping
/// addresses, the code at the same offset within a page (the image is
/// relocated as a whole), and the same image id.
pub fn layout_is_randomised(_: &mut Ctx) -> Outcome {
    let a = new_account("test-aslr", |_| {})?;
    let mut seen = [[0u64; 3]; 3];
    seen[0] = ok_or(addresses(), "own addresses")?;
    for slot in &mut seen[1..] {
        let (mine, theirs) = ok_or(sys::channel_create(), "channel_create failed")?;
        let p = spawn_with(a, role::ADDRESSES, 0, &[(theirs, rights::WRITE)])?;
        ok_or(sys::handle_close(theirs), "close failed")?;
        if wait_exit(p, 5000)? != 0 {
            return Err("child could not report its addresses");
        }
        let mut msg = [0u8; 24];
        let r = ok_or(
            sys::channel_recv(mine, &mut msg, &mut [], 1),
            "no addresses",
        )?;
        if r.bytes != 24 {
            return Err("short address message");
        }
        for (v, chunk) in slot.iter_mut().zip(msg.as_chunks::<8>().0) {
            *v = u64::from_le_bytes(*chunk);
        }
        let prov = ok_or(sys::provenance(p), "provenance")?;
        let own = ok_or(sys::provenance(startup::PROCESS), "provenance")?;
        if prov.image != own.image {
            return Err("relocation changed the image id");
        }
        for h in [mine, p] {
            ok_or(sys::handle_close(h), "close failed")?;
        }
    }
    println!(
        "measure: user::aslr_code_bases {:#x} {:#x} {:#x}",
        seen[0][0], seen[1][0], seen[2][0]
    );
    for i in 0..3 {
        for j in i + 1..3 {
            for k in 0..3 {
                if seen[i][k] == seen[j][k] {
                    return Err("two processes got the same address");
                }
            }
            if seen[i][0] % 4096 != seen[j][0] % 4096 {
                return Err("code moved by less than whole pages");
            }
        }
    }
    ok_or(sys::handle_close(a), "close failed")
}
