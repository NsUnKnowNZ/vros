//! [`Platform`] on VROS (ARCHITECTURE.md §9.3): surfaces are the display
//! service's (`vros_abi::dispproto`), double-buffered. After a commit of
//! one buffer, the next `draw` first copies what that commit changed into
//! the other buffer, so a component only ever repaints what it damages.
//! Window-manager requests (M6) are methods of [`VrosPlatform`] outside the
//! trait: only the shell makes them.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use vros_rt::dispproto::{MAX_RECTS, OPAQUE, Reader, SurfaceInfo, Writer, op};
use vros_rt::sys::{self, Handle, Mapping};
use vros_rt::{clock_ns, fsproto, perm, signal};
use vros_ui::platform::{Error, Event, Output, Placement, Platform, SurfaceId};
use vros_ui::{Canvas, Rect};

const PERIOD_NS: u64 = 16_666_667;

struct Surface {
    id: u32,
    width: u32,
    height: u32,
    buffers: Mapping,
    event: Handle,
    /// The buffer to draw into next.
    back: usize,
    /// A commit not yet shown.
    pending: bool,
    /// What the last commit changed, to copy into the back buffer.
    stale: Vec<Rect>,
}

/// A connection to the display service.
pub struct VrosPlatform {
    display: Handle,
    output: Output,
    surfaces: Vec<Surface>,
    frame_requested: bool,
}

fn err(e: vros_rt::Error) -> Error {
    match e {
        vros_rt::Error::PeerClosed | vros_rt::Error::BadHandle => Error::Disconnected,
        vros_rt::Error::OutOfMemory | vros_rt::Error::LimitReached => Error::NoResources,
        _ => Error::Invalid,
    }
}

impl VrosPlatform {
    /// Over `display`, a channel to the display service.
    pub fn new(display: Handle) -> Result<Self, Error> {
        let mut p = VrosPlatform {
            display,
            output: Output {
                width: 0,
                height: 0,
                scale: 1.0,
                refresh_mhz: 0,
            },
            surfaces: Vec::new(),
            frame_requested: false,
        };
        let mut req = Writer::<4>::new();
        req.u32(op::OUTPUT);
        let (body, n) = p.call(req.bytes(), &mut [])?;
        let o = vros_rt::dispproto::Output::decode(&body[..n]).ok_or(Error::Invalid)?;
        p.output = Output {
            width: o.width,
            height: o.height,
            scale: o.scale_milli as f32 / 1000.0,
            refresh_mhz: o.refresh_mhz,
        };
        Ok(p)
    }

    /// One request; the reply's body after the status.
    fn call(&self, request: &[u8], handles: &mut [Handle]) -> Result<([u8; 64], usize), Error> {
        let mut buf = [0u8; 16 + 16 * MAX_RECTS];
        buf[..request.len()].copy_from_slice(request);
        let got =
            sys::channel_call(self.display, &mut buf, request.len(), handles, 0, 0).map_err(err)?;
        let body = fsproto::reply_status(&buf[..got.bytes]).map_err(err)?;
        let mut out = [0u8; 64];
        let n = body.len().min(64);
        out[..n].copy_from_slice(&body[..n]);
        Ok((out, n))
    }

    /// The display connection.
    pub fn channel(&self) -> Handle {
        self.display
    }

    /// Becomes the window manager; the event the display signals when a
    /// surface is made or goes.
    pub fn become_wm(&mut self) -> Result<Handle, Error> {
        let mut req = Writer::<4>::new();
        req.u32(op::WM);
        let mut handles = [0; 1];
        self.call(req.bytes(), &mut handles)?;
        Ok(handles[0])
    }

    /// Every client's surfaces (window manager only).
    pub fn surfaces(&self) -> Result<Vec<SurfaceInfo>, Error> {
        let mut req = Writer::<4>::new();
        req.u32(op::SURFACES);
        let mut buf = alloc::vec![0u8; 16 * 1024];
        buf[..4].copy_from_slice(req.bytes());
        let got = sys::channel_call(self.display, &mut buf, 4, &mut [], 0, 0).map_err(err)?;
        let body = fsproto::reply_status(&buf[..got.bytes]).map_err(err)?;
        let mut r = Reader::new(body);
        let n = r.u32().ok_or(Error::Invalid)? as usize;
        let list = body.get(4..).ok_or(Error::Invalid)?;
        Ok(list
            .as_chunks::<{ SurfaceInfo::SIZE }>()
            .0
            .iter()
            .take(n)
            .filter_map(|c| SurfaceInfo::decode(c))
            .collect())
    }

    /// Places any client's surface (window manager only).
    pub fn place_any(&mut self, id: u32, p: Placement) -> Result<(), Error> {
        let mut req = Writer::<24>::new();
        req.u32(op::PLACE_ANY)
            .u32(id)
            .i32(p.x)
            .i32(p.y)
            .u32(u32::from(p.opacity))
            .i32(p.z);
        self.call(req.bytes(), &mut []).map(|_| ())
    }

    /// Moves any placed surface to (`x`, `y`) by the clock over
    /// `duration_ms` along `curve` (window manager only).
    pub fn move_any(
        &mut self,
        id: u32,
        x: i32,
        y: i32,
        duration_ms: u32,
        curve: [f32; 4],
    ) -> Result<(), Error> {
        let mut req = Writer::<40>::new();
        req.u32(op::MOVE_ANY).u32(id).i32(x).i32(y).u32(duration_ms);
        for c in curve {
            req.i32(libm::roundf(c * 1000.0) as i32);
        }
        self.call(req.bytes(), &mut []).map(|_| ())
    }

