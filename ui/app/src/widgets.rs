//! The few controls the apps share, drawn each frame and asked where
//! the pointer hit: [`Buttons`] (a bar of them, or any clickable spot),
//! [`Field`] (one line of text being typed), [`help_card`] (an app's
//! keys on a card, on F1) and [`scrollbar`].

use crate::{
    Face, Key, Paint, Painter, Pointer, PointerKind, Rect, Size, ctrl_letter, modifier, usage,
};

/// Clickable spots of one frame. Draw them (or name them with
/// [`Buttons::spot`]) while painting; give [`Buttons::pointer`] every
/// pointer input.
#[derive(Default)]
pub struct Buttons {
    spots: Vec<(Rect, u32)>,
    hover: Option<u32>,
}

impl Buttons {
    /// Forgets the spots of the last frame (start of a paint).
    pub fn clear(&mut self) {
        self.spots.clear();
    }

    /// The height of a button row for `size` text.
    pub fn height(p: &Painter<'_, '_>) -> i32 {
        p.line(Size::Small) + p.px(8.0)
    }

    /// Draws button `id` with its left edge at `x`, in a row whose top
    /// is `top`; returns its right edge. A button that is not `on` is
    /// drawn faint and cannot be clicked.
    pub fn button(
        &mut self,
        p: &mut Painter<'_, '_>,
        id: u32,
        label: &str,
        x: i32,
        top: i32,
        on: bool,
    ) -> i32 {
        let t = p.t;
        let h = Self::height(p);
        let pad = p.px(10.0);
        let tw = p.measure(Face::Sans, Size::Small, label).ceil() as i32;
        let r = Rect::new(x, top, tw + 2 * pad, h);
        let hot = on && self.hover == Some(id);
        let back = if hot {
            &t.focus.selection
        } else {
            &t.surface.raised
        };
        p.fill_rounded(r, t.radius.small, Paint::from(&t.line.hairline));
        p.fill_rounded(
            Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2),
            t.radius.small,
            Paint::from(back),
        );
        let ink = if on { &t.text.primary } else { &t.text.muted };
        let ty = top + (h - p.line(Size::Small)) / 2;
        p.text(
            Face::Sans,
            Size::Small,
            (x + pad) as f32,
            ty,
            label,
            Paint::from(ink),
        );
        if on {
            self.spots.push((r, id));
        }
        r.x + r.w
    }

    /// Makes `r` a clickable spot named `id` (something the app drew).
    pub fn spot(&mut self, r: Rect, id: u32) {
        self.spots.push((r, id));
    }

    /// The spot at (`x`, `y`); the last one drawn wins.
    pub fn at(&self, x: i32, y: i32) -> Option<u32> {
        self.spots
            .iter()
            .rev()
            .find(|(r, _)| r.contains(x, y))
            .map(|&(_, id)| id)
    }

    /// The spot the pointer is over.
    pub fn hover(&self) -> Option<u32> {
        self.hover
    }

    /// Takes a pointer input: the spot a left press hit, and whether
    /// the spot under the pointer changed (draw again to show it).
    pub fn pointer(&mut self, e: &Pointer) -> (Option<u32>, bool) {
        let now = match e.kind {
            PointerKind::Leave => None,
            _ => self.at(e.x, e.y),
        };
        let changed = now != self.hover;
        self.hover = now;
        (now.filter(|_| e.pressed()), changed)
    }
}

/// One line of text being typed, with a caret.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    /// The caret, as a byte offset into `text`.
    pub at: usize,
}

/// What a key did to a [`Field`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Typed {
    /// The text or the caret changed.
    Changed,
    /// Enter.
    Done,
    /// Escape.
    Cancel,
    /// `Ctrl+V`: ask the shell for the clipboard and [`Field::insert`]
    /// what comes.
    Paste,
    /// Not a key for the field.
    Other,
}

