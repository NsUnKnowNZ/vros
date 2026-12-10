//! [`Platform`] on the development machine (ARCHITECTURE.md §9.3), so a
//! VROS UI component can be run and looked at in a window on Windows or
//! Linux: a `winit` window whose pixels come from `softbuffer`. Surfaces
//! are composed with the same code as the display service's
//! (`vros_ui::compose`), over the same background, so the window shows
//! what VROS shows. Host-only: `cargo xtask lint` checks that no image
//! crate depends on this crate, `winit` or `softbuffer`.
//!
//! [`HostPlatform::headless`] composes without a window, for tests.
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};
use vros_ui::compose::{Damage, Layer, compose};
use vros_ui::platform::{Error, Event, Key, Output, Placement, Platform, SurfaceId, modifier};
use vros_ui::{Canvas, Paint, Rect};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::platform::pump_events::EventLoopExtPumpEvents;
use winit::window::{Window, WindowId};

const PERIOD: Duration = Duration::from_nanos(16_666_667);

struct Surface {
    width: u32,
    height: u32,
    opaque: bool,
    pixels: Vec<u32>,
    placement: Option<Placement>,
}

impl Surface {
    fn shown(&self) -> Option<Rect> {
        let p = self.placement?;
        (p.opacity > 0).then(|| Rect::new(p.x, p.y, self.width as i32, self.height as i32))
    }
}

/// The window and what it reports.
struct App {
    title: String,
    size: (u32, u32),
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    events: VecDeque<Event>,
    redraw: bool,
    failed: Option<String>,
    modifiers: u8,
    start: Instant,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title(self.title.clone())
            .with_inner_size(PhysicalSize::new(self.size.0, self.size.1))
            .with_resizable(false);
        let made = (|| {
            let window = Rc::new(
                event_loop
                    .create_window(attributes)
                    .map_err(|e| e.to_string())?,
            );
            let context = softbuffer::Context::new(window.clone()).map_err(|e| e.to_string())?;
            let mut surface =
                softbuffer::Surface::new(&context, window.clone()).map_err(|e| e.to_string())?;
            let (w, h) = self.size;
            surface
                .resize(
                    w.try_into().map_err(|_| "zero width")?,
                    h.try_into().map_err(|_| "zero height")?,
                )
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((window, surface))
        })();
        match made {
            Ok((window, surface)) => {
                self.window = Some(window);
                self.surface = Some(surface);
                self.redraw = true;
            }
            Err(e) => self.failed = Some(e),
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                self.events.push_back(Event::Close)
            }
            WindowEvent::RedrawRequested => self.redraw = true,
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
                if let PhysicalKey::Code(code) = event.physical_key
                    && let Some(usage) = usage(code)
                {
                    let pressed = event.state.is_pressed();
                    let commands = modifier::CTRL | modifier::ALT | modifier::SUPER;
                    let ch = event
                        .text
                        .as_ref()
                        .and_then(|t| t.chars().next())
                        .filter(|c| pressed && !c.is_control() && self.modifiers & commands == 0);
                    self.events.push_back(Event::Key(Key {
                        usage,
                        pressed,
                        repeat: event.repeat,
                        modifiers: self.modifiers,
                        ch,
                        time_ns: self.start.elapsed().as_nanos() as u64,
                    }));
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.events.push_back(Event::Pointer {
                    x: position.x as i32,
                    y: position.y as i32,
                });
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    winit::event::MouseButton::Left => 1,
                    winit::event::MouseButton::Right => 2,
                    winit::event::MouseButton::Middle => 3,
                    _ => return,
                };
                self.events.push_back(Event::Button {
                    button,
                    pressed: state.is_pressed(),
                });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    winit::event::MouseScrollDelta::LineDelta(_, y) => y as i32,
                    winit::event::MouseScrollDelta::PixelDelta(p) => (p.y / 40.0) as i32,
                };
                if dy != 0 {
                    self.events.push_back(Event::Scroll { dy });
                }
            }
            _ => {}
        }
    }
}

