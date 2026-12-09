//! QOI images (the "Quite OK Image" format, qoiformat.org), as themes store
//! wallpapers (DESIGN.md §10.1, docs/plans/M13.md).
//!
//! - [`Decoder`] streams pixels, so a 5120 × 2880 wallpaper is never held
//!   decoded: [`cover`] scales it to an output row by row.
//! - [`encode`] is for the host tools and `vros theme install`, which turn
//!   PNG and JPEG wallpapers into QOI once.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

const MAGIC: &[u8; 4] = b"qoif";
const HEADER: usize = 14;
const END: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
/// The largest image accepted: 400 million pixels, as the reference
/// decoder (and more than any wallpaper needs).
const PIXELS_MAX: u64 = 400_000_000;

const OP_INDEX: u8 = 0x00;
const OP_DIFF: u8 = 0x40;
const OP_LUMA: u8 = 0x80;
const OP_RUN: u8 = 0xc0;
const OP_RGB: u8 = 0xfe;
const OP_RGBA: u8 = 0xff;
const MASK: u8 = 0xc0;

/// An image's size and how it was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    /// 3 (RGB) or 4 (RGBA).
    pub channels: u8,
    /// 0 sRGB with linear alpha, 1 all channels linear.
    pub colorspace: u8,
}

impl Header {
    /// The header of `data`, if it is a QOI image of an accepted size.
    pub fn read(data: &[u8]) -> Option<Self> {
        if data.len() < HEADER + END.len() || &data[..4] != MAGIC {
            return None;
        }
        let be = |i: usize| u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        let h = Header {
            width: be(4),
            height: be(8),
            channels: data[12],
            colorspace: data[13],
        };
        let pixels = u64::from(h.width) * u64::from(h.height);
        (h.width > 0
            && h.height > 0
            && pixels <= PIXELS_MAX
            && matches!(h.channels, 3 | 4)
            && h.colorspace <= 1)
            .then_some(h)
    }
}

fn hash([r, g, b, a]: [u8; 4]) -> usize {
    (usize::from(r) * 3 + usize::from(g) * 5 + usize::from(b) * 7 + usize::from(a) * 11) % 64
}

/// Pixels of a QOI image in order, left to right and top to bottom.
pub struct Decoder<'a> {
    data: &'a [u8],
    at: usize,
    px: [u8; 4],
    index: [[u8; 4]; 64],
    run: u8,
    header: Header,
}

impl<'a> Decoder<'a> {
    /// A decoder for `data`, or `None` if it is not a QOI image.
    pub fn new(data: &'a [u8]) -> Option<Self> {
        let header = Header::read(data)?;
        Some(Decoder {
            data: &data[..data.len() - END.len()],
            at: HEADER,
            px: [0, 0, 0, 255],
            index: [[0; 4]; 64],
            run: 0,
            header,
        })
    }

    pub fn header(&self) -> Header {
        self.header
    }

    /// The next pixel as RGBA. A truncated image repeats its last pixel,
    /// as the reference decoder does.
    #[inline]
    pub fn next_rgba(&mut self) -> [u8; 4] {
        if self.run > 0 {
            self.run -= 1;
            return self.px;
        }
        let rest = self.data.get(self.at..).unwrap_or(&[]);
        let (px, used) = match *rest {
            [OP_RGB, r, g, b, ..] => ([r, g, b, self.px[3]], 4),
            [OP_RGBA, r, g, b, a, ..] => ([r, g, b, a], 5),
            [OP_RGB | OP_RGBA, ..] | [] => {
                // Truncated: stop here.
                self.at = self.data.len();
                return self.px;
            }
            [b1, ..] if b1 & MASK == OP_INDEX => (self.index[usize::from(b1)], 1),
            [b1, ..] if b1 & MASK == OP_DIFF => {
                let p = self.px;
                (
                    [
                        p[0].wrapping_add((b1 >> 4) & 3).wrapping_sub(2),
                        p[1].wrapping_add((b1 >> 2) & 3).wrapping_sub(2),
                        p[2].wrapping_add(b1 & 3).wrapping_sub(2),
                        p[3],
                    ],
                    1,
                )
            }
            [b1, b2, ..] if b1 & MASK == OP_LUMA => {
                let p = self.px;
                let dg = (b1 & 0x3f).wrapping_sub(32);
                (
                    [
                        p[0].wrapping_add(dg.wrapping_sub(8).wrapping_add(b2 >> 4)),
                        p[1].wrapping_add(dg),
                        p[2].wrapping_add(dg.wrapping_sub(8).wrapping_add(b2 & 0x0f)),
                        p[3],
                    ],
                    2,
                )
            }
            [b1, ..] if b1 & MASK == OP_RUN => {
                // A run repeats the pixel before (this call returns the
                // first of it).
                self.run = b1 & 0x3f;
                (self.px, 1)
            }
            _ => {
                self.at = self.data.len();
                return self.px;
            }
        };
        self.at += used;
        self.px = px;
        self.index[hash(px)] = px;
        px
    }

