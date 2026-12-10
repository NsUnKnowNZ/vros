//! `vros-app`: what every package app with a window repeats
//! (docs/plans/M16.md §3). The shell starts it with `display`, `app` and
//! the boot archive (fonts); [`Window`] turns the shell's messages into
//! [`Input`] (keys, a new size, close) and keeps the theme's tokens, and
//! [`Painter`] draws text in the theme's type scale.
//!
//! An app waits in [`Window::next`] and draws only when something
//! changed: no timer, no thread, nothing while idle.
#![forbid(unsafe_code)]
// `std::os::vros::rt` is std's own dependency: its items need
// `rustc_private`.
#![feature(rustc_private)]

use platform_vros::{VrosPlatform, key_of};
use std::os::vros::rt::inputproto::Record;
use std::os::vros::rt::sys::{self, Handle};
use std::os::vros::rt::{Error as RtError, appproto, env, perm, signal};
use vros_archive::{Archive, Node};
use vros_ui::platform::{Event, Platform, SurfaceId};
pub use vros_ui::platform::{Key, modifier};
pub use vros_ui::text::{Font, Line, Rasterizer, Style, shape};
pub use vros_ui::tokens::{Color, Tokens};
pub use vros_ui::{Canvas, Paint, Rect, Scale};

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

pub mod widgets;

#[cfg(feature = "pictures")]
pub mod picture;

const KEY_APP: u64 = 1;
const KEY_WAKE: u64 = 2;

/// Wakes the window's [`Window::next`] from another thread (work done
/// there: a page arrived). Costs nothing until used.
#[derive(Debug, Clone, Copy)]
pub struct Waker(Handle);

impl Waker {
    /// Makes [`Window::next`] return [`Input::Wake`].
    pub fn wake(&self) {
        let _ = sys::object_signal(self.0, 0, signal::SIGNALED);
    }
}

/// Most bytes one `mo_read` or `mo_write` moves.
const MO_STEP: usize = 64 * 1024;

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

/// The two fonts of the boot archive.
pub struct Fonts {
    pub sans: Font<'static>,
    pub mono: Font<'static>,
}

fn fonts(mo: Handle) -> Result<Fonts, String> {
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|e| format!("cannot read the boot archive: {e:?}"))?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|e| format!("cannot map the boot archive: {e:?}"))?
        .leak();
    let archive = Archive::parse(bytes).ok_or("the boot archive is malformed")?;
    let font = |path: &[u8]| match archive.lookup(path) {
        Some(Node::File(f)) => Font::new(f.data).ok_or_else(|| String::from("not a font")),
        _ => Err(String::from("a font is missing from the boot archive")),
    };
    Ok(Fonts {
        sans: font(b"fonts/IBMPlexSans-Variable.ttf")?,
        mono: font(b"fonts/IBMPlexMono-Regular.ttf")?,
    })
}

/// An app's window.
pub struct Window {
    p: VrosPlatform,
    app: Handle,
    pub tokens: Tokens,
    fonts: Fonts,
    raster: Rasterizer,
    /// Surface, width, height, scale.
    surface: Option<(SurfaceId, u32, u32, f32)>,
    /// Inputs read but not yet returned.
    pending: std::collections::VecDeque<Input>,
    /// The shell's answer to the last `ask_paste`.
    pasted: Option<Result<String, String>>,
    /// The last left press: when and where (double clicks).
    last_press: Option<(std::time::Instant, i32, i32)>,
    /// The event behind [`Window::waker`], once asked for.
    wake: Option<Handle>,
}

impl Window {
    /// Connects to the display and the shell and says the title.
    pub fn open(title: &str) -> Result<Window, String> {
        let display = env::capability("display").ok_or("no display connection")?;
        let app = env::capability("app").ok_or("no channel to the shell")?;
        let fonts = fonts(env::capability("boot-archive").ok_or("no boot archive")?)?;
        let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
        p.watch(app, signal::READABLE | signal::PEER_CLOSED, KEY_APP)
            .map_err(|_| "cannot wait for the shell")?;
        let mut w = Window {
            p,
            app,
            tokens: Tokens::base(),
            fonts,
            raster: Rasterizer::new(),
            surface: None,
            pending: std::collections::VecDeque::new(),
            pasted: None,
            last_press: None,
            wake: None,
        };
        w.set_title(title);
        Ok(w)
    }

    /// The title the shell shows on the window's strip.
    pub fn set_title(&mut self, title: &str) {
        let mut m = Vec::from(appproto::TITLE.to_le_bytes());
        m.extend_from_slice(title.as_bytes());
        m.truncate(appproto::MAX);
        let _ = sys::channel_send(self.app, &m, &[]);
    }

