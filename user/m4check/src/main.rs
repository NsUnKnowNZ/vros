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
//! the test driver `test-driver`: it checks what `devmgr` gave it, then
//! answers `ping` from clients with `pong <restarts>`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use vros_block::{Client, Request};
use vros_input::Event;
use vros_rt::fsproto::{Stat, op, reply_status};
use vros_rt::process;
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, clock_ns, env, object_type, pci, println, signal};
use vros_virtio::{Part, Queue, Transport};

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
    // 0. The processes the supervisor and devmgr started, once every
    // driver is up.
    if let Err(e) = processes() {
        fail("process table", &e);
    }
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
    if given != 3 {
        fail("exactly three capabilities", &given);
    }
    let highest = ["connect:fs", "connect:devmgr", "inspect"]
        .iter()
        .filter_map(|c| env::capability(c))
        .max()
        .unwrap_or(0);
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
    // 5. A driver that points its device outside its domain: the IOMMU
    // blocks the DMA (the kernel logs it), and the system goes on.
    if let Some(devmgr) = env::capability("connect:devmgr")
        && let Err(e) = stray_dma(devmgr)
    {
        fail("stray DMA", &e);
    }
    // 5b. The data disk through blk-virtio.
    if let Some(devmgr) = env::capability("connect:devmgr")
        && let Err(e) = disk(devmgr)
    {
        fail("block", &e);
    }
    // 6a. The virtio tablet: a move and a click through QMP arrive as a
    // pointer event and button events.
    if let Some(devmgr) = env::capability("connect:devmgr")
        && let Err(e) = pointer(devmgr)
    {
        fail("pointer", &e);
    }
    // 6. Keys typed through QMP arrive from input-virtio, then, once it is
    // stopped, from input-ps2.
    if let Some(devmgr) = env::capability("connect:devmgr")
        && let Err(e) = keys(devmgr)
    {
        fail("keys", &e);
    }
    // 7. Give the other services time to show their restart behaviour.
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
    let n = call(devmgr, b"kill test-driver", &mut buf).map_err(|_| "kill call failed")?;
    reply_status(&buf[..n]).map_err(|_| "devmgr refused to kill")?;
    if sys::object_wait_one(first, signal::PEER_CLOSED, clock_ns() + 2_000_000_000).is_err() {
        return Err("the killed driver's channel did not close");
    }
    let second = process::open_device(devmgr, "test").map_err(|_| "cannot reopen class test")?;
    if ping(second, &mut buf)? != b'1' {
        return Err("second instance is not restart 1");
    }
    println!(
        "m4check: test-driver killed, reset, restarted and answered again in {} ms",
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
        println!("test-driver: FAILED: missing capabilities");
        return 1;
    };
    let id = sys::pci_config_read(device, pci::VENDOR_ID, 4).unwrap_or(0);
    let types = (
        sys::handle_info(device).map(|(k, _)| k),
        sys::handle_info(domain).map(|(k, _)| k),
    );
    if types != (Ok(object_type::PCI_DEVICE), Ok(object_type::IOMMU_DOMAIN)) {
        println!("test-driver: FAILED: wrong handle types {types:?}");
        return 1;
    }
    // Attached to its domain, so it may master the bus and get buffers.
    let command = sys::pci_config_read(device, pci::COMMAND, 2).unwrap_or(0);
    let master = u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER);
    if sys::pci_config_write(device, pci::COMMAND, 2, command | master).is_err()
        || sys::dma_buffer_create(domain, 4096).is_err()
    {
        println!("test-driver: FAILED: no bus mastering or DMA buffer in its domain");
        return 1;
    }
    println!(
        "test-driver: driving {:04x}:{:04x} (VROS_RESTARTS={restarts})",
        id & 0xFFFF,
        id >> 16
    );
    let mut name = [0u8; 64];
    loop {
        let mut handles = [0; 1];
        match sys::channel_recv(accept, &mut name, &mut handles, 0) {
            Ok(got) if got.handles == 1 => serve(handles[0], restarts, device, domain),
            Ok(_) => {}
            Err(_) => return 1,
        }
    }
}

fn serve(client: Handle, restarts: u32, device: Handle, domain: Handle) {
    let mut buf = [0u8; 64];
    while let Ok(got) = sys::channel_recv(client, &mut buf, &mut [], 0) {
        let reply = match &buf[..got.bytes] {
            b"ping" => [b'p', b'o', b'n', b'g', b' ', b'0' + (restarts % 10) as u8],
            b"dma" => {
                let ok = dma_outside(device, domain).is_ok();
                [b'd', b'm', b'a', b' ', if ok { b'1' } else { b'0' }, b' ']
            }
            _ => break,
        };
        if sys::channel_reply(client, got.call_id, &reply, &[]).is_err() {
            break;
        }
    }
    let _ = sys::handle_close(client);
}

