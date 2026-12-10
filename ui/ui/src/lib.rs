//! UI foundation (ARCHITECTURE.md §9.3): the [`Platform`](platform::Platform)
//! trait components are written against, a software [`Canvas`], and the
//! composition of placed surfaces that `display` and `platform-host` share.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
// The portable vector types the row loops use (`rows`); the toolchain is
// pinned, so the feature cannot change underneath us.
#![feature(portable_simd)]

extern crate alloc;

pub mod canvas;
pub mod compose;
pub mod icons;
pub mod motion;
pub mod platform;
pub mod rows;
pub mod video;

pub use canvas::{Canvas, Paint};
pub use vros_text as text;
pub use vros_tokens as tokens;

#[cfg(test)]
mod tests;

/// A rectangle in physical pixels (`w`, `h` ≥ 0 when not empty).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// The overlap (empty if none).
    pub fn intersect(&self, o: &Rect) -> Rect {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        if r <= x || b <= y {
            Rect::default()
        } else {
            Rect::new(x, y, r - x, b - y)
        }
    }

    /// The bounding box of both (an empty one counts as nothing).
    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }

    /// Overlapping or sharing an edge.
    pub fn touches(&self, o: &Rect) -> bool {
        !self.is_empty()
            && !o.is_empty()
            && self.x <= o.right()
            && o.x <= self.right()
            && self.y <= o.bottom()
            && o.y <= self.bottom()
    }

    /// `o` lies entirely inside.
    pub fn covers(&self, o: &Rect) -> bool {
        o.x >= self.x && o.y >= self.y && o.right() <= self.right() && o.bottom() <= self.bottom()
    }

    /// Moved by `(dx, dy)`.
    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
}

/// Logical-to-physical conversion at one output scale (DESIGN.md §9.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale(pub f32);

impl Scale {
    /// A logical length in whole physical pixels.
    pub fn px(&self, logical: f32) -> i32 {
        vros_tokens::px(logical, self.0)
    }

    /// A logical rectangle, edges rounded separately so neighbours meet.
    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32) -> Rect {
        let (l, t) = (self.px(x), self.px(y));
        Rect::new(l, t, self.px(x + w) - l, self.px(y + h) - t)
    }
}
