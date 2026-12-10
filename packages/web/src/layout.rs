//! The page on the screen: its styles worked out (`vros-css`), its
//! boxes laid out for the window's width (`vros-layout`) with this
//! window's fonts, and the list of things that came out of it painted.
//! Done once per page and width; scrolling only moves what is drawn.

use crate::load::Page;
use std::collections::HashMap;
use vros_app::{Face, Paint, Painter, Rect, Size};
use vros_css::cascade::{Env, Styles, cascade};
use vros_css::select::Scene;
use vros_css::sheet::Media;
use vros_css::style::ListStyle;
use vros_css::value::Color;
use vros_html::{Control, ControlKind, Role};
use vros_layout::{Font, Host, Item, What};

pub use vros_layout::Nat;

/// Where Tab stops and what a click means: a link or a control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Link(usize),
    Control(usize),
}

/// A page laid out.
pub struct Laid {
    pub width: i32,
    pub scale: f32,
    /// What to paint, in page coordinates, later ones over earlier.
    pub items: Vec<Item>,
    pub height: i32,
    /// Where each `id` of the page is (its top).
    pub anchors: Vec<(String, i32)>,
    /// Links and controls in reading order, each with its first item.
    pub stops: Vec<(Target, usize)>,
    /// What the page stands on.
    pub ground: Paint,
}

impl Laid {
    /// What a click on item `i` means.
    pub fn target(&self, i: usize) -> Option<Target> {
        let it = self.items.get(i)?;
        match it.what {
            What::Control(c) => Some(Target::Control(c)),
            _ => it.link.map(Target::Link),
        }
    }

    /// The topmost link or control at (`x`, `y`) of the page: its item.
    pub fn at(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (x as f32, y as f32);
        self.items.iter().rposition(|it| {
            x >= it.x
                && x < it.x + it.w
                && y >= it.y
                && y < it.y + it.h
                && (it.link.is_some() || matches!(it.what, What::Control(_)))
        })
    }

    /// Item `i` in whole pixels: left, top, width, height.
    pub fn rect(&self, i: usize) -> Rect {
        self.items.get(i).map_or(Rect::new(0, 0, 0, 0), rect)
    }
}

/// An item's place in whole pixels; nothing with a size vanishes.
fn rect(it: &Item) -> Rect {
    let (x0, y0) = (it.x.round() as i32, it.y.round() as i32);
    let mut w = (it.x + it.w).round() as i32 - x0;
    let mut h = (it.y + it.h).round() as i32 - y0;
    if it.w > 0.0 && w == 0 {
        w = 1;
    }
    if it.h > 0.0 && h == 0 {
        h = 1;
    }
    Rect::new(x0, y0, w, h)
}

/// How big the page's pictures are, as far as known.
pub type Natural<'a> = &'a dyn Fn(usize) -> Nat;

/// The page's pictures, for drawing.
pub trait Pictures {
    /// Picture `i` scaled to `w` x `h` (premultiplied pixels, `w` per
    /// row) and whether every pixel is opaque; `None` until loaded.
    fn scaled(&mut self, i: usize, w: i32, h: i32) -> Option<(&[u32], bool)>;
}

fn face(font: &Font) -> Face {
    if font.mono { Face::Mono } else { Face::Sans }
}

/// Layout's questions answered with this window's fonts.
struct Measure<'a, 'b, 'c> {
    p: &'a Painter<'b, 'c>,
    controls: &'a [Control],
    natural: Natural<'a>,
    /// Widths of words already measured, by font.
    seen: HashMap<(bool, u32, u16), HashMap<String, f32>>,
}

impl Host for Measure<'_, '_, '_> {
    fn width(&mut self, font: &Font, text: &str) -> f32 {
        let words = self
            .seen
            .entry((font.mono, font.size.to_bits(), font.weight))
            .or_default();
        if let Some(w) = words.get(text) {
            return *w;
        }
        let w = self
            .p
            .measure_px(face(font), font.size, f32::from(font.weight), text);
        words.insert(text.to_string(), w);
        w
    }

    fn metrics(&mut self, font: &Font) -> (f32, f32) {
        self.p.metrics_px(face(font), font.size)
    }

    fn image(&mut self, i: usize) -> Nat {
        (self.natural)(i)
    }

    fn control(&mut self, i: usize, _: &Font) -> (f32, f32) {
        match self.controls.get(i) {
            Some(c) => {
                let (w, h) = control_size(self.p, c, f32::MAX);
                (w, h as f32)
            }
            None => (0.0, 0.0),
        }
    }
}

