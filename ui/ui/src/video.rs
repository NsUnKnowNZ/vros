//! A decoded video frame drawn into a box of pixels: scaled to the box and
//! converted from the decoder's luma and chroma planes to the screen's
//! colours in one go (docs/plans/graphics.md, stage G2).
//!
//! The frame is what video decoders produce for ordinary video: 8-bit
//! planes with the two chroma planes at half the width and half the height
//! (4:2:0), chroma samples sitting at the left of each pair of columns and
//! between each pair of rows. The result is opaque `0xFFRRGGBB` words, the
//! memory layout of every VROS surface.
//!
//! [`draw`] makes any band of the box's rows, so a caller with several
//! threads gives each its own rows of the destination; every split gives
//! the same pixels.
//!
//! Scaling is bilinear, per axis; an axis that shrinks to less than half
//! averages all the samples a destination pixel covers instead, which is
//! what keeps a 1080p frame in a small box from shimmering.
//!
//! Arithmetic is integer and fixed: [`convert`] defines the colour of one
//! sample triple, and the eight-at-a-time row loop gives exactly its
//! result (the tests hold it to that).

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;
use core::simd::prelude::*;
use core::simd::{i16x8, i32x8, u8x8, u16x8, u32x8};

/// Which standard's weights turn luma and chroma into red, green and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matrix {
    /// Standard definition (ITU-R BT.601).
    Bt601,
    /// High definition (ITU-R BT.709).
    Bt709,
    /// Ultra high definition (ITU-R BT.2020, non-constant luminance). Only
    /// the weights are applied; its wider colour range is not mapped.
    Bt2020,
}

impl Matrix {
    /// The matrix to assume when a stream does not say: BT.709 from 720
    /// rows up, BT.601 below, as players do.
    pub fn for_height(height: u32) -> Self {
        if height >= 720 {
            Matrix::Bt709
        } else {
            Matrix::Bt601
        }
    }
}

/// A decoded frame, borrowed: three planes of 8-bit samples.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    /// Luma, `y_stride` samples a row, at least `height` rows.
    pub y: &'a [u8],
    /// Chroma, `uv_stride` samples a row, at least `(height + 1) / 2` rows
    /// of `(width + 1) / 2` samples.
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub y_stride: usize,
    pub uv_stride: usize,
    /// The visible size, in luma samples.
    pub width: u32,
    pub height: u32,
    pub matrix: Matrix,
    /// Luma and chroma use all of 0-255 (otherwise 16-235 and 16-240).
    pub full_range: bool,
}

/// The weights of one matrix and range, in the fixed point [`convert`] uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Weights {
    /// Subtracted from luma first (16 or 0).
    y_floor: u8,
    /// Luma gain × 2^14.
    y: u16,
    /// Chroma weights × 2^13: V into red, U and V out of green, U into blue.
    rv: i16,
    gu: i16,
    gv: i16,
    bu: i16,
}

impl Weights {
    fn of(matrix: Matrix, full_range: bool) -> Self {
        // The standards' weights, rounded to the fixed point above:
        // for red `2 (1 - Kr)`, for blue `2 (1 - Kb)`, for green what
        // follows from those; limited range stretches luma by 255/219 and
        // chroma by 255/224.
        let (y_floor, y, [rv, gu, gv, bu]) = match (matrix, full_range) {
            (Matrix::Bt601, false) => (16, 19077, [13075, 3209, 6660, 16525]),
            (Matrix::Bt709, false) => (16, 19077, [14686, 1747, 4366, 17305]),
            (Matrix::Bt2020, false) => (16, 19077, [13752, 1535, 5328, 17545]),
            (Matrix::Bt601, true) => (0, 16384, [11485, 2819, 5850, 14516]),
            (Matrix::Bt709, true) => (0, 16384, [12901, 1535, 3835, 15201]),
            (Matrix::Bt2020, true) => (0, 16384, [12080, 1348, 4680, 15412]),
        };
        Weights {
            y_floor,
            y,
            rv,
            gu,
            gv,
            bu,
        }
    }
}