    /// Makes `text` the clipboard (M17). False if it is over
    /// `CLIPBOARD_MAX` bytes or could not be handed over.
    pub fn copy(&mut self, text: &str) -> bool {
        if text.len() > appproto::CLIPBOARD_MAX {
            return false;
        }
        let mut m = Vec::from(appproto::COPY.to_le_bytes());
        m.extend_from_slice(&(text.len() as u32).to_le_bytes());
        if text.is_empty() {
            return sys::channel_send(self.app, &m, &[]).is_ok();
        }
        let Ok(mo) = sys::mo_create(text.len() as u64) else {
            return false;
        };
        let written = text
            .as_bytes()
            .chunks(MO_STEP)
            .enumerate()
            .all(|(i, c)| sys::mo_write(mo, (i * MO_STEP) as u64, c).is_ok());
        if written && sys::channel_send(self.app, &m, &[mo]).is_ok() {
            true
        } else {
            let _ = sys::handle_close(mo);
            false
        }
    }

    /// Shows a notification (M17): one line, cut at `NOTIFY_MAX` bytes.
    /// The shell names the app on it and shows at most one a second.
    pub fn notify(&mut self, text: &str) {
        let line = text.lines().next().unwrap_or("");
        let mut end = line.len().min(appproto::NOTIFY_MAX);
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        let mut m = Vec::from(appproto::NOTIFY.to_le_bytes());
        m.extend_from_slice(&line.as_bytes()[..end]);
        let _ = sys::channel_send(self.app, &m, &[]);
    }

    /// Asks the shell for the clipboard. Call it on the key press that
    /// pastes: the shell answers only the focused window, just after a
    /// key went to it. The answer comes as [`Input::Pasted`].
    pub fn ask_paste(&mut self) {
        let _ = sys::channel_send(self.app, &appproto::PASTE.to_le_bytes(), &[]);
    }

    /// Takes the shell's answer to [`Window::ask_paste`]: the text, or
    /// why the shell refused.
    pub fn pasted(&mut self) -> Option<Result<String, String>> {
        self.pasted.take()
    }

    /// Width, height (pixels) and scale; (0, 0, 1) before the shell
    /// gave a size.
    pub fn size(&self) -> (i32, i32, f32) {
        self.surface
            .map_or((0, 0, 1.0), |(_, w, h, s)| (w as i32, h as i32, s))
    }

    /// Waits for the next input (until `deadline` on the clock, if given;
    /// `None` when it passes).
    pub fn next(&mut self, deadline: Option<u64>) -> Option<Input> {
        loop {
            if let Some(i) = self.pending.pop_front() {
                return Some(i);
            }
            match self.p.next_event(deadline) {
                Some(Event::Wake(KEY_APP)) => self.shell_messages(),
                Some(Event::Wake(KEY_WAKE)) => {
                    if let Some(h) = self.wake {
                        let _ = sys::object_signal(h, signal::SIGNALED, 0);
                    }
                    return Some(Input::Wake);
                }
                Some(Event::Close) => return Some(Input::Close),
                Some(_) => {}
                None => return None,
            }
        }
    }

    /// A handle a thread can wake this window's [`Window::next`] with.
    pub fn waker(&mut self) -> Result<Waker, String> {
        if let Some(h) = self.wake {
            return Ok(Waker(h));
        }
        let h = sys::event_create().map_err(|e| format!("cannot make an event: {e:?}"))?;
        self.p
            .watch(h, signal::SIGNALED, KEY_WAKE)
            .map_err(|_| "cannot wait for the event")?;
        self.wake = Some(h);
        Ok(Waker(h))
    }

