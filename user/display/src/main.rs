//! `display`: the display service (ARCHITECTURE.md §8.4). Started by
//! `devmgr` as the driver of the virtio-gpu function, with its `device`,
//! `domain` and `accept` capabilities and, when the manifest grants one, a
//! CPU `reservation` that its thread runs in. It drives the device itself
//! (`gpu`) and composes clients' surfaces (`vros_abi::dispproto`) into the
//! frame, recomposing and showing only what changed.
//!
//! Pacing: frames are made on a virtual vblank, every 1/60 s from the TSC
//! clock (ARCHITECTURE.md §12), and only when something changed or moves.
//! A frame's time runs from the vblank it starts at to the end of its
//! present; it is missed if that end comes after the next vblank.
//!
//! Window management (M6): a connection from the client `shell` may become
//! the window manager (`dispproto::op::WM`); it then places every client's
//! surfaces, and others may no longer place their own.
//!
//! Outputs (M12, docs/plans/M12.md): every enabled scanout is an output
//! with its own mode, vblank grid, damage and frame-time record; outputs
//! sit left to right in one plane of physical pixels that surfaces are
//! placed in. Outputs that come or go raise the device's configuration
//! interrupt.
//!
//! Arguments: `--scale <s>[,<s>...]` (the scale clients are told, per
//! output, the last repeated; default 1).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod comp;
mod gpu;

use alloc::vec::Vec;
use comp::{Animation, Record, Surface};
use vros_rt::dispproto::{
    MAX_MODES, MAX_RECTS, MAX_SIDE, Mode, OPAQUE, Output, OutputInfo, Reader, SurfaceInfo,
    WM_CLIENT, op,
};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, WaitResult, env, perm, println, rights, signal};
use vros_tokens::Tokens;
use vros_ui::compose::{Damage, Layer, compose};
use vros_ui::{Canvas, Paint, Rect};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const REFRESH_MHZ: u32 = 60_000;
/// The sizes offered on an output besides its own, where they fit.
const SIZES: [(u32, u32); 8] = [
    (3840, 2160),
    (2560, 1600),
    (2560, 1440),
    (1920, 1200),
    (1920, 1080),
    (1600, 900),
    (1366, 768),
    (1280, 720),
];
/// The refresh rates offered for each size (8 sizes of 4 rates fill
/// `MAX_MODES`); `REFRESH_MHZ` is one of them.
const RATES_MHZ: [u32; 4] = [144_000, 120_000, 60_000, 30_000];
const CONNECTIONS_MAX: usize = 32;
const SURFACES_PER_CLIENT: usize = 16;

const KEY_ACCEPT: u64 = 0;
const KEY_CONN: u64 = 1;
const KEY_CONFIG: u64 = u64::MAX;

struct Conn {
    channel: Handle,
    generation: u64,
    /// May become the window manager (client name `shell`).
    may_manage: bool,
    /// Its `Charge`, once it sent one: frames composed for it alone are
    /// billed to it.
    charge: Option<Handle>,
}

/// A re-layout being measured (`CONFIGURE`): when it was asked, the
/// vblank at which it takes effect (the first after it was asked: the
/// window manager has from then one frame to redraw), and the scale.
#[derive(Clone, Copy)]
struct Relayout {
    since_ns: u64,
    effect_ns: u64,
    scale_milli: u32,
}

/// An enabled output.
struct Out {
    /// Where it starts in the plane.
    x: i32,
    width: u32,
    height: u32,
    scale_milli: u32,
    refresh_mhz: u32,
    period_ns: u64,
    /// Its vblank grid starts here.
    epoch_ns: u64,
    /// Its area to recompose at its next frame (output coordinates).
    damage: Damage,
    record: Record,
    /// The size the device prefers, and the modes it may show.
    preferred: (u32, u32),
    modes: Vec<Mode>,
    relayout: Option<Relayout>,
}

impl Out {
    fn rect(&self) -> Rect {
        Rect::new(self.x, 0, self.width as i32, self.height as i32)
    }

    /// Its next vblank after `now`.
    fn next_vblank(&self, now: u64) -> u64 {
        let since = now.saturating_sub(self.epoch_ns);
        self.epoch_ns + since.div_ceil(self.period_ns).max(1) * self.period_ns
    }

    fn info(&self, index: usize) -> OutputInfo {
        OutputInfo {
            index: index as u32,
            x: self.x,
            y: 0,
            width: self.width,
            height: self.height,
            scale_milli: self.scale_milli,
            refresh_mhz: self.refresh_mhz,
            modes: self.modes.len() as u32,
        }
    }
}

fn period(refresh_mhz: u32) -> u64 {
    1_000_000_000_000 / u64::from(refresh_mhz.max(1000))
}