/// The colour of one luma sample with its chroma, as `0xFFRRGGBB`.
///
/// Fixed point with six fraction bits: luma is scaled with a 16-bit
/// multiply that keeps the high half, each chroma term likewise (and
/// doubled, so its weight may pass 2), the sums saturate at 16 bits, and
/// the result is rounded and held to 0-255. Within one step of the exact
/// arithmetic everywhere.
pub fn convert(y: u8, u: u8, v: u8, matrix: Matrix, full_range: bool) -> u32 {
    let w = Weights::of(matrix, full_range);
    let high = |a: i32, b: i32| (a * b) >> 16;
    let y6 = high(i32::from(y.saturating_sub(w.y_floor)) << 8, i32::from(w.y)) as i16;
    let (d, e) = ((i32::from(u) - 128) << 8, (i32::from(v) - 128) << 8);
    let term = |c: i32, k: i16| (high(c, i32::from(k)) as i16) << 1;
    let channel = |x: i16| u32::from((x.saturating_add(32) >> 6).clamp(0, 255) as u16);
    let r = channel(y6.saturating_add(term(e, w.rv)));
    let g = channel(y6.saturating_sub(term(d, w.gu).saturating_add(term(e, w.gv))));
    let b = channel(y6.saturating_add(term(d, w.bu)));
    0xFF00_0000 | r << 16 | g << 8 | b
}

/// Samples per step of the row loops.
const LANES: usize = 8;

/// [`convert`] for a row: `dst[i]` from `y[i]`, `u[i]`, `v[i]`.
fn convert_row(dst: &mut [u32], y: &[u8], u: &[u8], v: &[u8], w: Weights) {
    let n = dst.len().min(y.len()).min(u.len()).min(v.len());
    // The high half of a 16-bit product, as the CPU's own instruction for
    // it gives (the compiler recognises the widening multiply).
    let high_u =
        |a: u16x8, b: u16x8| -> i16x8 { ((a.cast::<u32>() * b.cast::<u32>()) >> 16).cast::<i16>() };
    let high_i = |a: i16x8, b: i16x8| -> i16x8 {
        ((a.cast::<i32>() * b.cast::<i32>()) >> i32x8::splat(16)).cast::<i16>()
    };
    let step = |y: &[u8; LANES], u: &[u8; LANES], v: &[u8; LANES]| -> [u32; LANES] {
        let y = u8x8::from_array(*y).saturating_sub(u8x8::splat(w.y_floor));
        let y6 = high_u(y.cast::<u16>() << 8, u16x8::splat(w.y));
        let centred =
            |c: &[u8; LANES]| (u8x8::from_array(*c).cast::<i16>() - i16x8::splat(128)) << 8;
        let (d, e) = (centred(u), centred(v));
        let term = |c: i16x8, k: i16| high_i(c, i16x8::splat(k)) << 1;
        let channel = |x: i16x8| -> u32x8 {
            (x.saturating_add(i16x8::splat(32)) >> 6)
                .simd_clamp(i16x8::splat(0), i16x8::splat(255))
                .cast::<u16>()
                .cast::<u32>()
        };
        let r = channel(y6.saturating_add(term(e, w.rv)));
        let g = channel(y6.saturating_sub(term(d, w.gu).saturating_add(term(e, w.gv))));
        let b = channel(y6.saturating_add(term(d, w.bu)));
        (u32x8::splat(0xFF00_0000) | r << 16 | g << 8 | b).to_array()
    };
    let (dst, dst_end) = dst[..n].as_chunks_mut::<LANES>();
    let (ys, y_end) = y[..n].as_chunks::<LANES>();
    let (us, u_end) = u[..n].as_chunks::<LANES>();
    let (vs, v_end) = v[..n].as_chunks::<LANES>();
    for (((d, y), u), v) in dst.iter_mut().zip(ys).zip(us).zip(vs) {
        *d = step(y, u, v);
    }
    if !dst_end.is_empty() {
        let pad = |s: &[u8]| {
            let mut a = [0u8; LANES];
            a[..s.len()].copy_from_slice(s);
            a
        };
        let out = step(&pad(y_end), &pad(u_end), &pad(v_end));
        dst_end.copy_from_slice(&out[..dst_end.len()]);
    }
}

/// How one axis of a plane maps onto the destination.
#[derive(Debug, Clone, Copy)]
enum Axis {
    /// Between two neighbouring samples: position of destination 0 and the
    /// step per destination sample, 16.16 fixed point; positions are held
    /// to `0..=last`.
    Between { start: i64, step: i64, last: i64 },
    /// The average of the samples each destination sample covers:
    /// `source` samples spread over `dest`.
    Average { source: u32, dest: u32 },
}

