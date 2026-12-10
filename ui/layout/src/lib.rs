//! Page layout for the browser: boxes from a page's tree and its
//! computed styles, laid out for a width, as a list of things to paint.
//!
//! The steps are the standard's: every element makes a box by its
//! `display` ([`boxes`]); blocks stand under one another with their
//! margins, borders and padding, and margins between them collapse
//! ([`flow`]); text and what stands in it is broken into lines
//! ([`inline`]); tables size their columns by what their cells hold
//! ([`table`]). What is not built yet (docs/plans/browser.md, stage
//! B3): floats stand in the line like inline blocks, positioned boxes
//! stay in the flow, a flex row is a line of inline blocks, a grid is
//! a stack of blocks, and nothing is clipped.
//!
//! All measures are device pixels: CSS pixels times the window's scale.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod boxes;
mod flow;
mod inline;
mod size;
mod table;

#[cfg(test)]
mod tests;

use alloc::string::String;
use alloc::vec::Vec;
use boxes::Bx;
use vros_css::cascade::Styles;
use vros_css::style::{BorderStyle, ListStyle, Style};
use vros_css::value::Len;
use vros_html::Document;
use vros_html::dom::NodeId;

pub use vros_css::value::Color;

/// What text is set in. `size` is in device pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Font {
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub mono: bool,
}

/// What is known of a picture of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nat {
    /// Still on its way.
    Waiting,
    /// Loaded: its own width and height.
    Size(u32, u32),
    /// It will not come: its words stand for it.
    Missing,
}

/// What layout asks of the program it runs in.
pub trait Host {
    /// How wide `text` is in `font`.
    fn width(&mut self, font: &Font, text: &str) -> f32;
    /// How far `font` reaches above and below the baseline (both
    /// positive).
    fn metrics(&mut self, font: &Font) -> (f32, f32);
    /// The size of picture `i` of the page, if known.
    fn image(&mut self, i: usize) -> Nat;
    /// How wide and high form control `i` is drawn, in device pixels.
    fn control(&mut self, i: usize, font: &Font) -> (f32, f32);
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    /// A filled rectangle: a background or one side of a border.
    Fill { color: Color, radius: f32 },
    /// Text on one line. `base` is the baseline's y.
    Text {
        text: String,
        font: Font,
        color: Color,
        base: f32,
        underline: bool,
        strike: bool,
    },
    /// Picture `index` of the page.
    Image(usize),
    /// Form control `index` of the page.
    Control(usize),
    /// A list item's mark.
    Bullet { kind: ListStyle, color: Color },
}

/// One thing to paint, in page coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub what: What,
    /// The link it is part of: index into the page's links.
    pub link: Option<usize>,
    pub node: NodeId,
}

/// A page laid out.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page {
    /// In painting order: later ones lie over earlier ones.
    pub items: Vec<Item>,
    pub width: f32,
    pub height: f32,
    /// Where each `id` of the page is (its top).
    pub anchors: Vec<(String, f32)>,
    /// What the page paints the whole window with, if anything.
    pub background: Option<Color>,
}

/// A place in the output, to move what comes after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark {
    items: usize,
    anchors: usize,
}

/// The widths around a box's content: margin, border, padding, each
/// top, right, bottom, left.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Edges {
    pub m: [f32; 4],
    pub b: [f32; 4],
    pub p: [f32; 4],
}

pub(crate) const TOP: usize = 0;
pub(crate) const RIGHT: usize = 1;
pub(crate) const BOTTOM: usize = 2;
pub(crate) const LEFT: usize = 3;

impl Edges {
    /// Border and padding, left and right.
    pub fn frame_w(&self) -> f32 {
        self.b[LEFT] + self.p[LEFT] + self.p[RIGHT] + self.b[RIGHT]
    }

    /// Border and padding, top and bottom.
    pub fn frame_h(&self) -> f32 {
        self.b[TOP] + self.p[TOP] + self.p[BOTTOM] + self.b[BOTTOM]
    }

    /// Everything left and right of the content.
    pub fn all_w(&self) -> f32 {
        self.frame_w() + self.m[LEFT] + self.m[RIGHT]
    }

    pub fn all_h(&self) -> f32 {
        self.frame_h() + self.m[TOP] + self.m[BOTTOM]
    }
}

/// The painted frame of a box whose height is not known yet.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Deco {
    bg: Option<usize>,
    /// The fill inside a rounded border, and how much lower than the
    /// border box it is.
    inner: Option<(usize, f32)>,
    side: [Option<usize>; 4],
    /// The top of the border box.
    y: f32,
}