fn css(c: &vros_app::Color) -> Color {
    let [r, g, b, a] = c.srgb8();
    Color::rgba(r, g, b, a)
}

/// A page's computed styles for a window: they stay the same while
/// pictures come in and the page is laid out again.
pub struct Styled {
    pub width: i32,
    pub scale: f32,
    styles: Styles,
    ground: Paint,
}

/// Works out the styles of `page` for a view `width` wide and `view_h`
/// high.
pub fn styles(p: &Painter<'_, '_>, page: &Page, width: i32, view_h: i32) -> Styled {
    let doc = &page.doc;
    let t = p.t;
    // A theme with a dark ground: pages are told, and a page that says
    // it is content with either stands on the theme's ground.
    let [r, g, b, _] = t.surface.base.srgb8();
    let dark = is_dark(r, g, b);
    let themed = dark && doc.dark_ok;
    let (ground, text, link) = if themed {
        (
            Paint::from(&t.surface.base),
            css(&t.text.primary),
            css(&t.state.info),
        )
    } else {
        (
            Paint::rgba(255, 255, 255, 255),
            Color::BLACK,
            Color::rgb(0, 0, 238),
        )
    };
    let env = Env {
        media: Media {
            width: width as f32 / p.scale,
            height: view_h as f32 / p.scale,
            dark,
        },
        text,
        link,
    };
    let checked = |node: usize| match doc.role(node) {
        Role::Control(i) => doc.controls.get(i).is_some_and(|c| c.checked),
        _ => false,
    };
    let scene = Scene {
        dom: &doc.dom,
        hover: None,
        focus: None,
        checked: &checked,
    };
    let sheets: Vec<&vros_css::sheet::Sheet> = page.sheets.iter().collect();
    Styled {
        width,
        scale: p.scale,
        styles: cascade(&doc.dom, default_sheet(), &sheets, &env, &scene),
        ground,
    }
}

/// Lays `page` out with its styles `st`.
pub fn layout(p: &Painter<'_, '_>, page: &Page, st: &Styled, natural: Natural<'_>) -> Laid {
    let doc = &page.doc;
    let (width, ground, styles) = (st.width, st.ground, &st.styles);
    let mut host = Measure {
        p,
        controls: &doc.controls,
        natural,
        seen: HashMap::new(),
    };
    let out = vros_layout::layout(doc, styles, &mut host, width as f32, p.scale);
    // Tab goes through links and controls as the page has them.
    let mut first: Vec<(usize, Target, usize)> = Vec::new();
    let mut known: HashMap<Target, usize> = HashMap::new();
    for (i, it) in out.items.iter().enumerate() {
        let target = match it.what {
            What::Control(c) => Target::Control(c),
            _ => match it.link {
                Some(n) => Target::Link(n),
                None => continue,
            },
        };
        match known.get(&target) {
            Some(&at) => {
                // The part that comes first in the page's text.
                if it.node < first[at].0 && matches!(it.what, What::Text { .. }) {
                    first[at] = (it.node, target, i);
                }
            }
            None => {
                known.insert(target, first.len());
                first.push((it.node, target, i));
            }
        }
    }
    first.sort_by_key(|f| f.0);
    let ground = match out.background {
        Some(c) => {
            // Over the ground the window gives (which is opaque).
            let under = [
                (ground.0 >> 16) as u8,
                (ground.0 >> 8) as u8,
                ground.0 as u8,
            ];
            let mix = |top: u8, under: u8| {
                ((u32::from(top) * u32::from(c.a) + u32::from(under) * (255 - u32::from(c.a)))
                    / 255) as u8
            };
            Paint::rgba(
                mix(c.r, under[0]),
                mix(c.g, under[1]),
                mix(c.b, under[2]),
                255,
            )
        }
        None => ground,
    };
    Laid {
        width,
        scale: p.scale,
        items: out.items,
        height: out.height as i32,
        anchors: out
            .anchors
            .into_iter()
            .map(|(n, y)| (n, y as i32))
            .collect(),
        stops: first.into_iter().map(|f| (f.1, f.2)).collect(),
        ground,
    }
}

