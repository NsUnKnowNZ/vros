//! Where windows go on an output (DESIGN.md §6.2): the work area right of
//! the rail, split into the tokens' grid columns with `window_gap` between
//! them and around the edges; a window spanning columns `col..col+span`
//! covers them and the gaps between.

use vros_ui::platform::Output;
use vros_ui::tokens::Tokens;
use vros_ui::{Rect, Scale};

/// The grid of one output, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub columns: u32,
    /// The work area (outer gaps excluded).
    pub area: Rect,
    pub gap: i32,
    /// Height of a window's title strip.
    pub strip: i32,
    /// Window corner radius.
    pub radius: i32,
}

impl Grid {
    pub fn new(t: &Tokens, out: &Output) -> Self {
        let s = Scale(out.scale);
        let gap = s.px(t.layout.window_gap);
        let left = s.px(t.layout.rail_width) + gap;
        let (w, h) = (out.width as i32, out.height as i32);
        Grid {
            columns: t.layout.grid_columns.max(1),
            area: Rect::new(left, gap, (w - left - gap).max(1), (h - 2 * gap).max(1)),
            gap,
            strip: s.px(t.layout.title_strip),
            radius: s.px(t.radius.medium),
        }
    }

    /// The left edge of column `i` (`i == columns`: the area's right edge
    /// plus a gap).
    fn edge(&self, i: u32) -> i32 {
        let total = i64::from(self.area.w + self.gap);
        self.area.x + (total * i64::from(i) / i64::from(self.columns)) as i32
    }

    /// The window covering columns `col..col + span`.
    pub fn window(&self, col: u32, span: u32) -> Rect {
        let end = (col + span).min(self.columns);
        let x = self.edge(col);
        let right = self.edge(end) - self.gap;
        Rect::new(x, self.area.y, (right - x).max(1), self.area.h)
    }

    /// Where an app's content goes inside window `w`: below the title
    /// strip, inside the hairline, clear of the rounded bottom corners.
    pub fn content(&self, w: Rect) -> Rect {
        let hair = 1;
        let bottom = self.radius.max(hair);
        Rect::new(
            w.x + hair,
            w.y + self.strip,
            (w.w - 2 * hair).max(1),
            (w.h - self.strip - bottom).max(1),
        )
    }
}
