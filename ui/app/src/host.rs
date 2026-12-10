//! The window on Windows, Linux and macOS: a `winit` window whose
//! pixels are shown by `softbuffer`. It gives the app the same inputs
//! as the shell does inside VROS, so an app is one program for both.
//!
//! The clipboard is the desktop's, reached through the small programs
//! every desktop has for it (`clip` and PowerShell on Windows, `pbcopy`
//! on macOS, `wl-copy`, `xclip` or `xsel` on Linux): no extra library,
//! at the price of starting a program for each copy and paste.

use crate::{DOUBLE_CLICK, Fonts, Input, Painter, Pointer, PointerKind, queue, usage};
use std::collections::VecDeque;
use std::io::Write;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use vros_ui::Canvas;
use vros_ui::platform::{Key, modifier};
use vros_ui::text::{Font, Rasterizer};
use vros_ui::tokens::Tokens;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::platform::pump_events::EventLoopExtPumpEvents;
use winit::window::WindowId;

static SANS: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");
static MONO: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf");

/// The window's size when it opens, in the desktop's own units.
const OPEN_SIZE: (f64, f64) = (1200.0, 820.0);

static START: OnceLock<Instant> = OnceLock::new();
static PROXY: OnceLock<EventLoopProxy<()>> = OnceLock::new();

/// The clock [`Window::next`] takes its deadline on, in nanoseconds.
pub fn clock_ns() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Wakes the window's [`Window::next`] from another thread.
#[derive(Debug, Clone, Copy)]
pub struct Waker(());

impl Waker {
    /// Makes [`Window::next`] return [`Input::Wake`].
    pub fn wake(&self) {
        if let Some(p) = PROXY.get() {
            let _ = p.send_event(());
        }
    }
}

/// Only inside VROS is there a shell to give a command line to.
pub fn control_line(_line: &str) -> Result<String, String> {
    Err("there is no VROS shell here".into())
}

/// What winit tells, gathered until [`Window::next`] is asked.
struct App {
    title: String,
    window: Option<Rc<winit::window::Window>>,
    surface: Option<softbuffer::Surface<Rc<winit::window::Window>, Rc<winit::window::Window>>>,
    failed: Option<String>,
    pending: VecDeque<Input>,
    modifiers: u8,
    /// Where the pointer is, in pixels.
    at: (i32, i32),
    /// Width, height in pixels; the desktop's scale.
    size: (u32, u32),
    scale: f32,
    /// The size changed: the app must draw again.
    resized: bool,
    /// The desktop wants the picture shown again.
    expose: bool,
    last_press: Option<(Instant, i32, i32)>,
    /// Parts of a wheel notch that a touchpad sent.
    wheel: f64,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = winit::window::Window::default_attributes()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(OPEN_SIZE.0, OPEN_SIZE.1));
        let made = (|| {
            let window = Rc::new(
                event_loop
                    .create_window(attributes)
                    .map_err(|e| e.to_string())?,
            );
            let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
            let surface =
                softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
            Ok::<_, String>((window, surface))
        })();
        match made {
            Ok((window, surface)) => {
                let s = window.inner_size();
                self.size = (s.width, s.height);
                self.scale = window.scale_factor() as f32;
                self.window = Some(window);
                self.surface = Some(surface);
                self.resized = true;
            }
            Err(e) => self.failed = Some(e),
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, _: ()) {
        if self.pending.back() != Some(&Input::Wake) {
            self.pending.push_back(Input::Wake);
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                self.pending.push_back(Input::Close);
            }
            WindowEvent::RedrawRequested => self.expose = true,
            WindowEvent::Resized(PhysicalSize { width, height }) => {
                if (width, height) != self.size {
                    self.size = (width, height);
                    self.resized = true;
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.scale = scale_factor as f32;
                self.resized = true;
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.modifiers = [
                    (s.shift_key(), modifier::SHIFT),
                    (s.control_key(), modifier::CTRL),
                    (s.alt_key(), modifier::ALT),
                    (s.super_key(), modifier::SUPER),
                ]
                .iter()
                .filter(|(on, _)| *on)
                .fold(0, |a, (_, b)| a | b);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if !event.state.is_pressed() {
                    return;
                }
                let commands = modifier::CTRL | modifier::ALT | modifier::SUPER;
                let ch = event
                    .text
                    .as_ref()
                    .and_then(|t| t.chars().next())
                    .filter(|c| !c.is_control() && self.modifiers & commands == 0);
                let usage = match event.physical_key {
                    PhysicalKey::Code(code) => usage_of(code),
                    PhysicalKey::Unidentified(_) => None,
                };
                // A key that types something counts even if this table
                // does not know where it sits on the keyboard.
                if usage.is_none() && ch.is_none() {
                    return;
                }
                self.pending.push_back(Input::Key(Key {
                    usage: usage.unwrap_or(0),
                    pressed: true,
                    repeat: event.repeat,
                    modifiers: self.modifiers,
                    ch,
                    time_ns: clock_ns(),
                }));
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.at = (position.x as i32, position.y as i32);
                self.pointer(PointerKind::Move, 0, 0);
            }
            WindowEvent::CursorLeft { .. } => self.pointer(PointerKind::Leave, 0, 0),
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 3,
                    _ => return,
                };
                let kind = match state.is_pressed() {
                    true => PointerKind::Down,
                    false => PointerKind::Up,
                };
                self.pointer(kind, button, 0);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let notches = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                    MouseScrollDelta::PixelDelta(p) => p.y / (40.0 * f64::from(self.scale)),
                };
                self.wheel += notches;
                let whole = self.wheel.trunc();
                if whole != 0.0 {
                    self.wheel -= whole;
                    self.pointer(PointerKind::Wheel, 0, whole as i32);
                }
            }
            _ => {}
        }
    }
}