/// The style sheet every page starts from, read once.
fn default_sheet() -> &'static vros_css::sheet::Sheet {
    static SHEET: std::sync::OnceLock<vros_css::sheet::Sheet> = std::sync::OnceLock::new();
    SHEET.get_or_init(vros_css::default_sheet)
}

/// What drawing needs to know beyond the items.
pub struct Look<'a> {
    pub controls: &'a [Control],
    pub pictures: &'a mut dyn Pictures,
    /// The link or control keys go to.
    pub focus: Option<Target>,
    /// The caret of the focused text control (a byte offset).
    pub caret: usize,
    /// The link the pointer is over.
    pub hover: Option<usize>,
    /// Found text to mark: item, from and to (pixels within the item),
    /// and whether it is the current one.
    pub found: &'a [(usize, f32, f32, bool)],
}

fn paint_of(c: Color) -> Paint {
    Paint::rgba(c.r, c.g, c.b, c.a)
}

/// Draws the items that show in `view_h` from `scroll`, moved down by
/// `dy`.
pub fn draw(
    p: &mut Painter<'_, '_>,
    laid: &Laid,
    dy: i32,
    scroll: i32,
    view_h: i32,
    look: &mut Look,
) {
    let t = p.t;
    let pal = Pal::new(p, laid.ground);
    let mut marks = look.found.iter().peekable();
    for (n, it) in laid.items.iter().enumerate() {
        while marks.peek().is_some_and(|m| m.0 < n) {
            marks.next();
        }
        if it.y + it.h <= scroll as f32 || it.y >= (scroll + view_h) as f32 {
            continue;
        }
        let mut r = rect(it);
        r.y += dy;
        match &it.what {
            What::Fill { color, radius } => {
                if *radius >= 1.0 {
                    p.c.fill_rounded(r, radius.round() as i32, paint_of(*color));
                } else {
                    p.fill(r, paint_of(*color));
                }
            }
            What::Text {
                text,
                font,
                color,
                base,
                underline,
                strike,
            } => {
                let focused = it.link.is_some() && it.link.map(Target::Link) == look.focus;
                if focused {
                    let around = Rect::new(r.x - p.px(2.0), r.y, r.w + p.px(4.0), r.h);
                    p.fill_rounded(around, 3.0, Paint::from(&t.focus.selection));
                }
                while let Some(&&(item, from, to, current)) = marks.peek() {
                    if item != n {
                        break;
                    }
                    marks.next();
                    let ink = if current {
                        &t.state.warn
                    } else {
                        &t.focus.selection
                    };
                    let m = Rect::new(r.x + from as i32 - 1, r.y, (to - from) as i32 + 2, r.h);
                    p.fill_rounded(
                        m,
                        2.0,
                        Paint::from(ink).scaled(if current { 150 } else { 255 }),
                    );
                }
                let ink = paint_of(*color);
                let base = base.round() as i32 + dy;
                p.text_px(
                    face(font),
                    font.size,
                    f32::from(font.weight),
                    it.x,
                    base,
                    text,
                    ink,
                );
                let thick = ((font.size / 14.0).round() as i32).max(1);
                if *underline {
                    let hover = it.link.is_some() && it.link == look.hover;
                    let line = Rect::new(
                        r.x,
                        base + thick.max(2),
                        r.w,
                        if hover { thick * 2 } else { thick },
                    );
                    p.fill(line, ink);
                }
                if *strike {
                    let up = (font.size * 0.3).round() as i32;
                    p.fill(Rect::new(r.x, base - up, r.w, thick), ink);
                }
            }
            What::Image(i) => {
                match look.pictures.scaled(*i, r.w, r.h) {
                    Some((px, opaque)) => {
                        p.c.blit(px, r.w, r.h, r.w as usize, r.x, r.y, 255, opaque);
                    }
                    None => {
                        // Still on its way: its place, kept.
                        p.fill(r, Paint::rgba(128, 128, 128, 48));
                    }
                }
                if it.link.is_some()
                    && (it.link.map(Target::Link) == look.focus || it.link == look.hover)
                {
                    let edge = p.px(2.0).max(1);
                    p.fill(
                        Rect::new(r.x, r.y + r.h - edge, r.w, edge),
                        Paint::from(&t.state.info),
                    );
                }
            }
            What::Control(i) => {
                if let Some(c) = look.controls.get(*i) {
                    let focused = look.focus == Some(Target::Control(*i));
                    control(p, c, r, focused, look.caret, &pal);
                }
            }
            What::Bullet { kind, color } => match kind {
                ListStyle::Square => p.fill(r, paint_of(*color)),
                ListStyle::Circle => {
                    p.c.fill_rounded(r, r.w / 2, paint_of(*color));
                    let inner = Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2);
                    p.c.fill_rounded(inner, inner.w / 2, laid.ground);
                }
                _ => p.c.fill_rounded(r, r.w / 2, paint_of(*color)),
            },
        }
    }
}

