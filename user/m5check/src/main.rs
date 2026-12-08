//! `m5check`: the M5 test client (`cargo xtask test --m5`). Opens the
//! display through `devmgr`, shows three surfaces (opaque, translucent,
//! faded) for the harness's screenshot, checks that a commit into the
//! second buffer is shown and signalled, then lets the display move one
//! surface by the clock for a while and prints the compositor's record.
//!
//! The colours and places here are repeated in `tools/xtask/src/test.rs`,
//! which computes the pixels it expects from them.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use vros_rt::dispproto::{OPAQUE, Output, Reader, Stats, Writer, op};
use vros_rt::sys::{self, Handle, Mapping};
use vros_rt::{Error, clock_ns, env, fsproto, perm, println, process, signal};
use vros_ui::{Canvas, Paint, Rect};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// (width, height, x, y, z, opacity, colour, opaque)
type Spec = (u32, u32, i32, i32, i32, u32, Paint, bool);
const A: Spec = (480, 320, 200, 150, 0, 255, Paint(0xFF30_60C0), true);
/// White at half coverage, premultiplied.
const B: Spec = (320, 240, 500, 300, 1, 255, Paint(0x8080_8080), false);
const C: Spec = (160, 160, 100, 700, 2, 192, Paint(0xFFE0_8020), true);
/// A's new left half after the second commit.
const A2: Paint = Paint(0xFF20_A040);
const SECONDS_DEFAULT: u64 = 60;

fn main() -> i32 {
    match check() {
        Ok(()) => {
            println!("m5check: all checks passed");
            0
        }
        Err(why) => {
            println!("m5check: FAILED: {why}");
            1
        }
    }
}

struct Surface {
    id: u32,
    buffers: Mapping,
    event: Handle,
    width: u32,
    height: u32,
}

impl Surface {
    fn canvas(&mut self, buffer: usize) -> Option<Canvas<'_>> {
        let words = (self.width * self.height) as usize;
        let (w, h) = (self.width, self.height);
        let pixels = self
            .buffers
            .words_mut()
            .get_mut(buffer * words..(buffer + 1) * words)?;
        Canvas::new(pixels, w, h, w as usize)
    }
}

/// One request; returns the reply body after the status and any handles.
fn call(
    display: Handle,
    request: &[u8],
    handles: &mut [Handle],
) -> Result<([u8; 64], usize), Error> {
    let mut buf = [0u8; 512];
    buf[..request.len()].copy_from_slice(request);
    let got = sys::channel_call(display, &mut buf, request.len(), handles, 0, 0)?;
    fsproto::reply_status(&buf[..got.bytes])?;
    let mut body = [0u8; 64];
    let n = (got.bytes - 4).min(64);
    body[..n].copy_from_slice(&buf[4..4 + n]);
    Ok((body, n))
}

fn surface(display: Handle, spec: Spec) -> Result<Surface, &'static str> {
    let (w, h, .., opaque) = spec;
    let mut req = Writer::<16>::new();
    req.u32(op::SURFACE)
        .u32(w)
        .u32(h)
        .u32(if opaque { OPAQUE } else { 0 });
    let mut handles = [0; 2];
    let (body, _) = call(display, req.bytes(), &mut handles).map_err(|_| "surface refused")?;
    let id = Reader::new(&body).u32().ok_or("no surface id")?;
    let bytes = 2 * (w * h * 4) as usize;
    let buffers = sys::vm_map(handles[0], 0, bytes, perm::READ | perm::WRITE)
        .map_err(|_| "cannot map the surface's buffers")?;
    Ok(Surface {
        id,
        buffers,
        event: handles[1],
        width: w,
        height: h,
    })
}

fn place(display: Handle, s: &Surface, spec: Spec) -> Result<(), &'static str> {
    let (.., x, y, z, opacity, _, _) = spec;
    let mut req = Writer::<24>::new();
    req.u32(op::PLACE)
        .u32(s.id)
        .i32(x)
        .i32(y)
        .u32(opacity)
        .i32(z);
    call(display, req.bytes(), &mut [])
        .map(|_| ())
        .map_err(|_| "place refused")
}

