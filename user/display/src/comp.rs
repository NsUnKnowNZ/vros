//! The compositor's state: surfaces, their animations, and the frame-time
//! record.

use alloc::vec::Vec;
use vros_rt::dispproto::{HISTOGRAM, Stats};
use vros_rt::sys::{Handle, Mapping};
use vros_ui::Rect;
use vros_ui::compose::Layer;

/// A client's surface.
pub struct Surface {
    pub id: u32,
    /// The connection that made it, and that connection's generation.
    pub owner: (usize, u64),
    pub width: i32,
    pub height: i32,
    pub opaque: bool,
    /// Both buffers, read-only here.
    pub buffers: Mapping,
    pub mo: Handle,
    pub event: Handle,
    /// The buffer being shown, once the first commit is.
    pub front: Option<usize>,
    /// A commit for the next frame: the buffer and the changed area
    /// (surface coordinates).
    pub pending: Option<(usize, Vec<Rect>)>,
    pub placed: bool,
    pub x: i32,
    pub y: i32,
    pub opacity: u8,
    pub z: i32,
    pub animation: Option<Animation>,
    /// When its last commit was taken into a frame.
    pub committed_ns: u64,
}

impl Surface {
    /// Shown on the output (placed, with content, not fully transparent).
    pub fn visible(&self) -> bool {
        self.placed && self.front.is_some() && self.opacity > 0
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }

    /// Its area on the output, if shown.
    pub fn shown(&self) -> Option<Rect> {
        self.visible().then(|| self.bounds())
    }

    pub fn layer(&self) -> Option<Layer<'_>> {
        let front = self.front?;
        let words = (self.width * self.height) as usize;
        let pixels = self
            .buffers
            .words()
            .get(front * words..(front + 1) * words)?;
        Some(Layer {
            pixels,
            width: self.width,
            height: self.height,
            stride: self.width as usize,
            x: self.x,
            y: self.y,
            opacity: self.opacity,
            opaque: self.opaque,
        })
    }
}

/// A move the display makes by the clock (DESIGN.md §8 rule 3: positions
/// come from the time, never from counting frames).
#[derive(Clone, Copy, Debug)]
pub struct Animation {
    pub from: (i32, i32),
    pub to: (i32, i32),
    pub start_ns: u64,
    pub duration_ns: u64,
    /// Back and forth until replaced.
    pub repeat: bool,
    /// Easing (cubic Bézier); linear if `None`.
    pub curve: Option<[f32; 4]>,
}

impl Animation {
    /// The position at `t`, and whether the animation has ended.
    pub fn at(&self, t: u64) -> ((i32, i32), bool) {
        let elapsed = t.saturating_sub(self.start_ns);
        if self.duration_ns == 0 || (!self.repeat && elapsed >= self.duration_ns) {
            return (self.to, true);
        }
        let leg = elapsed / self.duration_ns;
        let mut f = (elapsed % self.duration_ns) as f64 / self.duration_ns as f64;
        if self.repeat && leg % 2 == 1 {
            f = 1.0 - f;
        }
        if let Some(c) = self.curve {
            f = f64::from(vros_ui::motion::ease(c, f as f32));
        }
        let lerp = |a: i32, b: i32| a + libm::round(f64::from(b - a) * f) as i32;
        (
            (lerp(self.from.0, self.to.0), lerp(self.from.1, self.to.1)),
            false,
        )
    }
}

/// Frame times and presents since the last reset.
#[derive(Default)]
pub struct Record {
    /// Frame time of each frame, microseconds (at most `KEEP` kept).
    times_us: Vec<u32>,
    frames: u64,
    missed: u64,
    damage_px: u64,
    histogram: [u32; HISTOGRAM.len() + 1],
}

/// Frames whose times are kept: ten minutes at 60 Hz.
const KEEP: usize = 36_000;

impl Record {
    pub fn add(&mut self, time_ns: u64, missed: bool, damage_px: u64) {
        if self.times_us.len() < KEEP {
            self.times_us
                .push((time_ns / 1000).min(u64::from(u32::MAX)) as u32);
        }
        let us = (time_ns / 1000).min(u64::from(u32::MAX)) as u32;
        let bucket = HISTOGRAM
            .iter()
            .position(|&b| us <= b)
            .unwrap_or(HISTOGRAM.len());
        self.histogram[bucket] = self.histogram[bucket].saturating_add(1);
        self.frames += 1;
        self.missed += u64::from(missed);
        self.damage_px += damage_px;
    }

    pub fn stats(&self) -> Stats {
        let mut t = self.times_us.clone();
        t.sort_unstable();
        let pct = |p: usize| {
            if t.is_empty() {
                0
            } else {
                t[((t.len() * p).div_ceil(100))
                    .saturating_sub(1)
                    .min(t.len() - 1)]
            }
        };
        Stats {
            frames: self.frames,
            missed: self.missed,
            p50_us: pct(50),
            p99_us: pct(99),
            max_us: t.last().copied().unwrap_or(0),
            damage_px: self.damage_px.checked_div(self.frames).unwrap_or(0) as u32,
            histogram: self.histogram,
        }
    }
}
