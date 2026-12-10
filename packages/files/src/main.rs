//! `files`: a file manager in a window (docs/plans/M16.md step 3), for
//! the home directory (permission `home`). Buttons on top, the list on
//! the left, a look at the selected file on the right (its first lines,
//! a small copy of a picture, or its size).
//!
//! Mouse: click selects, double click opens, the wheel scrolls, the
//! buttons do the rest. Keys: Up/Down or j/k select, Enter or l opens (a
//! folder here, a picture in `view`, a page in `web`, anything else in
//! `edit`, through `control`), Backspace or h goes up, `/` filters, `n`
//! new folder, `f` new file, `r` or F2 rename or move, `c` copy, `d` or
//! Delete delete (then `y`), F5 reads the folder again, F1 the keys.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Read;
use vros_app::picture;
use vros_app::widgets::{Buttons, Field, Typed, help_card, scrollbar};
use vros_app::{
    Face, Input, Key, Paint, Painter, Pointer, PointerKind, Rect, Size, Window, ctrl_letter, usage,
};

/// The `control` channel, if given: opens files in `edit`.
mod control {
    // `std::os::vros::rt` is std's own dependency.
    pub fn run(line: &str) -> Result<String, String> {
        vros_app::control_line(line)
    }
}

fn main() {
    if let Err(why) = run() {
        println!("files: {why}");
        std::process::exit(1);
    }
}

/// The buttons; rows of the list are `ROW + index`.
mod id {
    pub const UP: u32 = 1;
    pub const NEW_FOLDER: u32 = 2;
    pub const NEW_FILE: u32 = 3;
    pub const RENAME: u32 = 4;
    pub const COPY: u32 = 5;
    pub const DELETE: u32 = 6;
    pub const OPEN: u32 = 7;
    pub const HELP: u32 = 8;
    pub const ROW: u32 = 1000;
}

const HELP: &[(&str, &str)] = &[
    ("Up Down  j k", "select"),
    (
        "Enter  l  double click",
        "open: a folder here, a file in its app",
    ),
    ("Backspace  h", "the folder above"),
    ("/", "show only names that contain what you type"),
    ("n", "new folder"),
    ("f", "new file"),
    ("r  F2", "rename or move"),
    ("c", "copy"),
    ("d  Delete", "delete (asks first)"),
    ("e", "open in the editor, whatever it is"),
    ("F5", "read the folder again"),
    ("F1  ?", "this card"),
    ("q  Ctrl+Q", "close files"),
];

/// A picture this large or smaller is shown small beside the list.
const THUMB_MAX: u64 = 8 << 20;

#[derive(Clone)]
struct Entry {
    name: String,
    dir: bool,
    size: u64,
}

/// A line being typed for an action.
#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    None,
    Filter,
    NewFolder,
    NewFile,
    Rename,
    Copy,
    Delete,
}

struct Files {
    /// The folder shown, from the home directory's root ("/" is home).
    dir: String,
    entries: Vec<Entry>,
    selected: usize,
    top: usize,
    /// Rows the list showed in the last frame.
    rows: usize,
    /// Keep the selected row in sight at the next frame.
    follow: bool,
    filter: String,
    prompt: Prompt,
    typed: Field,
    message: String,
    /// The selected file's first lines (or what it is).
    preview: Vec<String>,
    /// The selected picture, made small: pixels, width, height.
    thumb: Option<(Vec<u32>, i32, i32)>,
    buttons: Buttons,
    help: bool,
}

