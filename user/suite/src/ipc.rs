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
    // The answer to the last call, sent together with the next receive.
    let mut answer: Option<(u64, usize)> = None;
    loop {
        let received = match answer.take() {
            Some((id, len)) => sys::channel_reply_recv(ch, id, &mut buf, len, &mut [], 0, 0),
            None => sys::channel_recv(ch, &mut buf, &mut [], 0),
        };
        let Ok(r) = received else {
            return 1;
        };
        let len = match &buf[..r.bytes] {
            b"who" => {
                buf[..8].copy_from_slice(&r.sender_pid.to_le_bytes());
                buf[8..16].copy_from_slice(&r.sender_account.to_le_bytes());
                16
            }
            b"spin" => {
                let until = clock_ns() + 2_000_000;
                while clock_ns() < until {
                    core::hint::spin_loop();
                }
                buf[..4].copy_from_slice(b"done");
                4
            }
            b"quit" => {
                let _ = sys::channel_reply(ch, r.call_id, b"bye", &[]);
                return 0;
            }
            // Anything else is echoed.
            _ => r.bytes,
        };
        if r.call_id != 0 {
            answer = Some((r.call_id, len));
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

pub fn recv_deadline_and_size(cx: &mut Ctx) -> Outcome {
    let (a, b) = ok_or(sys::channel_create(), "channel_create failed")?;
    // Replying while receiving needs WRITE as well as READ.
    let read_only = ok_or(
        sys::handle_duplicate(b, rights::READ | rights::WAIT),
        "duplicate failed",
    )?;
    let mut buf = [0u8; 4];
    cx.denied(
        sys::channel_reply_recv(read_only, 1, &mut buf, 0, &mut [], 0, 1),
        nr::CHANNEL_RECV,
        read_only,
        Error::AccessDenied,
    )?;
    ok_or(sys::handle_close(read_only), "close failed")?;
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
    // Benchmark (ARCHITECTURE.md §12): round trips of a 64-byte message,
    // which the server echoes.
    let mut message = [0u8; 64];
    for (i, b) in message.iter_mut().enumerate() {
        *b = i as u8 ^ 0x5a;
    }
    for _ in 0..100 {
        ok_or(call(&mut buf, &message), "call failed")?;
    }
    let irq_before = ok_or(sys::system_stats(startup::ACCOUNT), "system stats")?.interrupts;
    let start = clock_ns();
    let mut last = 0;
    for _ in 0..ROUND_TRIPS {
        last = ok_or(call(&mut buf, &message), "call failed")?.bytes;
    }
    let ns = (clock_ns() - start) / ROUND_TRIPS;
    let irqs = ok_or(sys::system_stats(startup::ACCOUNT), "system stats")?.interrupts - irq_before;
    if last != 64 || buf != message {
        return Err("the echoed message differs");
    }
    println!(
        "measure: user::ipc_round_trip_ns {ns} (64 bytes; {irqs} interrupts in {ROUND_TRIPS} round trips)"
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
