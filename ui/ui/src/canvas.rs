//! Drawing into a pixel buffer: 32-bit premultiplied BGRA (`0xAARRGGBB` in
//! a little-endian `u32`, which is the byte order virtio-gpu's
//! `B8G8R8A8_UNORM` and softbuffer's window buffers use).
//!
//! Blending is premultiplied source-over on sRGB values with integer
//! arithmetic, as compositors usually do. Every drawing call is clipped to
//! the canvas and to its clip rectangle.

use crate::{Rect, rows};
use vros_text::{Font, Line, Rasterizer, Style, split_x};

/// A colour ready to draw: premultiplied `0xAARRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paint(pub u32);

impl Paint {
    /// From a token colour.
    pub fn from(color: &vros_tokens::Color) -> Self {
        let [r, g, b, a] = color.srgb8();
        Paint::rgba(r, g, b, a)
    }

    /// From straight (not premultiplied) sRGB values.
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        let p = |c: u8| mul(c, a);
        Paint(u32::from(a) << 24 | u32::from(p(r)) << 16 | u32::from(p(g)) << 8 | u32::from(p(b)))
    }

    /// Opacity, 0-255.
    pub fn alpha(self) -> u8 {
        (self.0 >> 24) as u8
    }

    /// This paint with its coverage scaled by `k` (0-255).
    pub fn scaled(self, k: u8) -> Self {
        Paint(scale(self.0, k))
    }
}

/// `a × b / 255`, rounded.
pub fn mul(a: u8, b: u8) -> u8 {
    let t = u32::from(a) * u32::from(b) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

/// Every channel of a premultiplied pixel scaled by `k / 255`.
pub fn scale(p: u32, k: u8) -> u32 {
    if k == 255 {
        return p;
    }
    if k == 0 {
        return 0;
    }
    let k = u32::from(k);
    // Two channels at a time (the usual 0x00FF00FF trick).
    let rb = (p & 0x00FF_00FF) * k + 0x0080_0080;
    let ag = ((p >> 8) & 0x00FF_00FF) * k + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    rb | ag
}

/// Premultiplied source-over: `src + dst × (1 - src.alpha)`. (A pixel that
/// is not premultiplied, which only a faulty client hands over, wraps
/// around rather than stopping the program.)
pub fn over(src: u32, dst: u32) -> u32 {
    let a = (src >> 24) as u8;
    match a {
        255 => src,
        0 => dst,
        _ => src.wrapping_add(scale(dst, 255 - a)),
    }
}

/// A view of a pixel buffer to draw into.
pub struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: i32,
    height: i32,
    /// Pixels from one row to the next.
    stride: usize,
    clip: Rect,
}

impl core::fmt::Debug for Canvas<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "Canvas({}×{}, clip {:?})",
            self.width, self.height, self.clip
        )
    }
}

impl<'a> Canvas<'a> {
    /// A canvas over `pixels`, `stride` pixels per row. `None` if the buffer
    /// is too small.
    pub fn new(pixels: &'a mut [u32], width: u32, height: u32, stride: usize) -> Option<Self> {
        let needed = if height == 0 {
            0
        } else {
            stride * (height as usize - 1) + width as usize
        };
        if stride < width as usize || pixels.len() < needed {
            return None;
        }
        let (width, height) = (width as i32, height as i32);
        Some(Canvas {
            pixels,
            width,
            height,
            stride,
            clip: Rect::new(0, 0, width, height),
        })
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// Limits drawing to `clip` (within the canvas) until the next call.
    pub fn set_clip(&mut self, clip: Rect) {
        self.clip = clip.intersect(&Rect::new(0, 0, self.width, self.height));
    }

    /// The pixel at `(x, y)`, for tests and screenshots.
    pub fn pixel(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return None;
        }
        Some(self.pixels[y as usize * self.stride + x as usize])
    }

    /// One row's pixels from `x0` to `x1` (already clipped).
    fn row(&mut self, y: i32, x0: i32, x1: i32) -> &mut [u32] {
        let start = y as usize * self.stride;
        &mut self.pixels[start + x0 as usize..start + x1 as usize]
    }