pub(crate) struct Lay<'a> {
    pub doc: &'a Document,
    pub host: &'a mut dyn Host,
    pub scale: f32,
    pub items: Vec<Item>,
    pub anchors: Vec<(String, f32)>,
    /// Least and greatest content widths already worked out, by box.
    pub sizes: Vec<Option<(f32, f32)>>,
    /// The baseline of the last line laid out.
    pub last_base: Option<f32>,
    /// The block being filled centres the blocks in it.
    pub centre: bool,
}

pub(crate) fn floor(v: f32) -> f32 {
    let t = v as i32 as f32;
    if t > v { t - 1.0 } else { t }
}

pub(crate) fn round(v: f32) -> f32 {
    floor(v + 0.5)
}

pub(crate) fn ceil(v: f32) -> f32 {
    -floor(-v)
}

impl Lay<'_> {
    pub fn font(&self, s: &Style) -> Font {
        Font {
            size: s.font_size * self.scale,
            weight: s.font_weight,
            italic: s.italic,
            mono: s.mono,
        }
    }

    /// `l` in device pixels, against `base`.
    pub fn len(&self, l: &Len, base: f32) -> f32 {
        let v = l.px * self.scale + l.pct * base / 100.0;
        let v = if v < l.lo * self.scale {
            l.lo * self.scale
        } else {
            v
        };
        if v > l.hi * self.scale {
            l.hi * self.scale
        } else {
            v
        }
    }

    /// `l` if it does not depend on anything.
    pub fn fixed(&self, l: &Option<Len>) -> Option<f32> {
        l.as_ref()
            .filter(|l| !l.relative())
            .map(|l| self.len(l, 0.0))
    }

    /// A border's width as drawn: whole pixels, at least one.
    fn border_px(&self, s: &Style, side: usize) -> f32 {
        let b = &s.border[side];
        if b.style == BorderStyle::None || b.width <= 0.0 {
            0.0
        } else {
            round(b.width * self.scale).max(1.0)
        }
    }

    /// The edges of a box in a containing block `cw` wide. `auto`
    /// margins count as none.
    pub fn edges(&self, s: &Style, cw: f32) -> Edges {
        let mut e = Edges::default();
        for side in 0..4 {
            e.m[side] = s.margin[side].as_ref().map_or(0.0, |l| self.len(l, cw));
            e.p[side] = self.len(&s.padding[side], cw).max(0.0);
            e.b[side] = self.border_px(s, side);
        }
        e
    }

    /// How far above and below the baseline a line of `s` text
    /// reaches, with its line height.
    pub fn strut(&mut self, s: &Style) -> (f32, f32) {
        let font = self.font(s);
        let (asc, desc) = self.host.metrics(&font);
        let line = match s.line_height {
            vros_css::style::LineHeight::Normal => asc + desc,
            vros_css::style::LineHeight::Number(n) => n * font.size,
            vros_css::style::LineHeight::Px(p) => p * self.scale,
        };
        let lead = (line - (asc + desc)) / 2.0;
        (asc + lead, desc + lead)
    }

    pub fn mark(&self) -> Mark {
        Mark {
            items: self.items.len(),
            anchors: self.anchors.len(),
        }
    }

    /// Moves what was put out between `from` and `to`.
    pub fn shift(&mut self, from: Mark, to: Mark, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        for it in &mut self.items[from.items..to.items] {
            it.x += dx;
            it.y += dy;
            if let What::Text { base, .. } = &mut it.what {
                *base += dy;
            }
        }
        for a in &mut self.anchors[from.anchors..to.anchors] {
            a.1 += dy;
        }
    }

    pub fn push(&mut self, b: &Bx, x: f32, y: f32, w: f32, h: f32, what: What) -> usize {
        self.items.push(Item {
            x,
            y,
            w,
            h,
            what,
            link: b.link,
            node: b.node,
        });
        self.items.len() - 1
    }

    /// Paints the background and border of `b`, whose border box is
    /// at (`x`, `y`), `w` wide and `h` high ([`Lay::set_height`]
    /// changes the height later).
    pub fn frame(&mut self, b: &Bx, e: &Edges, x: f32, y: f32, w: f32, h: f32) -> Deco {
        let mut d = Deco {
            y,
            ..Deco::default()
        };
        if !b.show {
            return d;
        }
        let s = &*b.style;
        let bordered = e.b.iter().any(|v| *v > 0.0);
        // A rounded border of one width and colour around an opaque
        // ground: the border's colour rounded, the ground rounded on
        // top of it.
        let bw = e.b[TOP];
        if bordered
            && s.radius > 0.0
            && e.b.iter().all(|v| *v == bw)
            && (1..4).all(|side| s.border_color(side) == s.border_color(TOP))
            && s.border_color(TOP).a == 255
            && s.background.a == 255
            && w > 2.0 * bw
        {
            let radius = s.radius * self.scale;
            let what = What::Fill {
                color: s.border_color(TOP),
                radius,
            };
            d.bg = Some(self.push(b, x, y, w, h, what));
            let what = What::Fill {
                color: s.background,
                radius: (radius - bw).max(0.0),
            };
            let i = self.push(
                b,
                x + bw,
                y + bw,
                w - 2.0 * bw,
                (h - 2.0 * bw).max(0.0),
                what,
            );
            d.inner = Some((i, 2.0 * bw));
            return d;
        }
        if s.background.a > 0 {
            let radius = if bordered { 0.0 } else { s.radius * self.scale };
            let what = What::Fill {
                color: s.background,
                radius,
            };
            d.bg = Some(self.push(b, x, y, w, h, what));
        }
        if bordered {
            let rects = [
                (x, y, w, e.b[TOP]),
                (x + w - e.b[RIGHT], y, e.b[RIGHT], h),
                (x, y + h - e.b[BOTTOM], w, e.b[BOTTOM]),
                (x, y, e.b[LEFT], h),
            ];
            for side in 0..4 {
                if e.b[side] > 0.0 {
                    let (rx, ry, rw, rh) = rects[side];
                    let what = What::Fill {
                        color: s.border_color(side),
                        radius: 0.0,
                    };
                    d.side[side] = Some(self.push(b, rx, ry, rw, rh, what));
                }
            }
        }
        d
    }

    /// Gives a frame its final height.
    pub fn set_height(&mut self, d: &Deco, h: f32) {
        if let Some(i) = d.bg {
            self.items[i].h = h;
        }
        if let Some((i, less)) = d.inner {
            self.items[i].h = (h - less).max(0.0);
        }
        for side in [LEFT, RIGHT] {
            if let Some(i) = d.side[side] {
                self.items[i].h = h;
            }
        }
        if let Some(i) = d.side[BOTTOM] {
            self.items[i].y = d.y + h - self.items[i].h;
        }
    }

    /// Takes one side of a frame's border away.
    pub fn drop_side(&mut self, d: &Deco, side: usize) {
        if let Some(i) = d.side[side] {
            self.items[i].w = 0.0;
            self.items[i].h = 0.0;
        }
    }

    /// Notes where the element of `b` is, if the page names it.
    pub fn anchor(&mut self, b: &Bx, y: f32) {
        if !b.anchor {
            return;
        }
        if let Some(e) = self.doc.dom.element(b.node) {
            let name = e
                .id()
                .or_else(|| if e.name == "a" { e.attr("name") } else { None });
            if let Some(name) = name
                && !name.is_empty()
            {
                self.anchors.push((String::from(name), y));
            }
        }
    }
}

