//! `files`: a file manager in a window (docs/plans/M16.md step 3), for
//! the home directory (permission `home`). The list on the left, a look
//! at the selected file on the right (its first lines, or its size).
//!
//! Keys: Up/Down or j/k select, Enter or l opens a folder (a file opens
//! in `edit`, through `control`), Backspace or h goes up, `/` filters,
//! `n` new folder, `f` new file, `r` rename or move, `c` copy, `d`
//! delete (then `y`), F5 reads the folder again.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Read;
use vros_app::{Face, Input, Key, Paint, Painter, Rect, Size, Window, usage};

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

#[derive(Clone)]
struct Entry {
    name: String,
    dir: bool,
    size: u64,
}

/// A line being typed for an action.
#[derive(Clone, PartialEq)]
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
    filter: String,
    prompt: Prompt,
    typed: String,
    message: String,
    /// The selected file's first lines (or what it is).
    preview: Vec<String>,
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
        let kind = match &head[..head.len().min(8)] {
            [0x89, b'P', b'N', b'G', ..] => Some("PNG image"),
            [0xFF, 0xD8, ..] => Some("JPEG image"),
            [b'q', b'o', b'i', b'f', ..] => Some("QOI image"),
            [b'V', b'R', b'A', b'R', ..] => Some("VROS archive"),
            _ => None,
        };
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
            self.filter.clear();
            self.read();
            println!("files: in {}", self.dir);
        } else {
            // Pictures open in view, everything else in edit.
            let l = e.name.to_ascii_lowercase();
            let app = if [".png", ".jpg", ".jpeg", ".qoi"]
                .iter()
                .any(|x| l.ends_with(x))
            {
                "view"
            } else {
                "edit"
            };
            let line = format!("vros run {app} -- {path}");
            match control::run(&line) {
                Ok(_) => {
                    self.message = format!("opened {path} in {app}");
                    println!("files: opened {path} in {app}");
                }
                Err(why) => self.message = format!("cannot open {path}: {why}"),
            }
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
        self.read();
        self.selected = self
            .shown()
            .iter()
            .position(|&i| self.entries[i].name == from)
            .unwrap_or(0);
        self.look();
    }

    /// Carries out the prompt with the typed text.
    fn act(&mut self) {
        let prompt = std::mem::replace(&mut self.prompt, Prompt::None);
        let typed = std::mem::take(&mut self.typed);
        let name = typed.trim();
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
            _ if name.is_empty() && prompt != Prompt::Delete => return,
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

    fn key(&mut self, k: &Key) {
        if self.prompt != Prompt::None {
            match k.usage {
                usage::ESCAPE => {
                    if self.prompt == Prompt::Filter {
                        self.filter.clear();
                        self.read();
                    }
                    self.prompt = Prompt::None;
                    self.typed.clear();
                }
                usage::ENTER => {
                    if self.prompt == Prompt::Filter {
                        self.prompt = Prompt::None;
                    } else {
                        self.act();
                    }
                }
                usage::BACKSPACE => {
                    self.typed.pop();
                    if self.prompt == Prompt::Filter {
                        self.filter = self.typed.clone();
                        self.selected = 0;
                        self.look();
                    }
                }
                _ => {
                    if let Some(c) = k.ch.filter(|c| !c.is_control()) {
                        self.typed.push(c);
                        if self.prompt == Prompt::Filter {
                            self.filter = self.typed.clone();
                            self.selected = 0;
                            self.look();
                        }
                    }
                }
            }
            return;
        }
        self.message.clear();
        let n = self.shown().len();
        let ask = |s: &mut Files, p: Prompt, start: String| {
            s.prompt = p;
            s.typed = start;
        };
        match (k.usage, k.ch) {
            (usage::UP, _) | (_, Some('k')) => self.selected = self.selected.saturating_sub(1),
            (usage::DOWN, _) | (_, Some('j')) => {
                self.selected = (self.selected + 1).min(n.saturating_sub(1))
            }
            (usage::PAGE_UP, _) => self.selected = self.selected.saturating_sub(10),
            (usage::PAGE_DOWN, _) => self.selected = (self.selected + 10).min(n.saturating_sub(1)),
            (usage::HOME, _) | (_, Some('g')) => self.selected = 0,
            (usage::END, _) | (_, Some('G')) => self.selected = n.saturating_sub(1),
            (usage::ENTER, _) | (usage::RIGHT, _) | (_, Some('l')) => {
                self.open();
                return;
            }
            (usage::BACKSPACE, _) | (usage::LEFT, _) | (_, Some('h')) => {
                self.up();
                return;
            }
            (usage::F5, _) => self.read(),
            (_, Some('/')) => ask(self, Prompt::Filter, self.filter.clone()),
            (_, Some('n')) => ask(self, Prompt::NewFolder, String::new()),
            (_, Some('f')) => ask(self, Prompt::NewFile, String::new()),
            (_, Some('r')) => {
                let name = self.current().map(|e| e.name.clone()).unwrap_or_default();
                ask(self, Prompt::Rename, name);
            }
            (_, Some('c')) => {
                let name = self
                    .current()
                    .map(|e| format!("{} copy", e.name))
                    .unwrap_or_default();
                ask(self, Prompt::Copy, name);
            }
            (_, Some('d')) if n > 0 => ask(self, Prompt::Delete, String::new()),
            _ => return,
        }
        self.look();
    }
}

