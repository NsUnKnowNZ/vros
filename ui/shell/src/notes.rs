//! Notifications (docs/plans/M17.md §3): an app (`appproto::NOTIFY`) or a
//! command (`vros notify`) hands the shell one line of text. The shell
//! shows it on a card at the top right for [`SHOW_NS`], keeps the last
//! [`KEEP`], and marks the rail until the Lens is next opened. One
//! source shows at most one a second; what it sends faster is dropped,
//! counted, and said in its next one.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use vros_command::NOTIFY_MAX;
use vros_ui::text::{Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

use crate::{Fonts, SANS};

/// How many are kept.
pub const KEEP: usize = 50;
/// How long the card shows.
pub const SHOW_NS: u64 = 5_000_000_000;
/// The least time between two cards of one source.
pub const GAP_NS: u64 = 1_000_000_000;
/// The card's width, logical px.
pub const CARD_W: f32 = 360.0;

/// One notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    /// Who sent it (`task1/web`, `vros notify`, `store`).
    pub from: String,
    pub text: String,
    /// The wall clock then (seconds since 1970), when it is known.
    pub at: Option<i64>,
}

/// The notifications kept and each source's pace.
#[derive(Debug, Default)]
pub struct Notes {
    /// The oldest first.
    kept: VecDeque<Note>,
    unread: usize,
    /// Per source: when its last one showed and how many were dropped
    /// since.
    pace: BTreeMap<String, (u64, u32)>,
}

/// The first line of `text` without control characters, at most
/// [`NOTIFY_MAX`] bytes.
pub fn clean(text: &str) -> String {
    let mut out = String::new();
    for c in text.lines().next().unwrap_or("").chars() {
        if c.is_control() {
            continue;
        }
        if out.len() + c.len_utf8() > NOTIFY_MAX {
            break;
        }
        out.push(c);
    }
    out.truncate(out.trim_end().len());
    out
}

impl Notes {
    /// A notification from `from` at `now`: kept and returned to show,
    /// or `None` when it is empty or comes within [`GAP_NS`] of the
    /// source's last one.
    pub fn add(&mut self, from: &str, text: &str, now: u64, wall: Option<i64>) -> Option<&Note> {
        let mut text = clean(text);
        if text.is_empty() {
            return None;
        }
        // Sources that have been quiet are forgotten.
        self.pace
            .retain(|_, (at, dropped)| *dropped > 0 || now.saturating_sub(*at) < GAP_NS);
        if let Some((at, dropped)) = self.pace.get_mut(from) {
            if now.saturating_sub(*at) < GAP_NS {
                *dropped += 1;
                return None;
            }
            if *dropped > 0 {
                text.push_str(&format!(" (and {dropped} more not shown)"));
            }
        }
        self.pace.insert(from.into(), (now, 0));
        if self.kept.len() == KEEP {
            self.kept.pop_front();
        }
        self.kept.push_back(Note {
            from: from.into(),
            text,
            at: wall,
        });
        self.unread = (self.unread + 1).min(self.kept.len());
        self.kept.back()
    }

    /// How many came since the Lens was last opened.
    pub fn unread(&self) -> usize {
        self.unread
    }

    /// The Lens showed them.
    pub fn read(&mut self) {
        self.unread = 0;
    }

    /// The kept ones, the newest first.
    pub fn kept(&self) -> impl Iterator<Item = &Note> {
        self.kept.iter().rev()
    }
}

/// The card's height for a scale, physical px: the sender's line and two
/// lines of text.
pub fn card_height(t: &Tokens, scale: f32) -> i32 {
    let s = Scale(scale);
    2 * s.px(t.space[4]) + s.px(t.scale.caption.line_height) + 2 * s.px(t.scale.small.line_height)
}

