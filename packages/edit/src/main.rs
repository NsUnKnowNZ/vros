//! `edit`: a modal, Vim-style text editor in a window (docs/plans/M16.md
//! step 2). The buffer and its keys are `vros-editor`'s; this program
//! reads and writes files (in the home directory, permission `home`)
//! and draws.
//!
//! `edit [FILE]`; in the editor `:e FILE`, `:w [FILE]`, `:q`. For people
//! who do not know Vim: buttons on top, Ctrl+S saves, Ctrl+Q quits,
//! Ctrl+Z undoes, Ctrl+F finds, a click puts the cursor, the wheel
//! scrolls, F1 lists the keys.
#![forbid(unsafe_code)]

use std::fs;
use vros_app::widgets::{Buttons, help_card};
use vros_app::{
    Face, Input, Key as AppKey, Paint, Painter, Pointer, PointerKind, Rect, Size, Window, modifier,
    usage,
};
use vros_editor::syntax::{Kind, Language, spans};
use vros_editor::{Action, Editor, Key, Mode};

fn main() {
    if let Err(why) = run() {
        println!("edit: {why}");
        std::process::exit(1);
    }
}

/// The buttons.
mod id {
    pub const SAVE: u32 = 1;
    pub const OPEN: u32 = 2;
    pub const FIND: u32 = 3;
    pub const UNDO: u32 = 4;
    pub const REDO: u32 = 5;
    pub const HELP: u32 = 6;
}

const HELP: &[(&str, &str)] = &[
    ("", "Always"),
    ("Ctrl+S", "save (asks for a name if there is none)"),
    ("Ctrl+O", "open another file"),
    ("Ctrl+Q", "close edit"),
    ("F1", "this card"),
    ("Ctrl+Z  Ctrl+Y", "undo, redo"),
    (
        "Ctrl+F",
        "find; then n and N for the next and the one before",
    ),
    ("Ctrl+C  Ctrl+X", "copy or cut the line"),
    ("Ctrl+V", "paste"),
    ("arrows  Home End", "move"),
    ("Page Up  Page Down", "a screen up or down"),
    ("click  wheel", "put the cursor, scroll"),
    ("", "NORMAL mode (keys are commands)"),
    ("i  a  o", "start typing: here, after, on a new line"),
    (
        "h j k l  w b",
        "move: left down up right, a word on or back",
    ),
    ("gg  G  12G", "first line, last line, line 12"),
    ("x  dd  dw", "delete a character, a line, a word"),
    ("yy  p", "copy a line, paste"),
    ("u  Ctrl+R", "undo, redo"),
    ("/text  n  N", "find"),
    (":w  :q  :wq  :e FILE", "write, quit, both, open"),
    ("", "INSERT mode (keys type)"),
    ("Esc", "back to NORMAL mode"),
];

/// What the last frame laid out, for the mouse.
#[derive(Default)]
struct Seen {
    /// Top of the first text line, a line's height, lines shown.
    top: i32,
    line: i32,
    rows: usize,
    /// Left edge of the text and a character's width.
    gutter: f32,
    cell: f32,
}

struct Ui {
    buttons: Buttons,
    help: bool,
    seen: Seen,
    /// A paste is waiting for the clipboard: `p`/`P` (after or before
    /// the cursor) or Ctrl+V (`None`).
    putting: Option<Option<bool>>,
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
    let mut ui = Ui {
        buttons: Buttons::default(),
        help: false,
        seen: Seen::default(),
        putting: None,
    };
    if let Some(f) = file {
        open(&mut e, &f);
    }
    title(&mut w, &e);
    println!("edit: started");
    loop {
        let before = (e.file.clone(), e.modified);
        let key = match w.next(None) {
            Some(Input::Key(k)) => {
                if ui.help {
                    ui.help = false;
                    draw(&mut w, &mut e, &mut ui);
                    continue;
                }
                if k.usage == usage::F1 {
                    ui.help = true;
                    draw(&mut w, &mut e, &mut ui);
                    continue;
                }
                key(&k)
            }
            Some(Input::Pointer(p)) => match pointer(&mut e, &mut ui, &p) {
                Clicked::Key(k) => Some(k),
                Clicked::Draw => {
                    draw(&mut w, &mut e, &mut ui);
                    None
                }
                Clicked::Nothing => None,
            },
            Some(Input::Pasted) => {
                // The clipboard's text if the shell gave any, else what
                // was last copied here.
                if let (Some(how), Some(answer)) = (ui.putting.take(), w.pasted()) {
                    let text = match answer {
                        Ok(text) => Some(text).filter(|t| !t.is_empty()),
                        Err(why) => {
                            println!("edit: no clipboard: {why}");
                            None
                        }
                    };
                    match (how, text) {
                        (Some(after), text) => {
                            if let Some(text) = text {
                                e.take_text(&text);
                            }
                            e.put(after);
                        }
                        (None, Some(text)) => e.insert_text(&text),
                        (None, None) => e.insert_register(),
                    }
                    if before.1 != e.modified {
                        title(&mut w, &e);
                    }
                    draw(&mut w, &mut e, &mut ui);
                }
                None
            }
            Some(Input::Redraw) => {
                draw(&mut w, &mut e, &mut ui);
                None
            }
            Some(Input::Wake) => None,
            Some(Input::Close) | None => return Ok(()),
        };
        let Some(k) = key else { continue };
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
                ui.putting = Some(Some(after));
                w.ask_paste();
            }
            Action::PasteHere => {
                ui.putting = Some(None);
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
        draw(&mut w, &mut e, &mut ui);
    }
}

