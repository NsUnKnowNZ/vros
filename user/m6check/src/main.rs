//! `m6check`: the M6 test client for the input service (`cargo xtask test
//! --m6`). Connects with `connect:input`, then asks the harness (by its
//! output lines) for keys and a pointer click typed through QMP and checks
//! the records: Shift+A types `A` with Shift held and brings an intent, a
//! held key repeats without intents, a click brings an intent too, and an
//! intent from the service makes a spawn `UserIntent`.
//!
//! Capabilities: `connect:input`, `spawn`, `boot-archive`.
//!
//! With `--wm` (run as a service named `shell`, which the display lets be
//! the window manager) it checks the display's window-manager requests
//! instead, with capability `connect:devmgr`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use vros_archive::{Archive, Node};
use vros_rt::dispproto::{SurfaceInfo, op};
use vros_rt::inputproto::{PAGE_BUTTON, PAGE_DESKTOP, PAGE_KEYBOARD, Record, flag, modifier};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, cause, clock_ns, env, fsproto, object_type, perm, println, signal};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

fn main() -> i32 {
    if env::args().any(|a| a == b"--child") {
        return 0;
    }
    if env::args().any(|a| a == b"--term") {
        return match term_check() {
            Ok(()) => 0,
            Err(why) => {
                println!("m6check: term FAILED: {why}");
                1
            }
        };
    }
    if env::args().any(|a| a == b"--wm") {
        return match wm_check() {
            Ok(()) => 0,
            Err(why) => {
                println!("m6check: window manager FAILED: {why}");
                1
            }
        };
    }
    match check() {
        Ok(()) => {
            println!("m6check: all checks passed");
            0
        }
        Err(why) => {
            println!("m6check: FAILED: {why}");
            1
        }
    }
}

/// The next record, with its intent handle if it brought one.
fn next(ch: Handle, deadline: u64) -> Result<(Record, Option<Handle>), &'static str> {
    let mut buf = [0u8; Record::SIZE];
    let mut handles = [0; 1];
    let got = sys::channel_recv(ch, &mut buf, &mut handles, deadline).map_err(|_| NO_RECORD)?;
    if got.bytes != Record::SIZE {
        return Err("an input message is not one record");
    }
    Ok((
        Record::decode(&buf),
        (got.handles == 1).then_some(handles[0]),
    ))
}

const NO_RECORD: &str = "no input record within 10 s";

/// Asks the harness for input (`ready for {what}`) and runs `step`; if no
/// record at all arrives in 5 s, asks once more: QEMU on a loaded TCG host
/// sometimes drops injected events while the guest is busy (seen in CI).
fn ask<T>(
    what: &str,
    mut step: impl FnMut(u64) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    println!("m6check: ready for {what}");
    match step(clock_ns() + 5_000_000_000) {
        Err(NO_RECORD) => {
            println!("m6check: ready for {what} (asked again: nothing arrived in 5 s)");
            step(clock_ns() + 10_000_000_000)
        }
        other => other,
    }
}

fn check() -> Result<(), &'static str> {
    let input = env::capability("connect:input").ok_or("no input connection")?;
    let mut buf = *b"sync";
    sys::channel_call(input, &mut buf, 4, &mut [], 0, clock_ns() + 5_000_000_000)
        .map_err(|_| "the input service does not answer")?;
    // 1. Shift+A.
    let (latency_us, intent) = ask("shift-a", |deadline| shift_a(input, deadline))?;
    println!("m6check: typed 'A' with Shift ({latency_us} us from the driver to here)");
    // 2. The intent makes a spawn UserIntent.
    spawn_with(intent)?;
    // 3. A held key repeats, without intents.
    let repeats = ask("held b", |deadline| held_b(input, deadline))?;
    println!("m6check: held b repeated {repeats} times");
    // 4. A click.
    ask("click", |deadline| click(input, deadline))
}