/// HID usage (keyboard page) of a key, for the keys components use.
fn usage(code: KeyCode) -> Option<u16> {
    use KeyCode::*;
    let letters = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    let digits = [
        Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9, Digit0,
    ];
    if let Some(i) = letters.iter().position(|&k| k == code) {
        return Some(4 + i as u16);
    }
    if let Some(i) = digits.iter().position(|&k| k == code) {
        return Some(30 + i as u16);
    }
    Some(match code {
        Enter => 40,
        Escape => 41,
        Backspace => 42,
        Tab => 43,
        Space => 44,
        ArrowRight => 79,
        ArrowLeft => 80,
        ArrowDown => 81,
        ArrowUp => 82,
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

/// A window (or, headless, just a frame) that components draw into.
pub struct HostPlatform {
    output: Output,
    background: Paint,
    start: Instant,
    surfaces: Vec<Surface>,
    /// The composed output, `width` a row.
    frame: Vec<u32>,
    damage: Damage,
    frame_requested: bool,
    window: Option<(EventLoop<()>, App)>,
}

impl HostPlatform {
    /// A window of `width × height` physical pixels showing an output of
    /// that size at `scale`, over `background`.
    pub fn window(
        title: &str,
        width: u32,
        height: u32,
        scale: f32,
        background: Paint,
    ) -> Result<Self, String> {
        let mut p = Self::headless(width, height, scale, background);
        let mut event_loop = EventLoop::new().map_err(|e| e.to_string())?;
        let mut app = App {
            title: title.into(),
            size: (width, height),
            window: None,
            surface: None,
            events: VecDeque::new(),
            redraw: false,
            failed: None,
            modifiers: 0,
            start: p.start,
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while app.window.is_none() && app.failed.is_none() && Instant::now() < deadline {
            let _ = event_loop.pump_app_events(Some(Duration::from_millis(50)), &mut app);
        }
        if let Some(e) = app.failed {
            return Err(e);
        }
        if app.window.is_none() {
            return Err("the window did not open".into());
        }
        p.window = Some((event_loop, app));
        Ok(p)
    }

    /// No window: frames are composed into [`HostPlatform::frame`] only.
    pub fn headless(width: u32, height: u32, scale: f32, background: Paint) -> Self {
        let mut damage = Damage::new();
        damage.add(Rect::new(0, 0, width as i32, height as i32));
        HostPlatform {
            output: Output {
                width,
                height,
                scale,
                refresh_mhz: 60_000,
            },
            background,
            start: Instant::now(),
            surfaces: Vec::new(),
            frame: vec![0; width as usize * height as usize],
            damage,
            frame_requested: false,
            window: None,
        }
    }

    /// The composed output (premultiplied `0xAARRGGBB`, `width` a row).
    pub fn frame(&self) -> &[u32] {
        &self.frame
    }

    /// Composes what changed; returns whether anything did.
    fn compose(&mut self) -> bool {
        if self.damage.is_empty() {
            return false;
        }
        let (w, h) = (self.output.width, self.output.height);
        let full = Rect::new(0, 0, w as i32, h as i32);
        let mut order: Vec<&Surface> = self
            .surfaces
            .iter()
            .filter(|s| s.shown().is_some())
            .collect();
        order.sort_by_key(|s| s.placement.map_or(0, |p| p.z));
        let layers: Vec<Layer<'_>> = order
            .iter()
            .filter_map(|s| {
                let p = s.placement?;
                Some(Layer {
                    pixels: &s.pixels,
                    width: s.width as i32,
                    height: s.height as i32,
                    stride: s.width as usize,
                    x: p.x,
                    y: p.y,
                    opacity: p.opacity,
                    opaque: s.opaque,
                })
            })
            .collect();
        let mut clipped = Damage::new();
        for r in self.damage.rects() {
            clipped.add(r.intersect(&full));
        }
        if let Some(mut canvas) = Canvas::new(&mut self.frame, w, h, w as usize) {
            compose(&mut canvas, self.background, &layers, &clipped);
        }
        self.damage.clear();
        true
    }

    /// Shows the frame in the window.
    fn present(&mut self) {
        let Some((_, app)) = &mut self.window else {
            return;
        };
        let Some(surface) = &mut app.surface else {
            return;
        };
        if let Ok(mut buffer) = surface.buffer_mut() {
            // softbuffer wants 0x00RRGGBB.
            for (dst, src) in buffer.iter_mut().zip(&self.frame) {
                *dst = src & 0x00FF_FFFF;
            }
            let _ = buffer.present();
        }
        app.redraw = false;
    }
}

impl Platform for HostPlatform {
    fn output(&self) -> Output {
        self.output
    }

    fn now_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    fn create_surface(
        &mut self,
        width: u32,
        height: u32,
        opaque: bool,
    ) -> Result<SurfaceId, Error> {
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(Error::Invalid);
        }
        self.surfaces.push(Surface {
            width,
            height,
            opaque,
            pixels: vec![0; width as usize * height as usize],
            placement: None,
        });
        Ok(SurfaceId(self.surfaces.len() as u32))
    }

    fn draw(
        &mut self,
        surface: SurfaceId,
        damage: &[Rect],
        draw: &mut dyn FnMut(&mut Canvas<'_>),
    ) -> Result<(), Error> {
        let s = self
            .surfaces
            .get_mut((surface.0 as usize).wrapping_sub(1))
            .ok_or(Error::Invalid)?;
        let (w, h) = (s.width, s.height);
        let mut canvas = Canvas::new(&mut s.pixels, w, h, w as usize).ok_or(Error::Invalid)?;
        draw(&mut canvas);
        if let Some(p) = s.placement.filter(|p| p.opacity > 0) {
            let bounds = Rect::new(0, 0, w as i32, h as i32);
            for r in damage {
                self.damage.add(r.intersect(&bounds).offset(p.x, p.y));
            }
        }
        Ok(())
    }

    fn destroy_surface(&mut self, surface: SurfaceId) -> Result<(), Error> {
        let s = self
            .surfaces
            .get_mut((surface.0 as usize).wrapping_sub(1))
            .ok_or(Error::Invalid)?;
        if let Some(r) = s.shown() {
            self.damage.add(r);
        }
        // Ids stay stable: the slot stays, empty.
        s.placement = None;
        s.pixels = Vec::new();
        s.width = 0;
        s.height = 0;
        Ok(())
    }

    fn place(&mut self, surface: SurfaceId, placement: Placement) -> Result<(), Error> {
        let s = self
            .surfaces
            .get_mut((surface.0 as usize).wrapping_sub(1))
            .ok_or(Error::Invalid)?;
        let before = s.shown();
        s.placement = Some(placement);
        for r in [before, s.shown()].into_iter().flatten() {
            self.damage.add(r);
        }
        Ok(())
    }

    fn move_to(
        &mut self,
        surface: SurfaceId,
        x: i32,
        y: i32,
        _duration_ms: u32,
        _curve: [f32; 4],
    ) -> Result<(), Error> {
        let s = self
            .surfaces
            .get((surface.0 as usize).wrapping_sub(1))
            .ok_or(Error::Invalid)?;
        let p = s.placement.ok_or(Error::Invalid)?;
        self.place(surface, Placement { x, y, ..p })
    }

    fn request_frame(&mut self) {
        self.frame_requested = true;
    }

    fn next_event(&mut self, deadline_ns: Option<u64>) -> Option<Event> {
        loop {
            if self.compose() {
                self.present();
            }
            if self.frame_requested {
                self.frame_requested = false;
                return Some(Event::Frame {
                    time_ns: self.now_ns() + PERIOD.as_nanos() as u64,
                });
            }
            let now = self.now_ns();
            let wait = match deadline_ns {
                Some(d) if d <= now => return None,
                Some(d) => Duration::from_nanos(d - now).min(Duration::from_millis(250)),
                None => Duration::from_millis(250),
            };
            let Some((event_loop, app)) = &mut self.window else {
                // Headless: nothing else will happen.
                return deadline_ns.map(|_| None).unwrap_or(Some(Event::Close));
            };
            let _ = event_loop.pump_app_events(Some(wait), app);
            if let Some(e) = app.events.pop_front() {
                return Some(e);
            }
            if app.redraw {
                self.present();
            }
        }
    }
}
