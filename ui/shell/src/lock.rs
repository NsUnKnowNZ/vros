//! The lock (docs/plans/M17.md §5). While locked the shell shows no
//! window (their surfaces are placed transparent, as a hidden task's
//! are), passes no key to any app, and puts a card on every output: the
//! time, the date and a line of dots for the password being typed.
//! `Enter` asks the host to check it; a wrong one waits one second,
//! then two, doubling up to thirty.
//!
//! This module holds the lock's state, the steps of `vros password` and
//! the card's drawing. [`crate::Shell`] owns the surfaces and the keys.

use alloc::format;
use alloc::string::String;
use vros_ui::text::{Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

use crate::{Fonts, SANS};

/// Most characters of a password.
pub const ENTRY_MAX: usize = 128;
/// Fewest characters of a new password.
pub const PASSWORD_MIN: usize = 4;
/// The wait after the first wrong password, and the longest wait.
pub const WAIT_NS: u64 = 1_000_000_000;
pub const WAIT_MAX_NS: u64 = 30_000_000_000;
/// The card's size, logical px.
pub const CARD_W: f32 = 360.0;

/// Wrong passwords in a row and when the next try is taken (shared by
/// the lock and `vros password`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tries {
    pub wrong: u32,
    pub retry_at: u64,
}

impl Tries {
    /// A wrong password at `now`: the wait that starts, in ns.
    pub fn wrong(&mut self, now: u64) -> u64 {
        let wait = WAIT_NS
            .checked_shl(self.wrong)
            .map_or(WAIT_MAX_NS, |w| w.min(WAIT_MAX_NS));
        self.wrong += 1;
        self.retry_at = now + wait;
        wait
    }

    /// Seconds still to wait at `now` (0: a try is taken).
    pub fn wait(&self, now: u64) -> u64 {
        self.retry_at.saturating_sub(now).div_ceil(1_000_000_000)
    }
}

/// The locked screen's state.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Lock {
    /// What has been typed.
    pub entry: String,
    /// What the card says under the dots.
    pub said: String,
    /// When the clock on the card next changes (monotonic ns), if the
    /// time is known.
    pub next_minute: Option<u64>,
}

/// What `vros password` asks for next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Current,
    New,
    Again,
}

/// `vros password` in the Command surface: the current password (when
/// one is set), then the new one twice; nothing typed is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// `vros password --off`: only the current one is asked.
    pub off: bool,
    pub stage: Stage,
    pub entry: String,
    /// The new password as first typed.
    pub first: String,
    pub said: String,
}

impl Ask {
    pub fn new(off: bool, has_password: bool) -> Self {
        Ask {
            off,
            stage: if has_password {
                Stage::Current
            } else {
                Stage::New
            },
            entry: String::new(),
            first: String::new(),
            said: String::new(),
        }
    }

    /// What the input line says while nothing is typed.
    pub fn prompt(&self) -> &'static str {
        match self.stage {
            Stage::Current => "Current password",
            Stage::New => "New password",
            Stage::Again => "New password again",
        }
    }
}

/// `n` dots, as a typed password shows.
pub fn dots(n: usize) -> String {
    "•".repeat(n)
}

/// The card's height for a scale, physical px.
pub fn card_height(t: &Tokens, scale: f32) -> i32 {
    let s = Scale(scale);
    2 * s.px(t.space[6])
        + s.px(t.scale.display.line_height)
        + s.px(t.scale.body.line_height)
        + s.px(t.space[5])
        + s.px(2.0 * t.space[3] + t.scale.body.line_height)
        + s.px(t.scale.small.line_height)
}

/// Where the clock's two lines are on the card (the part that changes by
/// itself), for a card `w` wide.
pub fn clock_rect(t: &Tokens, scale: f32, w: i32) -> Rect {
    let s = Scale(scale);
    Rect::new(
        0,
        s.px(t.space[6]),
        w,
        s.px(t.scale.display.line_height) + s.px(t.scale.body.line_height),
    )
}

