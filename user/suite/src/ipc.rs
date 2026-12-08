//! Milestone 2 step 8 tests: channels (bytes, handles, bounded queues
//! charged to the sender, kernel-stamped sender ids), `channel_call` with
//! billing donated to the caller, futexes, and the IPC round-trip benchmark.

use crate::procs::{new_account, spawn_with, wait_exit};
use crate::{Ctx, Outcome, ms_from_now, ok_or, stack};
use core::sync::atomic::{AtomicU32, Ordering};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, clock_ns, nr, println, rights, signal, startup};

/// Round trips timed by the benchmark.
const ROUND_TRIPS: u64 = 10_000;

/// The IPC server child: answers calls on the endpoint it was given until
/// told to quit. `who` → the sender ids it saw; `spin` → 2 ms of CPU first;
/// anything else is echoed.
pub fn server_main() -> i32 {
    let ch = startup::FIRST_PASSED;
    let mut buf = [0u8; 64];
    loop {
        let Ok(r) = sys::channel_recv(ch, &mut buf, &mut [], 0) else {
            return 1;
        };
        let msg = &buf[..r.bytes];
        let mut out = [0u8; 16];
        let reply: &[u8] = if msg == b"who" {
            out[..8].copy_from_slice(&r.sender_pid.to_le_bytes());
            out[8..].copy_from_slice(&r.sender_account.to_le_bytes());
            &out
        } else if msg == b"spin" {
            let until = clock_ns() + 2_000_000;
            while clock_ns() < until {
                core::hint::spin_loop();
            }
            b"done"
        } else if msg == b"quit" {
            let _ = sys::channel_reply(ch, r.call_id, b"bye", &[]);
            return 0;
        } else {
            &buf[..r.bytes]
        };
        // Copy out first: `reply` may borrow `buf`.
        let mut tmp = [0u8; 64];
        let n = reply.len();
        tmp[..n].copy_from_slice(reply);
        if r.call_id != 0 && sys::channel_reply(ch, r.call_id, &tmp[..n], &[]).is_err() {
            return 2;
        }
    }
}