fn run() -> Result<(), String> {
    let mut w = Window::open("files")?;
    let mut f = Files {
        dir: "/".into(),
        entries: Vec::new(),
        selected: 0,
        top: 0,
        filter: String::new(),
        prompt: Prompt::None,
        typed: String::new(),
        message: String::new(),
        preview: Vec::new(),
    };
    f.read();
    println!(
        "files: started, {} item(s) in your home directory",
        f.entries.len()
    );
    loop {
        match w.next(None) {
            Some(Input::Key(k)) => {
                let before = f.dir.clone();
                f.key(&k);
                if f.dir != before {
                    w.set_title(&format!("files {}", f.dir));
                }
                w.paint(|p| paint(p, &mut f));
            }
            Some(Input::Redraw) => w.paint(|p| paint(p, &mut f)),
            Some(Input::Pasted) => {}
            Some(Input::Close) | None => return Ok(()),
        }
    }
}

fn paint(p: &mut Painter<'_, '_>, f: &mut Files) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let line = p.line(Size::Body);
    let pad = p.px(t.space[3]);
    let primary = Paint::from(&t.text.primary);
    let secondary = Paint::from(&t.text.secondary);
    let muted = Paint::from(&t.text.muted);
    // The path on top.
    let path = if f.filter.is_empty() {
        format!("home{}", if f.dir == "/" { "" } else { &f.dir })
    } else {
        format!(
            "home{}  (filter: {})",
            if f.dir == "/" { "" } else { &f.dir },
            f.filter
        )
    };
    p.text(
        Face::Sans,
        Size::Strong,
        pad as f32,
        pad / 2,
        &path,
        primary,
    );
    let list_w = (w * 11 / 20).max(p.px(260.0));
    let top_y = pad / 2 + line + p.px(t.space[2]);
    let bottom = h - 2 * line - pad / 2;
    let rows = ((bottom - top_y) / line).max(1) as usize;
    let shown = f.shown();
    if f.selected < f.top {
        f.top = f.selected;
    } else if f.selected >= f.top + rows {
        f.top = f.selected + 1 - rows;
    }
    p.clip(Rect::new(0, 0, list_w, bottom));
    let size_x = list_w as f32 - pad as f32;
    for (i, &e) in shown.iter().enumerate().skip(f.top).take(rows) {
        let y = top_y + (i - f.top) as i32 * line;
        let e = &f.entries[e];
        if i == f.selected {
            p.fill_rounded(
                Rect::new(pad / 2, y, list_w - pad, line),
                t.radius.small,
                Paint::from(&t.focus.selection),
            );
        }
        let shown = if e.dir {
            format!("{}/", e.name)
        } else {
            e.name.clone()
        };
        p.text(
            Face::Sans,
            Size::Body,
            pad as f32,
            y,
            &shown,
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
            "This folder is empty"
        } else {
            "Nothing matches the filter"
        };
        p.text(Face::Sans, Size::Body, pad as f32, top_y, empty, muted);
    }
    // The look at the selected file.
    p.clip(Rect::new(0, 0, w, h));
    p.fill(
        Rect::new(list_w, top_y, 1, bottom - top_y),
        Paint::from(&t.line.hairline),
    );
    p.clip(Rect::new(list_w + 1, top_y, w - list_w - 1, bottom - top_y));
    let small = p.line(Size::Small);
    for (i, l) in f.preview.iter().enumerate() {
        let y = top_y + i as i32 * small;
        if y > bottom {
            break;
        }
        let (face, paint) = if i == 0 {
            (Face::Sans, secondary)
        } else {
            (Face::Mono, primary)
        };
        p.text(face, Size::Small, (list_w + pad) as f32, y, l, paint);
    }
    p.clip(Rect::new(0, 0, w, h));
    // The prompt or message, then the keys.
    p.fill(Rect::new(0, bottom, w, 1), Paint::from(&t.line.hairline));
    let asked = match f.prompt {
        Prompt::None => f.message.clone(),
        Prompt::Filter => format!("filter: {}▏", f.typed),
        Prompt::NewFolder => format!("new folder name: {}▏", f.typed),
        Prompt::NewFile => format!("new file name: {}▏", f.typed),
        Prompt::Rename => format!("rename or move to: {}▏", f.typed),
        Prompt::Copy => format!("copy to: {}▏", f.typed),
        Prompt::Delete => format!(
            "delete {}? y and Enter to delete: {}▏",
            f.current().map_or("", |e| e.name.as_str()),
            f.typed
        ),
    };
    p.text(
        Face::Sans,
        Size::Body,
        pad as f32,
        bottom + pad / 4,
        &asked,
        primary,
    );
    let keys = if f.prompt == Prompt::None {
        "Enter open   Backspace up   / filter   n folder   f file   r rename   c copy   d delete"
    } else {
        "Enter: do it   Esc: cancel"
    };
    p.text(
        Face::Sans,
        Size::Small,
        pad as f32,
        bottom + pad / 4 + line,
        keys,
        muted,
    );
}
