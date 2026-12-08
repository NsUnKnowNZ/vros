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

/// Request codes.
pub mod op {
    pub const OUTPUT: u32 = 1;
    pub const SURFACE: u32 = 2;
    pub const COMMIT: u32 = 3;
    pub const PLACE: u32 = 4;
    pub const ANIMATE: u32 = 5;
    pub const DESTROY: u32 = 6;
    pub const STATS: u32 = 7;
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
}

impl Stats {
    pub const SIZE: usize = 32;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..8].copy_from_slice(&self.frames.to_le_bytes());
        out[8..16].copy_from_slice(&self.missed.to_le_bytes());
        out[16..20].copy_from_slice(&self.p50_us.to_le_bytes());
        out[20..24].copy_from_slice(&self.p99_us.to_le_bytes());
        out[24..28].copy_from_slice(&self.max_us.to_le_bytes());
        out[28..32].copy_from_slice(&self.damage_px.to_le_bytes());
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
        })
    }
}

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