    /// Fills `row` with the next pixels as opaque `0xFFRRGGBB` (alpha is
    /// ignored: wallpapers are opaque).
    pub fn next_row(&mut self, row: &mut [u32]) {
        for p in row {
            let [r, g, b, _] = self.next_rgba();
            *p = 0xff00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b);
        }
    }
}

/// `pixels` (RGBA or RGB bytes, `channels` per pixel, row by row) as a QOI
/// image in sRGB. `None` if the sizes don't match.
pub fn encode(width: u32, height: u32, channels: u8, pixels: &[u8]) -> Option<Vec<u8>> {
    let n = channels as usize;
    let count = u64::from(width) * u64::from(height);
    if !matches!(channels, 3 | 4)
        || width == 0
        || height == 0
        || count > PIXELS_MAX
        || pixels.len() as u64 != count * n as u64
    {
        return None;
    }
    let mut out = Vec::with_capacity(HEADER + pixels.len() / 2 + END.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.push(channels);
    out.push(0);
    let mut index = [[0u8; 4]; 64];
    let mut prev = [0, 0, 0, 255u8];
    let mut run = 0u8;
    let last = pixels.len() / n - 1;
    for (i, c) in pixels.chunks_exact(n).enumerate() {
        let px = [c[0], c[1], c[2], if n == 4 { c[3] } else { prev[3] }];
        if px == prev {
            run += 1;
            if run == 62 || i == last {
                out.push(OP_RUN | (run - 1));
                run = 0;
            }
            continue;
        }
        if run > 0 {
            out.push(OP_RUN | (run - 1));
            run = 0;
        }
        let h = hash(px);
        if index[h] == px {
            out.push(OP_INDEX | h as u8);
        } else {
            index[h] = px;
            if px[3] == prev[3] {
                let dr = px[0].wrapping_sub(prev[0]) as i8;
                let dg = px[1].wrapping_sub(prev[1]) as i8;
                let db = px[2].wrapping_sub(prev[2]) as i8;
                let dr_dg = dr.wrapping_sub(dg);
                let db_dg = db.wrapping_sub(dg);
                let small = |d: i8| (-2..=1).contains(&d);
                if small(dr) && small(dg) && small(db) {
                    out.push(
                        OP_DIFF | ((dr + 2) as u8) << 4 | ((dg + 2) as u8) << 2 | (db + 2) as u8,
                    );
                } else if (-8..=7).contains(&dr_dg)
                    && (-32..=31).contains(&dg)
                    && (-8..=7).contains(&db_dg)
                {
                    out.push(OP_LUMA | (dg + 32) as u8);
                    out.push(((dr_dg + 8) as u8) << 4 | (db_dg + 8) as u8);
                } else {
                    out.extend_from_slice(&[OP_RGB, px[0], px[1], px[2]]);
                }
            } else {
                out.extend_from_slice(&[OP_RGBA, px[0], px[1], px[2], px[3]]);
            }
        }
        prev = px;
    }
    out.extend_from_slice(&END);
    Some(out)
}

/// sRGB byte to linear light, 0-65535.
fn linear_table() -> [u16; 256] {
    let mut t = [0u16; 256];
    for (i, v) in t.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        let l = if c <= 0.04045 {
            c / 12.92
        } else {
            libm::powf((c + 0.055) / 1.055, 2.4)
        };
        *v = (l * 65535.0 + 0.5) as u16;
    }
    t
}

/// Linear light (0-65535) back to the nearest sRGB byte.
fn encode_linear(table: &[u16; 256], l: u32) -> u8 {
    // The first entry at or above `l`, then whichever neighbour is nearer.
    let i = table.partition_point(|&v| u32::from(v) < l);
    if i == 0 {
        return 0;
    }
    if i == 256 {
        return 255;
    }
    let (lo, hi) = (u32::from(table[i - 1]), u32::from(table[i]));
    if l - lo < hi - l {
        (i - 1) as u8
    } else {
        i as u8
    }
}

