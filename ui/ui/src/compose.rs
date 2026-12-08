//! Composition (DESIGN.md §8 rule 1: animations move or fade surfaces that
//! are already drawn): placed layers, back to front, over a background
//! colour, recomputed only inside damaged rectangles.

use crate::Rect;
use crate::canvas::{Canvas, Paint};
use alloc::vec::Vec;

/// One surface as the compositor places it.
#[derive(Debug, Clone, Copy)]
pub struct Layer<'a> {
    /// Premultiplied pixels, `stride` per row.
    pub pixels: &'a [u32],
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    /// Top-left position on the output.
    pub x: i32,
    pub y: i32,
    /// 0-255.
    pub opacity: u8,
    /// Every pixel has alpha 255.
    pub opaque: bool,
}

impl Layer<'_> {
    /// Where it lands on the output.
    pub fn bounds(&self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }
}

/// Damage collected for one frame: a short list of rectangles. Overlapping
/// or nearby rectangles are merged, and past a limit everything collapses
/// into their bounding box, so the cost per frame stays bounded.
#[derive(Debug, Clone, Default)]
pub struct Damage {
    rects: Vec<Rect>,
}

/// More rectangles than this become one bounding box.
const MAX_RECTS: usize = 8;

impl Damage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    /// Adds a damaged area.
    pub fn add(&mut self, r: Rect) {
        if r.is_empty() {
            return;
        }
        let mut r = r;
        // Merge with anything it overlaps (repeat: a merge can grow into
        // another rectangle).
        loop {
            let Some(i) = self.rects.iter().position(|o| o.touches(&r)) else {
                break;
            };
            r = r.union(&self.rects.swap_remove(i));
        }
        self.rects.push(r);
        if self.rects.len() > MAX_RECTS {
            let all = self.rects.iter().fold(Rect::default(), |a, b| a.union(b));
            self.rects.clear();
            self.rects.push(all);
        }
    }

    /// Total damaged pixels.
    pub fn area(&self) -> i64 {
        self.rects
            .iter()
            .map(|r| i64::from(r.w) * i64::from(r.h))
            .sum()
    }
}

/// Recomposes `damage` on `target`: background, then layers back to front.
pub fn compose(target: &mut Canvas<'_>, background: Paint, layers: &[Layer<'_>], damage: &Damage) {
    for &area in damage.rects() {
        target.set_clip(area);
        // Start at the topmost layer that hides the whole area, if any:
        // nothing below it (background included) can show.
        let hides = |l: &Layer<'_>| l.opaque && l.opacity == 255 && l.bounds().covers(&area);
        let first = match layers.iter().rposition(hides) {
            Some(i) => i,
            None => {
                target.fill(area, background);
                0
            }
        };
        for l in &layers[first..] {
            target.blit(
                l.pixels, l.width, l.height, l.stride, l.x, l.y, l.opacity, l.opaque,
            );
        }
    }
    let (w, h) = (target.width(), target.height());
    target.set_clip(Rect::new(0, 0, w, h));
}