/// What an input asks for.
#[derive(PartialEq)]
enum Do {
    Nothing,
    Draw,
    Quit,
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn human(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// Copies a file or a folder (and what is in it).
fn copy_all(from: &str, to: &str) -> std::io::Result<u64> {
    if fs::metadata(from)?.is_dir() {
        fs::create_dir(to)?;
        let mut n = 0;
        for e in fs::read_dir(from)? {
            let name = e?.file_name().to_string_lossy().into_owned();
            n += copy_all(&join(from, &name), &join(to, &name))?;
        }
        Ok(n)
    } else {
        fs::copy(from, to)
    }
}

impl Files {
    fn read(&mut self) {
        self.entries.clear();
        match fs::read_dir(&self.dir) {
            Ok(list) => {
                for e in list.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let meta = fs::metadata(join(&self.dir, &name));
                    let dir = meta.as_ref().is_ok_and(|m| m.is_dir());
                    let size = meta.map_or(0, |m| m.len());
                    self.entries.push(Entry { name, dir, size });
                }
                self.entries.sort_by(|a, b| {
                    b.dir
                        .cmp(&a.dir)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                });
            }
            Err(e) => self.message = format!("cannot read {}: {e}", self.dir),
        }
        let n = self.shown().len();
        self.selected = self.selected.min(n.saturating_sub(1));
        self.look();
    }

    fn shown(&self) -> Vec<usize> {
        let f = self.filter.to_lowercase();
        (0..self.entries.len())
            .filter(|&i| f.is_empty() || self.entries[i].name.to_lowercase().contains(&f))
            .collect()
    }

    fn current(&self) -> Option<&Entry> {
        self.shown().get(self.selected).map(|&i| &self.entries[i])
    }

    /// Reads the start of the selected file for the right side.
    fn look(&mut self) {
        self.preview.clear();
        self.thumb = None;
        let Some(e) = self.current().cloned() else {
            return;
        };
        let path = join(&self.dir, &e.name);
        if e.dir {
            let n = fs::read_dir(&path).map(|l| l.count()).unwrap_or(0);
            self.preview.push(format!("folder, {n} item(s)"));
            return;
        }
        let mut head = vec![0u8; 4096];
        let got = fs::File::open(&path).and_then(|mut f| f.read(&mut head));
        let Ok(got) = got else {
            self.preview.push("cannot read it".into());
            return;
        };
        head.truncate(got);
        if let Some(k) = picture::kind(&head) {
            self.preview.push(format!("{k} picture, {}", human(e.size)));
            // A small copy of it, when it is not huge.
            if e.size <= THUMB_MAX
                && let Ok(pic) = fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|d| picture::decode(&d))
            {
                self.preview.push(format!("{} x {} pixels", pic.w, pic.h));
                let k = (320.0 / pic.w as f32).min(320.0 / pic.h as f32).min(1.0);
                let (sw, sh) = ((pic.w as f32 * k) as i32, (pic.h as f32 * k) as i32);
                self.thumb = Some(pic.scaled(sw, sh, sw, sh, 0, 0));
            }
            return;
        }
        let kind = match &head[..head.len().min(8)] {
            [b'V', b'R', b'A', b'R', ..] => Some("VROS archive"),
            _ => None,
        };
        // A character cut in half at the end of what was read is fine.
        let whole = match std::str::from_utf8(&head) {
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            _ => head.len(),
        };
        head.truncate(whole);
        match (kind, std::str::from_utf8(&head)) {
            (Some(k), _) => self.preview.push(format!("{k}, {}", human(e.size))),
            (None, Ok(text)) if !head.contains(&0) => {
                self.preview.push(format!("text, {}", human(e.size)));
                self.preview.push(String::new());
                self.preview
                    .extend(text.lines().take(60).map(|l| l.replace('\t', "    ")));
            }
            _ => self.preview.push(format!("data, {}", human(e.size))),
        }
    }

    fn open(&mut self) {
        let Some(e) = self.current().cloned() else {
            return;
        };
        let path = join(&self.dir, &e.name);
        if e.dir {
            self.dir = path;
            self.selected = 0;
            self.top = 0;
            self.follow = true;
            self.filter.clear();
            self.read();
            println!("files: in {}", self.dir);
        } else {
            // Pictures open in view, pages in web, everything else in
            // edit.
            let l = e.name.to_ascii_lowercase();
            let ends = |list: &[&str]| list.iter().any(|x| l.ends_with(x));
            let app = if ends(&[".png", ".jpg", ".jpeg", ".gif", ".qoi"]) {
                "view"
            } else if ends(&[".html", ".htm"]) {
                "web"
            } else {
                "edit"
            };
            self.open_in(app, &path);
        }
    }

    fn open_in(&mut self, app: &str, path: &str) {
        let line = format!("vros run {app} -- {path}");
        match control::run(&line) {
            Ok(_) => {
                self.message = format!("opened {path} in {app}");
                println!("files: opened {path} in {app}");
            }
            Err(why) => self.message = format!("cannot open {path}: {why}"),
        }
    }