/// Draws the lock card: `time` large, `date` under it, the entry line
/// with `typed` dots and the caret in task colour `hue`, and `said`.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    hue: usize,
    time: &str,
    date: &str,
    typed: usize,
    said: &str,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    let all = Rect::new(0, 0, w, h);
    c.clear(all);
    let radius = s.px(t.radius.large);
    c.fill_rounded(all, radius, Paint::from(&t.line.hairline));
    c.fill_rounded(
        Rect::new(1, 1, w - 2, h - 2),
        (radius - 1).max(0),
        Paint::from(&t.surface.overlay),
    );
    let pad = s.px(t.space[6]);
    let style = |ts: vros_ui::tokens::TypeStyle| Style {
        size: ts.size * scale,
        weight: ts.weight,
        tabular: true,
    };
    // A line of text centred in the card; its width.
    let mut centred = |c: &mut Canvas<'_>, top: i32, height: i32, st: Style, text: &str, paint| {
        let m = fonts.sans.metrics(st.size);
        let shaped = shape(&fonts.sans, text, st);
        let baseline = top + libm::roundf((height as f32 + m.ascent - m.descent) / 2.0) as i32;
        let x = (w as f32 - shaped.width) / 2.0;
        c.text(raster, SANS, &fonts.sans, st, &shaped, x, baseline, paint);
        (x, shaped.width)
    };
    let primary = Paint::from(&t.text.primary);
    let secondary = Paint::from(&t.text.secondary);
    let mut y = pad;
    let display_h = s.px(t.scale.display.line_height);
    centred(c, y, display_h, style(t.scale.display), time, primary);
    y += display_h;
    let body_h = s.px(t.scale.body.line_height);
    centred(c, y, body_h, style(t.scale.body), date, secondary);
    y += body_h + s.px(t.space[5]);
    // The entry line: a sunken field with the dots and the caret.
    let field_h = s.px(2.0 * t.space[3] + t.scale.body.line_height);
    let field = Rect::new(pad, y, w - 2 * pad, field_h);
    let r = s.px(t.radius.medium);
    c.fill_rounded(field, r, Paint::from(&t.line.hairline));
    c.fill_rounded(
        Rect::new(field.x + 1, field.y + 1, field.w - 2, field.h - 2),
        (r - 1).max(0),
        Paint::from(&t.surface.sunken),
    );
    let body = style(t.scale.body);
    let m = fonts.sans.metrics(body.size);
    // As many dots as fit; the caret after them.
    let room = (field.w - 2 * s.px(t.space[3])) as f32;
    let mut shown = typed;
    while shown > 0 && shape(&fonts.sans, &dots(shown), body).width > room {
        shown -= 1;
    }
    let (x, width) = if shown == 0 {
        if typed == 0 {
            centred(
                c,
                field.y,
                field.h,
                body,
                "Password",
                Paint::from(&t.text.muted),
            );
        }
        (w as f32 / 2.0, 0.0)
    } else {
        centred(c, field.y, field.h, body, &dots(shown), primary)
    };
    let caret_w = s.px(t.stroke_focus).max(1);
    let caret_h = libm::roundf(m.ascent + m.descent) as i32;
    let caret_x = if typed == 0 {
        field.x + s.px(t.space[3])
    } else {
        libm::roundf(x + width) as i32 + s.px(t.space[1])
    };
    c.fill(
        Rect::new(caret_x, field.y + (field.h - caret_h) / 2, caret_w, caret_h),
        Paint::from(&t.task.color(hue)),
    );
    y += field_h;
    let small_h = s.px(t.scale.small.line_height);
    if !said.is_empty() {
        centred(
            c,
            y + (h - pad - y - small_h).max(0) / 2,
            small_h,
            style(t.scale.small),
            said,
            Paint::from(&t.state.warn),
        );
    }
}

/// What the card says after a wrong password with `wait_ns` to wait.
pub fn wrong_text(wait_ns: u64) -> String {
    format!(
        "wrong password; next try in {} s",
        wait_ns.div_ceil(1_000_000_000)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_passwords_wait_longer_each_time_up_to_thirty_seconds() {
        let mut t = Tries::default();
        let s = 1_000_000_000;
        let waits: alloc::vec::Vec<u64> = (0..8).map(|_| t.wrong(100 * s) / s).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        assert_eq!(t.wait(100 * s), 30);
        assert_eq!(t.wait(129 * s + 1), 1);
        assert_eq!(t.wait(130 * s), 0);
        let mut many = Tries {
            wrong: 200,
            retry_at: 0,
        };
        assert_eq!(many.wrong(0), WAIT_MAX_NS);
        assert_eq!(wrong_text(4 * s), "wrong password; next try in 4 s");
    }

    #[test]
    fn the_steps_of_a_new_password() {
        assert_eq!(Ask::new(false, false).prompt(), "New password");
        assert_eq!(Ask::new(false, true).prompt(), "Current password");
        assert_eq!(Ask::new(true, true).stage, Stage::Current);
        assert_eq!(dots(3), "•••");
    }
}
