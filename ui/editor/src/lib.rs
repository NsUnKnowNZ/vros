//! The editor's state (docs/plans/M16.md step 2): a buffer of lines, a
//! cursor and Vim-style modes. [`Editor::key`] takes one key and says
//! what the app must do ([`Action`]: write, open, quit); everything else
//! (drawing, files) is the app's. No I/O here, so it is tested on the
//! host.
//!
//! Normal mode: `h j k l` and arrows, `w b e`, `0 ^ $`, `gg G`, `{N}G`,
//! Page Up/Down, `x`, `dd`, `dw`, `D`, `yy`, `p P`, `o O`, `i a I A`,
//! `J`, `u` and Ctrl+R, `/text` then `n N`, `:` commands (`w [file]`,
//! `q`, `q!`, `wq`, `x`, `e file`, `N`), counts (`3dd`, `5j`).
//!
//! In every mode, for people who do not know Vim: Ctrl+S writes (asking
//! for a name if there is none), Ctrl+Q quits (twice to leave unsaved
//! changes), Ctrl+Z and Ctrl+Y undo and redo, Ctrl+F searches, Ctrl+O
//! asks for a file to open, Ctrl+C copies the line, Ctrl+X cuts it,
//! Ctrl+V pastes. [`Editor::click`] and [`Editor::wheel`] are the
//! mouse.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod syntax;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

/// The editor's mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    /// A `:` line being typed.
    Command(String),
    /// A `/` search being typed.
    Search(String),
}

/// A key as the editor sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    /// Ctrl and a letter (lower case).
    Ctrl(char),
    Enter,
    Escape,
    Backspace,
    Delete,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

/// What the app must do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// Write the buffer to this file (`:w`), then call [`Editor::written`].
    Write(String),
    /// Write, then quit (`:wq`, `:x`).
    WriteQuit(String),
    /// Read this file into the buffer (`:e`).
    Open(String),
    Quit,
    /// `p` (true: after the cursor) or `P` with [`Editor::clipboard`] on:
    /// ask for the clipboard, give its text to [`Editor::take_text`] if
    /// there is any, then call [`Editor::put`].
    Paste(bool),
    /// Ctrl+V: ask for the clipboard and give its text to
    /// [`Editor::insert_text`] (or call [`Editor::insert_register`] if
    /// there is none).
    PasteHere,
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<String>,
    row: usize,
    col: usize,
    /// Taken in the middle of typing (at a new line): `u` goes past it
    /// to where the typing began, Ctrl+Z stops at it.
    soft: bool,
}

/// One buffer and its view.
pub struct Editor {
    pub lines: Vec<String>,
    /// Cursor line and column (in characters).
    pub row: usize,
    pub col: usize,
    /// First line shown.
    pub top: usize,
    pub mode: Mode,
    /// The file, if it has a name.
    pub file: Option<String>,
    /// Changed since read or written.
    pub modified: bool,
    /// A line for the status bar (an error, "written", ...).
    pub message: String,
    /// What `p` puts: whole lines (`dd`, `yy`) or text (`x`, `dw`).
    register: Register,
    /// The register changed since [`Editor::copied`] was last asked.
    yanked: bool,
    /// The app shares a clipboard: `p` and `P` answer [`Action::Paste`]
    /// instead of putting at once.
    pub clipboard: bool,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// A first key waiting for its second (`d`, `y`, `g`), with its
    /// count.
    pending: Option<(char, usize)>,
    count: usize,
    search: String,
    /// Lines a page moves (the app sets it from the window height).
    pub page: usize,
    /// Ctrl+Q was pressed with unsaved changes: once more quits.
    quit_asked: bool,
    /// In insert mode after an undo: the next change is kept for `u`
    /// first.
    fresh: bool,
}

#[derive(Clone, Default)]
enum Register {
    #[default]
    Empty,
    Lines(Vec<String>),
    Text(String),
}

