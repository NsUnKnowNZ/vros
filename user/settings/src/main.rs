//! `settings`: the settings app (DESIGN.md §6.5; M13 step 4). A searchable
//! list of every setting: its value, the command that sets it and the file
//! it is kept in, as `vros settings` answers. Typing filters the list;
//! Enter puts the selected setting's command in the edit line, where the
//! value is changed and Enter runs it through `control` (the same command
//! line as Command's `:` or `vros` in a terminal, so the change is logged,
//! replayable and kept by the shell in `/volume/etc/settings.toml`).
//!
//! Capabilities: `display`, `app` (keys, size, theme, close),
//! `boot-archive` (fonts), `control` (reads and changes settings).
//!
//! Keys: type to filter, Backspace, Up/Down select, Enter edit, then
//! Enter run or Escape cancel; Escape clears the filter.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use platform_vros::{VrosPlatform, key_of};
use vros_archive::{Archive, Node};
use vros_rt::inputproto::Record;
use vros_rt::sys::{self, Handle, Mapping};
use vros_rt::{MESSAGE_BYTES_MAX, appproto, clock_ns, env, perm, println, signal};
use vros_shell::settings::{Setting, parse_table};
use vros_ui::icons::Icons;
use vros_ui::platform::{Event, Platform, SurfaceId};
use vros_ui::text::{Font, Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_APP: u64 = 1;
/// HID usages it reads.
const UP: u16 = 0x52;
const DOWN: u16 = 0x51;
const ENTER: u16 = 0x28;
const ESCAPE: u16 = 0x29;
const BACKSPACE: u16 = 0x2A;

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("settings: {why}");
            1
        }
    }
}

fn fonts(mo: Handle) -> Result<(Font<'static>, Font<'static>), &'static str> {
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    let archive = Archive::parse(bytes).ok_or("the boot archive is malformed")?;
    let font = |path: &[u8]| match archive.lookup(path) {
        Some(Node::File(f)) => Font::new(f.data).ok_or("a font file is not a font"),
        _ => Err("a font is missing from the boot archive"),
    };
    Ok((
        font(b"fonts/IBMPlexSans-Variable.ttf")?,
        font(b"fonts/IBMPlexMono-Regular.ttf")?,
    ))
}

struct App {
    p: VrosPlatform,
    app: Handle,
    control: Option<Handle>,
    tokens: Tokens,
    /// The theme's icons (mapped from the shell's theme package).
    icons: Option<Icons<Mapping>>,
    sans: Font<'static>,
    mono: Font<'static>,
    raster: Rasterizer,
    surface: Option<(SurfaceId, u32, u32, f32)>,
    rows: Vec<Setting>,
    filter: String,
    selected: usize,
    /// The command line being edited (Enter runs it).
    editing: Option<String>,
    /// The last command's line and answer.
    said: String,
}

fn run() -> Result<(), &'static str> {
    let display = env::capability("display").ok_or("no display connection")?;
    let app = env::capability("app").ok_or("no channel to the shell")?;
    let (sans, mono) = fonts(env::capability("boot-archive").ok_or("no boot archive")?)?;
    let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
    p.watch(app, signal::READABLE | signal::PEER_CLOSED, KEY_APP)
        .map_err(|_| "cannot wait for the shell")?;
    let mut title = Vec::from(appproto::TITLE.to_le_bytes());
    title.extend_from_slice(b"settings");
    sys::channel_send(app, &title, &[]).map_err(|_| "the shell is gone")?;
    let mut s = App {
        p,
        app,
        control: env::capability("control"),
        tokens: Tokens::base(),
        icons: None,
        sans,
        mono,
        raster: Rasterizer::new(),
        surface: None,
        rows: Vec::new(),
        filter: String::new(),
        selected: 0,
        editing: None,
        said: String::new(),
    };
    println!("settings: started");
    loop {
        match s.p.next_event(None) {
            Some(Event::Wake(KEY_APP)) => {
                if !s.shell_messages()? {
                    return Ok(());
                }
            }
            Some(Event::Close) => return Ok(()),
            _ => {}
        }
    }
}