    /// Reads every waiting message from the shell into `pending`.
    fn shell_messages(&mut self) {
        let mut buf = [0u8; appproto::MAX];
        loop {
            let mut handles = [0; 1];
            let got = match sys::channel_recv(self.app, &mut buf, &mut handles, 1) {
                Ok(got) => got,
                Err(RtError::ShouldWait | RtError::TimedOut) => return,
                Err(_) => {
                    self.pending.push_back(Input::Close);
                    return;
                }
            };
            let Some((kind, body)) = buf[..got.bytes].split_first_chunk::<4>() else {
                continue;
            };
            let input = match u32::from_le_bytes(*kind) {
                appproto::KEY => body
                    .first_chunk::<{ Record::SIZE }>()
                    .map(|r| key_of(&Record::decode(r)))
                    .filter(|k| k.pressed)
                    .map(Input::Key),
                appproto::SIZE if body.len() >= 12 => {
                    let w = |i: usize| {
                        u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]])
                    };
                    let (width, height, scale) = (w(0), w(4), w(8) as f32 / 1000.0);
                    if width == 0 || height == 0 {
                        None
                    } else {
                        if let Some((old, ..)) = self.surface.take() {
                            let _ = self.p.destroy_surface(old);
                        }
                        match self.p.create_surface(width, height, true) {
                            Ok(id) => {
                                self.surface = Some((id, width, height, scale));
                                Some(Input::Redraw)
                            }
                            Err(_) => None,
                        }
                    }
                }
                appproto::THEME if body.len() >= 4 && got.handles == 1 => {
                    let len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                    platform_vros::theme_tokens(handles[0], len).map(|t| {
                        self.tokens = t;
                        Input::Redraw
                    })
                }
                appproto::CLOSE => Some(Input::Close),
                appproto::POINTER if body.len() >= appproto::pointer::SIZE => {
                    let i = |at: usize| {
                        i32::from_le_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]])
                    };
                    let kind = match body[0] {
                        appproto::pointer::MOVE => Some(PointerKind::Move),
                        appproto::pointer::DOWN => Some(PointerKind::Down),
                        appproto::pointer::UP => Some(PointerKind::Up),
                        appproto::pointer::WHEEL => Some(PointerKind::Wheel),
                        appproto::pointer::LEAVE => Some(PointerKind::Leave),
                        _ => None,
                    };
                    kind.map(|kind| {
                        let mut e = Pointer {
                            kind,
                            button: body[1],
                            modifiers: body[2],
                            x: i(4),
                            y: i(8),
                            dy: i(12),
                            clicks: 0,
                        };
                        if e.pressed() {
                            let now = std::time::Instant::now();
                            let near = |a: i32, b: i32| (a - b).abs() <= 6;
                            let double = self.last_press.is_some_and(|(t, x, y)| {
                                now.duration_since(t) <= DOUBLE_CLICK
                                    && near(x, e.x)
                                    && near(y, e.y)
                            });
                            e.clicks = if double { 2 } else { 1 };
                            self.last_press = (!double).then_some((now, e.x, e.y));
                        }
                        Input::Pointer(e)
                    })
                }
                appproto::CLIPBOARD if body.len() >= 4 => {
                    let len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
                    let text = if len == 0 {
                        Some(String::new())
                    } else if got.handles == 1 && len <= appproto::CLIPBOARD_MAX {
                        let mut bytes = vec![0u8; len];
                        let read = bytes.chunks_mut(MO_STEP).enumerate().all(|(i, c)| {
                            sys::mo_read(handles[0], (i * MO_STEP) as u64, c).is_ok()
                        });
                        read.then(|| String::from_utf8(bytes).ok()).flatten()
                    } else {
                        None
                    };
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                    self.pasted =
                        Some(text.ok_or_else(|| String::from("the clipboard could not be read")));
                    Some(Input::Pasted)
                }
                appproto::REFUSED => {
                    self.pasted = Some(Err(String::from_utf8_lossy(body).into_owned()));
                    Some(Input::Pasted)
                }
                _ => {
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                    None
                }
            };
            if let Some(i) = input {
                match (self.pending.back_mut(), i) {
                    // One redraw stands for several.
                    (Some(Input::Redraw), Input::Redraw) => {}
                    // Only the last place of a moving pointer matters,
                    // and wheel steps add up.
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
                    _ => self.pending.push_back(i),
                }
            }
        }
    }

    /// Draws the whole window with `f` and shows it at the next frame.
    pub fn paint(&mut self, f: impl FnOnce(&mut Painter<'_, '_>)) {
        let Some((id, w, h, scale)) = self.surface else {
            return;
        };
        let (t, fonts, raster) = (&self.tokens, &self.fonts, &mut self.raster);
        let mut f = Some(f);
        let _ = self
            .p
            .draw(id, &[Rect::new(0, 0, w as i32, h as i32)], &mut |c| {
                if let Some(f) = f.take() {
                    let mut p = Painter {
                        c,
                        t,
                        scale,
                        fonts,
                        raster,
                    };
                    f(&mut p);
                }
            });
        self.p.request_frame();
    }
}

/// Runs a command line in the shell over the `control` capability (the
/// package needs permission `control`): its answer, or why not.
pub fn control_line(line: &str) -> Result<String, String> {
    let control = env::capability("control").ok_or("no control permission")?;
    let mut buf = vec![0u8; std::os::vros::rt::MESSAGE_BYTES_MAX];
    if line.len() > buf.len() {
        return Err("line too long".into());
    }
    buf[..line.len()].copy_from_slice(line.as_bytes());
    let got = sys::channel_call(
        control,
        &mut buf,
        line.len(),
        &mut [],
        0,
        std::os::vros::rt::clock_ns() + 10_000_000_000,
    )
    .map_err(|e| format!("the shell did not answer ({e:?})"))?;
    let (status, text) = buf[..got.bytes]
        .split_first_chunk::<4>()
        .ok_or("malformed answer")?;
    let text = String::from_utf8_lossy(text).into_owned();
    if i32::from_le_bytes(*status) == 0 {
        Ok(text)
    } else {
        Err(text)
    }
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