impl Axis {
    /// `source` luma samples over `dest` destination samples. `chroma`:
    /// this plane has half the samples; `centred`: its samples sit between
    /// pairs of luma samples (the vertical case), not on the first of each
    /// pair.
    fn new(source: u32, dest: u32, chroma: bool, centred: bool) -> Self {
        let plane = if chroma { source.div_ceil(2) } else { source };
        if u64::from(dest) * 2 < u64::from(source) {
            return Axis::Average {
                source: plane,
                dest,
            };
        }
        // Destination sample `i` shows luma position
        // `(i + 0.5) × source / dest - 0.5`.
        let step = (i64::from(source) << 16) / i64::from(dest);
        let start = step / 2 - 0x8000;
        let (start, step) = if chroma {
            // A chroma sample `c` sits at luma `2c` (or `2c + 0.5`).
            let shift = if centred { 0x8000 } else { 0 };
            ((start - shift) / 2, step / 2)
        } else {
            (start, step)
        };
        Axis::Between {
            start,
            step,
            last: i64::from(plane - 1) << 16,
        }
    }

    /// For destination sample `i`: the first source sample, the one after
    /// (the same at the edge), and the second's weight out of 256.
    fn between(start: i64, step: i64, last: i64, i: u32) -> (usize, usize, u32) {
        let at = (start + step * i64::from(i)).clamp(0, last);
        let first = (at >> 16) as usize;
        let second = ((at + 0xFFFF).min(last + 0xFFFF) >> 16).min(last >> 16) as usize;
        (first, second.max(first), ((at >> 8) & 0xFF) as u32)
    }

    /// For destination sample `i` of an averaged axis: the source samples
    /// it covers (at least one).
    fn covered(source: u32, dest: u32, i: u32) -> Range<usize> {
        let at = |i: u32| (u64::from(i) * u64::from(source) / u64::from(dest)) as usize;
        let (a, b) = (at(i), at(i + 1));
        a..b.max(a + 1).min(source as usize).max(a + 1)
    }
}

/// One plane of the frame with its two axes, giving its rows resampled to
/// the destination's width.
struct Plane<'a> {
    samples: &'a [u8],
    stride: usize,
    width: usize,
    across: Axis,
    down: Axis,
    /// Source rows resampled across, kept while the band moves down:
    /// (source row, samples).
    kept: [(usize, Vec<u8>); 2],
    /// Sums for an averaged vertical axis.
    sums: Vec<u16>,
}

impl<'a> Plane<'a> {
    fn new(
        samples: &'a [u8],
        stride: usize,
        width: usize,
        across: Axis,
        down: Axis,
        dest_w: usize,
    ) -> Self {
        Plane {
            samples,
            stride,
            width,
            across,
            down,
            kept: [(usize::MAX, vec![0; dest_w]), (usize::MAX, vec![0; dest_w])],
            sums: Vec::new(),
        }
    }

    /// Source row `row`, or an empty row if the plane is shorter than its
    /// frame says (a faulty caller; nothing is read out of bounds).
    fn source(&self, row: usize) -> &'a [u8] {
        row.checked_mul(self.stride)
            .and_then(|at| self.samples.get(at..at + self.width))
            .unwrap_or(&[])
    }

    /// Source row `row` resampled to the destination's width, into `out`.
    fn across(&self, row: usize, out: &mut [u8]) {
        let src = self.source(row);
        if src.is_empty() {
            out.fill(0);
            return;
        }
        match self.across {
            Axis::Between { start, step, last } => {
                if step == 0x1_0000 && start == 0 && src.len() >= out.len() {
                    out.copy_from_slice(&src[..out.len()]);
                    return;
                }
                for (i, o) in out.iter_mut().enumerate() {
                    let (a, b, f) = Axis::between(start, step, last, i as u32);
                    let (a, b) = (u32::from(src[a]), u32::from(src[b]));
                    *o = ((a * (256 - f) + b * f + 128) >> 8) as u8;
                }
            }
            Axis::Average { source, dest } => {
                for (i, o) in out.iter_mut().enumerate() {
                    let span = &src[Axis::covered(source, dest, i as u32)];
                    let sum: u32 = span.iter().map(|&s| u32::from(s)).sum();
                    *o = ((sum + span.len() as u32 / 2) / span.len() as u32) as u8;
                }
            }
        }
    }

    /// Destination row `row` of this plane, into `out`.
    fn row(&mut self, row: u32, out: &mut [u8]) {
        match self.down {
            Axis::Between { start, step, last } => {
                let (a, b, f) = Axis::between(start, step, last, row);
                // Keep the two source rows in play; one usually carries
                // over from the destination row above.
                for want in [a, b] {
                    if !self.kept.iter().any(|(r, _)| *r == want) {
                        let slot = usize::from(self.kept[0].0 == a || self.kept[0].0 == b);
                        let mut samples = core::mem::take(&mut self.kept[slot].1);
                        self.across(want, &mut samples);
                        self.kept[slot] = (want, samples);
                    }
                }
                let of = |r: usize| self.kept.iter().find(|(k, _)| *k == r).map(|(_, s)| &s[..]);
                let (Some(top), Some(bottom)) = (of(a), of(b)) else {
                    return;
                };
                if f == 0 || a == b {
                    out.copy_from_slice(&top[..out.len()]);
                } else {
                    blend_rows(out, top, bottom, f as u16);
                }
            }
            Axis::Average { source, dest } => {
                let span = Axis::covered(source, dest, row);
                // At most 256 rows fit the 16-bit sums; a frame shrunk
                // further than that takes every `skip`th row.
                let skip = span.len().div_ceil(256);
                self.sums.clear();
                self.sums.resize(out.len(), 0);
                let mut rows = 0u16;
                let mut across = core::mem::take(&mut self.kept[0].1);
                self.kept[0].0 = usize::MAX;
                for r in span.step_by(skip) {
                    self.across(r, &mut across);
                    for (sum, &s) in self.sums.iter_mut().zip(&across) {
                        *sum += u16::from(s);
                    }
                    rows += 1;
                }
                self.kept[0].1 = across;
                for (o, &sum) in out.iter_mut().zip(&self.sums) {
                    *o = ((u32::from(sum) + u32::from(rows) / 2) / u32::from(rows)) as u8;
                }
            }
        }
    }
}