impl App {
    /// Messages from the shell; false once the window is closed.
    fn shell_messages(&mut self) -> Result<bool, &'static str> {
        let mut buf = [0u8; appproto::MAX];
        loop {
            let mut handles = [0; 1];
            let got = match sys::channel_recv(self.app, &mut buf, &mut handles, 1) {
                Ok(got) => got,
                Err(vros_rt::Error::ShouldWait | vros_rt::Error::TimedOut) => return Ok(true),
                Err(_) => return Ok(false),
            };
            let Some((kind, body)) = buf[..got.bytes].split_first_chunk::<4>() else {
                continue;
            };
            match u32::from_le_bytes(*kind) {
                appproto::KEY => {
                    if let Some(r) = body.first_chunk::<{ Record::SIZE }>() {
                        self.key(&Record::decode(r));
                        self.redraw()?;
                    }
                }
                appproto::SIZE if body.len() >= 12 => {
                    let w = |i: usize| {
                        u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]])
                    };
                    let (width, height, scale) = (w(0), w(4), w(8) as f32 / 1000.0);
                    if width > 0 && height > 0 {
                        if let Some((old, ..)) = self.surface.take() {
                            let _ = self.p.destroy_surface(old);
                        }
                        let id = self
                            .p
                            .create_surface(width, height, true)
                            .map_err(|_| "cannot make a surface")?;
                        self.surface = Some((id, width, height, scale));
                        if self.rows.is_empty() {
                            self.reload();
                        }
                        self.redraw()?;
                    }
                }
                appproto::THEME if body.len() >= 4 && got.handles == 1 => {
                    let len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                    if let Some(t) = platform_vros::theme(handles[0], len) {
                        println!(
                            "settings: theme {} {}, icons {}",
                            t.tokens.name,
                            t.tokens.version,
                            if t.icons.has("setting") {
                                "yes"
                            } else {
                                "none"
                            }
                        );
                        self.tokens = t.tokens;
                        if let Some(old) = self.icons.replace(t.icons) {
                            let _ = old.into_package().unmap();
                        }
                        self.reload();
                        self.redraw()?;
                    }
                }
                appproto::CLOSE => return Ok(false),
                _ => {
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                }
            }
        }
    }

    /// Sends a command line to the shell: its answer, or why it failed.
    fn command(&mut self, line: &str) -> Result<String, String> {
        let Some(control) = self.control else {
            return Err("no control capability".into());
        };
        let mut buf = alloc::vec![0u8; MESSAGE_BYTES_MAX];
        buf[..line.len()].copy_from_slice(line.as_bytes());
        match sys::channel_call(
            control,
            &mut buf,
            line.len(),
            &mut [],
            0,
            clock_ns() + 5_000_000_000,
        ) {
            Ok(got) => match buf[..got.bytes].split_first_chunk::<4>() {
                Some((status, text)) => {
                    let text = String::from_utf8_lossy(text).into_owned();
                    if i32::from_le_bytes(*status) == 0 {
                        Ok(text)
                    } else {
                        Err(text)
                    }
                }
                None => Err("malformed answer".into()),
            },
            Err(e) => Err(format!("the shell did not answer ({e:?})")),
        }
    }

    /// Reads every setting again (`vros settings`).
    fn reload(&mut self) {
        match self.command("vros settings") {
            Ok(text) => {
                let first = self.rows.is_empty();
                self.rows = parse_table(&text);
                if first {
                    println!("settings: {} setting(s)", self.rows.len());
                }
            }
            Err(why) => {
                println!("settings: vros settings: {why}");
                self.said = format!("vros settings: {why}");
            }
        }
    }

    /// The rows the filter leaves (indices into `rows`).
    fn shown(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|&i| self.rows[i].matches(&self.filter))
            .collect()
    }

    fn key(&mut self, r: &Record) {
        let k = key_of(r);
        if !k.pressed {
            return;
        }
        if let Some(line) = &mut self.editing {
            match (k.usage, k.ch) {
                (ESCAPE, _) => self.editing = None,
                (BACKSPACE, _) => {
                    line.pop();
                }
                (ENTER, _) => {
                    let line = core::mem::take(line);
                    self.editing = None;
                    let answer = self.command(&line);
                    let (how, text) = match &answer {
                        Ok(t) => ("answered", t.as_str()),
                        Err(t) => ("refused", t.as_str()),
                    };
                    let first = text.lines().next().unwrap_or("done");
                    println!("settings: {line} {how}: {first}");
                    self.said = format!("{line}  {first}");
                    self.reload();
                }
                (_, Some(c)) if !c.is_control() => line.push(c),
                _ => {}
            }
            return;
        }
        let shown = self.shown();
        match (k.usage, k.ch) {
            (UP, _) => self.selected = self.selected.saturating_sub(1),
            (DOWN, _) => self.selected = (self.selected + 1).min(shown.len().saturating_sub(1)),
            (ENTER, _) => {
                if let Some(&i) = shown.get(self.selected) {
                    self.editing = Some(self.rows[i].command.clone());
                }
            }
            (ESCAPE, _) => {
                self.filter.clear();
                self.selected = 0;
            }
            (BACKSPACE, _) => {
                self.filter.pop();
                self.selected = 0;
            }
            (_, Some(c)) if !c.is_control() => {
                self.filter.push(c);
                self.selected = 0;
            }
            _ => {}
        }
    }

    fn redraw(&mut self) -> Result<(), &'static str> {
        let Some((id, w, h, scale)) = self.surface else {
            return Ok(());
        };
        let shown = self.shown();
        let rows: Vec<&Setting> = shown.iter().map(|&i| &self.rows[i]).collect();
        let view = View {
            rows: &rows,
            filter: &self.filter,
            selected: self.selected,
            editing: self.editing.as_deref(),
            said: &self.said,
        };
        let (t, sans, mono, raster) = (&self.tokens, &self.sans, &self.mono, &mut self.raster);
        let icons = &mut self.icons;
        self.p
            .draw(id, &[Rect::new(0, 0, w as i32, h as i32)], &mut |c| {
                draw(c, t, scale, sans, mono, raster, icons.as_mut(), &view)
            })
            .map_err(|_| "the display is gone")?;
        self.p.request_frame();
        Ok(())
    }
}

