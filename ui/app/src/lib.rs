//! `vros-app`: what every app with a window repeats
//! (docs/plans/M16.md §3). [`Window`] turns what happens to the window
//! into [`Input`] (keys, the pointer, a new size, close) and keeps the
//! theme's tokens, and [`Painter`] draws text in the theme's type scale.
//!
//! There are two windows behind the one name. Inside VROS the shell
//! starts the app with `display`, `app` and the boot archive (fonts),
//! and the window is a surface the shell places (`vros.rs`). On Windows,
//! Linux and macOS it is a window of that desktop, through `winit` and
//! `softbuffer` (`host.rs`); the fonts are part of the program.
//!
//! An app waits in [`Window::next`] and draws only when something
//! changed: no timer, no thread, nothing while idle.
#![forbid(unsafe_code)]
// `std::os::vros::rt` is std's own dependency: its items need
// `rustc_private`.
#![cfg_attr(target_os = "vros", feature(rustc_private))]

pub use vros_ui::platform::{Key, modifier};
pub use vros_ui::text::{Font, Line, Rasterizer, Style, shape};
pub use vros_ui::tokens::{Color, Tokens};
pub use vros_ui::{Canvas, Paint, Rect, Scale};

#[cfg(not(target_os = "vros"))]
mod host;
#[cfg(target_os = "vros")]
mod vros;

#[cfg(not(target_os = "vros"))]
pub use host::{Waker, Window, clock_ns, control_line};
#[cfg(target_os = "vros")]
pub use vros::{Waker, Window, clock_ns, control_line};

/// HID usages apps read.
pub mod usage {
    pub const ENTER: u16 = 0x28;
    pub const ESCAPE: u16 = 0x29;
    pub const BACKSPACE: u16 = 0x2A;
    pub const TAB: u16 = 0x2B;
    pub const DELETE: u16 = 0x4C;
    pub const HOME: u16 = 0x4A;
    pub const PAGE_UP: u16 = 0x4B;
    pub const END: u16 = 0x4D;
    pub const PAGE_DOWN: u16 = 0x4E;
    pub const RIGHT: u16 = 0x4F;
    pub const LEFT: u16 = 0x50;
    pub const DOWN: u16 = 0x51;
    pub const UP: u16 = 0x52;
    pub const F5: u16 = 0x3E;
    pub const F1: u16 = 0x3A;
    pub const F2: u16 = 0x3B;
    pub const F3: u16 = 0x3C;
    pub const SPACE: u16 = 0x2C;
    pub const MINUS: u16 = 0x2D;
    pub const EQUAL: u16 = 0x2E;
    pub const A: u16 = 0x04;
    pub const Z: u16 = 0x1D;
}

/// The letter of a key held with `Ctrl` (`a`-`z`), whatever the keymap
/// gives it: `Ctrl+S` is `Some('s')`.
pub fn ctrl_letter(k: &Key) -> Option<char> {
    (k.modifiers & modifier::CTRL != 0 && (usage::A..=usage::Z).contains(&k.usage))
        .then(|| char::from(b'a' + (k.usage - usage::A) as u8))
}

/// What the pointer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    Move,
    /// A button went down.
    Down,
    /// A button went up (also outside the window, after a press in it).
    Up,
    /// The wheel turned `dy` notches.
    Wheel,
    /// The pointer left the window.
    Leave,
}

/// The pointer over the window (from the shell, `appproto::POINTER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub kind: PointerKind,
    /// 1 left, 2 right, 3 middle (presses and releases).
    pub button: u8,
    /// Modifier keys held.
    pub modifiers: u8,
    /// Pixels from the window's top left corner.
    pub x: i32,
    pub y: i32,
    /// Wheel notches: positive is away from the user (the view moves
    /// up).
    pub dy: i32,
    /// For a press: 2 when it is the second of a double click.
    pub clicks: u8,
}

impl Pointer {
    /// A press of the left button.
    pub fn pressed(&self) -> bool {
        self.kind == PointerKind::Down && self.button == 1
    }
}

/// Two presses this close in time and place are a double click.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(500);

/// Adds `i` to the inputs waiting, folding it into the last where one
/// can stand for both.
fn queue(pending: &mut std::collections::VecDeque<Input>, i: Input) {
    match (pending.back_mut(), i) {
        // One redraw stands for several.
        (Some(Input::Redraw), Input::Redraw) => {}
        // Only the last place of a moving pointer matters, and wheel
        // steps add up.
        (Some(Input::Pointer(last)), Input::Pointer(e))
            if last.kind == PointerKind::Move && e.kind == PointerKind::Move =>
        {
            *last = e;
        }
        (Some(Input::Pointer(last)), Input::Pointer(e))
            if last.kind == PointerKind::Wheel && e.kind == PointerKind::Wheel =>
        {
            last.dy += e.dy;
            (last.x, last.y) = (e.x, e.y);
        }
        _ => pending.push_back(i),
    }
}

pub mod widgets;

#[cfg(feature = "pictures")]
pub mod picture;

