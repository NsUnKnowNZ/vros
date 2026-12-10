//! [`Platform`] on VROS (ARCHITECTURE.md §9.3): surfaces are the display
//! service's (`vros_abi::dispproto`), double-buffered. After a commit of
//! one buffer, the next `draw` first copies what that commit changed into
//! the other buffer, so a component only ever repaints what it damages.
//! Window-manager requests (M6) are methods of [`VrosPlatform`] outside the
//! trait: only the shell makes them.
#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
// `std::os::vros::rt` is std's own dependency: its items need
// `rustc_private`.
#![cfg_attr(feature = "std", feature(rustc_private))]
#![cfg_attr(feature = "std", allow(exported_private_dependencies))]

extern crate alloc;

#[cfg(feature = "std")]
use std::os::vros::rt as vros_rt;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use vros_rt::dispproto::{
    MAX_MODES, MAX_OUTPUTS, MAX_RECTS, Mode as ModeRecord, OPAQUE, OutputInfo, Reader, Stats,
    SurfaceInfo, Writer, op,
};
use vros_rt::inputproto::{self, Record, flag};
use vros_rt::sys::{self, Handle, Mapping};
use vros_rt::{WaitResult, clock_ns, fsproto, perm, signal};
use vros_ui::platform::{
    Error, Event, FrameStats, Key, Mode, Output, OutputAt, Placement, Platform, SurfaceId,
};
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

/// Waitset keys the platform keeps for itself.
const KEY_DISPLAY: u64 = u64::MAX;
const KEY_INPUT: u64 = u64::MAX - 1;

