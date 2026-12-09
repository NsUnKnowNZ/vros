//! The log drawer (DESIGN.md §6.1; M7 step 7): the live log of the focused
//! window's app (or of a service picked in the Lens), sliding up over the
//! bottom third of the screen. `` Super+` `` opens and closes it.

use alloc::string::String;
use vros_ui::text::{Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

use crate::model::WinId;
use crate::{Fonts, SANS};

/// Font number of the mono face in the glyph cache.
const MONO: usize = 1;

/// Whose log the drawer shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogOf {
    Window(WinId),
    Service(String),
}

/// Draws the drawer: a raised panel with a hairline top edge, `title` on
/// its first line, then as many of the last lines of `text` as fit, in
/// the mono face.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    title: &str,
    text: &str,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    let all = Rect::new(0, 0, w, h);
    c.clear(all);
    let radius = s.px(t.radius.large);
    c.fill_rounded(all, radius, Paint::from(&t.line.hairline));
    c.fill_rounded(
        Rect::new(1, 1, w - 2, h - 1),
        (radius - 1).max(0),
        Paint::from(&t.surface.raised),
    );
    let pad = s.px(t.space[4]);
    let small = Style {
        size: t.scale.small.size * scale,
        weight: t.scale.small.weight,
        tabular: false,
    };
    let line = s.px(t.scale.small.line_height);
    let m = fonts.sans.metrics(small.size);
    let baseline = |top: i32| top + libm::roundf((line as f32 + m.ascent - m.descent) / 2.0) as i32;
    let head = shape(&fonts.sans, title, small);
    c.text(
        raster,
        SANS,
        &fonts.sans,
        small,
        &head,
        pad as f32,
        baseline(pad),
        Paint::from(&t.text.secondary),
    );
    let top = text_top(t, scale);
    c.fill(
        Rect::new(1, top - s.px(t.space[1]), w - 2, 1),
        Paint::from(&t.line.hairline),
    );
    let rows = ((h - top - pad) / line).max(0) as usize;
    let lines: alloc::vec::Vec<&str> = text.lines().collect();
    let first = lines.len().saturating_sub(rows);
    let mono = Style {
        size: t.scale.small.size * scale,
        weight: 400.0,
        tabular: false,
    };
    let mm = fonts.mono.metrics(mono.size);
    c.set_clip(Rect::new(0, 0, w - pad, h));
    for (i, l) in lines[first..].iter().enumerate() {
        let y = top + i as i32 * line;
        let shaped = shape(&fonts.mono, l, mono);
        let b = y + libm::roundf((line as f32 + mm.ascent - mm.descent) / 2.0) as i32;
        c.text(
            raster,
            MONO,
            &fonts.mono,
            mono,
            &shaped,
            pad as f32,
            b,
            Paint::from(&t.text.primary),
        );
    }
    c.set_clip(all);
}

/// Where the log's lines start, from the drawer's top (pixels).
pub fn text_top(t: &Tokens, scale: f32) -> i32 {
    let s = Scale(scale);
    s.px(t.space[4]) + s.px(t.scale.small.line_height) + s.px(t.space[2])
}

/// The drawer's title for a log.
pub fn title(of: &LogOf, name: &str) -> String {
    match of {
        LogOf::Window(_) => alloc::format!("LOG  {name}    Super+` closes"),
        LogOf::Service(s) => alloc::format!("LOG  service {s}    Super+` closes"),
    }
}
