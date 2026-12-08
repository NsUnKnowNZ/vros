//! `m4check`: the M4 test image's services (`etc/manifest.toml` there).
//! The first argument picks the role:
//!
//! - `check`: checks what the supervisor gave it (a client channel to `fs`
//!   and nothing else, its account's memory limit), waits so the other
//!   roles can show their restart behaviour, then prints
//!   `m4check: all checks passed` and exits (the manifest ends the system
//!   when it does).
//! - `flaky`: fails on its first run, then stays up.
//! - `crash`: always fails (restart back-off).
//! - `once`: exits with 0 (`on-failure` does not restart it).
//! - `chatty`: writes 4 KiB of log lines, then stays up (log ring limit).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use vros_rt::fsproto::{Stat, op, reply_status};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, clock_ns, env, object_type, println, signal};

vros_rt::entry!(main);

fn main() -> i32 {
    let restarts: u32 = var("VROS_RESTARTS")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut args = env::args();
    let _ = args.next();
    match args.next().unwrap_or(b"") {
        b"check" => check(),
        b"flaky" => {
            println!("flaky: VROS_RESTARTS={restarts}");
            if restarts == 0 {
                return 1;
            }
            idle()
        }
        b"crash" => {
            println!("crash: VROS_RESTARTS={restarts}");
            3
        }
        b"once" => {
            println!("once: done");
            0
        }
        b"chatty" => {
            // 64 lines of 64 bytes.
            for i in 0..64 {
                println!("chatty: line {i:02} ..............................................");
            }
            idle()
        }
        _ => {
            println!("m4check: unknown role");
            2
        }
    }
}

fn var(name: &str) -> Option<&'static str> {
    env::vars()
        .find(|(k, _)| *k == name.as_bytes())
        .and_then(|(_, v)| core::str::from_utf8(v).ok())
}

/// Stays up until killed.
fn idle() -> i32 {
    match sys::event_create() {
        Ok(e) => {
            let _ = sys::object_wait_one(e, signal::SIGNALED, 0);
            0
        }
        Err(_) => 1,
    }
}

fn check() -> i32 {
    let mut failed = 0;
    let mut fail = |what: &str, why: &dyn core::fmt::Debug| {
        println!("m4check: FAILED: {what}: {why:?}");
        failed += 1;
    };
    // 1. The client channel to fs works: stat the manifest through it.
    match env::capability("connect:fs") {
        None => fail("connect:fs", &"no VROS_CAP_connect:fs"),
        Some(fs) => match stat(fs, b"etc/manifest.toml") {
            Ok(s) if s.size > 0 => {
                println!("m4check: fs answers through connect:fs ({} bytes)", s.size)
            }
            other => fail("stat etc/manifest.toml through fs", &other),
        },
    }
    // 2. Nothing else was given: no other capability variables, and no
    // handle numbers past the ones named.
    let given: usize = env::vars()
        .filter(|(k, _)| k.starts_with(b"VROS_CAP_"))
        .count();
    if given != 1 {
        fail("exactly one capability", &given);
    }
    let highest = env::capability("connect:fs").unwrap_or(0);
    for h in highest + 1..highest + 8 {
        if let Ok((kind, _)) = sys::handle_info(h) {
            fail("unexpected handle", &(h, kind));
        }
    }
    if let Some(h) = env::capability("connect:fs")
        && sys::handle_info(h).map(|(k, _)| k) != Ok(object_type::CHANNEL)
    {
        fail("connect:fs is a channel", &h);
    }
    // 3. The account's memory limit (memory_mib = 8) holds.
    match sys::mo_create(16 << 20) {
        Err(Error::OutOfMemory) => {
            println!("m4check: 16 MiB refused by the 8 MiB account limit");
        }
        other => fail("16 MiB over an 8 MiB limit", &other),
    }
    // 4. Give the other services time to show their restart behaviour.
    vros_rt::thread::sleep_until(clock_ns() + 1_600_000_000);
    if failed == 0 {
        println!("m4check: all checks passed");
        0
    } else {
        println!("m4check: {failed} check(s) failed");
        1
    }
}

fn stat(fs: Handle, path: &[u8]) -> Result<Stat, Error> {
    let mut buf = [0u8; 256];
    buf[0] = op::STAT;
    buf[1..=path.len()].copy_from_slice(path);
    let got = sys::channel_call(fs, &mut buf, 1 + path.len(), &mut [], 0, 0)?;
    let body = reply_status(&buf[..got.bytes])?;
    body.first_chunk::<{ Stat::SIZE }>()
        .map(Stat::decode)
        .ok_or(Error::InvalidArgument)
}
