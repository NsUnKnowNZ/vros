//! `edit`: a modal, Vim-style text editor in a window (docs/plans/M16.md
//! step 2). The buffer and its keys are `vros-editor`'s; this program
//! reads and writes files (in the home directory, permission `home`)
//! and draws.
//!
//! `edit [FILE]`; in the editor `:e FILE`, `:w [FILE]`, `:q`.
#![forbid(unsafe_code)]

use std::fs;
use vros_app::{Face, Input, Key as AppKey, Paint, Painter, Rect, Size, Window, modifier, usage};
use vros_editor::syntax::{Kind, Language, spans};
use vros_editor::{Action, Editor, Key, Mode};

fn main() {
    if let Err(why) = run() {
        println!("edit: {why}");
        std::process::exit(1);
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
    let mut w = Window::open("edit")?;
    let mut e = Editor::new();
    // Copies go to the shell's clipboard, and `p` asks it first (M17).
    e.clipboard = true;
    let mut putting: Option<bool> = None;
    if let Some(f) = file {
        open(&mut e, &f);
    }
    title(&mut w, &e);
    println!("edit: started");
    loop {
        match w.next(None) {
            Some(Input::Key(k)) => {
                let Some(k) = key(&k) else { continue };
                let before = (e.file.clone(), e.modified);
                match e.key(k) {
                    Action::None => {}
                    Action::Write(f) => {
                        write(&mut e, &f);
                    }
                    Action::WriteQuit(f) => {
                        if write(&mut e, &f) {
                            return Ok(());
                        }
                    }
                    Action::Open(f) => open(&mut e, &f),
                    Action::Quit => {
                        println!("edit: quit");
                        return Ok(());
                    }
                    Action::Paste(after) => {
                        putting = Some(after);
                        w.ask_paste();
                    }
                }
                if let Some(text) = e.copied()
                    && !w.copy(&text)
                {
                    e.message = "too large for the clipboard (kept here for p)".into();
                }
                if before != (e.file.clone(), e.modified) {
                    title(&mut w, &e);
                }
                draw(&mut w, &mut e);
            }
            Some(Input::Pasted) => {
                // The clipboard's text if the shell gave any, else what
                // was last copied here.
                if let (Some(after), Some(answer)) = (putting.take(), w.pasted()) {
                    match answer {
                        Ok(text) => e.take_text(&text),
                        Err(why) => println!("edit: no clipboard: {why}"),
                    }
                    let before = e.modified;
                    e.put(after);
                    if before != e.modified {
                        title(&mut w, &e);
                    }
                    draw(&mut w, &mut e);
                }
            }
            Some(Input::Redraw) => draw(&mut w, &mut e),
            Some(Input::Close) | None => return Ok(()),
        }
    }
}

fn title(w: &mut Window, e: &Editor) {
    let name = e.file.as_deref().unwrap_or("[no name]");
    w.set_title(&format!(
        "edit {name}{}",
        if e.modified { " +" } else { "" }
    ));
}

fn open(e: &mut Editor, f: &str) {
    match fs::read(f) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            e.load(f, &text);
            println!("edit: opened {f} ({} lines)", e.lines.len());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            *e = Editor::new();
            e.file = Some(f.into());
            e.message = format!("\"{f}\" [new file]");
            println!("edit: new file {f}");
        }
        Err(err) => e.message = format!("cannot read {f}: {err}"),
    }
}

/// Writes the buffer; false if it failed (the reason is the message).
fn write(e: &mut Editor, f: &str) -> bool {
    let text = e.text();
    match fs::write(f, text.as_bytes()) {
        Ok(()) => {
            e.written(f, text.len());
            println!("edit: wrote {f} ({} bytes)", text.len());
            true
        }
        Err(err) => {
            e.message = format!("cannot write {f}: {err}");
            println!("edit: {}", e.message);
            false
        }
    }
}