/// `out = top × (256 - f) + bottom × f`, over 256, rounded.
fn blend_rows(out: &mut [u8], top: &[u8], bottom: &[u8], f: u16) {
    let n = out.len().min(top.len()).min(bottom.len());
    let (f, g) = (u16x8::splat(f), u16x8::splat(256 - f));
    let step = |a: &[u8; LANES], b: &[u8; LANES]| -> [u8; LANES] {
        let (a, b) = (
            u8x8::from_array(*a).cast::<u16>(),
            u8x8::from_array(*b).cast::<u16>(),
        );
        ((a * g + b * f + u16x8::splat(128)) >> 8)
            .cast::<u8>()
            .to_array()
    };
    let (out, out_end) = out[..n].as_chunks_mut::<LANES>();
    let (tops, top_end) = top[..n].as_chunks::<LANES>();
    let (bottoms, bottom_end) = bottom[..n].as_chunks::<LANES>();
    for ((o, a), b) in out.iter_mut().zip(tops).zip(bottoms) {
        *o = step(a, b);
    }
    if !out_end.is_empty() {
        let pad = |s: &[u8]| {
            let mut a = [0u8; LANES];
            a[..s.len()].copy_from_slice(s);
            a
        };
        out_end.copy_from_slice(&step(&pad(top_end), &pad(bottom_end))[..out_end.len()]);
    }
}

/// Draws rows `band` of `frame` scaled to a box of `width × height` pixels.
///
/// `dst` holds the band's rows only, `stride` pixels from one row to the
/// next: its first pixel is the box's column 0 of row `band.start`. Rows or
/// pixels `dst` is too short for are left out; a frame or a box with no
/// size draws nothing.
pub fn draw(
    frame: &Frame<'_>,
    width: u32,
    height: u32,
    band: Range<u32>,
    dst: &mut [u32],
    stride: usize,
) {
    if frame.width == 0 || frame.height == 0 || width == 0 || height == 0 || stride < width as usize
    {
        return;
    }
    let weights = Weights::of(frame.matrix, frame.full_range);
    let w = width as usize;
    let chroma_w = frame.width.div_ceil(2) as usize;
    let plane = |samples, stride, plane_w, chroma: bool| {
        Plane::new(
            samples,
            stride,
            plane_w,
            Axis::new(frame.width, width, chroma, false),
            Axis::new(frame.height, height, chroma, true),
            w,
        )
    };
    let mut y = plane(frame.y, frame.y_stride, frame.width as usize, false);
    let mut u = plane(frame.u, frame.uv_stride, chroma_w, true);
    let mut v = plane(frame.v, frame.uv_stride, chroma_w, true);
    let mut rows = [vec![0u8; w], vec![0u8; w], vec![0u8; w]];
    for (row, out) in (band.start..band.end.min(height)).zip(dst.chunks_mut(stride)) {
        let Some(out) = out.get_mut(..w) else {
            return;
        };
        let [ys, us, vs] = &mut rows;
        y.row(row, ys);
        u.row(row, us);
        v.row(row, vs);
        convert_row(out, ys, us, vs, weights);
    }
}