/// Where an image goes on an output: scaled to cover `width × height`,
/// keeping `focus` (fractions of the image, `[0.5, 0.5]` the centre) as
/// near the middle as the edges allow, and darkened by `dim` (0-1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cover {
    pub width: u32,
    pub height: u32,
    pub focus: [f32; 2],
    pub dim: f32,
}

/// The source range `[start, end)` each output column or row averages,
/// for an output of `out` pixels over `size` source pixels.
fn spans(size: u32, out: u32, k: f64, focus: f32) -> Vec<(u32, u32)> {
    let crop = f64::from(out) / k;
    let max = (f64::from(size) - crop).max(0.0);
    let origin = (f64::from(focus.clamp(0.0, 1.0)) * f64::from(size) - crop / 2.0).clamp(0.0, max);
    (0..out)
        .map(|i| {
            let a = libm::floor(origin + f64::from(i) / k) as u32;
            let b = libm::floor(origin + f64::from(i + 1) / k) as u32;
            let a = a.min(size - 1);
            (a, b.clamp(a + 1, size))
        })
        .collect()
}

/// Scales an image to cover an output (see [`Cover`]), one output row
/// at a time, averaging in linear light. Holds one source row and one
/// output row, never the whole image, so a caller can spread the work
/// over many short steps.
pub struct Scaler<'a> {
    decoder: Decoder<'a>,
    xs: Vec<(u32, u32)>,
    ys: Vec<(u32, u32)>,
    table: [u16; 256],
    /// `1 - dim`, in 1/65536ths.
    keep: u64,
    src: Vec<u32>,
    /// The source row `src` holds (none yet).
    have: Option<u32>,
    sums: Vec<[u64; 3]>,
    out: Vec<u32>,
    /// The next output row.
    y: u32,
}

impl<'a> Scaler<'a> {
    pub fn new(decoder: Decoder<'a>, c: Cover) -> Self {
        let h = decoder.header();
        let k = (f64::from(c.width) / f64::from(h.width))
            .max(f64::from(c.height) / f64::from(h.height));
        Scaler {
            xs: spans(h.width, c.width, k, c.focus[0]),
            ys: spans(h.height, c.height, k, c.focus[1]),
            table: linear_table(),
            keep: ((1.0 - c.dim.clamp(0.0, 1.0)) * 65536.0) as u64,
            src: vec![0; h.width as usize],
            have: None,
            sums: vec![[0; 3]; c.width as usize],
            out: vec![0; c.width as usize],
            y: 0,
            decoder,
        }
    }

    /// The next output row, top to bottom, as opaque `0xFFRRGGBB` pixels,
    /// with its number; `None` after the last.
    pub fn next_row(&mut self) -> Option<(u32, &[u32])> {
        let &(y0, y1) = self.ys.get(self.y as usize)?;
        self.sums.fill([0; 3]);
        for sy in y0..y1 {
            while self.have.is_none_or(|r| r < sy) {
                self.decoder.next_row(&mut self.src);
                self.have = Some(self.have.map_or(0, |r| r + 1));
            }
            let t = &self.table;
            for (s, &(x0, x1)) in self.sums.iter_mut().zip(&self.xs) {
                for &p in &self.src[x0 as usize..x1 as usize] {
                    s[0] += u64::from(t[(p >> 16 & 0xff) as usize]);
                    s[1] += u64::from(t[(p >> 8 & 0xff) as usize]);
                    s[2] += u64::from(t[(p & 0xff) as usize]);
                }
            }
        }
        for ((o, s), &(x0, x1)) in self.out.iter_mut().zip(&self.sums).zip(&self.xs) {
            let n = u64::from(x1 - x0) * u64::from(y1 - y0);
            let ch = |v: u64| encode_linear(&self.table, ((v * self.keep / n) >> 16) as u32);
            *o = 0xff00_0000
                | u32::from(ch(s[0])) << 16
                | u32::from(ch(s[1])) << 8
                | u32::from(ch(s[2]));
        }
        let y = self.y;
        self.y += 1;
        Some((y, &self.out))
    }
}

/// Scales the image `decoder` reads to cover the output (see [`Cover`])
/// and hands each output row, top to bottom, to `row`.
pub fn cover(decoder: Decoder<'_>, c: Cover, mut row: impl FnMut(u32, &[u32])) {
    if c.width == 0 || c.height == 0 {
        return;
    }
    let mut s = Scaler::new(decoder, c);
    while let Some((y, r)) = s.next_row() {
        row(y, r);
    }
}