/// Test driver: has virtio-rng fill a buffer at a device address outside
/// its domain. The IOMMU must refuse the write.
fn dma_outside(device: Handle, domain: Handle) -> Result<(), Error> {
    let t = Transport::new(device)?;
    t.negotiate(0)?;
    let mut q = Queue::new(domain, t.queue_max(0).min(8))?;
    t.queue_enable(0, &mut q, vros_virtio::NO_VECTOR)?;
    t.driver_ok();
    let outside = Part {
        addr: 0x7000_0000,
        len: 64,
        device_writes: true,
    };
    q.submit(&[outside]).ok_or(Error::LimitReached)?;
    t.notify(&q);
    println!(
        "test-driver: asked virtio-rng to write to device address 0x70000000 (outside its domain)"
    );
    // What the device did with it, for the log: QEMU marks the device as
    // needing a reset (status bit 0x40) when it cannot map the buffer.
    let end = clock_ns() + 1_000_000_000;
    let mut used = None;
    while clock_ns() < end && used.is_none() && t.status() & 0x40 == 0 {
        used = q.take_used();
        vros_rt::thread::sleep_until(clock_ns() + 10_000_000);
    }
    println!(
        "test-driver: after 0x70000000: device status {:#x}, used entry {used:?}",
        t.status()
    );
    Ok(())
}

/// Asks the test driver to send its device outside its domain.
fn stray_dma(devmgr: Handle) -> Result<(), &'static str> {
    let ch = process::open_device(devmgr, "test").map_err(|_| "cannot open class test")?;
    let mut buf = [0u8; 64];
    let n = call(ch, b"dma", &mut buf).map_err(|_| "dma call failed")?;
    if &buf[..n] != b"dma 1 " {
        return Err("the test driver could not set up its device");
    }
    // The fault is reported asynchronously; give it a moment.
    vros_rt::thread::sleep_until(clock_ns() + 200_000_000);
    let _ = sys::handle_close(ch);
    println!("m4check: the test driver's stray DMA is done; still running");
    Ok(())
}

/// Names of the running processes under the supervisor, once every
/// driver for a present device has started (up to 10 s).
fn processes() -> Result<(), &'static str> {
    const DRIVERS: [&[u8]; 4] = [b"blk-virtio", b"input-virtio", b"input-ps2", b"test-driver"];
    let view = env::capability("inspect").ok_or("no inspect capability")?;
    let end = clock_ns() + 10_000_000_000;
    let mut records = [vros_rt::ProcessRecord::default(); 32];
    let n = loop {
        let n = sys::account_processes(view, &mut records).map_err(|_| "cannot list processes")?;
        let running = |name: &[u8]| {
            records[..n.min(32)]
                .iter()
                .any(|r| r.state == vros_rt::state::RUNNING && r.name_str().as_bytes() == name)
        };
        if DRIVERS.iter().all(|d| running(d)) {
            break n.min(32);
        }
        if clock_ns() > end {
            return Err("not every driver started within 10 s");
        }
        vros_rt::thread::sleep_until(clock_ns() + 20_000_000);
    };
    // Unique running names, sorted, on one line.
    let mut names: [&str; 32] = [""; 32];
    let mut count = 0;
    for r in records[..n]
        .iter()
        .filter(|r| r.state == vros_rt::state::RUNNING)
    {
        let name = r.name_str();
        if !names[..count].contains(&name) {
            names[count] = name;
            count += 1;
        }
    }
    names[..count].sort_unstable();
    let mut line = [0u8; 512];
    let mut len = 0;
    for name in &names[..count] {
        let b = name.as_bytes();
        if len + b.len() + 1 > line.len() {
            break;
        }
        line[len..len + b.len()].copy_from_slice(b);
        line[len + b.len()] = b' ';
        len += b.len() + 1;
    }
    println!(
        "m4check: running processes: {}",
        core::str::from_utf8(&line[..len]).unwrap_or("?").trim_end()
    );
    Ok(())
}

/// Bytes per read request and requests in flight (the data area is 1 MiB).
const CHUNK: u64 = 256 << 10;
const IN_FLIGHT: usize = 4;

