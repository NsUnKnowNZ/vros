//! `view`: an image viewer (docs/plans/M16.md step 5). PNG, JPEG, GIF
//! and QOI files in the home directory (permission `home`), fitted to
//! the window or zoomed. The decoders are `vros-app`'s (`png`,
//! `zune-jpeg`, `vros-qoi`, and its own GIF reader).
//!
//! `view [FILE]`: that picture, then the others in its folder. Buttons on
//! top, or keys: Right or n next, Left or p previous, + and - zoom (the
//! wheel too), 0 fit, 1 full size, h j k l or a drag move, F1 the keys.
#![forbid(unsafe_code)]

use std::fs;
use vros_app::picture::{self, Picture};
use vros_app::widgets::{Buttons, help_card};
use vros_app::{
    Face, Input, Key, Paint, Painter, Pointer, PointerKind, Rect, Size, Window, ctrl_letter, usage,
};

fn main() {
    if let Err(why) = run() {
        println!("view: {why}");
        std::process::exit(1);
    }
}

fn is_picture(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".qoi"]
        .iter()
        .any(|e| l.ends_with(e))
}

/// The buttons.
mod id {
    pub const PREVIOUS: u32 = 1;
    pub const NEXT: u32 = 2;
    pub const SMALLER: u32 = 3;
    pub const LARGER: u32 = 4;
    pub const FIT: u32 = 5;
    pub const FULL: u32 = 6;
    pub const HELP: u32 = 7;
}

const HELP: &[(&str, &str)] = &[
    ("Right  n  Space", "next picture in the folder"),
    ("Left  p", "previous picture"),
    ("+  -  wheel", "zoom in and out"),
    ("0", "fit the window"),
    ("1", "full size"),
    ("h j k l  drag", "move a zoomed picture"),
    ("F1  ?", "this card"),
    ("q  Ctrl+Q", "close view"),
];

struct View {
    dir: String,
    files: Vec<String>,
    at: usize,
    pic: Option<Picture>,
    /// Zoom (None: fit).
    zoom: Option<f32>,
    pan: (i32, i32),
    message: String,
    buttons: Buttons,
    help: bool,
    /// The zoom as last drawn (what "fit" came to).
    shown_zoom: f32,
    /// Where a drag was last (the left button is held).
    drag: Option<(i32, i32)>,
}

/// What an input asks for.
enum Do {
    Nothing,
    Draw,
    Quit,
}

impl View {
    fn step(&mut self, by: isize) {
        let n = self.files.len().max(1) as isize;
        self.at = ((self.at as isize + by).rem_euclid(n)) as usize;
        self.load();
    }

    fn zoom_by(&mut self, k: f32) {
        self.zoom = Some((self.zoom.unwrap_or(self.shown_zoom) * k).clamp(0.02, 16.0));
    }

    fn act(&mut self, id: u32) {
        match id {
            id::PREVIOUS => self.step(-1),
            id::NEXT => self.step(1),
            id::SMALLER => self.zoom_by(0.8),
            id::LARGER => self.zoom_by(1.25),
            id::FIT => {
                self.zoom = None;
                self.pan = (0, 0);
            }
            id::FULL => self.zoom = Some(1.0),
            id::HELP => self.help = true,
            _ => {}
        }
    }

    fn key(&mut self, k: &Key) -> Do {
        if self.help {
            self.help = false;
            return Do::Draw;
        }
        if ctrl_letter(k) == Some('q') {
            return Do::Quit;
        }
        let step = 64;
        match (k.usage, k.ch) {
            (usage::F1, _) | (_, Some('?')) => self.help = true,
            (usage::RIGHT | usage::PAGE_DOWN, _) | (_, Some('n' | ' ')) => self.step(1),
            (usage::LEFT | usage::PAGE_UP, _) | (_, Some('p')) => self.step(-1),
            (_, Some('+' | '=')) => self.zoom_by(1.25),
            (_, Some('-')) => self.zoom_by(0.8),
            (_, Some('0')) => self.act(id::FIT),
            (_, Some('1')) => self.zoom = Some(1.0),
            (_, Some('h')) => self.pan.0 -= step,
            (_, Some('l')) => self.pan.0 += step,
            (usage::UP, _) | (_, Some('k')) => self.pan.1 -= step,
            (usage::DOWN, _) | (_, Some('j')) => self.pan.1 += step,
            (_, Some('q')) => return Do::Quit,
            _ => return Do::Nothing,
        }
        Do::Draw
    }

    fn pointer(&mut self, e: &Pointer) -> Do {
        if self.help {
            if e.pressed() {
                self.help = false;
                return Do::Draw;
            }
            return Do::Nothing;
        }
        let (hit, hover) = self.buttons.pointer(e);
        if let Some(id) = hit {
            self.act(id);
            return Do::Draw;
        }
        match e.kind {
            PointerKind::Wheel => {
                self.zoom_by(if e.dy > 0 { 1.25 } else { 0.8 });
                Do::Draw
            }
            PointerKind::Down if e.button == 1 => {
                if e.clicks == 2 {
                    // A double click: full size, or back to fit.
                    if self.zoom.is_some() {
                        self.act(id::FIT);
                    } else {
                        self.zoom = Some(1.0);
                    }
                    return Do::Draw;
                }
                self.drag = Some((e.x, e.y));
                Do::Nothing
            }
            PointerKind::Up => {
                self.drag = None;
                Do::Nothing
            }
            PointerKind::Move => match self.drag {
                Some((x, y)) => {
                    self.pan.0 -= e.x - x;
                    self.pan.1 -= e.y - y;
                    self.drag = Some((e.x, e.y));
                    Do::Draw
                }
                None if hover => Do::Draw,
                None => Do::Nothing,
            },
            _ if hover => Do::Draw,
            _ => Do::Nothing,
        }
    }