/// How a control is drawn: its width and height.
pub fn control_size(p: &Painter<'_, '_>, c: &Control, room: f32) -> (f32, i32) {
    let line = p.line(Size::Body);
    let h = line + p.px(6.0);
    let pad = p.px(10.0) as f32;
    let w = match c.kind {
        ControlKind::Hidden => return (0.0, 0),
        ControlKind::Text | ControlKind::Password => {
            let chars = if c.size == 0 { 20 } else { c.size.clamp(4, 80) };
            p.measure(Face::Sans, Size::Body, "n") * chars as f32 + pad
        }
        ControlKind::Checkbox | ControlKind::Radio => return ((line - p.px(4.0)) as f32, line),
        ControlKind::Submit | ControlKind::Button => {
            p.measure(Face::Sans, Size::Body, &c.label) + 2.0 * pad
        }
        ControlKind::Select => {
            let widest = c
                .options
                .iter()
                .map(|(label, _)| p.measure(Face::Sans, Size::Body, label))
                .fold(0.0, f32::max);
            widest + 2.0 * pad + p.px(14.0) as f32
        }
    };
    (w.min(room.max(p.px(40.0) as f32)), h)
}

/// The colours form controls are drawn in: the theme's where the page
/// stands on a ground like the theme's, and plain ones that can be
/// read where it does not (a light page under a dark theme).
struct Pal {
    edge: Paint,
    mark: Paint,
    field: Paint,
    button: Paint,
    text: Paint,
    muted: Paint,
}

fn is_dark(r: u8, g: u8, b: u8) -> bool {
    u32::from(r) * 3 + u32::from(g) * 6 + u32::from(b) < 1280
}

impl Pal {
    fn new(p: &Painter<'_, '_>, ground: Paint) -> Pal {
        let t = p.t;
        let [r, g, b, _] = t.surface.base.srgb8();
        let theme_dark = is_dark(r, g, b);
        let dark = is_dark(
            (ground.0 >> 16) as u8,
            (ground.0 >> 8) as u8,
            ground.0 as u8,
        );
        if dark == theme_dark {
            Pal {
                edge: Paint::from(&t.line.strong),
                mark: Paint::from(&t.state.info),
                field: Paint::from(&t.surface.sunken),
                button: Paint::from(&t.surface.raised),
                text: Paint::from(&t.text.primary),
                muted: Paint::from(&t.text.muted),
            }
        } else if dark {
            Pal {
                edge: Paint::rgba(112, 116, 124, 255),
                mark: Paint::rgba(110, 168, 254, 255),
                field: Paint::rgba(24, 26, 30, 255),
                button: Paint::rgba(52, 56, 62, 255),
                text: Paint::rgba(236, 238, 240, 255),
                muted: Paint::rgba(160, 164, 170, 255),
            }
        } else {
            Pal {
                edge: Paint::rgba(118, 118, 118, 255),
                mark: Paint::rgba(0, 95, 204, 255),
                field: Paint::rgba(255, 255, 255, 255),
                button: Paint::rgba(239, 239, 239, 255),
                text: Paint::rgba(16, 16, 16, 255),
                muted: Paint::rgba(96, 96, 96, 255),
            }
        }
    }
}

