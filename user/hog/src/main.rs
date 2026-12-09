//! `hog`: a CPU hog for the M7 exit criterion (docs/plans/M7.md step 10).
//! An app with a window that spins on one CPU and prints
//! `hog: second N, spinning` once a second, so the Lens can limit it and
//! the log drawer can show it. It starts one child (`hog --child`, which
//! only waits) in its spawn account, so stopping its task has more than
//! one process to end. Only the M7 test image carries it.
//!
//! Capabilities: `display`, `app` (size, close), `boot-archive` (its own
//! image, for the child), a spawn account.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use platform_vros::VrosPlatform;
use vros_archive::{Archive, Node};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{appproto, clock_ns, env, perm, println, signal};
use vros_ui::platform::{Event, Platform, SurfaceId};
use vros_ui::tokens::Tokens;
use vros_ui::{Paint, Rect};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_APP: u64 = 1;
const SECOND: u64 = 1_000_000_000;
/// How often the spinning loop looks at its messages.
const POLL_NS: u64 = 20_000_000;

fn main() -> i32 {
    let child = env::args().any(|a| a == b"--child");
    let result = if child { wait() } else { run() };
    match result {
        Ok(()) => 0,
        Err(why) => {
            println!("hog: {why}");
            1
        }
    }
}

/// The child: waits until it is ended.
fn wait() -> Result<(), &'static str> {
    let t = sys::timer_create().map_err(|_| "no timer")?;
    loop {
        sys::timer_set(t, clock_ns() + 60 * SECOND, 0).map_err(|_| "timer_set failed")?;
        let _ = sys::object_wait_one(t, signal::SIGNALED, u64::MAX);
    }
}

/// Starts `hog --child` from the boot archive in the spawn account.
fn start_child() -> Result<(), &'static str> {
    let mo = env::capability("boot-archive").ok_or("no boot archive")?;
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    let archive = Archive::parse(bytes).ok_or("the boot archive is malformed")?;
    let Some(Node::File(f)) = archive.lookup(b"bin/hog") else {
        return Err("bin/hog is not in the boot archive");
    };
    let (offset, len) = (f.offset as u64, f.data.len() as u64);
    let image = sys::mo_copy(mo, offset, len).map_err(|_| "cannot copy its image")?;
    let account = process::spawn_account().map_err(|_| "no spawn account")?;
    let args: [&[u8]; 1] = [b"--child"];
    let s = Spawn {
        image,
        image_len: len,
        account,
        name: b"hog",
        reason: b"the hog's child",
        args: &args,
        env: &[],
        stdio: [Stdio::Null; 3],
        namespace: None,
        spawn_account: None,
        network: None,
        extra: &[],
        intent: None,
    };
    let started = process::spawn(&s);
    let _ = sys::handle_close(image);
    let child = started.map_err(|_| "cannot start its child")?;
    let _ = sys::handle_close(child);
    println!("hog: started its child");
    Ok(())
}

fn run() -> Result<(), &'static str> {
    let display = env::capability("display").ok_or("no display connection")?;
    let app = env::capability("app").ok_or("no channel to the shell")?;
    let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
    p.watch(app, signal::READABLE | signal::PEER_CLOSED, KEY_APP)
        .map_err(|_| "cannot wait for the shell")?;
    let mut title = Vec::from(appproto::TITLE.to_le_bytes());
    title.extend_from_slice(b"hog");
    sys::channel_send(app, &title, &[]).map_err(|_| "the shell is gone")?;
    start_child()?;
    let tokens = Tokens::base();
    let mut surface: Option<SurfaceId> = None;
    let start = clock_ns();
    let mut second = 0u64;
    println!("hog: started, spinning");
    loop {
        // Spin until the next look at messages.
        let until = clock_ns() + POLL_NS;
        while clock_ns() < until {
            core::hint::spin_loop();
        }
        if clock_ns() >= start + (second + 1) * SECOND {
            second += 1;
            println!("hog: second {second}, spinning");
        }
        match p.next_event(Some(clock_ns())) {
            Some(Event::Wake(KEY_APP)) => {
                if !messages(&mut p, app, &tokens, &mut surface)? {
                    return Ok(());
                }
            }
            Some(Event::Close) => return Ok(()),
            _ => {}
        }
    }
}

/// Messages from the shell; false once the window is closed.
fn messages(
    p: &mut VrosPlatform,
    app: Handle,
    tokens: &Tokens,
    surface: &mut Option<SurfaceId>,
) -> Result<bool, &'static str> {
    let mut buf = [0u8; appproto::MAX];
    loop {
        let mut handles = [0; 1];
        let got = match sys::channel_recv(app, &mut buf, &mut handles, 1) {
            Ok(got) => got,
            Err(vros_rt::Error::ShouldWait | vros_rt::Error::TimedOut) => return Ok(true),
            Err(_) => return Ok(false),
        };
        // It keeps the base theme (a test load): handles are not kept.
        for &h in &handles[..got.handles] {
            let _ = sys::handle_close(h);
        }
        let Some((kind, body)) = buf[..got.bytes].split_first_chunk::<4>() else {
            continue;
        };
        match u32::from_le_bytes(*kind) {
            appproto::SIZE if body.len() >= 12 => {
                let w =
                    |i: usize| u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]]);
                let (width, height) = (w(0), w(4));
                if width == 0 || height == 0 {
                    continue;
                }
                if let Some(old) = surface.take() {
                    let _ = p.destroy_surface(old);
                }
                let id = p
                    .create_surface(width, height, true)
                    .map_err(|_| "cannot make a surface")?;
                *surface = Some(id);
                let all = Rect::new(0, 0, width as i32, height as i32);
                p.draw(id, &[all], &mut |c| {
                    c.fill(all, Paint::from(&tokens.surface.base))
                })
                .map_err(|_| "the display is gone")?;
                p.request_frame();
            }
            appproto::CLOSE => return Ok(false),
            _ => {}
        }
    }
}