fn connect_block(devmgr: Handle) -> Result<Client, &'static str> {
    let ch = process::open_device(devmgr, "block").map_err(|_| "cannot open class block")?;
    Client::connect(ch).map_err(|_| "block info call failed")
}

/// Checks refused requests, then reads the whole data disk and prints its
/// BLAKE3 for the harness to compare.
fn disk(devmgr: Handle) -> Result<(), &'static str> {
    let mut c = connect_block(devmgr)?;
    let info = c.info;
    if !info.read_only || info.sector_size != 512 || info.max_transfer < CHUNK as u32 {
        return Err("unexpected device info");
    }
    let refused = |c: &mut Client, r: Request, want: Error| -> Result<(), &'static str> {
        c.submit(r).map_err(|_| "submit failed")?;
        let done = c
            .wait(clock_ns() + 5_000_000_000)
            .map_err(|_| "no completion")?;
        if done.id != r.id || done.status != want.code() {
            return Err("a bad request was not refused as expected");
        }
        Ok(())
    };
    let read = |lba, sectors, offset| Request {
        op: op_read(),
        id: 7,
        lba,
        sectors,
        offset,
    };
    refused(
        &mut c,
        Request {
            op: vros_rt::blkproto::op::WRITE,
            ..read(0, 1, 0)
        },
        Error::AccessDenied,
    )?;
    refused(&mut c, read(info.sectors, 1, 0), Error::InvalidArgument)?;
    refused(&mut c, read(0, 1, info.data_bytes), Error::InvalidArgument)?;
    refused(&mut c, read(0, 1024, 0), Error::InvalidArgument)?;
    let start = clock_ns();
    let hash = read_all(devmgr, c, info.sectors * 512, None)?;
    let ms = ((clock_ns() - start) / 1_000_000).max(1);
    let mut hex = [0u8; 64];
    for (i, b) in hash.iter().enumerate() {
        hex[2 * i] = b"0123456789abcdef"[usize::from(b >> 4)];
        hex[2 * i + 1] = b"0123456789abcdef"[usize::from(b & 15)];
    }
    println!(
        "m4check: read {} MiB through blk-virtio in {ms} ms ({} MiB/s), blake3 {}",
        (info.sectors * 512) >> 20,
        ((info.sectors * 512) >> 20) * 1000 / ms,
        core::str::from_utf8(&hex).unwrap_or("?")
    );
    // Again, with blk-virtio killed halfway: devmgr restarts it, this
    // client reconnects and resubmits what was lost.
    let c = connect_block(devmgr)?;
    let half = info.sectors * 512 / 2;
    let again = read_all(devmgr, c, info.sectors * 512, Some(half))?;
    println!(
        "m4check: read again with blk-virtio killed at {} MiB: {}",
        half >> 20,
        if again == hash {
            "same blake3"
        } else {
            "DIFFERENT blake3"
        }
    );
    if again != hash {
        return Err("the read across the driver restart differs");
    }
    Ok(())
}

fn op_read() -> u8 {
    vros_rt::blkproto::op::READ
}