/// What happened to the window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    /// A key went down (or repeats).
    Key(Key),
    /// A new size or theme: draw everything again.
    Redraw,
    /// The window was closed (`Super+W`, `vros close`): end.
    Close,
    /// The shell answered [`Window::ask_paste`]: [`Window::pasted`] has
    /// the clipboard's text, or why it was refused.
    Pasted,
    /// The pointer moved, a button or the wheel.
    Pointer(Pointer),
    /// A [`Waker`] was used: work in another thread has something.
    Wake,
}

/// The two fonts apps draw with.
pub struct Fonts {
    pub sans: Font<'static>,
    pub mono: Font<'static>,
}

/// Which font.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Sans,
    Mono,
}

/// Which step of the theme's type scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Small,
    Body,
    Strong,
    Title,
    Heading,
}

/// Draws one frame of a window.
pub struct Painter<'a, 'c> {
    pub c: &'a mut Canvas<'c>,
    pub t: &'a Tokens,
    pub scale: f32,
    fonts: &'a Fonts,
    raster: &'a mut Rasterizer,
}

impl Painter<'_, '_> {
    /// Logical pixels to pixels.
    pub fn px(&self, v: f32) -> i32 {
        Scale(self.scale).px(v)
    }

    pub fn width(&self) -> i32 {
        self.c.width()
    }

    pub fn height(&self) -> i32 {
        self.c.height()
    }

    /// The style of a type-scale step at this scale.
    pub fn style(&self, size: Size) -> Style {
        let s = &self.t.scale;
        let st = match size {
            Size::Small => &s.small,
            Size::Body => &s.body,
            Size::Strong => &s.strong,
            Size::Title => &s.title,
            Size::Heading => &s.heading,
        };
        Style {
            size: st.size * self.scale,
            weight: st.weight,
            tabular: false,
        }
    }

    /// The height of one line of `size` text (with a little space).
    pub fn line(&self, size: Size) -> i32 {
        let s = &self.t.scale;
        let st = match size {
            Size::Small => &s.small,
            Size::Body => &s.body,
            Size::Strong => &s.strong,
            Size::Title => &s.title,
            Size::Heading => &s.heading,
        };
        self.px(st.line_height + self.t.space[1])
    }

    fn font(&self, face: Face) -> &Font<'static> {
        match face {
            Face::Sans => &self.fonts.sans,
            Face::Mono => &self.fonts.mono,
        }
    }

    /// How wide `s` is.
    pub fn measure(&self, face: Face, size: Size, s: &str) -> f32 {
        shape(self.font(face), s, self.style(size)).width
    }

    /// The advance of one monospace cell.
    pub fn cell(&self, size: Size) -> f32 {
        self.measure(Face::Mono, size, "M")
    }

    /// Draws `s` in a line box of `self.line(size)` whose top is `top`;
    /// returns its width.
    pub fn text(&mut self, face: Face, size: Size, x: f32, top: i32, s: &str, paint: Paint) -> f32 {
        let st = self.style(size);
        let line_h = self.line(size);
        let font = match face {
            Face::Sans => &self.fonts.sans,
            Face::Mono => &self.fonts.mono,
        };
        let m = font.metrics(st.size);
        let shaped = shape(font, s, st);
        let b = top + libm::roundf((line_h as f32 + m.ascent - m.descent) / 2.0) as i32;
        let id = usize::from(face == Face::Mono);
        self.c.text(self.raster, id, font, st, &shaped, x, b, paint);
        shaped.width
    }

    /// How wide `s` is at `px` pixels per em and a weight of 100 to
    /// 900 (for text at sizes of its own, as a web page's).
    pub fn measure_px(&self, face: Face, px: f32, weight: f32, s: &str) -> f32 {
        let st = Style {
            size: px,
            weight,
            tabular: false,
        };
        shape(self.font(face), s, st).width
    }

    /// How far text at `px` pixels per em reaches above and below its
    /// baseline.
    pub fn metrics_px(&self, face: Face, px: f32) -> (f32, f32) {
        let m = self.font(face).metrics(px);
        (m.ascent, m.descent)
    }

    /// Draws `s` at `px` pixels per em with its baseline at `base`;
    /// returns its width.
    #[allow(clippy::too_many_arguments)]
    pub fn text_px(
        &mut self,
        face: Face,
        px: f32,
        weight: f32,
        x: f32,
        base: i32,
        s: &str,
        paint: Paint,
    ) -> f32 {
        let st = Style {
            size: px,
            weight,
            tabular: false,
        };
        let font = match face {
            Face::Sans => &self.fonts.sans,
            Face::Mono => &self.fonts.mono,
        };
        let shaped = shape(font, s, st);
        let id = usize::from(face == Face::Mono);
        self.c
            .text(self.raster, id, font, st, &shaped, x, base, paint);
        shaped.width
    }

    pub fn fill(&mut self, r: Rect, paint: Paint) {
        self.c.fill(r, paint);
    }

    pub fn fill_rounded(&mut self, r: Rect, radius: f32, paint: Paint) {
        let rad = self.px(radius);
        self.c.fill_rounded(r, rad, paint);
    }

    pub fn clip(&mut self, r: Rect) {
        self.c.set_clip(r);
    }

    /// Paints from theme colours.
    pub fn paint(c: &Color) -> Paint {
        Paint::from(c)
    }
}