impl App {
    fn pointer(&mut self, kind: PointerKind, button: u8, dy: i32) {
        let mut e = Pointer {
            kind,
            button,
            modifiers: self.modifiers,
            x: self.at.0,
            y: self.at.1,
            dy,
            clicks: 0,
        };
        if e.pressed() {
            let now = Instant::now();
            let near = |a: i32, b: i32| (a - b).abs() <= 6;
            let double = self.last_press.is_some_and(|(t, x, y)| {
                now.duration_since(t) <= DOUBLE_CLICK && near(x, e.x) && near(y, e.y)
            });
            e.clicks = if double { 2 } else { 1 };
            self.last_press = (!double).then_some((now, e.x, e.y));
        }
        queue(&mut self.pending, Input::Pointer(e));
    }
}

/// Where a key sits, as a HID usage (keyboard page).
fn usage_of(code: KeyCode) -> Option<u16> {
    use KeyCode::*;
    let letters = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    let digits = [
        Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9, Digit0,
    ];
    let functions = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
    if let Some(i) = letters.iter().position(|&k| k == code) {
        return Some(usage::A + i as u16);
    }
    if let Some(i) = digits.iter().position(|&k| k == code) {
        return Some(0x1E + i as u16);
    }
    if let Some(i) = functions.iter().position(|&k| k == code) {
        return Some(usage::F1 + i as u16);
    }
    Some(match code {
        Enter | NumpadEnter => usage::ENTER,
        Escape => usage::ESCAPE,
        Backspace => usage::BACKSPACE,
        Tab => usage::TAB,
        Space => usage::SPACE,
        Minus => usage::MINUS,
        Equal => usage::EQUAL,
        BracketLeft => 0x2F,
        BracketRight => 0x30,
        Backslash => 0x31,
        Semicolon => 0x33,
        Quote => 0x34,
        Backquote => 0x35,
        Comma => 0x36,
        Period => 0x37,
        Slash => 0x38,
        Insert => 0x49,
        Home => usage::HOME,
        PageUp => usage::PAGE_UP,
        Delete => usage::DELETE,
        End => usage::END,
        PageDown => usage::PAGE_DOWN,
        ArrowRight => usage::RIGHT,
        ArrowLeft => usage::LEFT,
        ArrowDown => usage::DOWN,
        ArrowUp => usage::UP,
        ControlLeft => 0xE0,
        ShiftLeft => 0xE1,
        AltLeft => 0xE2,
        SuperLeft => 0xE3,
        ControlRight => 0xE4,
        ShiftRight => 0xE5,
        AltRight => 0xE6,
        SuperRight => 0xE7,
        _ => return None,
    })
}