/// What a pointer input came to.
enum Clicked {
    Nothing,
    Draw,
    /// As if this key was pressed.
    Key(Key),
}

fn pointer(e: &mut Editor, ui: &mut Ui, p: &Pointer) -> Clicked {
    if ui.help {
        if p.pressed() {
            ui.help = false;
            return Clicked::Draw;
        }
        return Clicked::Nothing;
    }
    let (hit, hover) = ui.buttons.pointer(p);
    if let Some(id) = hit {
        return match id {
            id::SAVE => Clicked::Key(Key::Ctrl('s')),
            id::OPEN => Clicked::Key(Key::Ctrl('o')),
            id::FIND => Clicked::Key(Key::Ctrl('f')),
            id::UNDO => Clicked::Key(Key::Ctrl('z')),
            id::REDO => Clicked::Key(Key::Ctrl('y')),
            _ => {
                ui.help = true;
                Clicked::Draw
            }
        };
    }
    let s = &ui.seen;
    match p.kind {
        PointerKind::Wheel => {
            e.wheel(-3 * p.dy as isize, s.rows);
            Clicked::Draw
        }
        PointerKind::Down if p.button == 1 && s.line > 0 && p.y >= s.top => {
            let row = ((p.y - s.top) / s.line) as usize;
            if row >= s.rows {
                return Clicked::Nothing;
            }
            let col = ((p.x as f32 - s.gutter) / s.cell.max(1.0) + 0.5).max(0.0) as usize;
            e.click(e.top + row, col);
            Clicked::Draw
        }
        _ if hover => Clicked::Draw,
        _ => Clicked::Nothing,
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

fn draw(w: &mut Window, e: &mut Editor, ui: &mut Ui) {
    let lang = Language::of(e.file.as_deref().unwrap_or(""));
    w.paint(|p| paint(p, e, ui, lang));
}

fn paint(p: &mut Painter<'_, '_>, e: &mut Editor, ui: &mut Ui, lang: Language) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let line = p.line(Size::Body);
    let cell = p.cell(Size::Body);
    let pad = p.px(t.space[2]);
    // The buttons on top.
    ui.buttons.clear();
    let mut x = pad;
    for (id, label) in [
        (id::SAVE, "Save"),
        (id::OPEN, "Open"),
        (id::FIND, "Find"),
        (id::UNDO, "Undo"),
        (id::REDO, "Redo"),
        (id::HELP, "Keys (F1)"),
    ] {
        x = ui.buttons.button(p, id, label, x, pad, true) + pad;
    }
    let bar = Buttons::height(p) + 2 * pad;
    p.fill(Rect::new(0, bar - 1, w, 1), Paint::from(&t.line.hairline));
    // Two lines at the bottom: status and message.
    let text_top = bar + pad / 2;
    let rows = ((h - text_top - 2 * line - pad / 2) / line).max(1) as usize;
    e.page = rows.saturating_sub(2).max(1);
    e.scroll(rows);
    let digits = e.lines.len().to_string().len().max(3);
    let gutter = pad as f32 + cell * (digits as f32 + 1.0);
    ui.seen = Seen {
        top: text_top,
        line,
        rows,
        gutter,
        cell,
    };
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
        let y = text_top + i as i32 * line;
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
    let status = h - 2 * line;
    p.fill(
        Rect::new(0, status, w, line),
        Paint::from(&t.surface.raised),
    );
    let sw = p.text(
        Face::Mono,
        Size::Body,
        pad as f32,
        status,
        &e.status(),
        Paint::from(&t.text.secondary),
    );
    let help = match &e.mode {
        Mode::Normal => "i: start typing   Ctrl+S save   Ctrl+Q close   F1 all keys",
        Mode::Insert => "typing   Esc: back to commands   Ctrl+S save   F1 all keys",
        Mode::Command(l) if l.starts_with("w ") => "type the file's name, then Enter   Esc cancels",
        Mode::Command(l) if l.starts_with("e ") => {
            "type the file to open, then Enter   Esc cancels"
        }
        Mode::Search(_) => "type what to find, then Enter   Esc cancels",
        Mode::Command(_) => "Enter runs   Esc cancels",
    };
    // The keys, where there is room for them.
    let hw = p.measure(Face::Sans, Size::Small, help);
    if sw + hw + 3.0 * pad as f32 <= w as f32 {
        p.text(
            Face::Sans,
            Size::Small,
            w as f32 - hw - pad as f32,
            status,
            help,
            muted,
        );
    }
    p.text(
        Face::Mono,
        Size::Body,
        pad as f32,
        status + line,
        &e.bottom(),
        Paint::from(&t.text.primary),
    );
    if ui.help {
        help_card(p, "edit: keys and mouse", HELP);
    }
}