struct Display {
    gpu: gpu::Gpu,
    /// By scanout.
    outputs: Vec<Option<Out>>,
    /// The scale each output starts at (`--scale`), the last repeated.
    scales: Vec<u32>,
    /// By output: the largest size it has had since the start.
    largest: Vec<(u32, u32)>,
    background: Paint,
    waitset: Handle,
    conns: Vec<Option<Conn>>,
    generation: u64,
    surfaces: Vec<Surface>,
    next_id: u32,
    /// The window manager's connection (slot, generation) and the event
    /// it is told about surface and output changes by.
    wm: Option<((usize, u64), Handle)>,
    reserved: bool,
}

fn main() -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("display: missing device, domain or accept capability");
        return 1;
    };
    let reserved = match env::capability("reservation") {
        Some(r) => match sys::thread_reserve(0, r) {
            Ok(()) => true,
            Err(e) => {
                println!("display: cannot run in the reservation: {e:?}");
                false
            }
        },
        None => false,
    };
    let gpu = match gpu::Gpu::new(device, domain) {
        Ok(g) => g,
        Err(e) => {
            println!("display: {e}");
            return 1;
        }
    };
    let Ok(waitset) = sys::waitset_create() else {
        println!("display: no waitset");
        return 1;
    };
    let tokens = Tokens::base();
    let mut d = Display {
        outputs: (0..gpu.scanouts).map(|_| None).collect(),
        gpu,
        scales: scale_argument(),
        largest: Vec::new(),
        background: Paint::from(&tokens.surface.sunken),
        waitset,
        conns: Vec::new(),
        generation: 0,
        surfaces: Vec::new(),
        next_id: 1,
        wm: None,
        reserved,
    };
    if let Err(e) = d.outputs_changed() {
        println!("display: {e}");
        return 1;
    }
    if d.outputs.iter().all(Option::is_none) {
        println!("display: {}", gpu::GpuError::NoOutput);
        return 1;
    }
    if sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).is_err() {
        println!("display: cannot wait");
        return 1;
    }
    if let Some(irq) = d.gpu.config_irq {
        let _ = sys::waitset_add(waitset, irq, signal::SIGNALED, KEY_CONFIG);
    }
    d.run(accept)
}

/// `--scale <s>[,<s>...]` as thousandths (1 to 3, steps of 0.05).
fn scale_argument() -> Vec<u32> {
    let mut args = env::args();
    while let Some(a) = args.next() {
        if a == b"--scale" {
            let Some(list) = args.next().and_then(|l| core::str::from_utf8(l).ok()) else {
                break;
            };
            return list
                .split(',')
                .filter_map(|s| s.trim().parse::<f32>().ok())
                .filter(|v| (1.0..=3.0).contains(v))
                .map(|v| (libm::roundf(v * 20.0) as u32) * 50)
                .collect();
        }
    }
    Vec::new()
}

/// A copy of `h` for a client (no `EXECUTE`, no `MANAGE`).
fn copy(h: Handle) -> Result<Handle, Error> {
    let (_, r) = sys::handle_info(h)?;
    sys::handle_duplicate(h, r & !(rights::EXECUTE | rights::MANAGE))
}

fn scale_text(milli: u32) -> (u32, u32) {
    (milli / 1000, milli % 1000)
}