/// Reads `bytes` from the start of the device in order, hashing as it
/// goes. With `kill_at`, asks devmgr to kill the driver once that many
/// bytes are hashed, then reconnects and submits again what was lost.
fn read_all(
    devmgr: Handle,
    mut c: Client,
    bytes: u64,
    kill_at: Option<u64>,
) -> Result<[u8; 32], &'static str> {
    let mut hasher = vros_blake3::Hasher::new();
    // Chunk number held by each in-flight slot, and whether it is done.
    let mut slot_chunk = [u64::MAX; IN_FLIGHT];
    let mut done = [false; IN_FLIGHT];
    let chunks = bytes.div_ceil(CHUNK);
    let (mut next, mut hashed) = (0u64, 0u64);
    let mut killed = kill_at.is_none();
    let mut copy = [0u8; 16 << 10];
    let submit = |c: &mut Client, slot: usize, chunk: u64| {
        let len = (bytes - chunk * CHUNK).min(CHUNK);
        c.submit(Request {
            op: op_read(),
            id: slot as u32,
            lba: chunk * CHUNK / 512,
            sectors: (len / 512) as u32,
            offset: slot as u64 * CHUNK,
        })
    };
    while hashed < chunks {
        // Keep IN_FLIGHT requests going.
        for slot in 0..IN_FLIGHT {
            if slot_chunk[slot] == u64::MAX && next < chunks {
                // Slots are used round-robin so chunks stay in order.
                if next % IN_FLIGHT as u64 != slot as u64 {
                    continue;
                }
                submit(&mut c, slot, next).map_err(|_| "submit failed")?;
                slot_chunk[slot] = next;
                done[slot] = false;
                next += 1;
            }
        }
        let oldest = (hashed % IN_FLIGHT as u64) as usize;
        while !done[oldest] {
            match c.wait(clock_ns() + 10_000_000_000) {
                Ok(d) => {
                    let slot = d.id as usize;
                    if slot >= IN_FLIGHT || d.status != 0 {
                        return Err("a read failed");
                    }
                    done[slot] = true;
                }
                Err(Error::PeerClosed) => {
                    // The driver ended: what is not done was lost.
                    c.close();
                    c = reconnect(devmgr)?;
                    for slot in 0..IN_FLIGHT {
                        if slot_chunk[slot] != u64::MAX && !done[slot] {
                            submit(&mut c, slot, slot_chunk[slot])
                                .map_err(|_| "resubmit failed")?;
                        }
                    }
                }
                Err(_) => return Err("no completion within 10 s"),
            }
        }
        let len = (bytes - hashed * CHUNK).min(CHUNK) as usize;
        let base = oldest * CHUNK as usize;
        for part in (0..len).step_by(copy.len()) {
            let n = copy.len().min(len - part);
            if !c.data().copy_out(base + part, &mut copy[..n]) {
                return Err("data area too small");
            }
            // Every sector starts with its own number.
            let first_lba = (hashed * CHUNK + part as u64) / 512;
            for (k, sector) in copy[..n].chunks(512).enumerate() {
                if sector[..8] != (first_lba + k as u64).to_le_bytes() {
                    return Err("a sector holds another sector's data");
                }
            }
            hasher.update(&copy[..n]);
        }
        slot_chunk[oldest] = u64::MAX;
        hashed += 1;
        if !killed && kill_at.is_some_and(|k| hashed * CHUNK >= k) {
            killed = true;
            let mut buf = [0u8; 64];
            let n = call(devmgr, b"kill blk-virtio", &mut buf).map_err(|_| "kill call failed")?;
            reply_status(&buf[..n]).map_err(|_| "devmgr refused to kill blk-virtio")?;
        }
    }
    c.close();
    Ok(hasher.finalize())
}

/// Opens a new connection after the driver ended (it may not be back yet:
/// the request waits in its accept channel).
fn reconnect(devmgr: Handle) -> Result<Client, &'static str> {
    let start = clock_ns();
    let c = connect_block(devmgr)?;
    println!(
        "m4check: blk-virtio ended; reconnected in {} ms",
        (clock_ns() - start) / 1_000_000
    );
    Ok(c)
}

/// Opens a keyboard driver and waits until it has taken the connection on.
fn open_keyboard(devmgr: Handle, name: &str) -> Result<Handle, &'static str> {
    let ch = process::open_device(devmgr, name).map_err(|_| "cannot open a keyboard driver")?;
    let mut buf = [0u8; 64];
    call(ch, b"sync", &mut buf).map_err(|_| "the keyboard driver does not answer")?;
    Ok(ch)
}

/// Waits up to 10 s for `want` events on `ch`. If none has come after
/// 3 s, asks the harness once to type them again (QEMU now and then drops
/// QMP keys; the harness reports how often it was asked).
fn expect_keys(ch: Handle, want: &[Event], again: &str) -> Result<(), &'static str> {
    let deadline = clock_ns() + 10_000_000_000;
    let mut asked = false;
    let mut seen = 0;
    let mut buf = [0u8; 256];
    while seen < want.len() {
        let wait = if seen == 0 && !asked {
            deadline - 7_000_000_000
        } else {
            deadline
        };
        let got = match sys::channel_recv(ch, &mut buf, &mut [], wait) {
            Err(Error::TimedOut) if seen == 0 && !asked => {
                asked = true;
                println!("m4check: no key events after 3 s; {again}");
                continue;
            }
            r => r,
        };
        let got = got.map_err(|_| {
            println!("m4check: {seen} of {} key events arrived", want.len());
            "not all key events arrived within 10 s"
        })?;
        for chunk in buf[..got.bytes].as_chunks::<{ Event::SIZE }>().0 {
            let e = Event::decode(chunk);
            if e.time_ns == 0 {
                return Err("a key event has no time stamp");
            }
            if want.get(seen) != Some(&e.at(0)) {
                println!("m4check: key event {seen}: got {e:?}");
                return Err("unexpected key event");
            }
            seen += 1;
        }
    }
    Ok(())
}