    fn find(&mut self, s: SurfaceId) -> Result<usize, Error> {
        self.surfaces
            .iter()
            .position(|x| x.id == s.0)
            .ok_or(Error::Invalid)
    }

    /// Waits until surface `i`'s last commit is shown (its other buffer is
    /// then free).
    fn settle(&mut self, i: usize) -> Result<(), Error> {
        let s = &mut self.surfaces[i];
        if s.pending {
            sys::object_wait_one(s.event, signal::SIGNALED, clock_ns() + 1_000_000_000)
                .map_err(|_| Error::Disconnected)?;
            let _ = sys::object_signal(s.event, signal::SIGNALED, 0);
            s.pending = false;
        }
        Ok(())
    }
}

/// The client id of display connection `display` (as the window manager
/// sees its surfaces'), asked before the connection is handed to an app.
pub fn client_id(display: Handle) -> Result<u64, Error> {
    let mut buf = [0u8; 16];
    buf[..4].copy_from_slice(&op::CLIENT.to_le_bytes());
    let got = sys::channel_call(display, &mut buf, 4, &mut [], 0, 0).map_err(err)?;
    let body = fsproto::reply_status(&buf[..got.bytes]).map_err(err)?;
    Reader::new(body).u64().ok_or(Error::Invalid)
}

impl Platform for VrosPlatform {
    fn output(&self) -> Output {
        self.output
    }

    fn now_ns(&self) -> u64 {
        clock_ns()
    }

    fn create_surface(
        &mut self,
        width: u32,
        height: u32,
        opaque: bool,
    ) -> Result<SurfaceId, Error> {
        let mut req = Writer::<16>::new();
        req.u32(op::SURFACE)
            .u32(width)
            .u32(height)
            .u32(if opaque { OPAQUE } else { 0 });
        let mut handles = [0; 2];
        let (body, _) = self.call(req.bytes(), &mut handles)?;
        let id = Reader::new(&body).u32().ok_or(Error::Invalid)?;
        let bytes = 2 * width as usize * height as usize * 4;
        let buffers = sys::vm_map(handles[0], 0, bytes, perm::READ | perm::WRITE).map_err(err)?;
        let _ = sys::handle_close(handles[0]);
        self.surfaces.push(Surface {
            id,
            width,
            height,
            buffers,
            event: handles[1],
            back: 0,
            pending: false,
            stale: Vec::new(),
        });
        Ok(SurfaceId(id))
    }

    fn draw(
        &mut self,
        surface: SurfaceId,
        damage: &[Rect],
        draw: &mut dyn FnMut(&mut Canvas<'_>),
    ) -> Result<(), Error> {
        if damage.len() > MAX_RECTS {
            return Err(Error::Invalid);
        }
        let i = self.find(surface)?;
        self.settle(i)?;
        let s = &mut self.surfaces[i];
        let (w, h) = (s.width as usize, s.height as usize);
        let words = w * h;
        let (back, front) = (s.back, 1 - s.back);
        let all = s.buffers.words_mut();
        // Bring the back buffer up to date with the last commit.
        let (lo, hi) = all.split_at_mut(words);
        let (dst, src) = if back == 0 { (lo, &*hi) } else { (hi, &*lo) };
        let bounds = Rect::new(0, 0, w as i32, h as i32);
        for r in s.stale.drain(..).map(|r| r.intersect(&bounds)) {
            for y in r.y..r.bottom() {
                let row = y as usize * w;
                let (a, b) = (row + r.x as usize, row + r.right() as usize);
                dst[a..b].copy_from_slice(&src[a..b]);
            }
        }
        let mut canvas = Canvas::new(dst, s.width, s.height, w).ok_or(Error::Invalid)?;
        draw(&mut canvas);
        let mut req = Writer::<{ 16 + 16 * MAX_RECTS }>::new();
        req.u32(op::COMMIT)
            .u32(s.id)
            .u32(back as u32)
            .u32(damage.len() as u32);
        for r in damage {
            req.i32(r.x).i32(r.y).i32(r.w).i32(r.h);
        }
        s.stale.extend_from_slice(damage);
        s.back = front;
        s.pending = true;
        self.call(req.bytes(), &mut []).map(|_| ())
    }

    fn place(&mut self, surface: SurfaceId, p: Placement) -> Result<(), Error> {
        let mut req = Writer::<24>::new();
        req.u32(op::PLACE)
            .u32(surface.0)
            .i32(p.x)
            .i32(p.y)
            .u32(u32::from(p.opacity))
            .i32(p.z);
        self.call(req.bytes(), &mut []).map(|_| ())
    }

    fn request_frame(&mut self) {
        self.frame_requested = true;
    }

    fn next_event(&mut self, deadline_ns: Option<u64>) -> Option<Event> {
        if self.frame_requested {
            self.frame_requested = false;
            // The frame after every pending commit is shown.
            for i in 0..self.surfaces.len() {
                if self.settle(i).is_err() {
                    return Some(Event::Close);
                }
            }
            return Some(Event::Frame {
                time_ns: clock_ns() + PERIOD_NS,
            });
        }
        match sys::object_wait_one(self.display, signal::PEER_CLOSED, deadline_ns.unwrap_or(0)) {
            Ok(_) => Some(Event::Close),
            Err(_) => None,
        }
    }
}
