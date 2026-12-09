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
//! Arguments: `--scale <s>` (the output scale clients are told, default 1).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod comp;
mod gpu;

use alloc::vec::Vec;
use comp::{Animation, Record, Surface};
use vros_rt::dispproto::{MAX_RECTS, MAX_SIDE, OPAQUE, Output, Reader, SurfaceInfo, WM_CLIENT, op};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, WaitResult, env, perm, println, rights, signal};
use vros_tokens::Tokens;
use vros_ui::compose::{Damage, Layer, compose};
use vros_ui::{Canvas, Paint, Rect};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const PERIOD_NS: u64 = 16_666_667;
const REFRESH_MHZ: u32 = 60_000;
const CONNECTIONS_MAX: usize = 32;
const SURFACES_PER_CLIENT: usize = 16;

const KEY_ACCEPT: u64 = 0;
const KEY_CONN: u64 = 1;

struct Conn {
    channel: Handle,
    generation: u64,
    /// May become the window manager (client name `shell`).
    may_manage: bool,
    /// Its `Charge`, once it sent one: frames composed for it alone are
    /// billed to it.
    charge: Option<Handle>,
}

struct Display {
    gpu: gpu::Gpu,
    output: Output,
    background: Paint,
    waitset: Handle,
    conns: Vec<Option<Conn>>,
    generation: u64,
    surfaces: Vec<Surface>,
    next_id: u32,
    /// Output area to recompose at the next frame.
    damage: Damage,
    /// The vblank grid starts here.
    epoch_ns: u64,
    record: Record,
    /// The window manager's connection (slot, generation) and the event
    /// it is told about surface changes by.
    wm: Option<((usize, u64), Handle)>,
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
    let scale_milli = scale_argument().unwrap_or(1000);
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
        output: Output {
            width: gpu.width,
            height: gpu.height,
            scale_milli,
            refresh_mhz: REFRESH_MHZ,
        },
        gpu,
        background: Paint::from(&tokens.surface.sunken),
        waitset,
        conns: Vec::new(),
        generation: 0,
        surfaces: Vec::new(),
        next_id: 1,
        damage: Damage::new(),
        epoch_ns: vros_rt::clock_ns(),
        record: Record::default(),
        wm: None,
    };
    // The first frame: the background everywhere.
    d.damage.add(d.full());
    if let Err(e) = d.frame(d.epoch_ns, d.epoch_ns + PERIOD_NS, false) {
        println!("display: present: {e}");
        return 1;
    }
    if sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).is_err() {
        println!("display: cannot wait");
        return 1;
    }
    println!(
        "display: {}x{} at scale {}.{:03}, 60 Hz, virtio-gpu 2D{}",
        d.output.width,
        d.output.height,
        scale_milli / 1000,
        scale_milli % 1000,
        if reserved { ", reserved CPU time" } else { "" }
    );
    d.run(accept)
}

/// `--scale <s>` as thousandths (1 to 4).
fn scale_argument() -> Option<u32> {
    let mut args = env::args();
    while let Some(a) = args.next() {
        if a == b"--scale" {
            let s = core::str::from_utf8(args.next()?).ok()?;
            let v: f32 = s.parse().ok()?;
            return (1.0..=4.0)
                .contains(&v)
                .then_some(libm::roundf(v * 1000.0) as u32);
        }
    }
    None
}

/// A copy of `h` for a client (no `EXECUTE`, no `MANAGE`).
fn copy(h: Handle) -> Result<Handle, Error> {
    let (_, r) = sys::handle_info(h)?;
    sys::handle_duplicate(h, r & !(rights::EXECUTE | rights::MANAGE))
}

impl Display {
    fn full(&self) -> Rect {
        Rect::new(0, 0, self.output.width as i32, self.output.height as i32)
    }

    fn run(&mut self, accept: Handle) -> i32 {
        let mut results = [WaitResult::default(); 16];
        loop {
            // Wake at the next vblank only if there is something to show.
            let deadline = if self.busy() {
                let now = vros_rt::clock_ns();
                let since = now.saturating_sub(self.epoch_ns);
                self.epoch_ns + since.div_ceil(PERIOD_NS).max(1) * PERIOD_NS
            } else {
                0
            };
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
                    k => self.request((k - KEY_CONN) as usize),
                }
            }
            let now = vros_rt::clock_ns();
            if deadline != 0 && now >= deadline {
                // Late wake-ups skip vblanks: aim at the next one still
                // ahead, and count the frame missed if it ends after it.
                let target = deadline + ((now - deadline) / PERIOD_NS + 1) * PERIOD_NS;
                if let Err(e) = self.frame(deadline, target, true) {
                    println!("display: present: {e}");
                    return 1;
                }
            }
        }
    }

    /// Something waits for the next frame.
    fn busy(&self) -> bool {
        !self.damage.is_empty()
            || self
                .surfaces
                .iter()
                .any(|s| s.pending.is_some() || s.animation.is_some())
    }

    /// Makes the frame for `vblank`, shown by `target`: applies commits and
    /// animations, recomposes the damage and presents it.
    fn frame(&mut self, vblank: u64, target: u64, record: bool) -> Result<(), gpu::GpuError> {
        let mut shown = Vec::new();
        // The connections whose commits or moves make this frame.
        let mut for_whom: Vec<(usize, u64)> = Vec::new();
        for s in &mut self.surfaces {
            if (s.pending.is_some() || s.animation.is_some()) && !for_whom.contains(&s.owner) {
                for_whom.push(s.owner);
            }
            if let Some((buffer, rects)) = s.pending.take() {
                let first = s.front.is_none();
                s.front = Some(buffer);
                shown.push(s.event);
                if first {
                    if let Some(b) = s.shown() {
                        self.damage.add(b);
                    }
                } else if s.visible() {
                    for r in rects {
                        self.damage.add(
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
                    for r in [before, s.shown()].into_iter().flatten() {
                        self.damage.add(r);
                    }
                }
                if done {
                    s.animation = None;
                }
            }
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
        let result = self.compose_and_present(vblank, target, record);
        if charge.is_some() {
            let _ = sys::thread_bill_to(0);
        }
        for e in shown {
            let _ = sys::object_signal(e, 0, signal::SIGNALED);
        }
        result
    }

    /// Recomposes the damage and presents it.
    fn compose_and_present(
        &mut self,
        vblank: u64,
        target: u64,
        record: bool,
    ) -> Result<(), gpu::GpuError> {
        if !self.damage.is_empty() {
            let full = self.full();
            let (width, height) = (self.output.width, self.output.height);
            let mut order: Vec<&Surface> = self.surfaces.iter().filter(|s| s.visible()).collect();
            order.sort_by_key(|s| (s.z, s.id));
            let layers: Vec<Layer<'_>> = order.iter().filter_map(|s| s.layer()).collect();
            let mut clipped = Damage::new();
            for r in self.damage.rects() {
                clipped.add(r.intersect(&full));
            }
            if let Some(mut canvas) = Canvas::new(self.gpu.frame(), width, height, width as usize) {
                compose(&mut canvas, self.background, &layers, &clipped);
            }
            self.gpu.present(clipped.rects())?;
            let end = vros_rt::clock_ns();
            if record {
                self.record.add(
                    end.saturating_sub(vblank),
                    end > target,
                    clipped.area() as u64,
                );
            }
            self.damage.clear();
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
                out.extend_from_slice(&self.output.encode());
                Ok(())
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
                out.extend_from_slice(&self.record.stats().encode());
                if reset {
                    self.record = Record::default();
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
            self.damage.add(r);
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
            self.damage.add(b);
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