struct View<'a> {
    rows: &'a [&'a Setting],
    filter: &'a str,
    selected: usize,
    editing: Option<&'a str>,
    said: &'a str,
}

/// The theme icon for a setting row.
fn icon_of(name: &str) -> &'static str {
    match name.split(' ').next().unwrap_or("") {
        "theme" => "setting",
        "scale" | "display" => "display",
        "volume" => "audio",
        "service" => "service",
        _ => "setting",
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    sans: &Font<'_>,
    mono: &Font<'_>,
    raster: &mut Rasterizer,
    mut icons: Option<&mut Icons<Mapping>>,
    v: &View<'_>,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    c.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let body = Style {
        size: t.scale.body.size * scale,
        weight: t.scale.body.weight,
        tabular: false,
    };
    let small = Style {
        size: t.scale.small.size * scale,
        weight: t.scale.small.weight,
        tabular: true,
    };
    let line = s.px(t.scale.body.line_height + t.space[2]);
    let pad = s.px(t.space[4]);
    let mut text = |c: &mut Canvas<'_>,
                    font: &Font<'_>,
                    st: Style,
                    x: i32,
                    top: i32,
                    s: &str,
                    paint: Paint| {
        let m = font.metrics(st.size);
        let shaped = shape(font, s, st);
        let b = top + libm::roundf((line as f32 + m.ascent - m.descent) / 2.0) as i32;
        // The glyph cache keys on the font id: sans 0, mono 1.
        let id = usize::from(core::ptr::eq(font, mono));
        c.text(raster, id, font, st, &shaped, x as f32, b, paint);
    };
    let primary = Paint::from(&t.text.primary);
    let secondary = Paint::from(&t.text.secondary);
    let muted = Paint::from(&t.text.muted);
    // The filter (or the line being edited) on top, in a raised field.
    let field = Rect::new(pad / 2, pad / 2, w - pad, line);
    c.fill_rounded(field, s.px(t.radius.small), Paint::from(&t.surface.raised));
    match v.editing {
        Some(l) => text(c, mono, body, pad, pad / 2, &format!("{l}▏"), primary),
        None if v.filter.is_empty() => {
            text(c, sans, body, pad, pad / 2, "Type to find a setting", muted)
        }
        None => text(
            c,
            mono,
            body,
            pad,
            pad / 2,
            &format!("{}▏", v.filter),
            primary,
        ),
    }
    let mut y = pad / 2 + line + s.px(t.space[3]);
    // Columns: setting, value, command, file.
    let (c1, c2, c3) = (pad + s.px(170.0), pad + s.px(300.0), w - pad - s.px(230.0));
    for (head, x) in [
        ("SETTING", pad),
        ("VALUE", c1),
        ("COMMAND", c2),
        ("KEPT IN", c3),
    ] {
        text(c, sans, small, x, y, head, muted);
    }
    y += line;
    let bottom = h - pad - 2 * line;
    c.set_clip(Rect::new(0, 0, w, bottom));
    for (i, r) in v.rows.iter().enumerate() {
        if y > bottom {
            break;
        }
        if i == v.selected {
            c.fill_rounded(
                Rect::new(pad / 2, y, w - pad, line),
                s.px(t.radius.small),
                Paint::from(&t.focus.selection),
            );
        }
        let side = line * 3 / 5;
        let drawn = icons.as_mut().is_some_and(|i| {
            i.draw(
                c,
                icon_of(&r.name),
                pad,
                y + (line - side) / 2,
                side as u32,
                secondary,
            )
        });
        let x = if drawn {
            pad + side + s.px(t.space[2])
        } else {
            pad
        };
        text(c, sans, body, x, y, &r.name, secondary);
        text(c, sans, body, c1, y, &r.value, primary);
        text(c, mono, small, c2, y, &r.command, secondary);
        text(c, mono, small, c3, y, r.file, muted);
        y += line;
    }
    if v.rows.is_empty() {
        text(c, sans, body, pad, y, "No setting matches", muted);
    }
    c.set_clip(Rect::new(0, 0, w, h));
    c.fill(Rect::new(0, bottom, w, 1), Paint::from(&t.line.hairline));
    text(c, mono, small, pad, bottom + pad / 4, v.said, primary);
    let keys = if v.editing.is_some() {
        "Edit the value   Enter runs it   Esc cancels"
    } else {
        "Type to filter   Up/Down select   Enter edits   Esc clears the filter"
    };
    text(c, sans, small, pad, bottom + pad / 4 + line, keys, muted);
}
