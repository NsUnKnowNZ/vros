//! How wide a box is at least (every line broken where it can be) and
//! at most (no line broken): what sizes a box that is as wide as what
//! it holds, and a table's columns.

use crate::Lay;
use crate::boxes::{Bx, Kind};
use crate::inline::Piece;
use alloc::vec::Vec;
use vros_css::style::Style;

impl<'a> Lay<'_> {
    /// Border and padding left and right that do not depend on the
    /// place's width.
    fn fixed_frame(&self, s: &Style) -> f32 {
        let e = self.edges(s, 0.0);
        e.frame_w()
    }

    /// The least and greatest width of the content of block `b`.
    pub(crate) fn inner_sizes(&mut self, b: &'a Bx) -> (f32, f32) {
        if b.children.is_empty() {
            return (0.0, 0.0);
        }
        if b.children.iter().all(|c| c.inline_level) {
            return self.inline_sizes(&b.children);
        }
        let mut least: f32 = 0.0;
        let mut most: f32 = 0.0;
        for c in &b.children {
            let (lo, hi) = self.sizes(c);
            least = least.max(lo);
            most = most.max(hi);
        }
        (least, most)
    }

    /// The least and greatest width of `b` with its padding, border
    /// and margins.
    pub(crate) fn sizes(&mut self, b: &'a Bx) -> (f32, f32) {
        if let Some(Some(v)) = self.sizes.get(b.id) {
            return *v;
        }
        let s = &*b.style;
        let e = self.edges(s, 0.0);
        let frame = self.fixed_frame(s);
        let edge = if s.border_box { frame } else { 0.0 };
        let chosen = self.fixed(&s.width);
        let (mut lo, mut hi) = match b.kind {
            Kind::Image(i) => {
                let (w, _) = self.image_size(i, s, None);
                // One that shrinks with its place can be any width.
                let shrinks = s.width.as_ref().is_some_and(|l| l.relative())
                    || s.max_width.as_ref().is_some_and(|l| l.relative());
                (if shrinks { 0.0 } else { w }, w)
            }
            Kind::Control(i) => {
                let (w, _) = self.control_size(i, s, None);
                let shrinks = s.width.as_ref().is_some_and(|l| l.relative());
                // A control keeps its own frame: nothing is added.
                let out = (if shrinks { w.min(40.0 * self.scale) } else { w }, w);
                let m = e.m[crate::LEFT] + e.m[crate::RIGHT];
                let out = (out.0 + m, out.1 + m);
                if let Some(slot) = self.sizes.get_mut(b.id) {
                    *slot = Some(out);
                }
                return out;
            }
            Kind::Table => {
                let (lo, hi) = self.table_sizes(b);
                match chosen {
                    Some(v) => (lo.max(v - edge), hi.max(v - edge)),
                    None => (lo, hi),
                }
            }
            Kind::Inline | Kind::Text(_) | Kind::Break => {
                self.inline_sizes(core::slice::from_ref(b))
            }
            _ => {
                let inner = self.inner_sizes(b);
                match chosen {
                    // A cell is never narrower than what it holds.
                    Some(v) if b.kind == Kind::Cell => (inner.0, inner.0.max(v - edge)),
                    Some(v) => (v - edge, v - edge),
                    None => inner,
                }
            }
        };
        if let Some(v) = self.fixed(&s.max_width) {
            lo = lo.min(v - edge);
            hi = hi.min(v - edge);
        }
        if !s.min_width.relative() {
            let v = self.len(&s.min_width, 0.0) - edge;
            lo = lo.max(v);
            hi = hi.max(v);
        }
        let around = frame + e.m[crate::LEFT] + e.m[crate::RIGHT];
        // Whole pixels, upwards: a box given just this width must
        // still hold its text on one line.
        let out = (
            crate::ceil(lo.max(0.0) + around),
            crate::ceil(hi.max(0.0) + around),
        );
        if let Some(slot) = self.sizes.get_mut(b.id) {
            *slot = Some(out);
        }
        out
    }

    /// The least and greatest width of lines of `kids`.
    pub(crate) fn inline_sizes(&mut self, kids: &'a [Bx]) -> (f32, f32) {
        let mut pieces: Vec<Piece<'a>> = Vec::new();
        let mut spaced = true;
        self.pieces(kids, 0.0, &mut pieces, &mut spaced);
        let mut least: f32 = 0.0;
        let mut most: f32 = 0.0;
        // What cannot be broken, and the line so far.
        let mut unit: f32 = 0.0;
        let mut line: f32 = 0.0;
        // A space at a line's end does not count.
        let mut trail: f32 = 0.0;
        for p in &pieces {
            match p {
                Piece::Open(_, w) | Piece::Close(_, w) => {
                    unit += w;
                    line += w;
                }
                Piece::Text { w, brk, .. } => {
                    if *brk {
                        least = least.max(unit);
                        unit = 0.0;
                    }
                    unit += w;
                    line += w;
                    trail = 0.0;
                }
                Piece::Space { w, wrap, .. } => {
                    if *wrap {
                        least = least.max(unit);
                        unit = 0.0;
                    } else {
                        unit += w;
                    }
                    line += w;
                    trail = *w;
                }
                Piece::Newline => {
                    least = least.max(unit);
                    unit = 0.0;
                    most = most.max(line - trail);
                    line = 0.0;
                    trail = 0.0;
                }
                Piece::Atom(bx, wrap) => {
                    let (lo, hi) = self.sizes(bx);
                    if *wrap {
                        least = least.max(unit).max(lo);
                        unit = 0.0;
                    } else {
                        unit += lo;
                    }
                    line += hi;
                    trail = 0.0;
                }
            }
        }
        least = least.max(unit);
        most = most.max(line - trail);
        (least, most.max(least))
    }
}