impl Field {
    pub fn new(text: &str) -> Field {
        Field {
            text: text.into(),
            at: text.len(),
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.at = 0;
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.into();
        self.at = self.text.len();
    }

    /// Puts `s` in at the caret (control characters left out).
    pub fn insert(&mut self, s: &str) {
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        self.text.insert_str(self.at, &clean);
        self.at += clean.len();
    }

    fn before(&self) -> usize {
        self.text[..self.at]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn after(&self) -> usize {
        self.text[self.at..]
            .chars()
            .next()
            .map_or(self.at, |c| self.at + c.len_utf8())
    }

    /// Takes a key press.
    pub fn key(&mut self, k: &Key) -> Typed {
        match ctrl_letter(k) {
            Some('v') => return Typed::Paste,
            Some('a') => {
                self.at = 0;
                return Typed::Changed;
            }
            Some('e') => {
                self.at = self.text.len();
                return Typed::Changed;
            }
            Some('u') => {
                self.clear();
                return Typed::Changed;
            }
            Some(_) => return Typed::Other,
            None => {}
        }
        match k.usage {
            usage::ENTER => return Typed::Done,
            usage::ESCAPE => return Typed::Cancel,
            usage::BACKSPACE => {
                if self.at == 0 {
                    return Typed::Changed;
                }
                let b = self.before();
                self.text.replace_range(b..self.at, "");
                self.at = b;
            }
            usage::DELETE => {
                let a = self.after();
                self.text.replace_range(self.at..a, "");
            }
            usage::LEFT => self.at = self.before(),
            usage::RIGHT => self.at = self.after(),
            usage::HOME => self.at = 0,
            usage::END => self.at = self.text.len(),
            _ => match k.ch.filter(|c| !c.is_control()) {
                Some(c) if k.modifiers & (modifier::CTRL | modifier::ALT) == 0 => {
                    self.text.insert(self.at, c);
                    self.at += c.len_utf8();
                }
                _ => return Typed::Other,
            },
        }
        Typed::Changed
    }

    /// Draws the text in `r` (clipped to it, moved left when the caret
    /// would not show), with the caret when `focused`. `shown` replaces
    /// the text drawn (password dots); `None` draws the text itself.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &self,
        p: &mut Painter<'_, '_>,
        r: Rect,
        face: Face,
        size: Size,
        ink: Paint,
        focused: bool,
        shown: Option<&str>,
    ) {
        let text = shown.unwrap_or(&self.text);
        let caret_at = match shown {
            Some(s) => s.len(),
            None => self.at.min(text.len()),
        };
        let caret_x = p.measure(face, size, &text[..caret_at]);
        let room = (r.w - p.px(4.0)).max(1) as f32;
        let shift = (caret_x - room).max(0.0);
        let top = r.y + (r.h - p.line(size)) / 2;
        let whole = Rect::new(0, 0, p.width(), p.height());
        p.clip(r);
        p.text(face, size, r.x as f32 - shift, top, text, ink);
        if focused {
            let x = r.x + (caret_x - shift) as i32 + p.px(1.0);
            p.fill(
                Rect::new(
                    x,
                    top + p.px(3.0),
                    p.px(2.0).max(1),
                    p.line(size) - p.px(6.0),
                ),
                ink,
            );
        }
        p.clip(whole);
    }

    /// Moves the caret to where a click at `x` (pixels from the text's
    /// left edge) points.
    pub fn click(&mut self, p: &Painter<'_, '_>, face: Face, size: Size, x: f32) {
        let mut best = (f32::MAX, 0);
        let ends = self
            .text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(self.text.len()));
        for i in ends {
            let d = (p.measure(face, size, &self.text[..i]) - x).abs();
            if d < best.0 {
                best = (d, i);
            }
        }
        self.at = best.1;
    }
}