/// An app's window.
pub struct Window {
    event_loop: EventLoop<()>,
    app: App,
    pub tokens: Tokens,
    fonts: Fonts,
    raster: Rasterizer,
    /// The picture last drawn, `width` pixels a row.
    pixels: Vec<u32>,
    /// The size the picture was drawn at.
    drawn: (u32, u32),
    pasted: Option<Result<String, String>>,
    /// What was copied last, for a desktop with no clipboard program.
    copied: String,
}

impl Window {
    /// Opens a window with this title.
    pub fn open(title: &str) -> Result<Window, String> {
        let _ = clock_ns();
        let mut event_loop =
            EventLoop::new().map_err(|e| format!("no desktop to open a window on: {e}"))?;
        let _ = PROXY.set(event_loop.create_proxy());
        let mut app = App {
            title: title.into(),
            window: None,
            surface: None,
            failed: None,
            pending: VecDeque::new(),
            modifiers: 0,
            at: (0, 0),
            size: (0, 0),
            scale: 1.0,
            resized: false,
            expose: false,
            last_press: None,
            wheel: 0.0,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.window.is_none() && app.failed.is_none() && Instant::now() < deadline {
            let _ = event_loop.pump_app_events(Some(Duration::from_millis(50)), &mut app);
        }
        if let Some(e) = app.failed {
            return Err(format!("the window did not open: {e}"));
        }
        if app.window.is_none() {
            return Err("the window did not open".into());
        }
        let font = |data: &'static [u8]| Font::new(data).ok_or("a built-in font is damaged");
        Ok(Window {
            event_loop,
            app,
            tokens: Tokens::base(),
            fonts: Fonts {
                sans: font(SANS)?,
                mono: font(MONO)?,
            },
            raster: Rasterizer::new(),
            pixels: Vec::new(),
            drawn: (0, 0),
            pasted: None,
            copied: String::new(),
        })
    }

    /// The title on the window's frame.
    pub fn set_title(&mut self, title: &str) {
        if let Some(w) = &self.app.window {
            w.set_title(title);
        }
    }

    /// Makes `text` the clipboard. False if the desktop did not take it
    /// (it is then still what this window pastes).
    pub fn copy(&mut self, text: &str) -> bool {
        self.copied = text.into();
        clipboard_write(text)
    }

    /// Something the user should know: on a desktop, a line on the
    /// program's output.
    pub fn notify(&mut self, text: &str) {
        println!("{}", text.lines().next().unwrap_or(""));
    }

    /// Asks for the clipboard. The answer comes as [`Input::Pasted`].
    pub fn ask_paste(&mut self) {
        let text = clipboard_read().unwrap_or_else(|| self.copied.clone());
        self.pasted = Some(Ok(text));
        self.app.pending.push_back(Input::Pasted);
    }

    /// Takes the answer to [`Window::ask_paste`].
    pub fn pasted(&mut self) -> Option<Result<String, String>> {
        self.pasted.take()
    }

    /// Width, height (pixels) and scale.
    pub fn size(&self) -> (i32, i32, f32) {
        (
            self.app.size.0 as i32,
            self.app.size.1 as i32,
            self.app.scale,
        )
    }

    /// Waits for the next input (until `deadline` on [`clock_ns`], if
    /// given; `None` when it passes).
    pub fn next(&mut self, deadline: Option<u64>) -> Option<Input> {
        loop {
            if self.app.resized {
                self.app.resized = false;
                self.app.expose = false;
                if self.app.size.0 > 0 && self.app.size.1 > 0 {
                    return Some(Input::Redraw);
                }
            }
            if self.app.expose {
                self.app.expose = false;
                self.present();
            }
            if let Some(i) = self.app.pending.pop_front() {
                return Some(i);
            }
            let now = clock_ns();
            let wait = match deadline {
                Some(d) if d <= now => return None,
                Some(d) => Duration::from_nanos(d - now).min(Duration::from_millis(500)),
                None => Duration::from_millis(500),
            };
            let _ = self.event_loop.pump_app_events(Some(wait), &mut self.app);
        }
    }

    /// A handle a thread can wake this window's [`Window::next`] with.
    pub fn waker(&mut self) -> Result<Waker, String> {
        Ok(Waker(()))
    }

    /// Draws the whole window with `f` and shows it.
    pub fn paint(&mut self, f: impl FnOnce(&mut Painter<'_, '_>)) {
        let (w, h) = self.app.size;
        if w == 0 || h == 0 {
            return;
        }
        self.pixels.resize(w as usize * h as usize, 0);
        self.drawn = (w, h);
        if let Some(mut c) = Canvas::new(&mut self.pixels, w, h, w as usize) {
            let mut p = Painter {
                c: &mut c,
                t: &self.tokens,
                scale: self.app.scale,
                fonts: &self.fonts,
                raster: &mut self.raster,
            };
            f(&mut p);
        }
        self.present();
    }

    /// Shows the picture last drawn.
    fn present(&mut self) {
        let (w, h) = self.drawn;
        let Some(surface) = &mut self.app.surface else {
            return;
        };
        let (Ok(nw), Ok(nh)) = (w.try_into(), h.try_into()) else {
            return;
        };
        if surface.resize(nw, nh).is_err() {
            return;
        }
        if let Ok(mut buffer) = surface.buffer_mut() {
            // softbuffer wants 0x00RRGGBB.
            for (dst, src) in buffer.iter_mut().zip(&self.pixels) {
                *dst = src & 0x00FF_FFFF;
            }
            let _ = buffer.present();
        }
    }
}

/// Runs a program with `input` on its standard input; whether it took
/// it.
fn feed(program: &str, args: &[&str], input: &[u8]) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let wrote = child
        .stdin
        .take()
        .is_some_and(|mut s| s.write_all(input).is_ok());
    child.wait().is_ok_and(|s| s.success()) && wrote
}

/// What a program writes, if it ran and ended well.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn clipboard_write(text: &str) -> bool {
    if cfg!(windows) {
        // `clip` takes UTF-16 when it starts with the byte order mark.
        let mut bytes = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        feed("clip", &[], &bytes)
    } else if cfg!(target_os = "macos") {
        feed("pbcopy", &[], text.as_bytes())
    } else {
        feed("wl-copy", &[], text.as_bytes())
            || feed("xclip", &["-selection", "clipboard"], text.as_bytes())
            || feed("xsel", &["--clipboard", "--input"], text.as_bytes())
    }
}

fn clipboard_read() -> Option<String> {
    let text = if cfg!(windows) {
        output(
            "powershell",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-Clipboard -Raw",
            ],
        )
    } else if cfg!(target_os = "macos") {
        output("pbpaste", &[])
    } else {
        output("wl-paste", &["--no-newline"])
            .or_else(|| output("xclip", &["-selection", "clipboard", "-o"]))
            .or_else(|| output("xsel", &["--clipboard", "--output"]))
    }?;
    // PowerShell ends what it prints with a line end.
    Some(match cfg!(windows) {
        true => text.trim_end_matches(['\r', '\n']).replace("\r\n", "\n"),
        false => text,
    })
}