/// The editor's key for a key press.
fn key(k: &AppKey) -> Option<Key> {
    if k.modifiers & modifier::CTRL != 0 {
        // Letters a-z are HID usages 0x04-0x1D.
        return (0x04..=0x1D)
            .contains(&k.usage)
            .then(|| Key::Ctrl(char::from(b'a' + (k.usage - 0x04) as u8)));
    }
    Some(match k.usage {
        usage::ENTER => Key::Enter,
        usage::ESCAPE => Key::Escape,
        usage::BACKSPACE => Key::Backspace,
        usage::TAB => Key::Tab,
        usage::DELETE => Key::Delete,
        usage::LEFT => Key::Left,
        usage::RIGHT => Key::Right,
        usage::UP => Key::Up,
        usage::DOWN => Key::Down,
        usage::HOME => Key::Home,
        usage::END => Key::End,
        usage::PAGE_UP => Key::PageUp,
        usage::PAGE_DOWN => Key::PageDown,
        _ => Key::Char(k.ch.filter(|c| !c.is_control())?),
    })
}

fn draw(w: &mut Window, e: &mut Editor) {
    let lang = Language::of(e.file.as_deref().unwrap_or(""));
    w.paint(|p| paint(p, e, lang));
}

fn paint(p: &mut Painter<'_, '_>, e: &mut Editor, lang: Language) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let line = p.line(Size::Body);
    let cell = p.cell(Size::Body);
    let pad = p.px(t.space[2]);
    // Two lines at the bottom: status and message.
    let rows = ((h - 2 * line - pad) / line).max(1) as usize;
    e.page = rows.saturating_sub(2).max(1);
    e.scroll(rows);
    let digits = e.lines.len().to_string().len().max(3);
    let gutter = pad as f32 + cell * (digits as f32 + 1.0);
    let colour = |k: Kind| match k {
        Kind::Plain => Paint::from(&t.text.primary),
        Kind::Keyword => Paint::from(&t.state.info),
        Kind::Type => Paint::from(&t.data.memory),
        Kind::String => Paint::from(&t.state.ok),
        Kind::Comment => Paint::from(&t.text.muted),
        Kind::Number => Paint::from(&t.state.warn),
        Kind::Heading => Paint::from(&t.data.cpu),
    };
    let muted = Paint::from(&t.text.muted);
    for (i, row) in (e.top..e.lines.len()).take(rows).enumerate() {
        let y = pad / 2 + i as i32 * line;
        let text = &e.lines[row];
        let n = format!("{:>digits$}", row + 1);
        p.text(Face::Mono, Size::Body, pad as f32, y, &n, muted);
        if row == e.row {
            // The cursor: a block in normal mode, a bar in insert mode.
            let x = gutter + cell * e.col as f32;
            let r = match e.mode {
                Mode::Insert => Rect::new(x as i32, y, p.px(2.0), line),
                _ => Rect::new(x as i32, y, cell.ceil() as i32, line),
            };
            p.fill(r, Paint::from(&t.focus.selection));
        }
        // Each piece in its colour, by character cells (monospace).
        let mut col = 0usize;
        for (a, b, k) in spans(lang, text) {
            let piece = &text[a..b];
            p.text(
                Face::Mono,
                Size::Body,
                gutter + cell * col as f32,
                y,
                piece,
                colour(k),
            );
            col += piece.chars().count();
        }
    }
    // Status bar and the message or the line being typed.
    let bar = h - 2 * line;
    p.fill(Rect::new(0, bar, w, line), Paint::from(&t.surface.raised));
    let sw = p.text(
        Face::Mono,
        Size::Body,
        pad as f32,
        bar,
        &e.status(),
        Paint::from(&t.text.secondary),
    );
    let help = match e.mode {
        Mode::Normal => "i insert   :w write   :q quit   /find",
        Mode::Insert => "Esc: normal mode",
        _ => "Enter runs   Esc cancels",
    };
    // The keys, where there is room for them.
    let hw = p.measure(Face::Sans, Size::Small, help);
    if sw + hw + 3.0 * pad as f32 <= w as f32 {
        p.text(
            Face::Sans,
            Size::Small,
            w as f32 - hw - pad as f32,
            bar,
            help,
            muted,
        );
    }
    p.text(
        Face::Mono,
        Size::Body,
        pad as f32,
        bar + line,
        &e.bottom(),
        Paint::from(&t.text.primary),
    );
}
