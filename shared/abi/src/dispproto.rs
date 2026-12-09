//! The display protocol (M5, docs/plans/M5.md step 7): clients and the
//! `display` service, over the channel `devmgr`'s `open display` gives.
//!
//! Every request is one `channel_call`: an `op` (`u32`) and its arguments,
//! little-endian. Every reply starts with an `i32` status (0, or an
//! [`Error`](crate::Error) code) as in [`fsproto`](crate::fsproto).
//!
//! - [`op::OUTPUT`]: the output's size, scale and refresh rate.
//! - [`op::SURFACE`] `(width, height, flags)`: a new surface, not shown
//!   yet. Reply: its id (`u32`) and two handles: a memory object holding
//!   two buffers of `width × height` premultiplied BGRA pixels, one after
//!   the other, and an event.
//! - [`op::COMMIT`] `(id, buffer, count, rects…)`: buffer 0 or 1 now holds
//!   the surface's content; `rects` (`x, y, w, h` as `i32`, at most
//!   [`MAX_RECTS`]) say what changed. The display shows it at the next
//!   frame, then sets the event's `SIGNALED`: from then on the other
//!   buffer is free to draw into (clear the signal before waiting again).
//! - [`op::PLACE`] `(id, x, y, opacity, z)`: where and how it is shown.
//! - [`op::ANIMATE`] `(id, x0, y0, x1, y1, duration_ms, repeat)`: the
//!   display moves the surface itself, by the clock (DESIGN.md §8 rules
//!   1 and 3), from `(x0, y0)` to `(x1, y1)`; with `repeat` it goes back
//!   and forth until the next `PLACE` or `ANIMATE`.
//! - [`op::DESTROY`] `(id)`.
//! - [`op::STATS`] `(reset)`: the compositor's frame-time and present
//!   record ([`Stats`]) since the last reset; a non-zero `reset` starts a
//!   new record after this one is read.
//!
//! Window management (M6, docs/plans/M6.md step 4). One connection may be
//! the window manager: one whose client name (as `devmgr` passes it) is
//! `shell`, after it asks with [`op::WM`]. While one exists, other clients'
//! `PLACE` and `ANIMATE` are refused (`AccessDenied`): the window manager
//! places their surfaces.
//!
//! - [`op::WM`]: become the window manager. Reply: an event whose
//!   `SIGNALED` the display sets whenever a surface is made or goes
//!   (clear it before reading [`op::SURFACES`]).
//! - [`op::CLIENT`]: this connection's client id (`u64`), unique while
//!   the display runs, as [`SurfaceInfo::client`] gives it.
//! - [`op::SURFACES`]: window manager only: `count` (`u32`), then that
//!   many [`SurfaceInfo`].
//! - [`op::PLACE_ANY`] `(id, x, y, opacity, z)`: window manager only:
//!   `PLACE` for any surface.
//! - [`op::MOVE_ANY`] `(id, x, y, duration_ms, curve…)`: window manager
//!   only: moves a placed surface from where it is to `(x, y)` by the
//!   clock, along the cubic Bézier `curve` (`x1, y1, x2, y2` as `i32`
//!   thousandths, the motion tokens' form).
//!
//! Billing (M7, docs/plans/M7.md step 9; ARCHITECTURE.md §7.3):
//!
//! - [`op::CHARGE`], with one handle: a `Charge` on the client's account
//!   (`charge_create`). Requests are calls, so the kernel already bills
//!   their handling to the caller; with a charge, the display also bills
//!   the frames it composes for this client alone (commits and moves of
//!   its surfaces only) to it.
//!
//! Outputs (M12, docs/plans/M12.md). Every enabled output shows part of one
//! plane of physical pixels: outputs sit left to right in output order, at
//! [`OutputInfo::x`]; `PLACE` positions are in that plane. `OUTPUT` answers
//! the first enabled output.
//!
//! - [`op::OUTPUTS`]: `count` (`u32`), then that many [`OutputInfo`].
//! - [`op::MODES`] `(output)`: `count`, then that many [`Mode`] (largest
//!   first).
//! - [`op::CONFIGURE`] `(output, width, height, refresh_mhz, scale_milli)`:
//!   window manager only: a mode from `MODES` (0s keep the mode) and a
//!   scale from 1000 to 3000 in steps of 50 (0 keeps it). `display` then
//!   measures the re-layout: frames until every window-manager surface on
//!   the output has been committed again.
//! - [`op::STATS`] `(reset, output)`: as before, for one output (default
//!   the first), with a frame-time histogram.
//! - The window manager's event is also set when an output comes, goes or
//!   changes.
//!
//! Themes (M13, docs/plans/M13.md):
//!
//! - [`op::BACKGROUND`] `(colour)`: window manager only: what shows where
//!   no surface is, as opaque `0xFFRRGGBB` (the theme's `surface.sunken`).