/// Draws a card over the window that lists an app's keys: `rows` are
/// (keys, what they do); a row with empty keys is a section heading.
pub fn help_card(p: &mut Painter<'_, '_>, title: &str, rows: &[(&str, &str)]) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.backdrop));
    let line = p.line(Size::Small);
    let pad = p.px(16.0);
    let key_w = rows
        .iter()
        .map(|(k, _)| p.measure(Face::Mono, Size::Small, k))
        .fold(0.0, f32::max)
        .ceil() as i32;
    let what_w = rows
        .iter()
        .map(|(_, d)| p.measure(Face::Sans, Size::Small, d))
        .fold(0.0, f32::max)
        .ceil() as i32;
    let head = p.line(Size::Strong) + p.px(8.0);
    let foot = line + p.px(8.0);
    // Two columns when one would not fit the height.
    let per_col_max = ((h - 2 * pad - head - foot - 2 * pad) / line).max(1) as usize;
    let cols = rows.len().div_ceil(per_col_max).clamp(1, 3);
    let per_col = rows.len().div_ceil(cols);
    let col_w = key_w + p.px(14.0) + what_w;
    let card_w = (cols as i32 * col_w + (cols as i32 - 1) * 2 * pad + 2 * pad).min(w - pad);
    let card_h = (head + per_col as i32 * line + foot + 2 * pad).min(h - pad);
    let card = Rect::new((w - card_w) / 2, (h - card_h) / 2, card_w, card_h);
    p.fill_rounded(card, t.radius.medium, Paint::from(&t.line.strong));
    p.fill_rounded(
        Rect::new(card.x + 1, card.y + 1, card.w - 2, card.h - 2),
        t.radius.medium,
        Paint::from(&t.surface.overlay),
    );
    p.clip(card);
    p.text(
        Face::Sans,
        Size::Strong,
        (card.x + pad) as f32,
        card.y + pad,
        title,
        Paint::from(&t.text.primary),
    );
    for (i, (keys, what)) in rows.iter().enumerate() {
        let x = card.x + pad + (i / per_col) as i32 * (col_w + 2 * pad);
        let y = card.y + pad + head + (i % per_col) as i32 * line;
        if keys.is_empty() {
            p.text(
                Face::Sans,
                Size::Small,
                x as f32,
                y,
                what,
                Paint::from(&t.text.muted),
            );
            continue;
        }
        p.text(
            Face::Mono,
            Size::Small,
            x as f32,
            y,
            keys,
            Paint::from(&t.state.info),
        );
        p.text(
            Face::Sans,
            Size::Small,
            (x + key_w + p.px(14.0)) as f32,
            y,
            what,
            Paint::from(&t.text.primary),
        );
    }
    p.text(
        Face::Sans,
        Size::Small,
        (card.x + pad) as f32,
        card.y + card.h - pad - line,
        "Press any key or click to close this card",
        Paint::from(&t.text.muted),
    );
    p.clip(Rect::new(0, 0, w, h));
}

/// Draws a scroll bar in `track` for a view of `view` pixels at `pos`
/// of `total`; returns the thumb, or `None` when everything shows.
pub fn scrollbar(
    p: &mut Painter<'_, '_>,
    track: Rect,
    pos: i32,
    view: i32,
    total: i32,
    hot: bool,
) -> Option<Rect> {
    if total <= view || track.h <= 0 {
        return None;
    }
    let t = p.t;
    let th =
        (i64::from(track.h) * i64::from(view) / i64::from(total)).max(i64::from(p.px(24.0))) as i32;
    let th = th.min(track.h);
    let ty = track.y
        + (i64::from(track.h - th) * i64::from(pos) / i64::from((total - view).max(1))) as i32;
    let thumb = Rect::new(track.x, ty, track.w, th);
    let ink = if hot { &t.text.muted } else { &t.line.strong };
    p.fill_rounded(thumb, t.radius.small, Paint::from(ink));
    Some(thumb)
}

/// The scroll position that puts the thumb's top at pointer `y` less
/// `grab` (where in the thumb it was taken), for [`scrollbar`]'s
/// arguments.
pub fn scroll_to(track: Rect, thumb_h: i32, y: i32, grab: i32, view: i32, total: i32) -> i32 {
    let room = (track.h - thumb_h).max(1);
    let top = (y - grab - track.y).clamp(0, room);
    (i64::from(top) * i64::from((total - view).max(0)) / i64::from(room)) as i32
}