/// Lays `doc` out `width` device pixels wide. `styles` are its computed
/// styles ([`vros_css::cascade::cascade`]) for a window of `width /
/// scale` CSS pixels.
pub fn layout(
    doc: &Document,
    styles: &Styles,
    host: &mut dyn Host,
    width: f32,
    scale: f32,
) -> Page {
    let mut missing = Vec::new();
    for i in 0..doc.images.len() {
        missing.push(host.image(i) == Nat::Missing);
    }
    let (roots, count) = boxes::build(doc, styles, &missing);
    let mut lay = Lay {
        doc,
        host,
        scale,
        items: Vec::new(),
        anchors: Vec::new(),
        sizes: alloc::vec![None; count],
        last_base: None,
        centre: false,
    };
    let mut y = 0.0;
    let mut background = None;
    for root in &roots {
        if background.is_none() {
            background = canvas(root);
        }
        let top = lay.top_margin(root);
        let (h, bottom) = lay.block(root, 0.0, y + top, width, None);
        y += top + h + bottom;
    }
    Page {
        items: lay.items,
        width,
        height: ceil(y.max(0.0)),
        anchors: lay.anchors,
        background,
    }
}

/// The background of the root element, or else of the body: it covers
/// the whole window.
fn canvas(root: &Bx) -> Option<Color> {
    if root.style.background.a > 0 {
        return Some(root.style.background);
    }
    root.children
        .iter()
        .find(|c| !c.inline_level && c.style.background.a > 0 && c.anchor)
        .map(|c| c.style.background)
}

impl Page {
    /// One line per item, for tests: what, where, how large.
    pub fn dump(&self) -> String {
        use core::fmt::Write;
        let mut out = String::new();
        for it in &self.items {
            let what = match &it.what {
                What::Fill { color, .. } => {
                    alloc::format!("fill #{:02x}{:02x}{:02x}", color.r, color.g, color.b)
                }
                What::Text { text, .. } => alloc::format!("text {text:?}"),
                What::Image(i) => alloc::format!("image {i}"),
                What::Control(i) => alloc::format!("control {i}"),
                What::Bullet { .. } => String::from("bullet"),
            };
            let _ = writeln!(
                out,
                "{what} at {},{} {}x{}",
                round(it.x),
                round(it.y),
                round(it.w),
                round(it.h)
            );
        }
        out
    }
}
