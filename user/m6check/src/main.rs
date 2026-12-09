//! `m6check`: the M6 test client for the input service (`cargo xtask test
//! --m6`). Connects with `connect:input`, then asks the harness (by its
//! output lines) for keys and a pointer click typed through QMP and checks
//! the records: Shift+A types `A` with Shift held and brings an intent, a
//! held key repeats without intents, a click brings an intent too, and an
//! intent from the service makes a spawn `UserIntent`.
//!
//! Capabilities: `connect:input`, `spawn`, `boot-archive`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use vros_archive::{Archive, Node};
use vros_rt::inputproto::{PAGE_BUTTON, PAGE_DESKTOP, PAGE_KEYBOARD, Record, flag, modifier};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{cause, clock_ns, env, object_type, perm, println};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

fn main() -> i32 {
    if env::args().any(|a| a == b"--child") {
        return 0;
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
    let got = sys::channel_recv(ch, &mut buf, &mut handles, deadline)
        .map_err(|_| "no input record within 10 s")?;
    if got.bytes != Record::SIZE {
        return Err("an input message is not one record");
    }
    Ok((
        Record::decode(&buf),
        (got.handles == 1).then_some(handles[0]),
    ))
}

fn check() -> Result<(), &'static str> {
    let input = env::capability("connect:input").ok_or("no input connection")?;
    let mut buf = *b"sync";
    sys::channel_call(input, &mut buf, 4, &mut [], 0, clock_ns() + 5_000_000_000)
        .map_err(|_| "the input service does not answer")?;
    // 1. Shift+A.
    println!("m6check: ready for shift-a");
    let deadline = clock_ns() + 10_000_000_000;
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
    let (latency_us, intent) = typed.ok_or("no press of A")?;
    println!("m6check: typed 'A' with Shift ({latency_us} us from the driver to here)");
    // 2. The intent makes a spawn UserIntent.
    spawn_with(intent)?;
    // 3. A held key repeats, without intents.
    println!("m6check: ready for held b");
    let deadline = clock_ns() + 10_000_000_000;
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
    println!("m6check: held b repeated {repeats} times");
    // 4. A click.
    println!("m6check: ready for click");
    let deadline = clock_ns() + 10_000_000_000;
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