pub fn bytes_and_handles(cx: &mut Ctx) -> Outcome {
    let (a, b) = ok_or(sys::channel_create(), "channel_create failed")?;
    let e = ok_or(sys::event_create(), "event_create failed")?;
    ok_or(sys::channel_send(a, b"hello", &[e]), "channel_send failed")?;
    // The event's handle moved: it is gone from this table...
    cx.denied(sys::handle_info(e), nr::HANDLE_INFO, e, Error::BadHandle)?;
    let mut buf = [0u8; 16];
    let mut hs = [0 as Handle; 4];
    let r = ok_or(
        sys::channel_recv(b, &mut buf, &mut hs, 0),
        "channel_recv failed",
    )?;
    let me = ok_or(sys::provenance(startup::PROCESS), "provenance")?;
    let account = ok_or(sys::account_stats(startup::ACCOUNT), "stats")?;
    if &buf[..r.bytes] != b"hello" || r.handles != 1 {
        return Err("message arrived changed");
    }
    if r.sender_pid != me.pid || r.sender_account != account.id || r.call_id != 0 {
        return Err("sender ids are not the sender's");
    }
    // ...and arrives with its rights.
    ok_or(
        sys::object_signal(hs[0], 0, signal::SIGNALED),
        "received event handle does not work",
    )?;
    // Neither end of a channel can travel through it.
    if sys::channel_send(a, b"x", &[a]) != Err(Error::InvalidArgument)
        || sys::channel_send(a, b"x", &[b]) != Err(Error::InvalidArgument)
    {
        return Err("a channel end was sent through its own channel");
    }
    for h in [hs[0], a, b] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

pub fn bounded_and_charged(_: &mut Ctx) -> Outcome {
    let (a, b) = ok_or(sys::channel_create(), "channel_create failed")?;
    let committed = || ok_or(sys::account_stats(startup::ACCOUNT), "stats").map(|s| s.committed);
    let before = committed()?;
    let payload = [7u8; 1000];
    for _ in 0..64 {
        ok_or(
            sys::channel_send(a, &payload, &[]),
            "send below the bound failed",
        )?;
    }
    if committed()? != before + 64 * 1000 {
        return Err("queued bytes are not charged to the sender's account");
    }
    if sys::channel_send(a, &payload, &[]) != Err(Error::ShouldWait) {
        return Err("a 65th queued message was accepted");
    }
    if sys::object_wait_one(a, signal::WRITABLE, 1) != Err(Error::TimedOut) {
        return Err("a full channel still signals WRITABLE");
    }
    let mut buf = [0u8; 1000];
    ok_or(sys::channel_recv(b, &mut buf, &mut [], 0), "recv failed")?;
    ok_or(
        sys::object_wait_one(a, signal::WRITABLE, 1),
        "WRITABLE did not come back after a receive",
    )?;
    // Closing the receiver drops what was queued and tells the sender.
    ok_or(sys::handle_close(b), "close failed")?;
    if committed()? != before {
        return Err("dropped messages are still charged");
    }
    ok_or(
        sys::object_wait_one(a, signal::PEER_CLOSED, 1),
        "PEER_CLOSED not signalled",
    )?;
    if sys::channel_send(a, b"x", &[]) != Err(Error::PeerClosed)
        || sys::channel_recv(a, &mut buf, &mut [], 0).map(|_| ()) != Err(Error::PeerClosed)
    {
        return Err("calls on a channel with a closed peer did not fail with PeerClosed");
    }
    ok_or(sys::handle_close(a), "close failed")
}

pub fn recv_deadline_and_size(_: &mut Ctx) -> Outcome {
    let (a, b) = ok_or(sys::channel_create(), "channel_create failed")?;
    let mut small = [0u8; 2];
    if sys::channel_recv(b, &mut small, &mut [], 1).map(|_| ()) != Err(Error::TimedOut) {
        return Err("polling an empty channel did not time out");
    }
    ok_or(sys::channel_send(a, b"four", &[]), "send failed")?;
    if sys::channel_recv(b, &mut small, &mut [], 0).map(|_| ()) != Err(Error::BufferTooSmall) {
        return Err("a too-small buffer was not refused");
    }
    let mut big = [0u8; 8];
    let r = ok_or(
        sys::channel_recv(b, &mut big, &mut [], 0),
        "message was lost after BufferTooSmall",
    )?;
    if &big[..r.bytes] != b"four" {
        return Err("message changed");
    }
    for h in [a, b] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

/// Calls to a server in another process: sender ids, billing of the
/// server's time to the caller, and the round-trip benchmark.
pub fn call_and_benchmark(_: &mut Ctx) -> Outcome {
    let s = new_account("test-server", |_| {})?;
    let (client, server_end) = ok_or(sys::channel_create(), "channel_create failed")?;
    let p = spawn_with(
        s,
        crate::procs::role::IPC_SERVER,
        0,
        &[(server_end, rights::READ | rights::WRITE | rights::WAIT)],
    )?;
    // The child has its own handle to that end now.
    ok_or(sys::handle_close(server_end), "close failed")?;
    let mut buf = [0u8; 64];
    let call = |buf: &mut [u8; 64], msg: &[u8]| {
        buf[..msg.len()].copy_from_slice(msg);
        sys::channel_call(client, buf, msg.len(), &mut [], 0, ms_from_now(5000))
    };
    let r = ok_or(call(&mut buf, b"who"), "call failed")?;
    let me = ok_or(sys::provenance(startup::PROCESS), "provenance")?;
    let account = ok_or(sys::account_stats(startup::ACCOUNT), "stats")?;
    let seen_pid = u64::from_le_bytes(buf[..8].try_into().unwrap_or([0; 8]));
    let seen_account = u64::from_le_bytes(buf[8..16].try_into().unwrap_or([0; 8]));
    if r.bytes != 16 || seen_pid != me.pid || seen_account != account.id {
        return Err("the server did not see the caller's ids");
    }
    // 20 calls that each cost the server 2 ms of CPU: billed to the caller.
    let server_before = ok_or(sys::account_stats(s), "stats")?.cpu_ns;
    for _ in 0..20 {
        ok_or(call(&mut buf, b"spin"), "call failed")?;
    }
    let server_ms = (ok_or(sys::account_stats(s), "stats")?.cpu_ns - server_before) / 1_000_000;
    println!("measure: user::ipc_server_ms_billed_to_server {server_ms} of 40");
    if server_ms > 10 {
        return Err("a server's time on calls was billed to the server, not the caller");
    }
    // Benchmark: small round trips.
    for _ in 0..100 {
        ok_or(call(&mut buf, b"ping1234"), "call failed")?;
    }
    let irq_before = ok_or(sys::system_stats(startup::ACCOUNT), "system stats")?.interrupts;
    vros_rt::syscall2(250, 0, 0);
    let start = clock_ns();
    for _ in 0..ROUND_TRIPS {
        ok_or(call(&mut buf, b"ping1234"), "call failed")?;
    }
    vros_rt::syscall2(250, 1, ROUND_TRIPS as usize);
    let ns = (clock_ns() - start) / ROUND_TRIPS;
    let irqs = ok_or(sys::system_stats(startup::ACCOUNT), "system stats")?.interrupts - irq_before;
    println!(
        "measure: user::ipc_round_trip_ns {ns} ({irqs} interrupts in {ROUND_TRIPS} round trips)"
    );
    // The cheapest system call, for comparison.
    let start = clock_ns();
    for _ in 0..ROUND_TRIPS {
        clock_ns();
    }
    let ns = (clock_ns() - start) / ROUND_TRIPS;
    println!("measure: user::null_syscall_ns {ns}");
    ok_or(call(&mut buf, b"quit"), "call failed")?;
    if wait_exit(p, 5000)? != 0 {
        return Err("server failed");
    }
    for h in [client, p, s] {
        ok_or(sys::handle_close(h), "close failed")?;
    }
    Ok(())
}

static WORD: AtomicU32 = AtomicU32::new(0);
static WOKE: AtomicU32 = AtomicU32::new(0);

extern "C" fn futex_sleeper(_: usize) -> ! {
    let r = sys::futex_wait(&WORD, 0, ms_from_now(5000));
    WOKE.store(
        if r.is_ok() && WORD.load(Ordering::SeqCst) == 1 {
            1
        } else {
            2
        },
        Ordering::SeqCst,
    );
    sys::thread_exit(0)
}

pub fn futex_wait_wake(_: &mut Ctx) -> Outcome {
    if sys::futex_wait(&WORD, 5, 0).is_err() {
        return Err("futex_wait with a different value did not return at once");
    }
    if sys::futex_wait(&WORD, 0, ms_from_now(10)) != Err(Error::TimedOut) {
        return Err("futex_wait did not time out");
    }
    let t = ok_or(
        sys::thread_create(futex_sleeper, stack()?, 0),
        "thread_create failed",
    )?;
    ok_or(sys::thread_start(t), "thread_start failed")?;
    // Wake only once it sleeps (retry: it may not have got there yet).
    let deadline = ms_from_now(5000);
    WORD.store(1, Ordering::SeqCst);
    let mut woken = 0;
    while woken == 0 && WOKE.load(Ordering::SeqCst) == 0 {
        if clock_ns() > deadline {
            return Err("sleeper was never woken");
        }
        woken = ok_or(sys::futex_wake(&WORD, 1), "futex_wake failed")?;
        sys::thread_yield();
    }
    ok_or(
        sys::object_wait_one(t, signal::TERMINATED, ms_from_now(5000)),
        "sleeper did not finish",
    )?;
    ok_or(sys::handle_close(t), "close failed")?;
    match WOKE.load(Ordering::SeqCst) {
        1 => Ok(()),
        _ => Err("sleeper woke without the value changing"),
    }
}