/// Commits `buffer` with one damaged rectangle and waits until it is
/// shown; returns how long that took.
fn commit(display: Handle, s: &Surface, buffer: u32, damage: Rect) -> Result<u64, &'static str> {
    let mut req = Writer::<32>::new();
    req.u32(op::COMMIT)
        .u32(s.id)
        .u32(buffer)
        .u32(1)
        .i32(damage.x)
        .i32(damage.y)
        .i32(damage.w)
        .i32(damage.h);
    let start = clock_ns();
    call(display, req.bytes(), &mut []).map_err(|_| "commit refused")?;
    sys::object_wait_one(s.event, signal::SIGNALED, start + 2_000_000_000)
        .map_err(|_| "the commit was not shown within 2 s")?;
    let shown = clock_ns() - start;
    let _ = sys::object_signal(s.event, signal::SIGNALED, 0);
    Ok(shown)
}

fn stats(display: Handle, reset: bool) -> Result<Stats, &'static str> {
    let mut req = Writer::<8>::new();
    req.u32(op::STATS).u32(u32::from(reset));
    let (body, n) = call(display, req.bytes(), &mut []).map_err(|_| "stats refused")?;
    Stats::decode(&body[..n]).ok_or("short stats reply")
}

fn check() -> Result<(), &'static str> {
    let seconds = env::args()
        .nth(1)
        .and_then(|a| core::str::from_utf8(a).ok()?.parse().ok())
        .unwrap_or(SECONDS_DEFAULT);
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let display =
        process::open_device(devmgr, "display").map_err(|_| "cannot open class display")?;
    let mut req = Writer::<4>::new();
    req.u32(op::OUTPUT);
    let (body, n) = call(display, req.bytes(), &mut []).map_err(|_| "output refused")?;
    let out = Output::decode(&body[..n]).ok_or("short output reply")?;
    println!(
        "m5check: output {}x{}, scale {}, refresh {} mHz",
        out.width, out.height, out.scale_milli, out.refresh_mhz
    );

    let mut surfaces = [
        surface(display, A)?,
        surface(display, B)?,
        surface(display, C)?,
    ];
    let mut shown_us = [0u64; 3];
    for (i, spec) in [A, B, C].into_iter().enumerate() {
        let s = &mut surfaces[i];
        let full = Rect::new(0, 0, s.width as i32, s.height as i32);
        s.canvas(0).ok_or("surface canvas")?.fill(full, spec.6);
        place(display, s, spec)?;
        shown_us[i] = commit(display, s, 0, full)? / 1000;
    }
    println!(
        "m5check: three surfaces shown ({} / {} / {} us after commit); static frame ready",
        shown_us[0], shown_us[1], shown_us[2]
    );
    // The harness takes its screenshot now.
    vros_rt::thread::sleep_until(clock_ns() + 3_000_000_000);

    // Double buffering: buffer 1 holds A's whole content again, with a new
    // left half; only that half is damaged.
    let a = &mut surfaces[0];
    let (w, h) = (a.width as i32, a.height as i32);
    let mut canvas = a.canvas(1).ok_or("surface canvas")?;
    canvas.fill(Rect::new(0, 0, w, h), A.6);
    canvas.fill(Rect::new(0, 0, w / 2, h), A2);
    let took = commit(display, a, 1, Rect::new(0, 0, w / 2, h))?;
    println!(
        "m5check: second buffer shown {} us after commit",
        took / 1000
    );

    // The animation: C goes back and forth across the output by the
    // clock, while A and B stay.
    let c = &surfaces[2];
    stats(display, true)?;
    let mut req = Writer::<32>::new();
    req.u32(op::ANIMATE)
        .u32(c.id)
        .i32(0)
        .i32(C.3)
        .i32(out.width as i32 - C.0 as i32)
        .i32(C.3)
        .u32(4000)
        .u32(1);
    call(display, req.bytes(), &mut []).map_err(|_| "animate refused")?;
    println!("m5check: animating for {seconds} s");
    vros_rt::thread::sleep_until(clock_ns() + seconds * 1_000_000_000);
    let s = stats(display, false)?;
    println!(
        "m5check: animation: {} frames, {} missed, frame time p50 {} us, p99 {} us, max {} us, {} px damaged per frame",
        s.frames, s.missed, s.p50_us, s.p99_us, s.max_us, s.damage_px
    );
    if s.frames == 0 {
        return Err("no frames during the animation");
    }
    Ok(())
}