impl Display {
    fn run(&mut self, accept: Handle) -> i32 {
        let mut results = [WaitResult::default(); 16];
        loop {
            // Wake at an output's next vblank only if there is something
            // to show.
            let now = vros_rt::clock_ns();
            let due: Vec<(usize, u64)> = if self.busy() {
                self.outputs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| o.as_ref().map(|o| (i, o.next_vblank(now))))
                    .collect()
            } else {
                Vec::new()
            };
            let deadline = due.iter().map(|&(_, d)| d).min().unwrap_or(0);
            let n = match sys::waitset_wait(self.waitset, &mut results, deadline) {
                Ok(n) => n,
                Err(Error::TimedOut) => 0,
                Err(e) => {
                    println!("display: waitset_wait: {e:?}");
                    return 1;
                }
            };
            for r in &results[..n] {
                match r.key {
                    KEY_ACCEPT => self.accept(accept),
                    KEY_CONFIG => {
                        if self.gpu.take_events() & gpu::EVENT_DISPLAY != 0
                            && let Err(e) = self.outputs_changed()
                        {
                            println!("display: outputs: {e}");
                        }
                    }
                    k => self.request((k - KEY_CONN) as usize),
                }
            }
            let now = vros_rt::clock_ns();
            for (i, d) in due {
                let Some(period) = self
                    .outputs
                    .get(i)
                    .and_then(Option::as_ref)
                    .map(|o| o.period_ns)
                else {
                    continue;
                };
                if now >= d {
                    // Late wake-ups skip vblanks: aim at the next one still
                    // ahead, and count the frame missed if it ends after it.
                    let target = d + ((now - d) / period + 1) * period;
                    if let Err(e) = self.frame(i, d, target, true) {
                        println!("display: present on output {i}: {e}");
                        return 1;
                    }
                }
            }
        }
    }

    /// Something waits for a frame.
    fn busy(&self) -> bool {
        self.outputs.iter().flatten().any(|o| !o.damage.is_empty())
            || self
                .surfaces
                .iter()
                .any(|s| s.pending.is_some() || s.animation.is_some())
    }

    /// Adds `r` (plane coordinates) to every output it touches.
    fn damage(&mut self, r: Rect) {
        for o in self.outputs.iter_mut().flatten() {
            let part = r.intersect(&o.rect());
            if !part.is_empty() {
                o.damage.add(part.offset(-o.x, 0));
            }
        }
    }

    /// Re-reads which outputs are enabled: sets up new ones at their
    /// preferred size, drops gone ones, lays the plane out again.
    fn outputs_changed(&mut self) -> Result<(), gpu::GpuError> {
        let enabled = self.gpu.display_info()?;
        let mut changed = false;
        for i in 0..self.outputs.len() {
            let now = enabled
                .iter()
                .find(|e| e.0 as usize == i)
                .map(|e| (e.1, e.2));
            let was = self.outputs[i].as_ref().map(|o| o.preferred);
            if now == was {
                continue;
            }
            // The size set here, said back by a window that followed it:
            // not a change.
            if let Some(o) = self.outputs[i].as_mut()
                && now == Some((o.width, o.height))
            {
                o.preferred = (o.width, o.height);
                continue;
            }
            changed = true;
            // A resized output keeps its rate.
            let rate = self.outputs[i]
                .as_ref()
                .map_or(REFRESH_MHZ, |o| o.refresh_mhz);
            if was.is_some() {
                self.outputs[i] = None;
                self.gpu.disable(i as u32)?;
                if now.is_none() {
                    println!("display: output {i} left");
                }
            }
            if let Some((w, h)) = now {
                self.add_output(i, w, h, rate)?;
            }
        }
        if changed {
            self.layout();
            self.surfaces_changed();
        }
        Ok(())
    }

    /// Shows output `i` at `w × h` and `refresh_mhz`.
    fn add_output(
        &mut self,
        i: usize,
        w: u32,
        h: u32,
        refresh_mhz: u32,
    ) -> Result<(), gpu::GpuError> {
        // The largest size the output has had: its window may follow the
        // size set here, and the larger sizes stay offered then.
        if self.largest.len() <= i {
            self.largest.resize(i + 1, (0, 0));
        }
        let (lw, lh) = self.largest[i];
        let largest = if w > lw || h > lh { (w, h) } else { (lw, lh) };
        self.largest[i] = largest;
        // A virtio-gpu output takes any size and has no beam: its own
        // size, the usual sizes and the sizes its description lists,
        // where they fit, each at the rates the compositor can pace (the
        // rate is how often VROS composes and presents).
        let listed: Vec<(u32, u32)> = self
            .gpu
            .edid(i as u32)
            .and_then(|b| vros_edid::parse(&b))
            .map(|e| e.modes)
            .unwrap_or_default()
            .into_iter()
            .map(|m| (m.width, m.height))
            .collect();
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        for size in [(w, h), largest].into_iter().chain(SIZES).chain(listed) {
            let fits = size.0 <= largest.0 && size.1 <= largest.1;
            if fits && !sizes.contains(&size) && sizes.len() < MAX_MODES / RATES_MHZ.len() {
                sizes.push(size);
            }
        }
        let mut modes: Vec<Mode> = sizes
            .into_iter()
            .flat_map(|(width, height)| {
                RATES_MHZ.into_iter().map(move |refresh_mhz| Mode {
                    width,
                    height,
                    refresh_mhz,
                })
            })
            .collect();
        modes.sort_unstable_by(|a, b| b.cmp(a));
        modes.dedup();
        self.gpu.set_mode(i as u32, w, h)?;
        let scale_milli = self
            .scales
            .get(i)
            .or(self.scales.last())
            .copied()
            .unwrap_or(1000);
        let mut out = Out {
            x: 0,
            width: w,
            height: h,
            scale_milli,
            refresh_mhz,
            period_ns: period(refresh_mhz),
            epoch_ns: vros_rt::clock_ns(),
            damage: Damage::new(),
            record: Record::default(),
            preferred: (w, h),
            modes,
            relayout: None,
        };
        out.damage.add(Rect::new(0, 0, w as i32, h as i32));
        let (a, b) = scale_text(scale_milli);
        if self.outputs.iter().all(Option::is_none) {
            // The first output's line, as M5 to M11 print it.
            println!(
                "display: {w}x{h} at scale {a}.{b:03}, 60 Hz, virtio-gpu 2D{}",
                if self.reserved {
                    ", reserved CPU time"
                } else {
                    ""
                }
            );
        } else {
            println!(
                "display: output {i}: {w}x{h} at scale {a}.{b:03}, {} Hz ({} modes)",
                refresh_mhz / 1000,
                out.modes.len()
            );
        }
        self.outputs[i] = Some(out);
        // The first frame: the background everywhere.
        let now = vros_rt::clock_ns();
        self.frame(i, now, now + period(refresh_mhz), false)
    }

    /// Places outputs left to right; an output that moved is redrawn.
    fn layout(&mut self) {
        let mut x = 0;
        for o in self.outputs.iter_mut().flatten() {
            if o.x != x {
                o.x = x;
                o.damage
                    .add(Rect::new(0, 0, o.width as i32, o.height as i32));
            }
            x += o.width as i32;
        }
    }

    /// `CONFIGURE` for output `i`.
    fn configure(&mut self, i: usize, mode: Mode, scale_milli: u32) -> Result<(), Error> {
        let bad = Error::InvalidArgument;
        let o = self
            .outputs
            .get(i)
            .and_then(Option::as_ref)
            .ok_or(Error::NotFound)?;
        let width = if mode.width == 0 { o.width } else { mode.width };
        let height = if mode.height == 0 {
            o.height
        } else {
            mode.height
        };
        let refresh_mhz = if mode.refresh_mhz == 0 {
            o.refresh_mhz
        } else {
            mode.refresh_mhz
        };
        let wanted = Mode {
            width,
            height,
            refresh_mhz,
        };
        let current = Mode {
            width: o.width,
            height: o.height,
            refresh_mhz: o.refresh_mhz,
        };
        if wanted != current && !o.modes.contains(&wanted) {
            return Err(bad);
        }
        let scale = if scale_milli == 0 {
            o.scale_milli
        } else {
            scale_milli
        };
        if !(1000..=3000).contains(&scale) || scale % 50 != 0 {
            return Err(bad);
        }
        if (width, height) != (o.width, o.height) {
            self.gpu.set_mode(i as u32, width, height).map_err(|e| {
                println!("display: output {i}: {e}");
                Error::IoError
            })?;
        }
        let now = vros_rt::clock_ns();
        let o = self.outputs[i].as_mut().ok_or(Error::NotFound)?;
        let resized = (width, height) != (o.width, o.height);
        (o.width, o.height, o.refresh_mhz, o.scale_milli) = (width, height, refresh_mhz, scale);
        if o.period_ns != period(refresh_mhz) {
            o.period_ns = period(refresh_mhz);
            o.epoch_ns = now;
            o.record = Record::default();
        }
        o.damage.add(Rect::new(0, 0, width as i32, height as i32));
        if self.wm.is_some() {
            o.relayout = Some(Relayout {
                since_ns: now,
                effect_ns: o.next_vblank(now),
                scale_milli: scale,
            });
        }
        let (a, b) = scale_text(scale);
        println!(
            "display: output {i}: {width}x{height} at scale {a}.{b:03}, {}.{:03} Hz",
            refresh_mhz / 1000,
            refresh_mhz % 1000
        );
        if resized {
            self.layout();
        }
        self.surfaces_changed();
        Ok(())
    }

    /// The window manager has committed every surface it shows on output
    /// `i` since `since_ns`.
    fn relaid_out(&self, i: usize, since_ns: u64) -> bool {
        let (Some(o), Some((wm, _))) = (self.outputs.get(i).and_then(Option::as_ref), self.wm)
        else {
            return true;
        };
        let rect = o.rect();
        self.surfaces
            .iter()
            .filter(|s| s.owner == wm && s.visible() && !s.bounds().intersect(&rect).is_empty())
            .all(|s| s.committed_ns >= since_ns)
    }

    /// Makes output `i`'s frame for `vblank`, shown by `target`: applies
    /// commits and animations, recomposes the damage and presents it.
    fn frame(
        &mut self,
        i: usize,
        vblank: u64,
        target: u64,
        record: bool,
    ) -> Result<(), gpu::GpuError> {
        let mut shown = Vec::new();
        let mut damage = Vec::new();
        // The connections whose commits or moves make this frame.
        let mut for_whom: Vec<(usize, u64)> = Vec::new();
        let now = vros_rt::clock_ns();
        for s in &mut self.surfaces {
            if (s.pending.is_some() || s.animation.is_some()) && !for_whom.contains(&s.owner) {
                for_whom.push(s.owner);
            }
            if let Some((buffer, rects)) = s.pending.take() {
                let first = s.front.is_none();
                s.front = Some(buffer);
                s.committed_ns = now;
                shown.push(s.event);
                if first {
                    damage.extend(s.shown());
                } else if s.visible() {
                    for r in rects {
                        damage.push(
                            r.intersect(&Rect::new(0, 0, s.width, s.height))
                                .offset(s.x, s.y),
                        );
                    }
                }
            }
            if let Some(a) = s.animation {
                // Positions for the moment the frame is seen.
                let ((x, y), done) = a.at(target);
                if (x, y) != (s.x, s.y) {
                    let before = s.shown();
                    s.x = x;
                    s.y = y;
                    damage.extend(before);
                    damage.extend(s.shown());
                }
                if done {
                    s.animation = None;
                }
            }
        }
        for r in damage {
            self.damage(r);
        }
        // While the window manager re-lays an output out, its frames wait
        // (until one period after the vblank the change takes effect at),
        // so the change shows whole.
        if let Some((r, hold_until)) = self
            .outputs
            .get(i)
            .and_then(Option::as_ref)
            .and_then(|o| o.relayout.map(|r| (r, r.effect_ns + o.period_ns)))
            && now < hold_until
            && !self.relaid_out(i, r.since_ns)
        {
            for e in shown {
                let _ = sys::object_signal(e, 0, signal::SIGNALED);
            }
            return Ok(());
        }
        // A frame for one client alone is billed to it, if it gave a charge.
        let charge = match for_whom[..] {
            [(conn, generation)] => self
                .conns
                .get(conn)
                .and_then(Option::as_ref)
                .filter(|c| c.generation == generation)
                .and_then(|c| c.charge),
            _ => None,
        };
        if let Some(c) = charge {
            let _ = sys::thread_bill_to(c);
        }
        let result = self.compose_and_present(i, vblank, target, record);
        if charge.is_some() {
            let _ = sys::thread_bill_to(0);
        }
        for e in shown {
            let _ = sys::object_signal(e, 0, signal::SIGNALED);
        }
        result
    }

    /// Recomposes output `i`'s damage and presents it.
    fn compose_and_present(
        &mut self,
        i: usize,
        vblank: u64,
        target: u64,
        record: bool,
    ) -> Result<(), gpu::GpuError> {
        let Self {
            gpu,
            outputs,
            surfaces,
            background,
            ..
        } = self;
        let Some(out) = outputs.get_mut(i).and_then(Option::as_mut) else {
            return Ok(());
        };
        if out.damage.is_empty() {
            return Ok(());
        }
        let full = Rect::new(0, 0, out.width as i32, out.height as i32);
        let (width, height) = (out.width, out.height);
        let mut order: Vec<&Surface> = surfaces.iter().filter(|s| s.visible()).collect();
        order.sort_by_key(|s| (s.z, s.id));
        let layers: Vec<Layer<'_>> = order
            .iter()
            .filter_map(|s| s.layer())
            .map(|mut l| {
                l.x -= out.x;
                l
            })
            .collect();
        let mut clipped = Damage::new();
        for r in out.damage.rects() {
            clipped.add(r.intersect(&full));
        }
        if let Some(mut canvas) = Canvas::new(gpu.frame(i as u32), width, height, width as usize) {
            compose(&mut canvas, *background, &layers, &clipped);
        }
        gpu.present(i as u32, clipped.rects())?;
        let end = vros_rt::clock_ns();
        if record {
            out.record.add(
                end.saturating_sub(vblank),
                end > target,
                clipped.area() as u64,
            );
        }
        out.damage.clear();
        let out_period = out.period_ns;
        if let Some(r) = out.relayout.take() {
            let since = r.since_ns;
            let done = self.relaid_out(i, since);
            let late = end > since + 1_000_000_000;
            if done || late {
                let (a, b) = scale_text(r.scale_milli);
                if done {
                    // Frames after the vblank the change took effect at:
                    // 0 is that vblank's own frame, 1 the next (the
                    // criterion: within one frame).
                    let frames = vblank.saturating_sub(r.effect_ns).div_ceil(out_period);
                    println!(
                        "display: output {i} re-laid out at scale {a}.{b:03} in {} us (asked {} us before a vblank), shown {frames} frame(s) after that vblank",
                        (end - since) / 1000,
                        (r.effect_ns - since) / 1000,
                    );
                } else {
                    println!("display: output {i} not re-laid out at scale {a}.{b:03} within 1 s");
                }
            } else if let Some(o) = self.outputs.get_mut(i).and_then(Option::as_mut) {
                o.relayout = Some(r);
            }
        }
        Ok(())
    }

    /// New clients from `devmgr`.
    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            let slot = match self.conns.iter().position(Option::is_none) {
                Some(s) => s,
                None if self.conns.len() < CONNECTIONS_MAX => {
                    self.conns.push(None);
                    self.conns.len() - 1
                }
                None => {
                    let _ = sys::handle_close(handles[0]);
                    continue;
                }
            };
            self.generation += 1;
            let _ = sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                KEY_CONN + slot as u64,
            );
            self.conns[slot] = Some(Conn {
                channel: handles[0],
                generation: self.generation,
                may_manage: &name[..got.bytes] == WM_CLIENT,
                charge: None,
            });
        }
    }

    /// Requests from client `i`, or its channel closed.
    fn request(&mut self, i: usize) {
        let Some((channel, generation)) = self
            .conns
            .get(i)
            .and_then(Option::as_ref)
            .map(|c| (c.channel, c.generation))
        else {
            return;
        };
        let mut buf = [0u8; 16 + 16 * MAX_RECTS];
        loop {
            let mut handles = [0; 1];
            let got = match sys::channel_recv(channel, &mut buf, &mut handles, 1) {
                Ok(got) => got,
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => return self.drop_conn(i),
            };
            if got.handles == 1 {
                let is_charge =
                    buf[..got.bytes].first_chunk::<4>() == Some(&op::CHARGE.to_le_bytes());
                // A handle is only taken with CHARGE, and only a Charge.
                let taken = is_charge
                    && sys::thread_bill_to(handles[0]).is_ok()
                    && sys::thread_bill_to(0).is_ok();
                let status: i32 = if taken {
                    if let Some(c) = self.conns.get_mut(i).and_then(Option::as_mut)
                        && let Some(old) = c.charge.replace(handles[0])
                    {
                        let _ = sys::handle_close(old);
                    }
                    0
                } else {
                    let _ = sys::handle_close(handles[0]);
                    Error::InvalidArgument.code()
                };
                let _ = sys::channel_reply(channel, got.call_id, &status.to_le_bytes(), &[]);
                continue;
            }
            let mut reply = Vec::from([0u8; 4]);
            let mut give = Vec::new();
            let (status, len) =
                match self.handle(i, generation, &buf[..got.bytes], &mut reply, &mut give) {
                    Ok(()) => (0, reply.len() - 4),
                    Err(e) => (e.code(), 0),
                };
            reply[..4].copy_from_slice(&status.to_le_bytes());
            if sys::channel_reply(channel, got.call_id, &reply[..4 + len], &give).is_err() {
                for h in give {
                    let _ = sys::handle_close(h);
                }
            }
        }
    }

    /// Tells the window manager the surface list changed.
    fn surfaces_changed(&self) {
        if let Some((_, event)) = self.wm {
            let _ = sys::object_signal(event, 0, signal::SIGNALED);
        }
    }

    /// One request; appends the reply body to `out`.
    fn handle(
        &mut self,
        conn: usize,
        generation: u64,
        req: &[u8],
        out: &mut Vec<u8>,
        give: &mut Vec<Handle>,
    ) -> Result<(), Error> {
        let mut r = Reader::new(req);
        let bad = Error::InvalidArgument;
        let owner = (conn, generation);
        let is_wm = self.wm.is_some_and(|(w, _)| w == owner);
        // While there is a window manager, only it places surfaces.
        let may_place = is_wm || self.wm.is_none();
        match r.u32().ok_or(bad)? {
            op::OUTPUT => {
                let o = self
                    .outputs
                    .iter()
                    .flatten()
                    .next()
                    .ok_or(Error::NotFound)?;
                let output = Output {
                    width: o.width,
                    height: o.height,
                    scale_milli: o.scale_milli,
                    refresh_mhz: o.refresh_mhz,
                };
                out.extend_from_slice(&output.encode());
                Ok(())
            }
            op::OUTPUTS => {
                let list: Vec<OutputInfo> = self
                    .outputs
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| o.as_ref().map(|o| o.info(i)))
                    .collect();
                out.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for o in list {
                    out.extend_from_slice(&o.encode());
                }
                Ok(())
            }
            op::MODES => {
                let i = r.u32().ok_or(bad)? as usize;
                let o = self
                    .outputs
                    .get(i)
                    .and_then(Option::as_ref)
                    .ok_or(Error::NotFound)?;
                out.extend_from_slice(&(o.modes.len() as u32).to_le_bytes());
                for m in &o.modes {
                    out.extend_from_slice(&m.encode());
                }
                Ok(())
            }
            op::BACKGROUND => {
                if !is_wm {
                    return Err(Error::AccessDenied);
                }
                let c = r.u32().ok_or(bad)?;
                self.background = Paint(c | 0xff00_0000);
                let all: Vec<Rect> = self.outputs.iter().flatten().map(|o| o.rect()).collect();
                for rect in all {
                    self.damage(rect);
                }
                Ok(())
            }
            op::CONFIGURE => {
                if !is_wm {
                    return Err(Error::AccessDenied);
                }
                let v = [r.u32(), r.u32(), r.u32(), r.u32(), r.u32()];
                let [
                    Some(i),
                    Some(width),
                    Some(height),
                    Some(refresh_mhz),
                    Some(scale),
                ] = v
                else {
                    return Err(bad);
                };
                let mode = Mode {
                    width,
                    height,
                    refresh_mhz,
                };
                self.configure(i as usize, mode, scale)
            }
            op::WM => {
                let may = self
                    .conns
                    .get(conn)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| c.may_manage);
                if !may || self.wm.is_some() {
                    return Err(Error::AccessDenied);
                }
                let event = sys::event_create()?;
                give.push(copy(event)?);
                self.wm = Some((owner, event));
                self.surfaces_changed();
                Ok(())
            }
            op::CLIENT => {
                out.extend_from_slice(&generation.to_le_bytes());
                Ok(())
            }
            op::SURFACES => {
                if !is_wm {
                    return Err(Error::AccessDenied);
                }
                out.extend_from_slice(&(self.surfaces.len() as u32).to_le_bytes());
                for s in &self.surfaces {
                    let info = SurfaceInfo {
                        id: s.id,
                        client: s.owner.1,
                        width: s.width as u32,
                        height: s.height as u32,
                    };
                    out.extend_from_slice(&info.encode());
                }
                Ok(())
            }
            op::PLACE_ANY => {
                if !is_wm {
                    return Err(Error::AccessDenied);
                }
                let id = r.u32().ok_or(bad)?;
                let s = self
                    .surfaces
                    .iter()
                    .position(|s| s.id == id)
                    .ok_or(Error::NotFound)?;
                self.place(s, &mut r)
            }
            op::MOVE_ANY => {
                if !is_wm {
                    return Err(Error::AccessDenied);
                }
                let id = r.u32().ok_or(bad)?;
                let v = [r.i32(), r.i32()];
                let [Some(x), Some(y)] = v else {
                    return Err(bad);
                };
                let duration_ms = r.u32().ok_or(bad)?;
                let mut curve = [0f32; 4];
                for c in &mut curve {
                    *c = r.i32().ok_or(bad)? as f32 / 1000.0;
                }
                let s = self
                    .surfaces
                    .iter_mut()
                    .find(|s| s.id == id)
                    .ok_or(Error::NotFound)?;
                if !s.placed {
                    return Err(bad);
                }
                s.animation = Some(Animation {
                    from: (s.x, s.y),
                    to: (x, y),
                    start_ns: vros_rt::clock_ns(),
                    duration_ns: u64::from(duration_ms) * 1_000_000,
                    repeat: false,
                    curve: Some(curve),
                });
                Ok(())
            }
            op::SURFACE => {
                let (w, h, flags) = (
                    r.u32().ok_or(bad)?,
                    r.u32().ok_or(bad)?,
                    r.u32().ok_or(bad)?,
                );
                if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                    return Err(bad);
                }
                if self.surfaces.iter().filter(|s| s.owner == owner).count() >= SURFACES_PER_CLIENT
                {
                    return Err(Error::LimitReached);
                }
                let bytes = 2 * w as usize * h as usize * 4;
                let mo = sys::mo_create(bytes as u64)?;
                let made = (|| {
                    let buffers = sys::vm_map(mo, 0, bytes, perm::READ)?;
                    let event = sys::event_create()?;
                    Ok::<_, Error>((buffers, event))
                })();
                let (buffers, event) = match made {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = sys::handle_close(mo);
                        return Err(e);
                    }
                };
                give.push(copy(mo)?);
                give.push(copy(event)?);
                self.surfaces_changed();
                let id = self.next_id;
                self.next_id += 1;
                self.surfaces.push(Surface {
                    id,
                    owner,
                    width: w as i32,
                    height: h as i32,
                    opaque: flags & OPAQUE != 0,
                    buffers,
                    mo,
                    event,
                    front: None,
                    pending: None,
                    placed: false,
                    x: 0,
                    y: 0,
                    opacity: 255,
                    z: 0,
                    animation: None,
                    committed_ns: 0,
                });
                out.extend_from_slice(&id.to_le_bytes());
                Ok(())
            }
            op::COMMIT => {
                let s = self.find(owner, r.u32().ok_or(bad)?)?;
                let buffer = r.u32().ok_or(bad)? as usize;
                let count = r.u32().ok_or(bad)? as usize;
                if buffer > 1 || count > MAX_RECTS {
                    return Err(bad);
                }
                let mut rects = Vec::with_capacity(count);
                for _ in 0..count {
                    let v = [r.i32(), r.i32(), r.i32(), r.i32()];
                    let [Some(x), Some(y), Some(w), Some(h)] = v else {
                        return Err(bad);
                    };
                    rects.push(Rect::new(x, y, w, h));
                }
                let s = &mut self.surfaces[s];
                // A commit not shown yet is replaced; its damage still counts.
                if let Some((_, old)) = s.pending.take() {
                    rects.extend(old);
                }
                let _ = sys::object_signal(s.event, signal::SIGNALED, 0);
                s.pending = Some((buffer, rects));
                Ok(())
            }
            op::PLACE => {
                let s = self.find(owner, r.u32().ok_or(bad)?)?;
                if !may_place {
                    return Err(Error::AccessDenied);
                }
                self.place(s, &mut r)
            }
            op::ANIMATE => {
                let s = self.find(owner, r.u32().ok_or(bad)?)?;
                if !may_place {
                    return Err(Error::AccessDenied);
                }
                let v = [r.i32(), r.i32(), r.i32(), r.i32()];
                let [Some(x0), Some(y0), Some(x1), Some(y1)] = v else {
                    return Err(bad);
                };
                let duration_ms = r.u32().ok_or(bad)?;
                let repeat = r.u32().ok_or(bad)? != 0;
                let s = &mut self.surfaces[s];
                if !s.placed {
                    return Err(Error::InvalidArgument);
                }
                s.animation = Some(Animation {
                    from: (x0, y0),
                    to: (x1, y1),
                    start_ns: vros_rt::clock_ns(),
                    duration_ns: u64::from(duration_ms) * 1_000_000,
                    repeat,
                    curve: None,
                });
                Ok(())
            }
            op::DESTROY => {
                let s = self.find(owner, r.u32().ok_or(bad)?)?;
                self.remove(s);
                Ok(())
            }
            op::STATS => {
                let reset = r.u32().unwrap_or(0) != 0;
                let first = self.outputs.iter().position(Option::is_some).unwrap_or(0);
                let i = r.u32().map_or(first, |i| i as usize);
                let o = self
                    .outputs
                    .get_mut(i)
                    .and_then(Option::as_mut)
                    .ok_or(Error::NotFound)?;
                out.extend_from_slice(&o.record.stats().encode());
                if reset {
                    o.record = Record::default();
                }
                Ok(())
            }
            _ => Err(bad),
        }
    }

    /// `PLACE`'s arguments after the id, for surface `s`.
    fn place(&mut self, s: usize, r: &mut Reader<'_>) -> Result<(), Error> {
        let bad = Error::InvalidArgument;
        let (x, y) = (r.i32().ok_or(bad)?, r.i32().ok_or(bad)?);
        let opacity = r.u32().ok_or(bad)?.min(255) as u8;
        let z = r.i32().ok_or(bad)?;
        let s = &mut self.surfaces[s];
        let before = s.shown();
        (s.x, s.y, s.opacity, s.z, s.placed) = (x, y, opacity, z, true);
        s.animation = None;
        let after = s.shown();
        for r in [before, after].into_iter().flatten() {
            self.damage(r);
        }
        Ok(())
    }

    /// The index of surface `id` if `owner` made it.
    fn find(&self, owner: (usize, u64), id: u32) -> Result<usize, Error> {
        self.surfaces
            .iter()
            .position(|s| s.id == id && s.owner == owner)
            .ok_or(Error::NotFound)
    }

    fn remove(&mut self, i: usize) {
        let s = self.surfaces.remove(i);
        if let Some(b) = s.shown() {
            self.damage(b);
        }
        let _ = s.buffers.unmap();
        let _ = sys::handle_close(s.mo);
        let _ = sys::handle_close(s.event);
        self.surfaces_changed();
    }

    fn drop_conn(&mut self, i: usize) {
        let Some(conn) = self.conns.get_mut(i).and_then(Option::take) else {
            return;
        };
        let _ = sys::waitset_remove(self.waitset, KEY_CONN + i as u64);
        let _ = sys::handle_close(conn.channel);
        if let Some(c) = conn.charge {
            let _ = sys::handle_close(c);
        }
        if let Some((owner, event)) = self.wm
            && owner == (i, conn.generation)
        {
            self.wm = None;
            let _ = sys::handle_close(event);
        }
        while let Some(s) = self
            .surfaces
            .iter()
            .position(|s| s.owner == (i, conn.generation))
        {
            self.remove(s);
        }
    }
}