/// Draws one form control in `r`.
fn control(p: &mut Painter<'_, '_>, c: &Control, r: Rect, focused: bool, caret: usize, pal: &Pal) {
    let t = p.t;
    let edge = if focused { pal.mark } else { pal.edge };
    let pad = p.px(5.0);
    let line = p.line(Size::Body);
    let ty = r.y + (r.h - line) / 2;
    let frame = |p: &mut Painter<'_, '_>, r: Rect, radius: f32, inside: Paint| {
        p.fill_rounded(r, radius, edge);
        let w = if focused { 2 } else { 1 };
        p.fill_rounded(
            Rect::new(r.x + w, r.y + w, r.w - 2 * w, r.h - 2 * w),
            radius,
            inside,
        );
    };
    match c.kind {
        ControlKind::Hidden => {}
        ControlKind::Text | ControlKind::Password => {
            frame(p, r, t.radius.small, pal.field);
            let inner = Rect::new(r.x + pad, r.y, r.w - 2 * pad, r.h);
            if c.value.is_empty() && !focused {
                p.text(
                    Face::Sans,
                    Size::Body,
                    inner.x as f32,
                    ty,
                    &fit(p, &c.label, inner.w),
                    pal.muted,
                );
                return;
            }
            let dots: String;
            let (text, at) = if c.kind == ControlKind::Password {
                dots = "•".repeat(c.value.chars().count());
                let at = "•".len() * c.value[..caret.min(c.value.len())].chars().count();
                (dots.as_str(), at)
            } else {
                (c.value.as_str(), caret.min(c.value.len()))
            };
            // Keep the caret in sight: show the text's end part when it
            // is longer than the box.
            let before = p.measure(Face::Sans, Size::Body, &text[..at]);
            let shift = (before - (inner.w - p.px(3.0)) as f32).max(0.0);
            let mut from = 0;
            if shift > 0.0 {
                for (i, _) in text.char_indices() {
                    if p.measure(Face::Sans, Size::Body, &text[..i]) >= shift {
                        from = i;
                        break;
                    }
                }
            }
            let shown = fit(p, &text[from..], inner.w);
            p.text(Face::Sans, Size::Body, inner.x as f32, ty, &shown, pal.text);
            if focused {
                let cx = p.measure(Face::Sans, Size::Body, &text[from..at.max(from)]);
                p.fill(
                    Rect::new(
                        inner.x + cx as i32,
                        ty + p.px(3.0),
                        p.px(2.0).max(1),
                        line - p.px(6.0),
                    ),
                    pal.text,
                );
            }
        }
        ControlKind::Checkbox | ControlKind::Radio => {
            let side = r.w.min(r.h) - p.px(2.0);
            let b = Rect::new(r.x, r.y + (r.h - side) / 2, side, side);
            let radius = if c.kind == ControlKind::Radio {
                side as f32
            } else {
                t.radius.small
            };
            frame(p, b, radius, pal.field);
            if c.checked {
                let m = (side / 4).max(2);
                p.fill_rounded(
                    Rect::new(b.x + m, b.y + m, side - 2 * m, side - 2 * m),
                    radius,
                    pal.mark,
                );
            }
        }
        ControlKind::Submit | ControlKind::Button => {
            frame(p, r, t.radius.small, pal.button);
            let ink = if c.kind == ControlKind::Submit {
                pal.text
            } else {
                pal.muted
            };
            let label = fit(p, &c.label, r.w - 2 * pad);
            let tw = p.measure(Face::Sans, Size::Body, &label);
            p.text(
                Face::Sans,
                Size::Body,
                r.x as f32 + (r.w as f32 - tw) / 2.0,
                ty,
                &label,
                ink,
            );
        }
        ControlKind::Select => {
            frame(p, r, t.radius.small, pal.button);
            let label = c.options.get(c.selected).map_or("", |o| o.0.as_str());
            let label = fit(p, label, r.w - 3 * pad - p.px(10.0));
            p.text(
                Face::Sans,
                Size::Body,
                (r.x + pad) as f32,
                ty,
                &label,
                pal.text,
            );
            // A small arrow: there is more to choose.
            let (ax, ay) = (r.x + r.w - pad - p.px(9.0), r.y + r.h / 2 - p.px(2.0));
            for i in 0..4 {
                let step = p.px(1.0).max(1);
                p.fill(
                    Rect::new(ax + i * step, ay + i * step, p.px(9.0) - 2 * i * step, step),
                    pal.muted,
                );
            }
        }
    }
}

/// `s` cut to fit `w` pixels (in the body face).
fn fit(p: &Painter<'_, '_>, s: &str, w: i32) -> String {
    if p.measure(Face::Sans, Size::Body, s) <= w as f32 {
        return s.to_string();
    }
    let mut end = s.len();
    while end > 0 {
        end = s[..end].char_indices().next_back().map_or(0, |(i, _)| i);
        if p.measure(Face::Sans, Size::Body, &s[..end]) <= w as f32 {
            break;
        }
    }
    s[..end].to_string()
}