/// A connection to the display service (and, if given, the input service).
pub struct VrosPlatform {
    display: Handle,
    output: Output,
    surfaces: Vec<Surface>,
    frame_requested: bool,
    waitset: Handle,
    input: Option<Handle>,
    /// The intent that came with the last press, until taken or replaced.
    intent: Option<Handle>,
    events: VecDeque<Event>,
    /// Every output, left to right (`OUTPUTS`).
    outputs: Vec<OutputAt>,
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
            waitset: sys::waitset_create().map_err(err)?,
            input: None,
            intent: None,
            events: VecDeque::new(),
            outputs: Vec::new(),
        };
        sys::waitset_add(p.waitset, display, signal::PEER_CLOSED, KEY_DISPLAY).map_err(err)?;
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
        p.refresh_outputs();
        // Frames composed for us alone are billed to our account
        // (ARCHITECTURE.md §7.3); without a charge they stay the display's.
        if let Ok(charge) = sys::charge_create(vros_rt::startup::ACCOUNT) {
            let mut buf = [0u8; 16];
            buf[..4].copy_from_slice(&op::CHARGE.to_le_bytes());
            let mut handles = [charge];
            if sys::channel_call(display, &mut buf, 4, &mut handles, 1, 0).is_err() {
                let _ = sys::handle_close(charge);
            }
        }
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

    /// Takes keys and pointer events from `input`, a connection to the
    /// input service (`vros_abi::inputproto`).
    pub fn set_input(&mut self, input: Handle) -> Result<(), Error> {
        sys::waitset_add(self.waitset, input, signal::READABLE, KEY_INPUT).map_err(err)?;
        self.input = Some(input);
        Ok(())
    }

    /// Makes `next_event` return `Event::Wake(key)` when `handle` has any
    /// of `signals` (`key` below `u64::MAX - 1`).
    pub fn watch(&mut self, handle: Handle, signals: u32, key: u64) -> Result<(), Error> {
        sys::waitset_add(self.waitset, handle, signals, key).map_err(err)
    }

    /// Stops watching what `key` named.
    pub fn unwatch(&mut self, key: u64) {
        let _ = sys::waitset_remove(self.waitset, key);
    }

    /// The intent that came with the last key or button press, if it is
    /// still here (each press replaces the one before; it lives 2 s).
    pub fn take_intent(&mut self) -> Option<Handle> {
        self.intent.take()
    }

    /// Reads what the input service sent.
    fn read_input(&mut self) {
        let Some(input) = self.input else { return };
        let mut buf = [0u8; Record::SIZE];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(input, &mut buf, &mut handles, 1) {
            if got.handles == 1
                && let Some(old) = self.intent.replace(handles[0])
            {
                let _ = sys::handle_close(old);
            }
            if got.bytes == Record::SIZE {
                let r = Record::decode(&buf);
                if let Some(e) = event_of(&r, &self.plane()) {
                    self.events.push_back(e);
                }
            }
        }
    }

    /// Asks the display for its outputs again; true if they changed.
    pub fn refresh_outputs(&mut self) -> bool {
        let mut buf = [0u8; 8 + MAX_OUTPUTS * OutputInfo::SIZE];
        buf[..4].copy_from_slice(&op::OUTPUTS.to_le_bytes());
        let Ok(got) = sys::channel_call(self.display, &mut buf, 4, &mut [], 0, 0) else {
            return false;
        };
        let Ok(body) = fsproto::reply_status(&buf[..got.bytes]) else {
            // An older display: one output.
            let one = alloc::vec![OutputAt {
                index: 0,
                x: 0,
                y: 0,
                output: self.output,
            }];
            let changed = self.outputs != one;
            self.outputs = one;
            return changed;
        };
        let n = Reader::new(body).u32().unwrap_or(0) as usize;
        let list: Vec<OutputAt> = (0..n)
            .filter_map(|i| OutputInfo::decode(body.get(4 + i * OutputInfo::SIZE..)?))
            .map(|o| OutputAt {
                index: o.index,
                x: o.x,
                y: o.y,
                output: Output {
                    width: o.width,
                    height: o.height,
                    scale: o.scale(),
                    refresh_mhz: o.refresh_mhz,
                },
            })
            .collect();
        if list == self.outputs {
            return false;
        }
        if let Some(first) = list.first() {
            self.output = first.output;
        }
        self.outputs = list;
        true
    }

    /// The plane all outputs show: total width, tallest height.
    fn plane(&self) -> Output {
        let mut o = self.output;
        if !self.outputs.is_empty() {
            o.width = self
                .outputs
                .iter()
                .map(|a| (a.x.max(0) as u32) + a.output.width)
                .max()
                .unwrap_or(o.width);
            o.height = self
                .outputs
                .iter()
                .map(|a| a.output.height)
                .max()
                .unwrap_or(o.height);
        }
        o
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

/// A theme as an app gets it (`appproto::THEME`): its tokens and icons.
pub struct Theme {
    pub tokens: vros_ui::tokens::Tokens,
    /// Icons from the theme package, mapped read-only (shared with the
    /// shell, not copied); unmap with [`Theme::close`].
    pub icons: vros_ui::icons::Icons<Mapping>,
}

impl Theme {
    /// Unmaps the theme package.
    pub fn close(self) {
        let _ = self.icons.into_package().unmap();
    }
}

/// The theme in memory object `mo` of `len` bytes (from
/// `appproto::THEME`): a theme package, or plain `theme.toml` text.
/// Closes `mo`.
pub fn theme(mo: Handle, len: u32) -> Option<Theme> {
    let mapped = sys::vm_map(mo, 0, len.min(64 << 20) as usize, perm::READ);
    let _ = sys::handle_close(mo);
    let mapped = match mapped {
        Ok(m) => m,
        Err(e) => {
            vros_rt::println!("theme: cannot map the package ({len} bytes): {e:?}");
            return None;
        }
    };
    let bytes = mapped.bytes();
    let text = vros_ui::icons::package_toml(bytes).unwrap_or(bytes);
    match core::str::from_utf8(text)
        .ok()
        .and_then(|t| vros_ui::tokens::Tokens::from_toml(t).ok())
    {
        Some(tokens) => Some(Theme {
            tokens,
            icons: vros_ui::icons::Icons::new(mapped),
        }),
        None => {
            let _ = mapped.unmap();
            None
        }
    }
}

/// The tokens of the theme in `mo` (see [`theme`]), for apps that draw
/// no icons. Closes `mo`.
pub fn theme_tokens(mo: Handle, len: u32) -> Option<vros_ui::tokens::Tokens> {
    let Theme { tokens, icons } = theme(mo, len)?;
    let _ = icons.into_package().unmap();
    Some(tokens)
}

/// The platform event for an input record.
pub fn event_of(r: &Record, o: &Output) -> Option<Event> {
    let px = |v: u16, side: u32| (u64::from(v) * u64::from(side) / 32768) as i32;
    match r.page {
        inputproto::PAGE_KEYBOARD => Some(Event::Key(key_of(r))),
        inputproto::PAGE_DESKTOP if r.usage == inputproto::USAGE_WHEEL => Some(Event::Scroll {
            dy: i32::from(r.delta),
        }),
        inputproto::PAGE_DESKTOP => Some(Event::Pointer {
            x: px(r.x, o.width),
            y: px(r.y, o.height),
        }),
        inputproto::PAGE_BUTTON => Some(Event::Button {
            button: r.usage as u8,
            pressed: r.flags & flag::PRESSED != 0,
        }),
        _ => None,
    }
}

/// The platform key for a keyboard record.
pub fn key_of(r: &Record) -> Key {
    Key {
        usage: r.usage,
        pressed: r.flags & flag::PRESSED != 0,
        repeat: r.flags & flag::REPEAT != 0,
        modifiers: r.modifiers,
        ch: (r.ch != '\0').then_some(r.ch),
        time_ns: r.time_ns,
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

    fn outputs(&self) -> Vec<OutputAt> {
        if self.outputs.is_empty() {
            alloc::vec![OutputAt {
                index: 0,
                x: 0,
                y: 0,
                output: self.output,
            }]
        } else {
            self.outputs.clone()
        }
    }

    fn modes(&self, index: u32) -> Vec<Mode> {
        let mut buf = alloc::vec![0u8; 8 + MAX_MODES * ModeRecord::SIZE];
        buf[..4].copy_from_slice(&op::MODES.to_le_bytes());
        buf[4..8].copy_from_slice(&index.to_le_bytes());
        let Ok(got) = sys::channel_call(self.display, &mut buf, 8, &mut [], 0, 0) else {
            return Vec::new();
        };
        let Ok(body) = fsproto::reply_status(&buf[..got.bytes]) else {
            return Vec::new();
        };
        let n = Reader::new(body).u32().unwrap_or(0) as usize;
        (0..n)
            .filter_map(|i| ModeRecord::decode(body.get(4 + i * ModeRecord::SIZE..)?))
            .map(|m| Mode {
                width: m.width,
                height: m.height,
                refresh_mhz: m.refresh_mhz,
            })
            .collect()
    }

    fn set_background(&mut self, color: u32) -> Result<(), Error> {
        let mut req = Writer::<8>::new();
        req.u32(op::BACKGROUND).u32(color);
        self.call(req.bytes(), &mut []).map(|_| ())
    }

    fn configure(&mut self, index: u32, mode: Mode, scale_milli: u32) -> Result<(), Error> {
        let mut req = Writer::<24>::new();
        req.u32(op::CONFIGURE)
            .u32(index)
            .u32(mode.width)
            .u32(mode.height)
            .u32(mode.refresh_mhz)
            .u32(scale_milli);
        self.call(req.bytes(), &mut [])?;
        self.refresh_outputs();
        Ok(())
    }

    fn frame_stats(&self, index: u32) -> Option<FrameStats> {
        let mut buf = [0u8; 4 + Stats::SIZE];
        let mut req = Writer::<12>::new();
        req.u32(op::STATS).u32(0).u32(index);
        buf[..12].copy_from_slice(req.bytes());
        let got = sys::channel_call(self.display, &mut buf, 12, &mut [], 0, 0).ok()?;
        let s = Stats::decode(fsproto::reply_status(&buf[..got.bytes]).ok()?)?;
        Some(FrameStats {
            frames: s.frames,
            missed: s.missed,
            p50_us: s.p50_us,
            p99_us: s.p99_us,
            max_us: s.max_us,
            histogram: s.histogram,
        })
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

    fn draw_unshown(
        &mut self,
        surface: SurfaceId,
        draw: &mut dyn FnMut(&mut Canvas<'_>),
    ) -> Result<(), Error> {
        let i = self.find(surface)?;
        self.settle(i)?;
        let s = &mut self.surfaces[i];
        let (w, h) = (s.width as usize, s.height as usize);
        let words = w * h;
        let back = s.back;
        let all = s.buffers.words_mut();
        let (lo, hi) = all.split_at_mut(words);
        // Bring the back buffer up to date, as `draw` does; the stale
        // list empties, so later steps copy nothing.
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
        Ok(())
    }

    fn destroy_surface(&mut self, surface: SurfaceId) -> Result<(), Error> {
        let i = self.find(surface)?;
        let s = self.surfaces.remove(i);
        let _ = s.buffers.unmap();
        let _ = sys::handle_close(s.event);
        let mut req = Writer::<8>::new();
        req.u32(op::DESTROY).u32(s.id);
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

    /// Through `MOVE_ANY`: the window manager's own surfaces only (others
    /// get `Invalid`, after the display's `AccessDenied`).
    fn move_to(
        &mut self,
        surface: SurfaceId,
        x: i32,
        y: i32,
        duration_ms: u32,
        curve: [f32; 4],
    ) -> Result<(), Error> {
        self.move_any(surface.0, x, y, duration_ms, curve)
    }

    fn request_frame(&mut self) {
        self.frame_requested = true;
    }

    fn next_event(&mut self, deadline_ns: Option<u64>) -> Option<Event> {
        if let Some(e) = self.events.pop_front() {
            return Some(e);
        }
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
        let mut results = [WaitResult::default(); 8];
        let n = sys::waitset_wait(self.waitset, &mut results, deadline_ns.unwrap_or(0)).ok()?;
        for r in &results[..n] {
            match r.key {
                KEY_DISPLAY => return Some(Event::Close),
                KEY_INPUT => self.read_input(),
                k => self.events.push_back(Event::Wake(k)),
            }
        }
        self.events.pop_front()
    }
}