fn shift_a(input: Handle, deadline: u64) -> Result<(u64, Handle), &'static str> {
    let mut typed = None;
    let mut released = false;
    while !released {
        let (r, intent) = next(input, deadline)?;
        if r.page != PAGE_KEYBOARD {
            continue;
        }
        if r.usage == 0x04 && r.is_press() {
            if r.ch != 'A' || r.modifiers & modifier::SHIFT == 0 {
                println!("m6check: shift-a gave {r:?}");
                return Err("Shift+A did not type 'A' with Shift held");
            }
            let intent = intent.ok_or("a key press brought no intent")?;
            if sys::handle_info(intent).map(|(t, _)| t) != Ok(object_type::INTENT) {
                return Err("a key press's handle is not an intent");
            }
            typed = Some((clock_ns().saturating_sub(r.time_ns) / 1000, intent));
        } else if intent.is_some() != r.is_press() {
            return Err("a press without an intent, or a release with one");
        }
        released = typed.is_some() && r.usage == 0x04 && r.flags & flag::PRESSED == 0;
    }
    typed.ok_or("no press of A")
}

fn held_b(input: Handle, deadline: u64) -> Result<u32, &'static str> {
    let (mut presses, mut repeats) = (0, 0);
    loop {
        let (r, intent) = next(input, deadline)?;
        if r.page != PAGE_KEYBOARD || r.usage != 0x05 {
            continue;
        }
        if r.flags & flag::REPEAT != 0 {
            if intent.is_some() || r.ch != 'b' {
                return Err("a repeat brought an intent or the wrong character");
            }
            repeats += 1;
        } else if r.is_press() {
            presses += 1;
        } else {
            break;
        }
    }
    if presses != 1 || repeats < 5 {
        println!("m6check: b: {presses} presses, {repeats} repeats");
        return Err("a held key did not repeat");
    }
    Ok(repeats)
}