    fn path(&self) -> Option<String> {
        let f = self.files.get(self.at)?;
        Some(if self.dir == "/" {
            format!("/{f}")
        } else {
            format!("{}/{f}", self.dir)
        })
    }

    fn load(&mut self) {
        self.pic = None;
        self.zoom = None;
        self.pan = (0, 0);
        let Some(path) = self.path() else {
            self.message = "no pictures here".into();
            return;
        };
        match fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|d| picture::decode(&d))
        {
            Ok(p) => {
                println!("view: {path} {}x{}", p.w, p.h);
                self.message = format!(
                    "{path}   {} x {}   {} of {}",
                    p.w,
                    p.h,
                    self.at + 1,
                    self.files.len()
                );
                self.pic = Some(p);
            }
            Err(e) => {
                println!("view: {path}: {e}");
                self.message = format!("{path}: {e}");
            }
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut file = None;
    while let Some(a) = args.next() {
        if a == "--task" {
            args.next();
        } else {
            file = Some(a);
        }
    }
    let (dir, name) = match file
        .as_deref()
        .map(|f| f.rsplit_once('/').unwrap_or(("", f)))
    {
        Some(("", n)) => ("/".to_string(), Some(n.to_string())),
        Some((d, n)) => (d.to_string(), Some(n.to_string())),
        None => ("/".to_string(), None),
    };
    let mut files: Vec<String> = fs::read_dir(&dir)
        .map_err(|e| format!("cannot read {dir}: {e}"))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_picture(n))
        .collect();
    files.sort();
    let at = name
        .as_ref()
        .and_then(|n| files.iter().position(|f| f == n))
        .unwrap_or(0);
    let mut v = View {
        dir,
        files,
        at,
        pic: None,
        zoom: None,
        pan: (0, 0),
        message: String::new(),
        buttons: Buttons::default(),
        help: false,
        shown_zoom: 1.0,
        drag: None,
    };
    let mut w = Window::open("view")?;
    v.load();
    println!("view: started, {} picture(s)", v.files.len());
    loop {
        let todo = match w.next(None) {
            Some(Input::Key(k)) => {
                let before = v.at;
                let todo = v.key(&k);
                if v.at != before
                    && let Some(path) = v.path()
                {
                    w.set_title(&format!("view {path}"));
                }
                todo
            }
            Some(Input::Pointer(e)) => {
                let before = v.at;
                let todo = v.pointer(&e);
                if v.at != before
                    && let Some(path) = v.path()
                {
                    w.set_title(&format!("view {path}"));
                }
                todo
            }
            Some(Input::Redraw) => Do::Draw,
            Some(Input::Pasted | Input::Wake) => Do::Nothing,
            Some(Input::Close) | None => Do::Quit,
        };
        match todo {
            Do::Nothing => {}
            Do::Draw => w.paint(|p| paint(p, &mut v)),
            Do::Quit => {
                println!("view: quit");
                return Ok(());
            }
        }
    }
}

fn paint(p: &mut Painter<'_, '_>, v: &mut View) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.sunken));
    let pad = p.px(t.space[2]);
    // The buttons on top.
    let bar = Buttons::height(p) + 2 * pad;
    p.fill(Rect::new(0, 0, w, bar), Paint::from(&t.surface.base));
    p.fill(Rect::new(0, bar - 1, w, 1), Paint::from(&t.line.hairline));
    v.buttons.clear();
    let many = v.files.len() > 1;
    let has = v.pic.is_some();
    let mut x = pad;
    for (id, label, on) in [
        (id::PREVIOUS, "Previous", many),
        (id::NEXT, "Next", many),
        (id::SMALLER, "Zoom out", has),
        (id::LARGER, "Zoom in", has),
        (id::FIT, "Fit", has),
        (id::FULL, "Full size", has),
        (id::HELP, "Keys (F1)", true),
    ] {
        x = v.buttons.button(p, id, label, x, pad, on) + pad;
    }
    let line = p.line(Size::Small);
    let area = Rect::new(0, bar, w, h - bar - line - pad);
    if let Some(pic) = &v.pic {
        let fit = (area.w as f32 / pic.w as f32)
            .min(area.h as f32 / pic.h as f32)
            .min(1.0);
        let k = v.zoom.unwrap_or(fit).clamp(0.01, 16.0);
        v.shown_zoom = k;
        let (sw, sh) = (
            ((pic.w as f32 * k) as i32).max(1),
            ((pic.h as f32 * k) as i32).max(1),
        );
        // Keep the pan inside the picture.
        v.pan.0 = v.pan.0.clamp(0, (sw - area.w).max(0));
        v.pan.1 = v.pan.1.clamp(0, (sh - area.h).max(0));
        let (buf, bw, bh) = pic.scaled(sw, sh, area.w, area.h, v.pan.0, v.pan.1);
        let x = area.x + ((area.w - bw) / 2).max(0);
        let y = area.y + ((area.h - bh) / 2).max(0);
        p.clip(area);
        p.c.blit(&buf, bw, bh, bw as usize, x, y, 255, pic.opaque);
        p.clip(Rect::new(0, 0, w, h));
    }
    let message = match &v.pic {
        Some(_) => format!("{}  {:.0}%", v.message, v.shown_zoom * 100.0),
        None => v.message.clone(),
    };
    p.text(
        Face::Sans,
        Size::Small,
        pad as f32,
        h - line - pad / 2,
        &message,
        Paint::from(&t.text.secondary),
    );
    if v.help {
        help_card(p, "view: keys", HELP);
    }
}