/// Draws the card: who sent it, then the text on up to two lines (cut
/// with `…`).
pub fn draw_card(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    hue: usize,
    note: &Note,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    let all = Rect::new(0, 0, w, h);
    c.clear(all);
    let radius = s.px(t.radius.medium);
    c.fill_rounded(all, radius, Paint::from(&t.line.hairline));
    c.fill_rounded(
        Rect::new(1, 1, w - 2, h - 2),
        (radius - 1).max(0),
        Paint::from(&t.surface.overlay),
    );
    let pad = s.px(t.space[4]);
    // A mark in the task's colour down the left edge.
    let mark = s.px(t.stroke_focus).max(1);
    c.fill(
        Rect::new(1, radius, mark, h - 2 * radius),
        Paint::from(&t.task.color(hue)),
    );
    let mut line = |c: &mut Canvas<'_>, top: i32, height: i32, style: Style, text: &str, paint| {
        let m = fonts.sans.metrics(style.size);
        let shaped = shape(&fonts.sans, text, style);
        let baseline = top + libm::roundf((height as f32 + m.ascent - m.descent) / 2.0) as i32;
        c.text(
            raster,
            SANS,
            &fonts.sans,
            style,
            &shaped,
            pad as f32,
            baseline,
            paint,
        );
    };
    let caption = Style {
        size: t.scale.caption.size * scale,
        weight: t.scale.caption.weight,
        tabular: false,
    };
    let small = Style {
        size: t.scale.small.size * scale,
        weight: t.scale.small.weight,
        tabular: false,
    };
    let caption_h = s.px(t.scale.caption.line_height);
    let small_h = s.px(t.scale.small.line_height);
    line(
        c,
        pad,
        caption_h,
        caption,
        &note.from.to_uppercase(),
        Paint::from(&t.text.secondary),
    );
    let room = (w - 2 * pad) as f32;
    let (first, second) = wrap(&note.text, |s| shape(&fonts.sans, s, small).width <= room);
    let primary = Paint::from(&t.text.primary);
    line(c, pad + caption_h, small_h, small, &first, primary);
    if !second.is_empty() {
        line(
            c,
            pad + caption_h + small_h,
            small_h,
            small,
            &second,
            primary,
        );
    }
}

/// `text` on two lines: broken at a space where the first line still
/// `fits`, the second cut with `…` when it does not fit.
pub fn wrap(text: &str, fits: impl Fn(&str) -> bool) -> (String, String) {
    if fits(text) {
        return (text.into(), String::new());
    }
    // The longest start that fits, ending at a space if there is one.
    let mut cut = 0;
    let mut space = None;
    for (i, ch) in text.char_indices() {
        if !fits(&text[..i + ch.len_utf8()]) {
            break;
        }
        cut = i + ch.len_utf8();
        if ch == ' ' {
            space = Some(i);
        }
    }
    let at = space.unwrap_or(cut);
    let first = text[..at].trim_end();
    let mut second: String = text[at..].trim_start().into();
    if !fits(&second) {
        while !second.is_empty() && !fits(&format!("{second}…")) {
            second.pop();
        }
        second.truncate(second.trim_end().len());
        second.push('…');
    }
    (first.into(), second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_shows_one_a_second_and_the_rest_is_counted() {
        let mut n = Notes::default();
        let s = 1_000_000_000;
        assert_eq!(
            n.add("task1/web", "one", 10 * s, Some(5)).unwrap().text,
            "one"
        );
        assert!(n.add("task1/web", "two", 10 * s + 1, None).is_none());
        assert!(n.add("task1/web", "three", 10 * s + s / 2, None).is_none());
        // Another source is not held back by the first.
        assert!(n.add("store", "installed edit", 10 * s + 2, None).is_some());
        let next = n.add("task1/web", "four", 11 * s, None).unwrap();
        assert_eq!(next.text, "four (and 2 more not shown)");
        assert_eq!(n.unread(), 3);
        let kept: alloc::vec::Vec<&str> = n.kept().map(|k| k.text.as_str()).collect();
        assert_eq!(
            kept,
            ["four (and 2 more not shown)", "installed edit", "one"]
        );
        n.read();
        assert_eq!(n.unread(), 0);
        assert!(n.add("store", "", 20 * s, None).is_none());
        assert!(n.add("store", "\n\n", 20 * s, None).is_none());
    }

    #[test]
    fn only_the_last_fifty_are_kept_and_text_is_one_clean_line() {
        let mut n = Notes::default();
        for i in 0..60u64 {
            n.add("a", &format!("note {i}"), i * 2 * GAP_NS, None);
        }
        assert_eq!(n.kept().count(), KEEP);
        assert_eq!(n.kept().next().unwrap().text, "note 59");
        assert_eq!(n.kept().last().unwrap().text, "note 10");
        assert_eq!(n.unread(), KEEP);
        assert_eq!(clean("a\tb\u{7}c\nsecond line"), "abc");
        let long = "é".repeat(150);
        let cut = clean(&long);
        assert_eq!(cut.len(), 200);
        assert_eq!(cut.chars().count(), 100);
    }

    #[test]
    fn text_wraps_onto_two_lines_and_is_cut_after() {
        let fits = |s: &str| s.chars().count() <= 10;
        assert_eq!(wrap("short", fits), ("short".into(), String::new()));
        assert_eq!(
            wrap("the page is there", fits),
            ("the page".into(), "is there".into())
        );
        assert_eq!(
            wrap("the page is there and more follows", fits),
            ("the page".into(), "is there…".into())
        );
        assert_eq!(
            wrap("abcdefghijklmnopqrstuvwxyz0123", fits),
            ("abcdefghij".into(), "klmnopqrs…".into())
        );
    }
}