const UNDO_MAX: usize = 200;

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// The byte index of character `c` in `s` (its length past the end).
fn byte_at(s: &str, c: usize) -> usize {
    s.char_indices().nth(c).map_or(s.len(), |(i, _)| i)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Default for Editor {
    fn default() -> Self {
        Editor::new()
    }
}

impl Editor {
    /// An empty, unnamed buffer.
    pub fn new() -> Editor {
        Editor {
            lines: vec![String::new()],
            row: 0,
            col: 0,
            top: 0,
            mode: Mode::Normal,
            file: None,
            modified: false,
            message: String::new(),
            register: Register::Empty,
            yanked: false,
            clipboard: false,
            undo: Vec::new(),
            redo: Vec::new(),
            pending: None,
            count: 0,
            search: String::new(),
            page: 20,
            quit_asked: false,
            fresh: false,
        }
    }

    /// Takes the text of `file` (read by the app).
    pub fn load(&mut self, file: &str, text: &str) {
        self.lines = text.lines().map(String::from).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.file = Some(file.into());
        self.row = 0;
        self.col = 0;
        self.top = 0;
        self.modified = false;
        self.undo.clear();
        self.redo.clear();
        self.message = format!("\"{file}\" {} line(s)", self.lines.len());
    }

    /// The buffer as file text (lines ending in `\n`).
    pub fn text(&self) -> String {
        let mut s = self.lines.join("\n");
        s.push('\n');
        s
    }

    /// The app wrote the buffer to `file`.
    pub fn written(&mut self, file: &str, bytes: usize) {
        self.file = Some(file.into());
        self.modified = false;
        self.message = format!(
            "\"{file}\" {} line(s), {bytes} byte(s) written",
            self.lines.len()
        );
    }

    fn line_len(&self) -> usize {
        chars(&self.lines[self.row])
    }

    /// Keeps the cursor inside the text (on the last character in
    /// normal mode, one past it in insert mode).
    fn clamp(&mut self) {
        self.row = self.row.min(self.lines.len() - 1);
        let max = match self.mode {
            Mode::Insert => self.line_len(),
            _ => self.line_len().saturating_sub(1),
        };
        self.col = self.col.min(max);
    }

    /// Scrolls so the cursor shows in a view of `rows` lines.
    pub fn scroll(&mut self, rows: usize) {
        let rows = rows.max(1);
        if self.row < self.top {
            self.top = self.row;
        } else if self.row >= self.top + rows {
            self.top = self.row + 1 - rows;
        }
    }

    fn save_undo(&mut self) {
        self.snapshot();
        self.modified = true;
    }

    /// Keeps the buffer as it is for `u` (before insert mode: what is
    /// typed there is one change).
    fn snapshot(&mut self) {
        self.keep(false);
    }

    fn keep(&mut self, soft: bool) {
        self.undo.push(Snapshot {
            lines: self.lines.clone(),
            row: self.row,
            col: self.col,
            soft,
        });
        if self.undo.len() > UNDO_MAX {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Undoes (or redoes) one change. `whole` (`u`) undoes everything
    /// typed in one stay in insert mode; without it (Ctrl+Z) what was
    /// typed goes line by line.
    fn restore(&mut self, from_undo: bool, whole: bool) {
        let (from, to) = if from_undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        let Some(mut s) = from.pop() else {
            self.message = if from_undo {
                "already at the oldest change".into()
            } else {
                "already at the newest change".into()
            };
            return;
        };
        while whole && from_undo && s.soft {
            match from.pop() {
                Some(older) => s = older,
                None => break,
            }
        }
        to.push(Snapshot {
            lines: core::mem::replace(&mut self.lines, s.lines),
            row: self.row,
            col: self.col,
            soft: s.soft && !whole,
        });
        self.row = s.row;
        self.col = s.col;
        self.modified = true;
        self.clamp();
    }

    /// One key.
    pub fn key(&mut self, k: Key) -> Action {
        let asked = core::mem::take(&mut self.quit_asked);
        if let Key::Ctrl(c) = k
            && let Some(action) = self.shortcut(c, asked)
        {
            self.clamp();
            return action;
        }
        let action = match self.mode.clone() {
            Mode::Insert => {
                self.insert_key(k);
                Action::None
            }
            Mode::Command(line) => self.line_key(k, line, true),
            Mode::Search(line) => self.line_key(k, line, false),
            Mode::Normal => self.normal_key(k),
        };
        self.clamp();
        action
    }

    /// The keys that work in every mode (Ctrl and a letter); `None` if
    /// `c` is not one of them here.
    fn shortcut(&mut self, c: char, quit_asked: bool) -> Option<Action> {
        let typing = self.mode == Mode::Insert;
        // A `:` or `/` line being typed is dropped.
        let leave_line = |e: &mut Editor| {
            if matches!(e.mode, Mode::Command(_) | Mode::Search(_)) {
                e.mode = Mode::Normal;
            }
        };
        match c {
            's' => {
                leave_line(self);
                match self.file.clone() {
                    Some(f) => return Some(Action::Write(f)),
                    None => {
                        // Ask for the name: `:w ` waits for it.
                        self.leave_insert();
                        self.mode = Mode::Command("w ".into());
                        self.message.clear();
                    }
                }
            }
            'q' => {
                leave_line(self);
                if self.modified && !quit_asked {
                    self.quit_asked = true;
                    self.message =
                        "unsaved changes: Ctrl+S saves them, Ctrl+Q again leaves them".into();
                } else {
                    return Some(Action::Quit);
                }
            }
            'z' | 'y' => {
                leave_line(self);
                self.restore(c == 'z', false);
                self.fresh = typing;
            }
            'f' => {
                self.leave_insert();
                self.mode = Mode::Search(String::new());
            }
            'o' => {
                self.leave_insert();
                if self.modified {
                    self.message = "unsaved changes: Ctrl+S first".into();
                    self.mode = Mode::Normal;
                } else {
                    self.mode = Mode::Command("e ".into());
                    self.message.clear();
                }
            }
            'c' | 'x' => {
                leave_line(self);
                if c == 'x' {
                    self.save_undo();
                    let line = self.lines.remove(self.row);
                    if self.lines.is_empty() {
                        self.lines.push(String::new());
                    }
                    self.yank(Register::Lines(vec![line]));
                    self.message = "line cut (Ctrl+V puts it back)".into();
                    self.fresh = typing;
                } else {
                    self.yank(Register::Lines(vec![self.lines[self.row].clone()]));
                    self.message = "line copied".into();
                }
            }
            'v' => {
                leave_line(self);
                return Some(Action::PasteHere);
            }
            _ => return None,
        }
        Some(Action::None)
    }

    /// Insert mode back to normal mode (the cursor steps back, as Escape
    /// does).
    fn leave_insert(&mut self) {
        if self.mode == Mode::Insert {
            self.mode = Mode::Normal;
            self.col = self.col.saturating_sub(1);
        }
    }

    /// Puts `text` in at the cursor (line breaks make lines), as one
    /// change; the cursor ends after it.
    pub fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.save_undo();
        self.fresh = self.mode == Mode::Insert;
        self.col = self.col.min(self.line_len());
        for c in text.chars() {
            match c {
                '\r' => {}
                '\n' => {
                    let line = &mut self.lines[self.row];
                    let at = byte_at(line, self.col);
                    let rest = line.split_off(at);
                    self.row += 1;
                    self.col = 0;
                    self.lines.insert(self.row, rest);
                }
                '\t' => {
                    for _ in 0..4 {
                        self.insert_char(' ');
                    }
                }
                c if c.is_control() => {}
                c => self.insert_char(c),
            }
        }
        self.clamp();
    }

    /// Ctrl+V without a clipboard: what was last copied or cut here.
    pub fn insert_register(&mut self) {
        match self.register.clone() {
            Register::Empty => self.message = "nothing to paste".into(),
            Register::Text(t) => self.insert_text(&t),
            Register::Lines(lines) => {
                let mut text = lines.join("\n");
                text.push('\n');
                self.col = 0;
                self.insert_text(&text);
            }
        }
    }

    /// A click on line `row` (from 0), character `col`: the cursor goes
    /// there (to the end of the text when the click is past it).
    pub fn click(&mut self, row: usize, col: usize) {
        if matches!(self.mode, Mode::Command(_) | Mode::Search(_)) {
            self.mode = Mode::Normal;
        }
        self.pending = None;
        self.count = 0;
        self.row = row.min(self.lines.len() - 1);
        self.col = col;
        self.clamp();
    }

    /// The wheel: the view moves `lines` down (negative: up) in a window
    /// of `rows` lines, and the cursor stays in sight.
    pub fn wheel(&mut self, lines: isize, rows: usize) {
        let rows = rows.max(1);
        let last = self.lines.len().saturating_sub(1);
        self.top = self.top.saturating_add_signed(lines).min(last);
        self.row = self.row.clamp(self.top, (self.top + rows - 1).min(last));
        self.clamp();
    }

    fn insert_key(&mut self, k: Key) {
        // After an undo, or at each new line, what is typed next is a
        // change of its own for `u`.
        let changes = matches!(
            k,
            Key::Char(_) | Key::Tab | Key::Enter | Key::Backspace | Key::Delete
        );
        if changes {
            if core::mem::take(&mut self.fresh) {
                self.snapshot();
            } else if k == Key::Enter {
                self.keep(true);
            }
        }
        match k {
            Key::Escape => {
                self.mode = Mode::Normal;
                self.col = self.col.saturating_sub(1);
            }
            Key::Char(c) => self.insert_char(c),
            Key::Tab => {
                for _ in 0..4 {
                    self.insert_char(' ');
                }
            }
            Key::Enter => {
                let line = &mut self.lines[self.row];
                let at = byte_at(line, self.col);
                let rest = line.split_off(at);
                // Keep the indent.
                let indent: String = line.chars().take_while(|c| *c == ' ').collect();
                self.row += 1;
                self.col = chars(&indent);
                self.lines.insert(self.row, indent + &rest);
                self.modified = true;
            }
            Key::Backspace => {
                if self.col > 0 {
                    let line = &mut self.lines[self.row];
                    let at = byte_at(line, self.col - 1);
                    line.remove(at);
                    self.col -= 1;
                    self.modified = true;
                } else if self.row > 0 {
                    let line = self.lines.remove(self.row);
                    self.row -= 1;
                    self.col = self.line_len();
                    self.lines[self.row].push_str(&line);
                    self.modified = true;
                }
            }
            Key::Delete => self.delete_char_or_join(),
            other => {
                self.motion(other, 1);
            }
        }
    }

    fn insert_char(&mut self, c: char) {
        let line = &mut self.lines[self.row];
        let at = byte_at(line, self.col);
        line.insert(at, c);
        self.col += 1;
        self.modified = true;
    }

    fn delete_char_or_join(&mut self) {
        if self.col < self.line_len() {
            let line = &mut self.lines[self.row];
            let at = byte_at(line, self.col);
            line.remove(at);
            self.modified = true;
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
            self.modified = true;
        }
    }

    /// A key that moves the cursor; true if it was one.
    fn motion(&mut self, k: Key, n: usize) -> bool {
        match k {
            Key::Left | Key::Char('h') => self.col = self.col.saturating_sub(n),
            Key::Right | Key::Char('l') => self.col += n,
            Key::Up | Key::Char('k') => self.row = self.row.saturating_sub(n),
            Key::Down | Key::Char('j') => self.row = (self.row + n).min(self.lines.len() - 1),
            Key::Home | Key::Char('0') => self.col = 0,
            Key::End | Key::Char('$') => self.col = usize::MAX,
            Key::Char('^') => {
                self.col = self.lines[self.row]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .count()
            }
            Key::PageUp => self.row = self.row.saturating_sub(self.page * n),
            Key::PageDown => self.row = (self.row + self.page * n).min(self.lines.len() - 1),
            Key::Char('w') => {
                for _ in 0..n {
                    self.word_forward();
                }
            }
            Key::Char('b') => {
                for _ in 0..n {
                    self.word_back();
                }
            }
            Key::Char('e') => {
                for _ in 0..n {
                    self.word_end();
                }
            }
            _ => return false,
        }
        true
    }

    fn char_at(&self, row: usize, col: usize) -> Option<char> {
        self.lines[row].chars().nth(col)
    }

    fn word_forward(&mut self) {
        let start = self.char_at(self.row, self.col);
        let class = |c: Option<char>| {
            c.map(|c| {
                if is_word(c) {
                    1
                } else if c.is_whitespace() {
                    0
                } else {
                    2
                }
            })
        };
        let from = class(start);
        // Leave the current word, then skip blanks (across lines).
        while self.col < self.line_len()
            && class(self.char_at(self.row, self.col)) == from
            && from != Some(0)
        {
            self.col += 1;
        }
        loop {
            if self.col >= self.line_len() {
                if self.row + 1 >= self.lines.len() {
                    self.col = self.line_len();
                    return;
                }
                self.row += 1;
                self.col = 0;
                if self.line_len() == 0 {
                    return;
                }
                continue;
            }
            if class(self.char_at(self.row, self.col)) == Some(0) {
                self.col += 1;
            } else {
                return;
            }
        }
    }

    fn word_back(&mut self) {
        let class = |c: char| {
            if is_word(c) {
                1
            } else if c.is_whitespace() {
                0
            } else {
                2
            }
        };
        loop {
            if self.col == 0 {
                if self.row == 0 {
                    return;
                }
                self.row -= 1;
                self.col = self.line_len();
                if self.col == 0 {
                    return;
                }
                continue;
            }
            let c = self.char_at(self.row, self.col - 1).unwrap_or(' ');
            if class(c) == 0 {
                self.col -= 1;
            } else {
                break;
            }
        }
        let k = class(self.char_at(self.row, self.col - 1).unwrap_or(' '));
        while self.col > 0 && class(self.char_at(self.row, self.col - 1).unwrap_or(' ')) == k {
            self.col -= 1;
        }
    }

    fn word_end(&mut self) {
        let class = |c: char| {
            if is_word(c) {
                1
            } else if c.is_whitespace() {
                0
            } else {
                2
            }
        };
        self.col += 1;
        loop {
            match self.char_at(self.row, self.col) {
                None => {
                    if self.row + 1 >= self.lines.len() {
                        return;
                    }
                    self.row += 1;
                    self.col = 0;
                }
                Some(c) if class(c) == 0 => self.col += 1,
                Some(c) => {
                    let k = class(c);
                    while self
                        .char_at(self.row, self.col + 1)
                        .is_some_and(|c| class(c) == k)
                    {
                        self.col += 1;
                    }
                    return;
                }
            }
        }
    }

    fn normal_key(&mut self, k: Key) -> Action {
        if let Key::Char(d @ '0'..='9') = k
            && (d != '0' || self.count > 0)
        {
            self.count = self.count * 10 + d.to_digit(10).unwrap_or(0) as usize;
            return Action::None;
        }
        let n = self.count.max(1);
        let counted = self.count > 0;
        self.count = 0;
        if let Some((first, before)) = self.pending.take() {
            // `2dd` and `d2d` both count.
            self.two_keys(first, k, before * n);
            return Action::None;
        }
        self.message.clear();
        if self.motion(k, n) {
            return Action::None;
        }
        match k {
            Key::Char(c @ ('d' | 'y' | 'g')) => self.pending = Some((c, n)),
            Key::Char('G') => {
                self.row = if counted {
                    n.saturating_sub(1).min(self.lines.len() - 1)
                } else {
                    self.lines.len() - 1
                };
                self.col = 0;
            }
            Key::Char('i') => {
                self.snapshot();
                self.mode = Mode::Insert;
            }
            Key::Char('a') => {
                self.snapshot();
                self.mode = Mode::Insert;
                if self.line_len() > 0 {
                    self.col += 1;
                }
            }
            Key::Char('I') => {
                self.snapshot();
                self.mode = Mode::Insert;
                self.motion(Key::Char('^'), 1);
            }
            Key::Char('A') => {
                self.snapshot();
                self.mode = Mode::Insert;
                self.col = self.line_len();
            }
            Key::Char(c @ ('o' | 'O')) => {
                self.save_undo();
                let indent: String = self.lines[self.row]
                    .chars()
                    .take_while(|c| *c == ' ')
                    .collect();
                if c == 'o' {
                    self.row += 1;
                }
                self.col = chars(&indent);
                self.lines.insert(self.row, indent);
                self.mode = Mode::Insert;
            }
            Key::Char('x') | Key::Delete => {
                if self.line_len() > 0 {
                    self.save_undo();
                    let line = &mut self.lines[self.row];
                    let a = byte_at(line, self.col);
                    let b = byte_at(line, self.col + n);
                    let cut = line[a..b].to_string();
                    line.replace_range(a..b, "");
                    self.yank(Register::Text(cut));
                }
            }
            Key::Char('D') => {
                self.save_undo();
                let line = &mut self.lines[self.row];
                let a = byte_at(line, self.col);
                let cut = line[a..].to_string();
                line.truncate(a);
                self.yank(Register::Text(cut));
            }
            Key::Char('J') => {
                if self.row + 1 < self.lines.len() {
                    self.save_undo();
                    let next = self.lines.remove(self.row + 1);
                    let line = &mut self.lines[self.row];
                    self.col = chars(line);
                    let next = next.trim_start();
                    if !line.is_empty() && !next.is_empty() {
                        line.push(' ');
                    }
                    line.push_str(next);
                }
            }
            Key::Char(c @ ('p' | 'P')) if self.clipboard => return Action::Paste(c == 'p'),
            Key::Char(c @ ('p' | 'P')) => self.put(c == 'p'),
            Key::Char('u') => self.restore(true, true),
            Key::Ctrl('r') => self.restore(false, true),
            Key::Char(':') => self.mode = Mode::Command(String::new()),
            Key::Char('/') => self.mode = Mode::Search(String::new()),
            Key::Char('n') => self.find(true),
            Key::Char('N') => self.find(false),
            Key::Escape => {}
            _ => {}
        }
        Action::None
    }

    fn two_keys(&mut self, first: char, k: Key, n: usize) {
        match (first, k) {
            ('g', Key::Char('g')) => {
                self.row = 0;
                self.col = 0;
            }
            ('d', Key::Char('d')) => {
                self.save_undo();
                let end = (self.row + n).min(self.lines.len());
                let taken: Vec<String> = self.lines.drain(self.row..end).collect();
                self.yank(Register::Lines(taken));
                if self.lines.is_empty() {
                    self.lines.push(String::new());
                }
                self.row = self.row.min(self.lines.len() - 1);
                self.col = 0;
            }
            ('y', Key::Char('y')) => {
                let end = (self.row + n).min(self.lines.len());
                self.yank(Register::Lines(self.lines[self.row..end].to_vec()));
                self.message = format!("{} line(s) copied", end - self.row);
            }
            ('d' | 'y', Key::Char('w' | 'e' | '$')) => {
                let (row, col) = (self.row, self.col);
                let motion = match k {
                    Key::Char('$') => Key::End,
                    other => other,
                };
                self.motion(motion, n);
                // Within the line only.
                let end = if self.row != row {
                    chars(&self.lines[row])
                } else if motion == Key::Char('e') {
                    (self.col + 1).min(chars(&self.lines[row]))
                } else {
                    self.col.min(chars(&self.lines[row]))
                };
                self.row = row;
                self.col = col;
                let line = &self.lines[row];
                let (a, b) = (byte_at(line, col), byte_at(line, end));
                if a < b {
                    let text = line[a..b].to_string();
                    if first == 'd' {
                        self.save_undo();
                        self.lines[row].replace_range(a..b, "");
                    }
                    self.yank(Register::Text(text));
                }
            }
            _ => {}
        }
    }

    fn yank(&mut self, r: Register) {
        self.register = r;
        self.yanked = true;
    }

    /// What was deleted or copied since the last call, as text for a
    /// clipboard: whole lines end with a line break each.
    pub fn copied(&mut self) -> Option<String> {
        if !core::mem::take(&mut self.yanked) {
            return None;
        }
        match &self.register {
            Register::Empty => None,
            Register::Text(t) => Some(t.clone()),
            Register::Lines(lines) => Some(lines.iter().fold(String::new(), |mut s, l| {
                s.push_str(l);
                s.push('\n');
                s
            })),
        }
    }

    /// Makes clipboard text what `p` puts: text with a line break is
    /// whole lines, other text goes in at the cursor.
    pub fn take_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.register = if text.contains('\n') {
            Register::Lines(text.lines().map(String::from).collect())
        } else {
            Register::Text(String::from(text))
        };
    }

    /// Puts the register after (`p`) or before (`P`) the cursor.
    pub fn put(&mut self, after: bool) {
        self.put_register(after);
        self.clamp();
    }

    fn put_register(&mut self, after: bool) {
        match self.register.clone() {
            Register::Empty => self.message = "nothing to put".into(),
            Register::Lines(lines) => {
                self.save_undo();
                let at = if after { self.row + 1 } else { self.row };
                for (i, l) in lines.into_iter().enumerate() {
                    self.lines.insert(at + i, l);
                }
                self.row = at;
                self.col = 0;
            }
            Register::Text(t) => {
                self.save_undo();
                let col = if after && self.line_len() > 0 {
                    self.col + 1
                } else {
                    self.col
                };
                let line = &mut self.lines[self.row];
                let at = byte_at(line, col);
                line.insert_str(at, &t);
                self.col = col + chars(&t).saturating_sub(1);
            }
        }
    }

    fn find(&mut self, forward: bool) {
        if self.search.is_empty() {
            self.message = "no search yet (type /)".into();
            return;
        }
        let total = self.lines.len();
        let needle = self.search.clone();
        for step in 0..=total {
            let row = if forward {
                (self.row + step) % total
            } else {
                (self.row + total - step % total) % total
            };
            let line = &self.lines[row];
            let found = if step == 0 {
                // In the cursor's own line: after (or before) it.
                if forward {
                    let from = byte_at(line, self.col + 1).min(line.len());
                    line[from..].find(&needle).map(|i| chars(&line[..from + i]))
                } else {
                    let to = byte_at(line, self.col);
                    line[..to].rfind(&needle).map(|i| chars(&line[..i]))
                }
            } else if forward {
                line.find(&needle).map(|i| chars(&line[..i]))
            } else {
                line.rfind(&needle).map(|i| chars(&line[..i]))
            };
            if let Some(col) = found {
                if (forward && row < self.row) || (!forward && row > self.row) {
                    self.message = "search wrapped around".into();
                }
                self.row = row;
                self.col = col;
                return;
            }
        }
        self.message = format!("not found: {needle}");
    }

    fn line_key(&mut self, k: Key, mut line: String, command: bool) -> Action {
        match k {
            Key::Escape => self.mode = Mode::Normal,
            Key::Backspace => {
                if line.pop().is_none() {
                    self.mode = Mode::Normal;
                } else {
                    self.mode = if command {
                        Mode::Command(line)
                    } else {
                        Mode::Search(line)
                    };
                }
            }
            Key::Char(c) => {
                line.push(c);
                self.mode = if command {
                    Mode::Command(line)
                } else {
                    Mode::Search(line)
                };
            }
            Key::Enter => {
                self.mode = Mode::Normal;
                if command {
                    return self.run(line.trim());
                }
                if !line.is_empty() {
                    self.search = line;
                }
                self.find(true);
            }
            _ => {}
        }
        Action::None
    }

    /// A `:` command.
    fn run(&mut self, line: &str) -> Action {
        let (verb, arg) = match line.split_once(' ') {
            Some((v, a)) => (v, Some(a.trim()).filter(|a| !a.is_empty())),
            None => (line, None),
        };
        let file = || arg.map(String::from).or_else(|| self.file.clone());
        match verb {
            "" => Action::None,
            "w" => match file() {
                Some(f) => Action::Write(f),
                None => {
                    self.message = "no file name: :w NAME".into();
                    Action::None
                }
            },
            "wq" | "x" => match file() {
                Some(f) => Action::WriteQuit(f),
                None => {
                    self.message = "no file name: :wq NAME".into();
                    Action::None
                }
            },
            "q" if self.modified => {
                self.message = "unsaved changes: :w to write, :q! to leave them".into();
                Action::None
            }
            "q" | "q!" => Action::Quit,
            "e" | "e!" => match arg {
                Some(_) if self.modified && verb == "e" => {
                    self.message = "unsaved changes: :w first, or :e! NAME".into();
                    Action::None
                }
                Some(f) => Action::Open(f.into()),
                None => {
                    self.message = "which file? :e NAME".into();
                    Action::None
                }
            },
            n if n.parse::<usize>().is_ok() => {
                let n: usize = n.parse().unwrap_or(1);
                self.row = n.saturating_sub(1).min(self.lines.len() - 1);
                self.col = 0;
                Action::None
            }
            other => {
                self.message = format!("not a command: {other}");
                Action::None
            }
        }
    }

    /// The status line: mode, file, changed mark, position.
    pub fn status(&self) -> String {
        let mode = match &self.mode {
            Mode::Normal => "NORMAL",
            Mode::Insert => "INSERT",
            Mode::Command(_) | Mode::Search(_) => "",
        };
        format!(
            "{mode}  {}{}  {}:{}",
            self.file.as_deref().unwrap_or("[no name]"),
            if self.modified { " [+]" } else { "" },
            self.row + 1,
            self.col + 1
        )
    }

    /// The bottom line: the `:` or `/` being typed, or the message.
    pub fn bottom(&self) -> String {
        match &self.mode {
            Mode::Command(l) => format!(":{l}"),
            Mode::Search(l) => format!("/{l}"),
            _ => self.message.clone(),
        }
    }
}