/// Request codes.
pub mod op {
    pub const OUTPUT: u32 = 1;
    pub const SURFACE: u32 = 2;
    pub const COMMIT: u32 = 3;
    pub const PLACE: u32 = 4;
    pub const ANIMATE: u32 = 5;
    pub const DESTROY: u32 = 6;
    pub const STATS: u32 = 7;
    pub const WM: u32 = 8;
    pub const CLIENT: u32 = 9;
    pub const SURFACES: u32 = 10;
    pub const PLACE_ANY: u32 = 11;
    pub const MOVE_ANY: u32 = 12;
    pub const CHARGE: u32 = 13;
    pub const OUTPUTS: u32 = 14;
    pub const MODES: u32 = 15;
    pub const CONFIGURE: u32 = 16;
    pub const BACKGROUND: u32 = 17;
}

/// The client name of the one connection that may be the window manager.
pub const WM_CLIENT: &[u8] = b"shell";

/// One surface in [`op::SURFACES`]'s reply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceInfo {
    pub id: u32,
    /// The connection that made it ([`op::CLIENT`]).
    pub client: u64,
    pub width: u32,
    pub height: u32,
}

impl SurfaceInfo {
    pub const SIZE: usize = 20;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.id.to_le_bytes());
        out[4..12].copy_from_slice(&self.client.to_le_bytes());
        out[12..16].copy_from_slice(&self.width.to_le_bytes());
        out[16..20].copy_from_slice(&self.height.to_le_bytes());
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        Some(SurfaceInfo {
            id: r.u32()?,
            client: r.u64()?,
            width: r.u32()?,
            height: r.u32()?,
        })
    }
}

/// `SURFACE` flag: every pixel will have alpha 255.
pub const OPAQUE: u32 = 1;
/// Most damage rectangles in one `COMMIT`.
pub const MAX_RECTS: usize = 16;
/// Largest surface side, in pixels.
pub const MAX_SIDE: u32 = 8192;

/// The output (`op::OUTPUT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub width: u32,
    pub height: u32,
    /// Scale × 1000 (1.5 = 1500).
    pub scale_milli: u32,
    /// Refresh rate in millihertz.
    pub refresh_mhz: u32,
}

impl Output {
    pub const SIZE: usize = 16;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        for (i, v) in [self.width, self.height, self.scale_milli, self.refresh_mhz]
            .into_iter()
            .enumerate()
        {
            out[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        Some(Output {
            width: r.u32()?,
            height: r.u32()?,
            scale_milli: r.u32()?,
            refresh_mhz: r.u32()?,
        })
    }
}

/// The compositor's record (`op::STATS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Frames composed.
    pub frames: u64,
    /// Frames whose present completed after their vblank.
    pub missed: u64,
    /// Frame time (compose start to present complete), microseconds.
    pub p50_us: u32,
    pub p99_us: u32,
    pub max_us: u32,
    /// Mean damaged pixels per frame.
    pub damage_px: u32,
    /// Frames by frame time: up to 1, 2, 4, 8, 16.7 and 33.3 ms, then more.
    pub histogram: [u32; HISTOGRAM.len() + 1],
}