    fn up(&mut self) {
        if self.dir == "/" {
            return;
        }
        let from = self.dir.rsplit('/').next().unwrap_or("").to_string();
        self.dir = match self.dir.rsplit_once('/') {
            Some(("", _)) | None => "/".into(),
            Some((parent, _)) => parent.into(),
        };
        self.filter.clear();
        self.follow = true;
        self.read();
        self.selected = self
            .shown()
            .iter()
            .position(|&i| self.entries[i].name == from)
            .unwrap_or(0);
        self.look();
    }

    /// Carries out the prompt with the typed text.
    fn act_prompt(&mut self) {
        let prompt = std::mem::replace(&mut self.prompt, Prompt::None);
        let typed = std::mem::take(&mut self.typed).text;
        let name = typed.trim();
        self.follow = true;
        let selected = self.current().map(|e| e.name.clone());
        let target = |n: &str| {
            if n.starts_with('/') {
                n.to_string()
            } else {
                join(&self.dir, n)
            }
        };
        let result: Result<String, String> = match prompt {
            Prompt::None | Prompt::Filter => return,
            _ if name.is_empty() => return,
            Prompt::NewFolder => fs::create_dir(target(name))
                .map(|()| format!("made folder {name}"))
                .map_err(|e| e.to_string()),
            Prompt::NewFile => fs::write(target(name), b"")
                .map(|()| format!("made file {name}"))
                .map_err(|e| e.to_string()),
            Prompt::Rename => match &selected {
                Some(s) => fs::rename(join(&self.dir, s), target(name))
                    .map(|()| format!("{s} is now {name}"))
                    .map_err(|e| e.to_string()),
                None => return,
            },
            Prompt::Copy => match &selected {
                Some(s) => copy_all(&join(&self.dir, s), &target(name))
                    .map(|n| format!("copied {s} to {name} ({})", human(n)))
                    .map_err(|e| e.to_string()),
                None => return,
            },
            Prompt::Delete => match (&selected, name) {
                (Some(s), "y" | "yes") => {
                    let p = join(&self.dir, s);
                    let r = if fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
                        fs::remove_dir_all(&p)
                    } else {
                        fs::remove_file(&p)
                    };
                    r.map(|()| format!("deleted {s}"))
                        .map_err(|e| e.to_string())
                }
                _ => Ok("not deleted".into()),
            },
        };
        self.message = match result {
            Ok(m) => {
                println!("files: {m}");
                m
            }
            Err(e) => {
                println!("files: failed: {e}");
                format!("failed: {e}")
            }
        };
        self.read();
        if let Some(i) = self
            .shown()
            .iter()
            .position(|&i| self.entries[i].name == name)
        {
            self.selected = i;
            self.look();
        }
    }

    /// Starts asking for a line.
    fn ask(&mut self, prompt: Prompt) {
        let name = self.current().map(|e| e.name.clone()).unwrap_or_default();
        let start = match prompt {
            Prompt::Filter => self.filter.clone(),
            Prompt::Rename => name,
            Prompt::Copy if !name.is_empty() => format!("{name} copy"),
            Prompt::Delete if name.is_empty() => return,
            _ => String::new(),
        };
        if matches!(prompt, Prompt::Rename | Prompt::Copy) && start.is_empty() {
            return;
        }
        self.message.clear();
        self.prompt = prompt;
        self.typed = Field::new(&start);
    }

    /// A button or its key.
    fn act(&mut self, id: u32) {
        match id {
            id::UP => self.up(),
            id::NEW_FOLDER => self.ask(Prompt::NewFolder),
            id::NEW_FILE => self.ask(Prompt::NewFile),
            id::RENAME => self.ask(Prompt::Rename),
            id::COPY => self.ask(Prompt::Copy),
            id::DELETE => self.ask(Prompt::Delete),
            id::OPEN => self.open(),
            id::HELP => self.help = true,
            _ => {}
        }
    }

    fn select(&mut self, to: usize) {
        let n = self.shown().len();
        let to = to.min(n.saturating_sub(1));
        self.follow = true;
        if to != self.selected {
            self.selected = to;
            self.look();
        }
    }

    /// A key while a line is being typed. `Some` asks the window for the
    /// clipboard.
    fn prompt_key(&mut self, k: &Key) -> bool {
        if self.prompt == Prompt::Delete {
            // One key answers: y deletes, anything else keeps it.
            self.typed = Field::new(if k.ch == Some('y') { "y" } else { "" });
            self.act_prompt();
            return false;
        }
        match self.typed.key(k) {
            Typed::Cancel => {
                if self.prompt == Prompt::Filter {
                    self.filter.clear();
                    self.read();
                }
                self.prompt = Prompt::None;
                self.typed.clear();
            }
            Typed::Done => {
                if self.prompt == Prompt::Filter {
                    self.prompt = Prompt::None;
                } else {
                    self.act_prompt();
                }
            }
            Typed::Changed => self.filter_typed(),
            Typed::Paste => return true,
            Typed::Other => {}
        }
        false
    }

    /// While filtering, the list follows what is typed.
    fn filter_typed(&mut self) {
        if self.prompt == Prompt::Filter {
            self.filter = self.typed.text.clone();
            self.selected = 0;
            self.top = 0;
            self.look();
        }
    }

    /// Handles a key; true asks the window for the clipboard.
    fn key(&mut self, k: &Key) -> (Do, bool) {
        if self.help {
            self.help = false;
            return (Do::Draw, false);
        }
        if self.prompt != Prompt::None {
            let paste = self.prompt_key(k);
            return (Do::Draw, paste);
        }
        if ctrl_letter(k) == Some('q') {
            return (Do::Quit, false);
        }
        if ctrl_letter(k).is_some() {
            return (Do::Nothing, false);
        }
        self.message.clear();
        let n = self.shown().len();
        let page = self.rows.max(2) - 1;
        match (k.usage, k.ch) {
            (usage::UP, _) | (_, Some('k')) => self.select(self.selected.saturating_sub(1)),
            (usage::DOWN, _) | (_, Some('j')) => self.select(self.selected + 1),
            (usage::PAGE_UP, _) => self.select(self.selected.saturating_sub(page)),
            (usage::PAGE_DOWN, _) => self.select(self.selected + page),
            (usage::HOME, _) | (_, Some('g')) => self.select(0),
            (usage::END, _) | (_, Some('G')) => self.select(n.saturating_sub(1)),
            (usage::ENTER, _) | (usage::RIGHT, _) | (_, Some('l')) => self.open(),
            (usage::BACKSPACE, _) | (usage::LEFT, _) | (_, Some('h')) => self.up(),
            (usage::F5, _) => self.read(),
            (usage::F1, _) | (_, Some('?')) => self.help = true,
            (usage::F2, _) | (_, Some('r')) => self.ask(Prompt::Rename),
            (usage::DELETE, _) | (_, Some('d')) => self.ask(Prompt::Delete),
            (_, Some('/')) => self.ask(Prompt::Filter),
            (_, Some('n')) => self.ask(Prompt::NewFolder),
            (_, Some('f')) => self.ask(Prompt::NewFile),
            (_, Some('c')) => self.ask(Prompt::Copy),
            (_, Some('e')) => {
                if let Some(e) = self.current().filter(|e| !e.dir).cloned() {
                    let path = join(&self.dir, &e.name);
                    self.open_in("edit", &path);
                }
            }
            (_, Some('q')) => return (Do::Quit, false),
            _ => return (Do::Nothing, false),
        }
        (Do::Draw, false)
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
        if e.kind == PointerKind::Wheel {
            // Three rows a notch; the selection stays where it is.
            let n = self.shown().len();
            let last = n.saturating_sub(self.rows.max(1));
            self.top = (self.top as i64 - 3 * i64::from(e.dy)).clamp(0, last as i64) as usize;
            self.follow = false;
            return Do::Draw;
        }
        match hit {
            Some(row) if row >= id::ROW => {
                if self.prompt != Prompt::None && self.prompt != Prompt::Filter {
                    return Do::Nothing;
                }
                self.message.clear();
                self.select((row - id::ROW) as usize);
                if e.clicks == 2 {
                    self.open();
                }
                Do::Draw
            }
            Some(button) => {
                if self.prompt == Prompt::Delete {
                    self.prompt = Prompt::None;
                }
                self.act(button);
                Do::Draw
            }
            None if hover => Do::Draw,
            None => Do::Nothing,
        }
    }
}