    /// Makes `rect` fully transparent (replacing what was there).
    pub fn clear(&mut self, rect: Rect) {
        let r = rect.intersect(&self.clip);
        if r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            self.row(y, r.x, r.right()).fill(0);
        }
    }

    /// Fills `rect` with `paint` (blended unless opaque).
    pub fn fill(&mut self, rect: Rect, paint: Paint) {
        let r = rect.intersect(&self.clip);
        if r.is_empty() || paint.0 == 0 {
            return;
        }
        for y in r.y..r.bottom() {
            let row = self.row(y, r.x, r.right());
            if paint.alpha() == 255 {
                row.fill(paint.0);
            } else {
                rows::tint(row, paint.0);
            }
        }
    }

    /// Blends `paint` into one pixel with coverage `k`.
    fn blend_at(&mut self, x: i32, y: i32, paint: Paint, k: u8) {
        if k == 0 || !self.clip.contains(x, y) {
            return;
        }
        let i = y as usize * self.stride + x as usize;
        self.pixels[i] = over(paint.scaled(k).0, self.pixels[i]);
    }

    /// Fills a rectangle with rounded corners (radius in physical pixels),
    /// with antialiased corner edges.
    pub fn fill_rounded(&mut self, rect: Rect, radius: i32, paint: Paint) {
        let radius = radius.clamp(0, rect.w.min(rect.h) / 2);
        if radius == 0 {
            self.fill(rect, paint);
            return;
        }
        // The middle band and the two side bands between the corners.
        self.fill(
            Rect::new(rect.x, rect.y + radius, rect.w, rect.h - 2 * radius),
            paint,
        );
        for (y, h) in [(rect.y, radius), (rect.bottom() - radius, radius)] {
            self.fill(Rect::new(rect.x + radius, y, rect.w - 2 * radius, h), paint);
        }
        // Corners: coverage from the distance of each pixel centre to the
        // corner circle's centre (a one-pixel ramp across the edge).
        let r = radius as f32;
        for cy in 0..radius {
            for cx in 0..radius {
                let dx = r - (cx as f32 + 0.5);
                let dy = r - (cy as f32 + 0.5);
                let d = libm::sqrtf(dx * dx + dy * dy);
                let k = ((r - d + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let (left, right) = (rect.x + cx, rect.right() - 1 - cx);
                let (top, bottom) = (rect.y + cy, rect.bottom() - 1 - cy);
                self.blend_at(left, top, paint, k);
                self.blend_at(right, top, paint, k);
                self.blend_at(left, bottom, paint, k);
                self.blend_at(right, bottom, paint, k);
            }
        }
    }

    /// A one-physical-pixel outline just inside `rect` (DESIGN.md §9.2:
    /// hairlines are one physical pixel at any scale).
    pub fn hairline(&mut self, rect: Rect, paint: Paint) {
        self.fill(Rect::new(rect.x, rect.y, rect.w, 1), paint);
        self.fill(Rect::new(rect.x, rect.bottom() - 1, rect.w, 1), paint);
        self.fill(Rect::new(rect.x, rect.y + 1, 1, rect.h - 2), paint);
        self.fill(
            Rect::new(rect.right() - 1, rect.y + 1, 1, rect.h - 2),
            paint,
        );
    }

    /// Draws a shaped line with its baseline starting at `(x, baseline)`.
    #[allow(clippy::too_many_arguments)]
    pub fn text(
        &mut self,
        raster: &mut Rasterizer,
        font_id: usize,
        font: &Font<'_>,
        style: Style,
        line: &Line,
        x: f32,
        baseline: i32,
        paint: Paint,
    ) {
        for g in &line.glyphs {
            let (px, quarter) = split_x(x + g.x);
            let mask = raster.mask(font_id, font, style, g.id, quarter);
            let left = px + mask.left;
            let top = baseline - libm::roundf(g.y) as i32 - mask.top;
            let area =
                Rect::new(left, top, mask.width as i32, mask.height as i32).intersect(&self.clip);
            if area.is_empty() {
                continue;
            }
            // One pixel at a time: a glyph's rows are a few pixels wide, and
            // measured (docs/plans/graphics.md §2) the vector step gains
            // nothing on them on a real CPU and loses under emulation.
            for y in area.y..area.bottom() {
                let my = (y - top) as usize * mask.width as usize;
                for xx in area.x..area.right() {
                    let k = mask.data[my + (xx - left) as usize];
                    if k != 0 {
                        let i = y as usize * self.stride + xx as usize;
                        self.pixels[i] = over(paint.scaled(k).0, self.pixels[i]);
                    }
                }
            }
        }
    }

    /// Copies `src` (premultiplied, `src_stride` pixels per row) with its
    /// top-left at `(x, y)`, blended with `opacity`; only inside the clip.
    /// `opaque` says every source pixel has alpha 255, so full-opacity rows
    /// are copied rather than blended.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(
        &mut self,
        src: &[u32],
        src_w: i32,
        src_h: i32,
        src_stride: usize,
        x: i32,
        y: i32,
        opacity: u8,
        opaque: bool,
    ) {
        let area = Rect::new(x, y, src_w, src_h).intersect(&self.clip);
        if area.is_empty() || opacity == 0 {
            return;
        }
        for row in area.y..area.bottom() {
            let s0 = (row - y) as usize * src_stride + (area.x - x) as usize;
            let s = &src[s0..s0 + area.w as usize];
            let d = self.row(row, area.x, area.right());
            if opaque && opacity == 255 {
                d.copy_from_slice(s);
            } else if opacity == 255 {
                rows::blend(d, s);
            } else {
                rows::blend_faded(d, s, opacity);
            }
        }
    }
}