/// Upper bounds of [`Stats::histogram`]'s buckets, microseconds.
pub const HISTOGRAM: [u32; 6] = [1_000, 2_000, 4_000, 8_000, 16_667, 33_333];

impl Stats {
    pub const SIZE: usize = 32 + 4 * (HISTOGRAM.len() + 1);

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..8].copy_from_slice(&self.frames.to_le_bytes());
        out[8..16].copy_from_slice(&self.missed.to_le_bytes());
        out[16..20].copy_from_slice(&self.p50_us.to_le_bytes());
        out[20..24].copy_from_slice(&self.p99_us.to_le_bytes());
        out[24..28].copy_from_slice(&self.max_us.to_le_bytes());
        out[28..32].copy_from_slice(&self.damage_px.to_le_bytes());
        for (i, n) in self.histogram.iter().enumerate() {
            out[32 + 4 * i..36 + 4 * i].copy_from_slice(&n.to_le_bytes());
        }
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        Some(Stats {
            frames: r.u64()?,
            missed: r.u64()?,
            p50_us: r.u32()?,
            p99_us: r.u32()?,
            max_us: r.u32()?,
            damage_px: r.u32()?,
            histogram: {
                let mut h = [0; HISTOGRAM.len() + 1];
                for n in &mut h {
                    *n = r.u32()?;
                }
                h
            },
        })
    }
}

/// One output (`op::OUTPUTS`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutputInfo {
    /// Its number (the device's scanout).
    pub index: u32,
    /// Where it starts in the plane (physical pixels).
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_milli: u32,
    pub refresh_mhz: u32,
    /// How many modes `MODES` lists for it.
    pub modes: u32,
}

impl OutputInfo {
    pub const SIZE: usize = 32;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        let words = [
            self.index,
            self.x as u32,
            self.y as u32,
            self.width,
            self.height,
            self.scale_milli,
            self.refresh_mhz,
            self.modes,
        ];
        for (i, v) in words.into_iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        Some(OutputInfo {
            index: r.u32()?,
            x: r.i32()?,
            y: r.i32()?,
            width: r.u32()?,
            height: r.u32()?,
            scale_milli: r.u32()?,
            refresh_mhz: r.u32()?,
            modes: r.u32()?,
        })
    }

    /// Its scale as a factor.
    pub fn scale(&self) -> f32 {
        self.scale_milli as f32 / 1000.0
    }
}

/// A mode (`op::MODES`): size in pixels, refresh rate in millihertz.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

impl Mode {
    pub const SIZE: usize = 12;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        for (i, v) in [self.width, self.height, self.refresh_mhz]
            .into_iter()
            .enumerate()
        {
            out[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let mut r = Reader::new(b);
        Some(Mode {
            width: r.u32()?,
            height: r.u32()?,
            refresh_mhz: r.u32()?,
        })
    }
}

/// Most modes `MODES` lists for one output.
pub const MAX_MODES: usize = 32;
/// Most outputs.
pub const MAX_OUTPUTS: usize = 16;

/// Reads little-endian fields in order.
#[derive(Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes }
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.bytes.split_first_chunk::<N>()?;
        self.bytes = rest;
        Some(*head)
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    pub fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }

    pub fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
}

/// Writes little-endian fields in order into a fixed buffer.
#[derive(Debug)]
pub struct Writer<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Default for Writer<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Writer<N> {
    pub fn new() -> Self {
        Writer {
            buf: [0; N],
            len: 0,
        }
    }

    /// Appends `bytes` (dropped if they do not fit; callers size `N`).
    pub fn put(&mut self, bytes: &[u8]) -> &mut Self {
        if let Some(dst) = self.buf.get_mut(self.len..self.len + bytes.len()) {
            dst.copy_from_slice(bytes);
            self.len += bytes.len();
        }
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.put(&v.to_le_bytes())
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.put(&v.to_le_bytes())
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}