fn run() -> Result<(), String> {
    let mut w = Window::open("files")?;
    let mut f = Files {
        dir: "/".into(),
        entries: Vec::new(),
        selected: 0,
        top: 0,
        rows: 1,
        follow: true,
        filter: String::new(),
        prompt: Prompt::None,
        typed: Field::default(),
        message: String::new(),
        preview: Vec::new(),
        thumb: None,
        buttons: Buttons::default(),
        help: false,
    };
    f.read();
    println!(
        "files: started, {} item(s) in your home directory",
        f.entries.len()
    );
    loop {
        let before = f.dir.clone();
        let todo = match w.next(None) {
            Some(Input::Key(k)) => {
                let (todo, paste) = f.key(&k);
                if paste {
                    w.ask_paste();
                }
                todo
            }
            Some(Input::Pointer(e)) => f.pointer(&e),
            Some(Input::Pasted) => match w.pasted() {
                Some(Ok(text)) if f.prompt != Prompt::None && f.prompt != Prompt::Delete => {
                    f.typed.insert(text.lines().next().unwrap_or(""));
                    f.filter_typed();
                    Do::Draw
                }
                Some(Err(why)) => {
                    f.message = format!("no clipboard: {why}");
                    Do::Draw
                }
                _ => Do::Nothing,
            },
            Some(Input::Redraw) => Do::Draw,
            Some(Input::Wake) => Do::Nothing,
            Some(Input::Close) | None => Do::Quit,
        };
        if f.dir != before {
            w.set_title(&format!("files {}", f.dir));
        }
        match todo {
            Do::Nothing => {}
            Do::Draw => w.paint(|p| paint(p, &mut f)),
            Do::Quit => {
                println!("files: quit");
                return Ok(());
            }
        }
    }
}

