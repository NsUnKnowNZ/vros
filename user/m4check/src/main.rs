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
//!
//! Started by `devmgr` (no role argument, a `device` capability), it is
//! the test driver `test-input`: it checks what `devmgr` gave it, then
//! answers `ping` from clients with `pong <restarts>`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use vros_rt::fsproto::{Stat, op, reply_status};
use vros_rt::process;
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, clock_ns, env, object_type, pci, println, signal};

vros_rt::entry!(main);

fn main() -> i32 {
    let restarts: u32 = var("VROS_RESTARTS")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut args = env::args();
    let _ = args.next();
    if env::capability("device").is_some() {
        return driver(restarts);
    }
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
    if given != 2 {
        fail("exactly two capabilities", &given);
    }
    let highest = env::capability("connect:devmgr").unwrap_or(0);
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
    // 4. devmgr: a channel to the test driver, which answers; after the
    // driver is killed, devmgr restarts it and a new channel reaches it.
    match env::capability("connect:devmgr") {
        None => fail("connect:devmgr", &"no VROS_CAP_connect:devmgr"),
        Some(devmgr) => {
            if let Err(e) = devices(devmgr) {
                fail("devmgr", &e);
            }
        }
    }
    // 5. Give the other services time to show their restart behaviour.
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

/// Sends `request` on `channel`, returns the reply's length in `buf`.
fn call(channel: Handle, request: &[u8], buf: &mut [u8; 64]) -> Result<usize, Error> {
    buf[..request.len()].copy_from_slice(request);
    sys::channel_call(channel, buf, request.len(), &mut [], 0, 0).map(|got| got.bytes)
}

fn devices(devmgr: Handle) -> Result<(), &'static str> {
    let nothing = process::open_device(devmgr, "nothing");
    if nothing != Err(Error::NotFound) {
        println!("m4check: open nothing: {nothing:?}");
        return Err("a class no driver offers was found");
    }
    let mut buf = [0u8; 64];
    let ping = |ch: Handle, buf: &mut [u8; 64]| -> Result<u8, &'static str> {
        let n = call(ch, b"ping", buf).map_err(|_| "ping failed")?;
        match &buf[..n] {
            [b'p', b'o', b'n', b'g', b' ', r] => Ok(*r),
            _ => Err("bad pong"),
        }
    };
    let first = process::open_device(devmgr, "test").map_err(|_| "cannot open class test")?;
    if ping(first, &mut buf)? != b'0' {
        return Err("first instance is not restart 0");
    }
    let start = clock_ns();
    let n = call(devmgr, b"kill test-input", &mut buf).map_err(|_| "kill call failed")?;
    reply_status(&buf[..n]).map_err(|_| "devmgr refused to kill")?;
    if sys::object_wait_one(first, signal::PEER_CLOSED, clock_ns() + 2_000_000_000).is_err() {
        return Err("the killed driver's channel did not close");
    }
    let second = process::open_device(devmgr, "test").map_err(|_| "cannot reopen class test")?;
    if ping(second, &mut buf)? != b'1' {
        return Err("second instance is not restart 1");
    }
    println!(
        "m4check: test-input killed, reset, restarted and answered again in {} ms",
        (clock_ns() - start) / 1_000_000
    );
    let n = call(devmgr, b"bogus", &mut buf).map_err(|_| "bogus call failed")?;
    if reply_status(&buf[..n]) != Err(Error::InvalidArgument) {
        return Err("devmgr accepted a bogus request");
    }
    for h in [first, second] {
        let _ = sys::handle_close(h);
    }
    Ok(())
}

/// The test driver: checks its capabilities, then answers clients.
fn driver(restarts: u32) -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("test-input: FAILED: missing capabilities");
        return 1;
    };
    let id = sys::pci_config_read(device, pci::VENDOR_ID, 4).unwrap_or(0);
    let types = (
        sys::handle_info(device).map(|(k, _)| k),
        sys::handle_info(domain).map(|(k, _)| k),
    );
    if types != (Ok(object_type::PCI_DEVICE), Ok(object_type::IOMMU_DOMAIN)) {
        println!("test-input: FAILED: wrong handle types {types:?}");
        return 1;
    }
    // Attached to its domain, so it may master the bus and get buffers.
    let command = sys::pci_config_read(device, pci::COMMAND, 2).unwrap_or(0);
    let master = u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER);
    if sys::pci_config_write(device, pci::COMMAND, 2, command | master).is_err()
        || sys::dma_buffer_create(domain, 4096).is_err()
    {
        println!("test-input: FAILED: no bus mastering or DMA buffer in its domain");
        return 1;
    }
    println!(
        "test-input: driving {:04x}:{:04x} (VROS_RESTARTS={restarts})",
        id & 0xFFFF,
        id >> 16
    );
    let mut name = [0u8; 64];
    loop {
        let mut handles = [0; 1];
        match sys::channel_recv(accept, &mut name, &mut handles, 0) {
            Ok(got) if got.handles == 1 => serve(handles[0], restarts),
            Ok(_) => {}
            Err(_) => return 1,
        }
    }
}

fn serve(client: Handle, restarts: u32) {
    let mut buf = [0u8; 64];
    while let Ok(got) = sys::channel_recv(client, &mut buf, &mut [], 0) {
        let reply = [b'p', b'o', b'n', b'g', b' ', b'0' + (restarts % 10) as u8];
        if &buf[..got.bytes] != b"ping"
            || sys::channel_reply(client, got.call_id, &reply, &[]).is_err()
        {
            break;
        }
    }
    let _ = sys::handle_close(client);
}