fn click(input: Handle, deadline: u64) -> Result<(), &'static str> {
    let mut moved = false;
    loop {
        let (r, intent) = next(input, deadline)?;
        match r.page {
            PAGE_DESKTOP => moved = true,
            PAGE_BUTTON if r.is_press() => {
                if intent.is_none() {
                    return Err("a button press brought no intent");
                }
                println!("m6check: click at ({}, {}), moved first: {moved}", r.x, r.y);
                break;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Starts `bin/m6check --child` with `intent`; its provenance must say
/// `UserIntent`.
fn spawn_with(intent: Handle) -> Result<(), &'static str> {
    let archive_mo = env::capability("boot-archive").ok_or("no boot archive")?;
    let mut header = [0u8; 16];
    sys::mo_read(archive_mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let map = sys::vm_map(archive_mo, 0, len, perm::READ).map_err(|_| "cannot map the archive")?;
    let archive = Archive::parse(map.bytes()).ok_or("the boot archive is malformed")?;
    let Some(Node::File(f)) = archive.lookup(b"bin/m6check") else {
        return Err("bin/m6check is not in the boot archive");
    };
    let image = sys::mo_copy(archive_mo, f.offset as u64, f.data.len() as u64)
        .map_err(|_| "cannot copy the image")?;
    let account = process::spawn_account().map_err(|_| "no account to spawn in")?;
    let started = process::spawn(&Spawn {
        image,
        image_len: f.data.len() as u64,
        account,
        name: b"m6child",
        reason: b"started by a key press",
        args: &[b"m6check", b"--child"],
        env: &[],
        stdio: [Stdio::Null; 3],
        namespace: None,
        spawn_account: None,
        network: None,
        extra: &[],
        intent: Some(intent),
    });
    let _ = sys::handle_close(image);
    let child = started.map_err(|e| {
        println!("m6check: spawn: {e:?}");
        "a spawn with the key's intent failed"
    })?;
    process::wait(child).map_err(|_| "cannot wait for the child")?;
    let p = sys::provenance(child).map_err(|_| "cannot read the child's provenance")?;
    if p.cause != cause::USER_INTENT || p.intent == 0 {
        return Err("the child's provenance is not UserIntent");
    }
    println!(
        "m6check: child started with the key's intent: cause UserIntent, intent {}",
        p.intent
    );
    let _ = sys::handle_close(child);
    Ok(())
}

/// One display request of `u32` words; the reply body and the handles.
fn dcall(ch: Handle, words: &[u32], handles: &mut [Handle]) -> Result<Vec<u8>, Error> {
    let mut buf = alloc::vec![0u8; 4096];
    for (i, w) in words.iter().enumerate() {
        buf[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    let got = sys::channel_call(ch, &mut buf, 4 * words.len(), handles, 0, 0)?;
    fsproto::reply_status(&buf[..got.bytes]).map(Vec::from)
}

/// The display's window-manager rules, from two connections of client
/// `shell`: the first becomes the window manager, the second acts as an
/// app.
fn wm_check() -> Result<(), &'static str> {
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let wm = process::open_device(devmgr, "display").map_err(|_| "cannot open the display")?;
    let app = process::open_device(devmgr, "display").map_err(|_| "cannot open the display")?;
    let mut h = [0; 2];
    dcall(wm, &[op::WM], &mut h[..1]).map_err(|_| "the display refused the window manager")?;
    let event = h[0];
    if dcall(app, &[op::WM], &mut []) != Err(Error::AccessDenied) {
        return Err("a second window manager was accepted");
    }
    let client = dcall(app, &[op::CLIENT], &mut [])
        .ok()
        .and_then(|b| b.first_chunk::<8>().map(|c| u64::from_le_bytes(*c)))
        .ok_or("no client id")?;
    let _ = sys::object_signal(event, signal::SIGNALED, 0);
    let made = dcall(app, &[op::SURFACE, 64, 48, 1], &mut h).map_err(|_| "no surface")?;
    let id = u32::from_le_bytes(*made.first_chunk::<4>().ok_or("no surface id")?);
    if dcall(app, &[op::PLACE, id, 10, 10, 255, 0], &mut []) != Err(Error::AccessDenied) {
        return Err("an app placed its own surface while a window manager exists");
    }
    if dcall(app, &[op::PLACE_ANY, id, 10, 10, 255, 0], &mut []) != Err(Error::AccessDenied) {
        return Err("an app used PLACE_ANY");
    }
    sys::object_wait_one(event, signal::SIGNALED, clock_ns() + 2_000_000_000)
        .map_err(|_| "the window manager was not told of the new surface")?;
    let list = |ch: Handle| -> Result<Vec<SurfaceInfo>, &'static str> {
        let body = dcall(ch, &[op::SURFACES], &mut []).map_err(|_| "SURFACES refused")?;
        Ok(body
            .get(4..)
            .unwrap_or(&[])
            .as_chunks::<{ SurfaceInfo::SIZE }>()
            .0
            .iter()
            .filter_map(|c| SurfaceInfo::decode(c))
            .collect())
    };
    let want = SurfaceInfo {
        id,
        client,
        width: 64,
        height: 48,
    };
    if !list(wm)?.contains(&want) {
        return Err("SURFACES does not list the app's surface with its client id");
    }
    dcall(wm, &[op::PLACE_ANY, id, 100, 100, 255, 3], &mut []).map_err(|_| "PLACE_ANY refused")?;
    // motion.standard's curve, thousandths.
    dcall(
        wm,
        &[op::MOVE_ANY, id, 300, 100, 140, 200, 0, 0, 1000],
        &mut [],
    )
    .map_err(|_| "MOVE_ANY refused")?;
    let _ = sys::object_signal(event, signal::SIGNALED, 0);
    let _ = sys::handle_close(app);
    sys::object_wait_one(event, signal::SIGNALED, clock_ns() + 2_000_000_000)
        .map_err(|_| "the window manager was not told the app went")?;
    if list(wm)?.iter().any(|s| s.client == client) {
        return Err("the app's surface outlived its connection");
    }
    println!(
        "m6check: window manager: claimed once, sees surface {id} of client {client}, places and moves it; apps cannot place"
    );
    Ok(())
}

/// A key record for usage `usage` typing `ch`, pressed now.
fn key(usage: u16, ch: char) -> [u8; 4 + Record::SIZE] {
    let r = Record {
        time_ns: clock_ns(),
        page: PAGE_KEYBOARD,
        usage,
        flags: flag::PRESSED,
        ch,
        ..Record::default()
    };
    let mut b = [0u8; 4 + Record::SIZE];
    b[..4].copy_from_slice(&vros_rt::appproto::KEY.to_le_bytes());
    let mut rec = [0u8; Record::SIZE];
    r.encode(&mut rec);
    b[4..].copy_from_slice(&rec);
    b
}

/// The HID usage of the US-keyboard character `c` (letters, digits,
/// space; Enter for `\n`).
fn usage_of(c: char) -> u16 {
    match c {
        'a'..='z' => 4 + (c as u16 - 'a' as u16),
        '1'..='9' => 0x1E + (c as u16 - '1' as u16),
        '0' => 0x27,
        ' ' => 0x2C,
        '\n' => 0x28,
        _ => 0,
    }
}

/// Plays the shell for `term`: starts it, gives it a size and types
/// command lines to it, reading its log lines from its stdout.
fn term_check() -> Result<(), &'static str> {
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let archive_mo = env::capability("boot-archive").ok_or("no boot archive")?;
    let inspect = env::capability("inspect").ok_or("no inspect view")?;
    let display = process::open_device(devmgr, "display").map_err(|_| "cannot open the display")?;
    let (app, app_theirs) = sys::channel_create().map_err(|_| "no channel")?;
    let (out, out_theirs) = sys::channel_create().map_err(|_| "no channel")?;
    let mut header = [0u8; 16];
    sys::mo_read(archive_mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let map = sys::vm_map(archive_mo, 0, len, perm::READ).map_err(|_| "cannot map the archive")?;
    let archive = Archive::parse(map.bytes()).ok_or("the boot archive is malformed")?;
    let Some(Node::File(f)) = archive.lookup(b"bin/term") else {
        return Err("bin/term is not in the boot archive");
    };
    let image = sys::mo_copy(archive_mo, f.offset as u64, f.data.len() as u64)
        .map_err(|_| "cannot copy the image")?;
    let account = process::spawn_account().map_err(|_| "no account to spawn in")?;
    let base = Spawn {
        image,
        image_len: f.data.len() as u64,
        account,
        name: b"term",
        reason: b"term check",
        args: &[b"term"],
        env: &[],
        stdio: [
            Stdio::Null,
            Stdio::Channel(out_theirs),
            Stdio::Channel(out_theirs),
        ],
        namespace: None,
        spawn_account: None,
        network: None,
        extra: &[],
        intent: None,
    };
    let child = process::spawn_with_caps(
        &base,
        &[
            ("display", display),
            ("app", app_theirs),
            ("boot-archive", archive_mo),
            ("inspect", inspect),
        ],
    )
    .map_err(|e| {
        println!("m6check: spawn term: {e:?}");
        "cannot start term"
    })?;
    for h in [image, display, app_theirs, out_theirs] {
        let _ = sys::handle_close(h);
    }
    let pid = sys::process_record(child).map_err(|_| "no record")?.pid;
    let mut size = Vec::from(vros_rt::appproto::SIZE.to_le_bytes());
    for v in [800u32, 600, 1000] {
        size.extend_from_slice(&v.to_le_bytes());
    }
    sys::channel_send(app, &size, &[]).map_err(|_| "term is gone")?;
    let mut log = alloc::string::String::new();
    let read_until = |what: &str, log: &mut alloc::string::String| -> Result<(), &'static str> {
        let deadline = clock_ns() + 20_000_000_000;
        let mut buf = [0u8; 512];
        while !log.contains(what) {
            let got = sys::channel_recv(out, &mut buf, &mut [], deadline)
                .map_err(|_| "term did not answer within 20 s")?;
            log.push_str(core::str::from_utf8(&buf[..got.bytes]).unwrap_or("?"));
        }
        Ok(())
    };
    read_until("term: started", &mut log)?;
    let line = alloc::format!("echo hello\nps\nwhy {pid}\n");
    for c in line.chars() {
        sys::channel_send(
            app,
            &key(usage_of(c), if c == '\n' { '\0' } else { c }),
            &[],
        )
        .map_err(|_| "term is gone")?;
        // About typing speed, so each glyph is drawn on its own.
        vros_rt::thread::sleep_until(clock_ns() + 20_000_000);
    }
    read_until("image blake3", &mut log)?;
    read_until("key-to-glyph", &mut log)?;
    sys::channel_send(app, &vros_rt::appproto::CLOSE.to_le_bytes(), &[])
        .map_err(|_| "term is gone")?;
    process::wait(child).map_err(|_| "term did not end")?;
    for l in log.lines() {
        println!("m6check| {l}");
    }
    for want in ["term: hello", "term: $ ps", " term ", "cause Spawned"] {
        if !log.contains(want) {
            println!("m6check: term log:\n{log}");
            println!("m6check: missing {want:?}");
            return Err("term's output is not as expected");
        }
    }
    let latency = log
        .lines()
        .rfind(|l| l.contains("key-to-glyph"))
        .unwrap_or("");
    println!("m6check: term ran echo, ps and why; {latency}");
    let _ = (out, app);
    Ok(())
}