/// Press and release of each usage, in order.
fn typed(usages: [u16; 3]) -> [Event; 6] {
    core::array::from_fn(|i| Event::key(usages[i / 2], i % 2 == 0))
}

/// The tablet is the second `input-virtio` instance (the harness puts it
/// on a bus after the keyboard's). The harness moves it to (16384, 8192)
/// and clicks the left button.
fn pointer(devmgr: Handle) -> Result<(), &'static str> {
    let mut names = [0u8; 256];
    let n = process::list_devices(devmgr, "input", &mut names)
        .map_err(|_| "devmgr cannot list class input")?;
    let text = core::str::from_utf8(&names[..n]).map_err(|_| "instance names are not UTF-8")?;
    for name in text.lines() {
        println!("m4check: input instance {name}");
    }
    let tablet = text
        .lines()
        .filter(|l| l.starts_with("input-virtio@"))
        .nth(1)
        .ok_or("no second input-virtio instance")?;
    let ch = open_keyboard(devmgr, tablet)?;
    println!("m4check: ready for pointer on {tablet}");
    let deadline = clock_ns() + 10_000_000_000;
    let mut buf = [0u8; 256];
    let mut at = None;
    let mut buttons = [Event::default(); 2];
    let mut pressed = 0;
    while pressed < 2 {
        let got = sys::channel_recv(ch, &mut buf, &mut [], deadline)
            .map_err(|_| "pointer events did not arrive within 10 s")?;
        for chunk in buf[..got.bytes].as_chunks::<{ Event::SIZE }>().0 {
            let e = Event::decode(chunk).at(0);
            match e.page {
                vros_input::PAGE_DESKTOP => at = Some((e.x, e.y)),
                vros_input::PAGE_BUTTON if pressed < 2 => {
                    buttons[pressed] = e;
                    pressed += 1;
                }
                vros_input::PAGE_BUTTON => return Err("more than two button events arrived"),
                _ => return Err("a non-pointer event came from the tablet"),
            }
        }
    }
    let close = |a: u16, b: u16| a.abs_diff(b) <= 1;
    let Some((x, y)) = at else {
        return Err("no pointer move arrived");
    };
    if !close(x, 16384) || !close(y, 8192) {
        println!("m4check: pointer at ({x}, {y})");
        return Err("the pointer is not where QMP put it");
    }
    let want = [Event::button(1, true, x, y), Event::button(1, false, x, y)];
    if buttons != want {
        println!("m4check: buttons {buttons:?}");
        return Err("the left button's press and release did not arrive");
    }
    println!("m4check: pointer at ({x}, {y}), left button pressed and released");
    let _ = sys::handle_close(ch);
    Ok(())
}

fn keys(devmgr: Handle) -> Result<(), &'static str> {
    let virtio = open_keyboard(devmgr, "input-virtio")?;
    let ps2 = open_keyboard(devmgr, "input-ps2")?;
    println!("m4check: ready for keys on input-virtio");
    // a, b, c
    let mut buf = [0u8; 64];
    if let Err(e) = expect_keys(
        virtio,
        &typed([0x04, 0x05, 0x06]),
        "ready for keys on input-virtio (again)",
    ) {
        // Say where the keys went, for the log.
        return Err(match sys::channel_recv(ps2, &mut buf, &mut [], 1) {
            Ok(_) => "keys meant for input-virtio arrived at input-ps2",
            Err(_) => e,
        });
    }
    if !matches!(
        sys::channel_recv(ps2, &mut buf, &mut [], 1),
        Err(Error::ShouldWait | Error::TimedOut)
    ) {
        return Err("input-ps2 saw keys while input-virtio was active");
    }
    // Without its driver (reset by devmgr), QEMU sends keys to the i8042.
    let n = call(devmgr, b"stop input-virtio", &mut buf).map_err(|_| "stop call failed")?;
    reply_status(&buf[..n]).map_err(|_| "devmgr refused to stop input-virtio")?;
    if sys::object_wait_one(virtio, signal::PEER_CLOSED, clock_ns() + 2_000_000_000).is_err() {
        return Err("input-virtio's channel did not close");
    }
    vros_rt::thread::sleep_until(clock_ns() + 300_000_000);
    println!("m4check: ready for keys on input-ps2");
    // x, y, z
    expect_keys(
        ps2,
        &typed([0x1B, 0x1C, 0x1D]),
        "ready for keys on input-ps2 (again)",
    )?;
    println!("m4check: keys arrived: a b c from input-virtio, x y z from input-ps2");
    for h in [virtio, ps2] {
        let _ = sys::handle_close(h);
    }
    Ok(())
}