fn paint(p: &mut Painter<'_, '_>, f: &mut Files) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let line = p.line(Size::Body);
    let pad = p.px(t.space[3]);
    let gap = p.px(t.space[2]);
    let primary = Paint::from(&t.text.primary);
    let secondary = Paint::from(&t.text.secondary);
    let muted = Paint::from(&t.text.muted);
    // The buttons on top.
    f.buttons.clear();
    let asking = f.prompt != Prompt::None;
    let any = f.current().is_some();
    let mut x = pad;
    for (id, label, on) in [
        (id::UP, "Up", f.dir != "/" && !asking),
        (id::OPEN, "Open", any && !asking),
        (id::NEW_FOLDER, "New folder", !asking),
        (id::NEW_FILE, "New file", !asking),
        (id::RENAME, "Rename", any && !asking),
        (id::COPY, "Copy", any && !asking),
        (id::DELETE, "Delete", any && !asking),
        (id::HELP, "Keys (F1)", true),
    ] {
        x = f.buttons.button(p, id, label, x, gap, on) + gap;
    }
    let bar = Buttons::height(p) + 2 * gap;
    p.fill(Rect::new(0, bar - 1, w, 1), Paint::from(&t.line.hairline));
    // The path.
    let path = if f.filter.is_empty() {
        format!("home{}", if f.dir == "/" { "" } else { &f.dir })
    } else {
        format!(
            "home{}  (only names with: {})",
            if f.dir == "/" { "" } else { &f.dir },
            f.filter
        )
    };
    p.text(
        Face::Sans,
        Size::Strong,
        pad as f32,
        bar + gap / 2,
        &path,
        primary,
    );
    let list_w = (w * 11 / 20).max(p.px(260.0));
    let top_y = bar + gap / 2 + line + gap;
    let bottom = h - 2 * line - pad / 2;
    let rows = ((bottom - top_y) / line).max(1) as usize;
    f.rows = rows;
    let shown = f.shown();
    if f.follow {
        if f.selected < f.top {
            f.top = f.selected;
        } else if f.selected >= f.top + rows {
            f.top = f.selected + 1 - rows;
        }
    }
    f.top = f.top.min(shown.len().saturating_sub(rows));
    p.clip(Rect::new(0, 0, list_w, bottom));
    let size_x = list_w as f32 - pad as f32;
    for (i, &e) in shown.iter().enumerate().skip(f.top).take(rows) {
        let y = top_y + (i - f.top) as i32 * line;
        let e = &f.entries[e];
        let row = Rect::new(pad / 2, y, list_w - pad, line);
        let spot = id::ROW + i as u32;
        if i == f.selected {
            p.fill_rounded(row, t.radius.small, Paint::from(&t.focus.selection));
        } else if f.buttons.hover() == Some(spot) {
            p.fill_rounded(row, t.radius.small, Paint::from(&t.surface.raised));
        }
        f.buttons.spot(row, spot);
        let name = if e.dir {
            format!("{}/", e.name)
        } else {
            e.name.clone()
        };
        p.text(
            Face::Sans,
            Size::Body,
            pad as f32,
            y,
            &name,
            if e.dir { primary } else { secondary },
        );
        if !e.dir {
            let s = human(e.size);
            let sw = p.measure(Face::Sans, Size::Small, &s);
            p.text(Face::Sans, Size::Small, size_x - sw, y, &s, muted);
        }
    }
    if shown.is_empty() {
        let empty = if f.filter.is_empty() {
            "This folder is empty. New folder and New file make something."
        } else {
            "No name here contains that. Esc shows everything again."
        };
        p.text(Face::Sans, Size::Body, pad as f32, top_y, empty, muted);
    }
    p.clip(Rect::new(0, 0, w, h));
    scrollbar(
        p,
        Rect::new(list_w - p.px(5.0), top_y, p.px(4.0), bottom - top_y),
        f.top as i32,
        rows as i32,
        shown.len() as i32,
        false,
    );
    // The look at the selected file.
    p.fill(
        Rect::new(list_w, top_y, 1, bottom - top_y),
        Paint::from(&t.line.hairline),
    );
    p.clip(Rect::new(list_w + 1, top_y, w - list_w - 1, bottom - top_y));
    let small = p.line(Size::Small);
    let mut y = top_y;
    for (i, l) in f.preview.iter().enumerate() {
        if y > bottom {
            break;
        }
        let (face, paint) = if i == 0 || f.thumb.is_some() {
            (Face::Sans, secondary)
        } else {
            (Face::Mono, primary)
        };
        p.text(face, Size::Small, (list_w + pad) as f32, y, l, paint);
        y += small;
    }
    if let Some((px, tw, th)) = &f.thumb {
        p.c.blit(
            px,
            *tw,
            *th,
            *tw as usize,
            list_w + pad,
            y + gap,
            255,
            false,
        );
    }
    p.clip(Rect::new(0, 0, w, h));
    // The question or message, then the keys.
    p.fill(Rect::new(0, bottom, w, 1), Paint::from(&t.line.hairline));
    let name = f.current().map_or("", |e| e.name.as_str()).to_string();
    let asked = match f.prompt {
        Prompt::None => String::new(),
        Prompt::Filter => "Show only names with: ".into(),
        Prompt::NewFolder => "New folder name: ".into(),
        Prompt::NewFile => "New file name: ".into(),
        Prompt::Rename => "Rename or move to: ".into(),
        Prompt::Copy => "Copy to: ".into(),
        Prompt::Delete => format!("Delete {name}? Press y to delete it, any other key to keep it."),
    };
    let ay = bottom + pad / 4;
    if f.prompt == Prompt::None {
        p.text(Face::Sans, Size::Body, pad as f32, ay, &f.message, primary);
    } else {
        let aw = p.text(Face::Sans, Size::Body, pad as f32, ay, &asked, secondary);
        if f.prompt != Prompt::Delete {
            let r = Rect::new(pad + aw as i32, ay, w - 2 * pad - aw as i32, line);
            f.typed
                .paint(p, r, Face::Sans, Size::Body, primary, true, None);
        }
    }
    let keys = match f.prompt {
        Prompt::None => {
            "Enter open   Backspace up   / filter   n folder   f file   r rename   c copy   d delete   F1 all keys"
        }
        Prompt::Delete => "y: delete   any other key: keep",
        _ => "Enter: do it   Esc: cancel   Ctrl+V: paste",
    };
    p.text(
        Face::Sans,
        Size::Small,
        pad as f32,
        bottom + pad / 4 + line,
        keys,
        muted,
    );
    if f.help {
        help_card(p, "files: keys and mouse", HELP);
    }
}
