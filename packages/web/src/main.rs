//! `web`: a web browser (docs/plans/M16.md step 6, made friendlier in
//! docs/plans/apps-friendly.md). HTTP/1.1 and HTTPS (TLS 1.3 through
//! `vros-tls`) over the network service (permission `network`), and
//! files of the home directory (permission `home`). Pages are read by
//! `vros-html` into text, links, tables, pictures and forms and laid
//! out here: no scripts, and no CSS beyond what hides things.
//!
//! `web [ADDRESS]`. Everything is on the toolbar and under the mouse;
//! F1 lists the keys.
//!
//! It is the same program inside VROS (a package app, its window from
//! the shell) and on a normal desktop (`cargo run --release -p web`, its
//! window from `vros-app`'s desktop back end).
#![forbid(unsafe_code)]

mod layout;
mod load;
mod net;
mod start;

use layout::{Laid, Look, Nat, Pictures, Target};
use load::{Msg, Outcome, Page, Pic};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;
use vros_app::widgets::{Buttons, Field, Typed, help_card, scroll_to, scrollbar};
use vros_app::{
    Face, Input, Key, Paint, Painter, Pointer, PointerKind, Rect, Size, Waker, Window, ctrl_letter,
    modifier, usage,
};
use vros_html::{ControlKind, form};
use vros_layout::What;

/// Letters of link hints.
const HINT_KEYS: &[u8] = b"asdfghjkl";
/// A load that takes this long ends with a notification (M17).
const SLOW: Duration = Duration::from_secs(3);
/// Pages this far from the one shown stay in memory (Back is instant).
const KEEP: usize = 3;

mod id {
    pub const BACK: u32 = 1;
    pub const FORWARD: u32 = 2;
    pub const RELOAD: u32 = 3;
    pub const HOME: u32 = 4;
    pub const ADDRESS: u32 = 5;
    pub const BOOKMARK: u32 = 6;
    pub const KEYS: u32 = 7;
}

const HELP: &[(&str, &str)] = &[
    ("", "Going places"),
    (
        "o  Ctrl+L  click the address",
        "type an address, or words to search for",
    ),
    ("O", "change the address of this page"),
    ("click  Enter", "follow the link, press the button"),
    ("f", "letters appear on links: type them to follow one"),
    ("Tab  Shift+Tab", "next and previous link or field"),
    ("Backspace  H  Alt+Left", "back"),
    ("L  Alt+Right", "forward"),
    ("r  F5", "load the page again"),
    ("Esc", "stop loading, leave a field"),
    ("", "Reading"),
    ("wheel  Up Down  j k", "scroll"),
    ("Space  b  Page Down  Page Up", "a screen down, up"),
    ("Home End  g G", "top, end"),
    ("/  Ctrl+F", "find on this page (n next, N previous)"),
    ("", "Keeping"),
    ("Ctrl+D", "bookmark this page (shown on the start page)"),
    ("y  Ctrl+C", "copy this page's address"),
    ("Ctrl+V", "paste into the address or a field"),
    ("F1", "this card"),
    ("Ctrl+Q", "close web"),
];

fn main() {
    if let Err(why) = run() {
        println!("web: {why}");
        std::process::exit(1);
    }
}

impl Pictures for Vec<Pic> {
    fn scaled(&mut self, i: usize, w: i32, h: i32) -> Option<(&[u32], bool)> {
        let Pic::Ready { pic, scaled } = self.get_mut(i)? else {
            return None;
        };
        if scaled.as_ref().is_none_or(|s| s.0 != w || s.1 != h) {
            let (px, vw, vh) = pic.scaled(w, h, w, h, 0, 0);
            *scaled = Some((vw, vh, px));
        }
        let s = scaled.as_ref()?;
        (s.0 == w && s.1 == h).then_some((&s.2[..], pic.opaque))
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Read,
    /// Typing an address.
    Address,
    /// Following a link: the letters typed so far.
    Hint(String),
    /// Typing what to find on the page.
    Find,
    /// Typing in a text field of the page.
    Edit(usize),
}

/// A hint on the screen: letters, what it goes to, where.
struct Hint {
    label: String,
    target: Target,
    x: f32,
    top: i32,
    h: i32,
}

/// One place in the history.
struct Entry {
    address: String,
    /// The form it was asked for with (sent again on reload).
    form: Option<String>,
    title: String,
    /// Kept while near the page shown.
    page: Option<Box<Page>>,
    /// The page's styles for a width and scale.
    styled: Option<layout::Styled>,
    /// The page laid out for that width and scale.
    laid: Option<Laid>,
    scroll: i32,
}

/// How a load lands in the history.
#[derive(Debug, Clone, Copy)]
enum How {
    New,
    /// In place of the page shown (reload).
    Replace,
    /// At a place it already has (back to a page no longer kept).
    Move(usize),
}

struct Loading {
    id: u64,
    address: String,
    form: Option<String>,
    how: How,
    /// The `#name` to show once it is there.
    fragment: Option<String>,
}

struct Browser {
    sh: Arc<net::Shared>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    waker: Option<Waker>,
    history: Vec<Entry>,
    at: usize,
    loading: Option<Loading>,
    mode: Mode,
    address: Field,
    /// The address field's text is all selected: typing replaces it.
    fresh: bool,
    find: Field,
    /// The text field of the page being typed in.
    edit: Field,
    focus: Option<Target>,
    /// The link under the pointer.
    hover: Option<usize>,
    message: String,
    /// The message is something that went wrong.
    warned: bool,
    hints: Vec<Hint>,
    /// What was found: item of the page, bytes from and to.
    found: Vec<(usize, usize, usize)>,
    found_at: usize,
    /// A `#name` to go to once the page is laid out.
    jump: Option<String>,
    /// The page shown is a bookmark.
    star: bool,
    buttons: Buttons,
    help: bool,
    quit: bool,
    /// From the last frame: one line, the page's area, the scroll bar.
    step: i32,
    view: Rect,
    track: Rect,
    thumb: Option<Rect>,
    /// The scroll bar is held, this far down its thumb.
    drag: Option<i32>,
}

impl Browser {
    fn entry(&self) -> Option<&Entry> {
        self.history.get(self.at)
    }

    fn page(&self) -> Option<&Page> {
        self.entry()?.page.as_deref()
    }

    fn page_mut(&mut self) -> Option<&mut Page> {
        self.history.get_mut(self.at)?.page.as_deref_mut()
    }

    fn say(&mut self, text: String) {
        self.message = text;
        self.warned = false;
    }

    fn warn(&mut self, text: String) {
        self.message = text;
        self.warned = true;
    }

    /// Whether threads may still answer.
    fn busy(&self) -> bool {
        self.loading.is_some()
            || self
                .page()
                .is_some_and(|p| p.pics.iter().any(|p| matches!(p, Pic::Waiting)))
    }

    /// Starts loading `address`.
    fn open(&mut self, w: &mut Window, address: &str, form: Option<String>, how: How) {
        let address = address.trim();
        if address.is_empty() {
            return;
        }
        let (address, fragment) = match address.split_once('#') {
            Some((a, f)) => (a, Some(f.to_string())),
            None => (address, None),
        };
        let id = self.sh.page.fetch_add(1, Ordering::Relaxed) + 1;
        self.mode = Mode::Read;
        self.message.clear();
        match load::start_page(
            &self.sh,
            &self.tx,
            self.waker,
            id,
            address.to_string(),
            form.clone(),
        ) {
            Ok(()) => {
                self.loading = Some(Loading {
                    id,
                    address: address.to_string(),
                    form,
                    how,
                    fragment,
                });
            }
            Err(e) => self.warn(e),
        }
        let _ = w;
    }

    /// Takes what the threads sent; whether anything changed.
    fn arrived(&mut self, w: &mut Window) -> bool {
        let mut changed = false;
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Page { id, outcome, took } => {
                    if self.loading.as_ref().is_some_and(|l| l.id == id) {
                        self.loaded(w, outcome, took);
                        changed = true;
                    }
                }
                Msg::Picture { id, indices, pic } => {
                    let Some(e) = self
                        .history
                        .iter_mut()
                        .find(|e| e.page.as_ref().is_some_and(|p| p.id == id))
                    else {
                        continue;
                    };
                    let Some(page) = e.page.as_mut() else {
                        continue;
                    };
                    for i in indices {
                        let sized = page
                            .doc
                            .images
                            .get(i)
                            .is_some_and(|im| im.width.is_some() && im.height.is_some());
                        let Some(slot) = page.pics.get_mut(i) else {
                            continue;
                        };
                        *slot = match &pic {
                            Some(p) => Pic::Ready {
                                pic: p.clone(),
                                scaled: None,
                            },
                            None => Pic::Missing,
                        };
                        // Its size was not known: the lines move.
                        if !sized || pic.is_none() {
                            e.laid = None;
                        }
                    }
                    if !page.pics.iter().any(|p| matches!(p, Pic::Waiting)) {
                        let shown = page
                            .pics
                            .iter()
                            .filter(|p| matches!(p, Pic::Ready { .. }))
                            .count();
                        println!(
                            "web: pictures of {}: {shown} shown, {} not",
                            page.address,
                            page.pics.len() - shown
                        );
                    }
                    changed = true;
                }
            }
        }
        changed
    }

    /// A load ended.
    fn loaded(&mut self, w: &mut Window, outcome: Result<Outcome, String>, took: Duration) {
        let Some(l) = self.loading.take() else {
            return;
        };
        let slow = took >= SLOW;
        match outcome {
            Ok(Outcome::Page(page)) => {
                println!(
                    "web: loaded {} (title {}, {} links, {} bytes{}{})",
                    page.address,
                    page.doc.title,
                    page.doc.links.len(),
                    page.bytes,
                    if page.note.is_empty() { "" } else { ", " },
                    page.note
                );
                // A slow load: the user may be elsewhere by now.
                if slow {
                    w.notify(&format!("Loaded: {}", page.doc.title));
                }
                self.message = page.note.clone();
                self.warned = !page.note.is_empty();
                w.set_title(&format!("web {}", page.doc.title));
                let mut entry = Entry {
                    address: page.address.clone(),
                    form: l.form,
                    title: page.doc.title.clone(),
                    page: Some(page),
                    styled: None,
                    laid: None,
                    scroll: 0,
                };
                match l.how {
                    How::Replace if self.at < self.history.len() => {
                        entry.scroll = self.history[self.at].scroll;
                        self.history[self.at] = entry;
                    }
                    How::Move(i) if i < self.history.len() => {
                        entry.scroll = self.history[i].scroll;
                        self.history[i] = entry;
                        self.at = i;
                    }
                    _ => {
                        self.history
                            .truncate(self.at + usize::from(!self.history.is_empty()));
                        self.history.push(entry);
                        self.at = self.history.len() - 1;
                    }
                }
                self.jump = l.fragment;
                if !matches!(self.mode, Mode::Address) {
                    self.mode = Mode::Read;
                }
                self.shown();
            }
            Ok(Outcome::Saved(line)) => {
                println!("web: {line}");
                if slow {
                    w.notify(&line);
                }
                self.say(line);
                self.pictures_go();
            }
            Err(e) => {
                println!("web: {e}");
                if slow {
                    w.notify(&format!("Not loaded: {e}"));
                }
                self.warn(e);
                self.pictures_go();
            }
        }
    }

    /// Another page is the one shown now.
    fn shown(&mut self) {
        self.focus = None;
        self.hover = None;
        self.found.clear();
        self.hints.clear();
        self.drag = None;
        // Pages far away are read again when gone back to.
        let at = self.at;
        for (i, e) in self.history.iter_mut().enumerate() {
            if i.abs_diff(at) > KEEP {
                e.page = None;
                e.styled = None;
                e.laid = None;
            }
        }
        self.star = self.entry().is_some_and(|e| start::is_bookmark(&e.address));
        self.pictures_go();
    }

    /// Fetches the pictures of the page shown that are still to come.
    fn pictures_go(&mut self) {
        let (sh, tx, waker) = (self.sh.clone(), self.tx.clone(), self.waker);
        let Some(e) = self.history.get_mut(self.at) else {
            return;
        };
        let Some(page) = e.page.as_mut() else {
            return;
        };
        if !page.pics.iter().any(|p| matches!(p, Pic::Waiting)) {
            return;
        }
        // A number of its own: what an earlier fetch still sends is not
        // taken twice.
        page.id = sh.page.fetch_add(1, Ordering::Relaxed) + 1;
        let missing = load::start_pictures(&sh, &tx, waker, page);
        for i in missing {
            page.pics[i] = Pic::Missing;
            e.laid = None;
        }
    }

    /// Moves `by` entries in the history.
    fn go(&mut self, w: &mut Window, by: isize) {
        let Some(to) = self
            .at
            .checked_add_signed(by)
            .filter(|&i| i < self.history.len())
        else {
            self.warn(
                if by < 0 {
                    "nothing to go back to"
                } else {
                    "nothing to go forward to"
                }
                .into(),
            );
            return;
        };
        let address = self.history[to].address.clone();
        println!(
            "web: {} to {address}",
            if by < 0 { "back" } else { "forward" }
        );
        if self.history[to].page.is_some() {
            // Still here: shown at once.
            self.loading = None;
            self.at = to;
            self.mode = Mode::Read;
            self.message.clear();
            w.set_title(&format!("web {}", self.history[to].title));
            self.shown();
        } else {
            let form = self.history[to].form.clone();
            self.open(w, &address, form, How::Move(to));
        }
    }

    fn reload(&mut self, w: &mut Window) {
        if let Some(e) = self.entry() {
            let (address, form) = (e.address.clone(), e.form.clone());
            self.open(w, &address, form, How::Replace);
        }
    }

    /// Stops the load under way.
    fn stop(&mut self) {
        if self.loading.take().is_some() {
            self.sh.page.fetch_add(1, Ordering::Relaxed);
            self.say("stopped".into());
            self.pictures_go();
        }
    }

    /// Where `href` of the page shown goes, as an address.
    fn resolve(&self, href: &str) -> Result<String, String> {
        let page = self.page().ok_or("no page")?;
        let href = href.trim();
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("javascript:") {
            return Err("this link needs a script, which web does not run".into());
        }
        if lower.starts_with("mailto:") || lower.starts_with("tel:") {
            return Err(format!("web does not open {href}"));
        }
        if lower.starts_with("about:") {
            return Ok(href.to_string());
        }
        let (plain, fragment) = match href.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (href, None),
        };
        let to = match &page.base {
            Some(base) => base
                .join(plain)
                .map(|u| u.to_string())
                .ok_or_else(|| format!("web cannot open {href}"))?,
            None if plain.contains("://") || start::is_path(plain) => plain.to_string(),
            None if plain.is_empty() => page.address.clone(),
            None => {
                let dir = page.address.rsplit_once('/').map_or("", |(d, _)| d);
                format!("{dir}/{plain}")
            }
        };
        Ok(match fragment {
            Some(f) => format!("{to}#{f}"),
            None => to,
        })
    }

    /// Follows link `n` of the page.
    fn follow(&mut self, w: &mut Window, n: usize) {
        let Some(href) = self.page().and_then(|p| p.doc.links.get(n)).cloned() else {
            return;
        };
        match self.resolve(&href) {
            Ok(to) => {
                // Another place on this page.
                if let Some((plain, fragment)) = to.split_once('#')
                    && self.page().is_some_and(|p| p.address == plain)
                {
                    self.jump_to(fragment);
                    return;
                }
                println!("web: following link {} to {to}", n + 1);
                self.open(w, &to, None, How::New);
            }
            Err(e) => self.warn(e),
        }
    }

    /// Scrolls to what the page names `name`.
    fn jump_to(&mut self, name: &str) {
        let step = self.step;
        let Some(e) = self.history.get_mut(self.at) else {
            return;
        };
        let top = match (name, &e.laid) {
            ("" | "top", _) => Some(0),
            (_, Some(l)) => l.anchors.iter().find(|a| a.0 == name).map(|a| a.1),
            _ => None,
        };
        match top {
            Some(top) => {
                e.scroll = (top - step / 2).max(0);
                println!("web: went to #{name}");
                self.message.clear();
            }
            None => self.warn(format!("nothing on this page is named {name}")),
        }
    }

    /// A click or Enter on a link or control (`back`: with Shift).
    fn activate(&mut self, w: &mut Window, target: Target, back: bool) {
        let i = match target {
            Target::Link(n) => return self.follow(w, n),
            Target::Control(i) => i,
        };
        let Some(page) = self
            .history
            .get_mut(self.at)
            .and_then(|e| e.page.as_deref_mut())
        else {
            return;
        };
        let controls = &mut page.doc.controls;
        let Some(c) = controls.get(i).cloned() else {
            return;
        };
        self.focus = Some(target);
        self.mode = Mode::Read;
        match c.kind {
            ControlKind::Text | ControlKind::Password => {
                self.edit = Field::new(&c.value);
                self.mode = Mode::Edit(i);
            }
            ControlKind::Checkbox => controls[i].checked = !c.checked,
            ControlKind::Radio => {
                for (j, o) in controls.iter_mut().enumerate() {
                    if o.kind == ControlKind::Radio && o.form == c.form && o.name == c.name {
                        o.checked = j == i;
                    }
                }
            }
            ControlKind::Select => self.choose(i, if back { -1 } else { 1 }),
            ControlKind::Submit => match c.form {
                Some(f) => self.submit(w, f, Some(i)),
                None => self.warn("this button belongs to no form".into()),
            },
            ControlKind::Button => {
                self.warn("this button needs a script, which web does not run".into());
            }
            ControlKind::Hidden => {}
        }
    }

    /// Moves a list's choice `by` options.
    fn choose(&mut self, i: usize, by: isize) {
        if let Some(c) = self.page_mut().and_then(|p| p.doc.controls.get_mut(i)) {
            let n = c.options.len() as isize;
            if n > 0 {
                c.selected = (c.selected as isize + by).rem_euclid(n) as usize;
            }
        }
    }

    /// Sends form `f` of the page, as when control `by` was pressed.
    fn submit(&mut self, w: &mut Window, f: usize, by: Option<usize>) {
        let Some(page) = self.page() else {
            return;
        };
        let Some(form) = page.doc.forms.get(f).cloned() else {
            return;
        };
        let by = by.or_else(|| {
            page.doc
                .controls
                .iter()
                .position(|c| c.form == Some(f) && c.kind == ControlKind::Submit)
        });
        let pairs = form::pairs(&page.doc.controls, f, by);
        if form.action == start::SEARCH {
            let words = pairs.iter().find(|p| p.0 == "q").map_or("", |p| &p.1);
            if !words.trim().is_empty() {
                let to = start::search_address(words);
                println!("web: searching the web");
                self.open(w, &to, None, How::New);
            }
            return;
        }
        let action = form.action.trim();
        let target = if action.is_empty() {
            Ok(page.address.clone())
        } else {
            self.resolve(action)
        };
        let target = match target {
            Ok(t) => t.split('#').next().unwrap_or("").to_string(),
            Err(e) => return self.warn(e),
        };
        if !target.contains("://") {
            return self.warn("this form has nowhere to send what it holds".into());
        }
        // What the form holds stays out of the log.
        let plain = target.split('?').next().unwrap_or("").to_string();
        println!("web: sending a form to {plain}");
        let query = form::query(&pairs);
        if form.post {
            self.open(w, &target, Some(query), How::New);
        } else {
            self.open(w, &format!("{plain}?{query}"), None, How::New);
        }
    }

    /// Tab: the next (or previous) link or control.
    fn tab(&mut self, back: bool) {
        let (step, view_h) = (self.step, self.view.h);
        let Some(e) = self.history.get_mut(self.at) else {
            return;
        };
        let (Some(l), Some(page)) = (&e.laid, &e.page) else {
            return;
        };
        let n = l.stops.len();
        if n == 0 {
            return self.warn("no links or fields on this page".into());
        }
        let scroll = e.scroll;
        let current = self
            .focus
            .and_then(|f| l.stops.iter().position(|s| s.0 == f));
        let next = match current {
            Some(i) if back => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None => {
                // The first (or last) one on the screen.
                let on = |s: &(Target, usize)| {
                    let r = l.rect(s.1);
                    r.y + r.h > scroll && r.y < scroll + view_h
                };
                if back {
                    l.stops.iter().rposition(on).unwrap_or(n - 1)
                } else {
                    l.stops.iter().position(on).unwrap_or(0)
                }
            }
        };
        let (target, item) = l.stops[next];
        let (top, h) = (l.rect(item).y, l.rect(item).h);
        self.focus = Some(target);
        self.mode = Mode::Read;
        if let Target::Control(i) = target
            && let Some(c) = page.doc.controls.get(i)
            && matches!(c.kind, ControlKind::Text | ControlKind::Password)
        {
            self.edit = Field::new(&c.value);
            self.mode = Mode::Edit(i);
        }
        if top < scroll {
            e.scroll = (top - step).max(0);
        } else if top + h > scroll + view_h {
            e.scroll = top + h + step - view_h;
        }
    }

    /// Labels the links and controls on the screen.
    fn make_hints(&mut self) {
        self.hints.clear();
        let Some(e) = self.entry() else {
            return;
        };
        let Some(l) = &e.laid else {
            return;
        };
        let mut hints = Vec::new();
        for &(target, item) in &l.stops {
            let r = l.rect(item);
            if r.y + r.h <= e.scroll || r.y >= e.scroll + self.view.h {
                continue;
            }
            hints.push(Hint {
                label: String::new(),
                target,
                x: r.x as f32,
                top: r.y,
                h: r.h,
            });
        }
        let n = HINT_KEYS.len();
        hints.truncate(n * n);
        let two = hints.len() > n;
        for (i, h) in hints.iter_mut().enumerate() {
            h.label = if two {
                [HINT_KEYS[i / n] as char, HINT_KEYS[i % n] as char]
                    .iter()
                    .collect()
            } else {
                (HINT_KEYS[i] as char).to_string()
            };
        }
        self.hints = hints;
    }

    /// Finds the find field's text on the page.
    fn refind(&mut self) {
        self.found.clear();
        let needle = self.find.text.to_ascii_lowercase();
        let Some(e) = self.history.get(self.at) else {
            return;
        };
        let Some(l) = &e.laid else {
            return;
        };
        if needle.is_empty() {
            return;
        }
        for (n, item) in l.items.iter().enumerate() {
            let What::Text { text, .. } = &item.what else {
                continue;
            };
            // Only ASCII letters change: the offsets stay true.
            let hay = text.to_ascii_lowercase();
            let mut from = 0;
            while let Some(i) = hay[from..].find(&needle) {
                self.found.push((n, from + i, from + i + needle.len()));
                from += i + needle.len();
            }
        }
        // Down the page (cells of a table are laid out one by one).
        self.found.sort_by_key(|f| {
            let r = l.rect(f.0);
            (r.y, r.x, f.1)
        });
        let scroll = e.scroll;
        self.found_at = self
            .found
            .iter()
            .position(|f| l.rect(f.0).y + l.rect(f.0).h > scroll)
            .unwrap_or(0);
    }

    /// Brings the current find into view.
    fn show_found(&mut self) {
        let (step, view_h) = (self.step, self.view.h);
        let Some(&(item, ..)) = self.found.get(self.found_at) else {
            return;
        };
        let Some(e) = self.history.get_mut(self.at) else {
            return;
        };
        let Some(r) = e.laid.as_ref().map(|l| l.rect(item)) else {
            return;
        };
        if r.y < e.scroll + step || r.y + r.h > e.scroll + view_h - step {
            e.scroll = (r.y - view_h / 3).max(0);
        }
    }

    fn find_step(&mut self, back: bool) {
        let n = self.found.len();
        if n == 0 {
            if !self.find.text.is_empty() {
                self.warn(format!("“{}” is not on this page", self.find.text));
            }
            return;
        }
        self.found_at = (self.found_at + if back { n - 1 } else { 1 }) % n;
        self.show_found();
    }

    fn edit_address(&mut self, text: &str, fresh: bool) {
        self.address.set(text);
        self.fresh = fresh && !text.is_empty();
        self.mode = Mode::Address;
    }

    /// The address of the page shown, as the address field has it.
    fn current(&self) -> String {
        self.entry()
            .map(|e| e.address.clone())
            .filter(|a| a != start::START)
            .unwrap_or_default()
    }

    fn copy_address(&mut self, w: &mut Window) {
        let a = self.current();
        if !a.is_empty() && w.copy(&a) {
            println!("web: copied {a}");
            self.say(format!("copied {a}"));
        } else {
            self.warn("no address to copy".into());
        }
    }

    fn bookmark(&mut self) {
        let Some(e) = self.entry() else {
            return;
        };
        if e.address == start::START {
            return self.warn("the start page is always there: it needs no bookmark".into());
        }
        match start::toggle_bookmark(&e.address, &e.title) {
            Ok(true) => {
                self.star = true;
                self.say("bookmarked: it is on the start page now".into());
            }
            Ok(false) => {
                self.star = false;
                self.say("bookmark removed".into());
            }
            Err(e) => self.warn(e),
        }
    }

    fn scroll_by(&mut self, d: i32) {
        if let Some(e) = self.history.get_mut(self.at) {
            e.scroll += d;
        }
    }

    /// Writes the text being typed back to its control.
    fn typed_back(&mut self, i: usize) {
        let text = self.edit.text.clone();
        if let Some(c) = self.page_mut().and_then(|p| p.doc.controls.get_mut(i)) {
            c.value = text;
        }
    }

    /// The shell's answer to Ctrl+V: the clipboard's first line is typed
    /// where the typing goes.
    fn pasted(&mut self, answer: Result<String, String>) {
        let text = match answer {
            Ok(t) => t,
            Err(why) => return self.warn(format!("no clipboard: {why}")),
        };
        let line = text.lines().next().unwrap_or("").trim();
        match self.mode {
            Mode::Address => {
                if std::mem::take(&mut self.fresh) {
                    self.address.clear();
                }
                self.address.insert(line);
                println!("web: pasted {} byte(s) into the address", line.len());
            }
            Mode::Find => {
                self.find.insert(line);
                self.refind();
                self.show_found();
            }
            Mode::Edit(i) => {
                self.edit.insert(line);
                self.typed_back(i);
            }
            _ => {}
        }
    }

    /// A toolbar button.
    fn press(&mut self, w: &mut Window, button: u32) {
        match button {
            id::BACK => self.go(w, -1),
            id::FORWARD => self.go(w, 1),
            id::RELOAD if self.loading.is_some() => self.stop(),
            id::RELOAD => self.reload(w),
            id::HOME => self.open(w, start::START, None, How::New),
            id::ADDRESS => {
                if self.mode != Mode::Address {
                    let current = self.current();
                    self.edit_address(&current, true);
                }
            }
            id::BOOKMARK => self.bookmark(),
            id::KEYS => self.help = true,
            _ => {}
        }
    }

    /// The link under (`x`, `y`) of the window.
    fn target_at(&self, x: i32, y: i32) -> Option<Target> {
        if !self.view.contains(x, y) {
            return None;
        }
        let e = self.entry()?;
        let l = e.laid.as_ref()?;
        let item = l.at(x - self.view.x, y - self.view.y + e.scroll)?;
        l.target(item)
    }

    /// Handles the pointer; whether to draw again.
    fn pointer(&mut self, w: &mut Window, e: Pointer) -> bool {
        if self.help {
            if e.kind == PointerKind::Down {
                self.help = false;
                return true;
            }
            return false;
        }
        if let Some(grab) = self.drag {
            match e.kind {
                PointerKind::Move => {
                    let (track, view_h) = (self.track, self.view.h);
                    let thumb_h = self.thumb.map_or(0, |t| t.h);
                    if let Some(en) = self.history.get_mut(self.at)
                        && let Some(l) = &en.laid
                    {
                        en.scroll = scroll_to(track, thumb_h, e.y, grab, view_h, l.height);
                    }
                    return true;
                }
                PointerKind::Up | PointerKind::Leave => {
                    self.drag = None;
                    return true;
                }
                _ => {}
            }
        }
        let (clicked, changed) = self.buttons.pointer(&e);
        if let Some(button) = clicked {
            self.press(w, button);
            return true;
        }
        match e.kind {
            PointerKind::Wheel => {
                self.scroll_by(-e.dy * 3 * self.step);
                true
            }
            PointerKind::Move | PointerKind::Leave => {
                let over = match (e.kind, self.target_at(e.x, e.y)) {
                    (PointerKind::Move, Some(Target::Link(n))) => Some(n),
                    _ => None,
                };
                let moved = over != self.hover;
                self.hover = over;
                changed || moved
            }
            PointerKind::Down if e.button == 1 => {
                if let Some(thumb) = self.thumb.filter(|t| t.contains(e.x, e.y)) {
                    self.drag = Some(e.y - thumb.y);
                } else if self.track.contains(e.x, e.y) {
                    // Beside the thumb: it comes under the pointer.
                    let half = self.thumb.map_or(0, |t| t.h / 2);
                    self.drag = Some(half);
                    let (track, view_h) = (self.track, self.view.h);
                    if let Some(en) = self.history.get_mut(self.at)
                        && let Some(l) = &en.laid
                    {
                        en.scroll = scroll_to(track, half * 2, e.y, half, view_h, l.height);
                    }
                } else if self.view.contains(e.x, e.y) {
                    match self.target_at(e.x, e.y) {
                        Some(t) => {
                            let back = e.modifiers & modifier::SHIFT != 0;
                            self.activate(w, t, back);
                        }
                        None => {
                            self.focus = None;
                            if self.mode != Mode::Find {
                                self.mode = Mode::Read;
                            }
                        }
                    }
                }
                true
            }
            _ => changed,
        }
    }

    /// Handles a key.
    fn key(&mut self, w: &mut Window, k: Key) {
        if self.help {
            self.help = false;
            return;
        }
        if k.usage == usage::F1 {
            self.help = true;
            return;
        }
        if ctrl_letter(&k) == Some('q') {
            self.quit = true;
            return;
        }
        let shift = k.modifiers & modifier::SHIFT != 0;
        match self.mode.clone() {
            Mode::Address => {
                // All of it is selected: what is typed takes its place.
                if std::mem::take(&mut self.fresh) {
                    let types = k.ch.is_some_and(|c| !c.is_control())
                        && k.modifiers & (modifier::CTRL | modifier::ALT) == 0;
                    if (types || matches!(k.usage, usage::BACKSPACE | usage::DELETE))
                        && k.usage != usage::ENTER
                    {
                        self.address.clear();
                        if !types {
                            return;
                        }
                    }
                }
                match self.address.key(&k) {
                    Typed::Done => {
                        let to = start::typed(&self.address.text);
                        self.open(w, &to, None, How::New);
                    }
                    Typed::Cancel => self.mode = Mode::Read,
                    Typed::Paste => {
                        // Put back for `pasted`: it replaces the text.
                        w.ask_paste();
                    }
                    _ => {}
                }
            }
            Mode::Find => match self.find.key(&k) {
                Typed::Changed => {
                    self.refind();
                    self.show_found();
                }
                Typed::Done => self.find_step(shift),
                Typed::Cancel => self.mode = Mode::Read,
                Typed::Paste => w.ask_paste(),
                Typed::Other => {}
            },
            Mode::Edit(i) => {
                if k.usage == usage::TAB {
                    return self.tab(shift);
                }
                match self.edit.key(&k) {
                    Typed::Changed => self.typed_back(i),
                    Typed::Done => {
                        let form = self
                            .page()
                            .and_then(|p| p.doc.controls.get(i))
                            .and_then(|c| c.form);
                        if let Some(f) = form {
                            self.submit(w, f, None);
                        }
                    }
                    Typed::Cancel => self.mode = Mode::Read,
                    Typed::Paste => w.ask_paste(),
                    Typed::Other => {}
                }
            }
            Mode::Hint(mut s) => match (k.usage, k.ch) {
                (usage::ESCAPE, _) => self.mode = Mode::Read,
                (usage::BACKSPACE, _) => {
                    s.pop();
                    self.mode = Mode::Hint(s);
                }
                (_, Some(c)) if HINT_KEYS.contains(&(c as u8)) => {
                    s.push(c);
                    let some = self.hints.iter().any(|h| h.label.starts_with(&s));
                    match self.hints.iter().find(|h| h.label == s).map(|h| h.target) {
                        Some(target) => {
                            self.mode = Mode::Read;
                            self.activate(w, target, false);
                        }
                        None if some => self.mode = Mode::Hint(s),
                        None => self.mode = Mode::Read,
                    }
                }
                _ => self.mode = Mode::Read,
            },
            Mode::Read => self.read_key(w, k),
        }
    }

    /// A key while reading.
    fn read_key(&mut self, w: &mut Window, k: Key) {
        let shift = k.modifiers & modifier::SHIFT != 0;
        let alt = k.modifiers & modifier::ALT != 0;
        self.message.clear();
        let step = self.step;
        let screen = (self.view.h - 2 * step).max(step);
        if let Some(letter) = ctrl_letter(&k) {
            match letter {
                'l' => {
                    let current = self.current();
                    self.edit_address(&current, true);
                }
                'f' => self.mode = Mode::Find,
                'd' => self.bookmark(),
                'r' => self.reload(w),
                'c' => self.copy_address(w),
                _ => {}
            }
            return;
        }
        // A list that has the focus: the arrows choose.
        if let Some(Target::Control(i)) = self.focus
            && matches!(k.usage, usage::UP | usage::DOWN)
            && self
                .page()
                .and_then(|p| p.doc.controls.get(i))
                .is_some_and(|c| c.kind == ControlKind::Select)
        {
            return self.choose(i, if k.usage == usage::UP { -1 } else { 1 });
        }
        match k.usage {
            usage::LEFT if alt => return self.go(w, -1),
            usage::RIGHT if alt => return self.go(w, 1),
            usage::TAB => return self.tab(shift),
            usage::ENTER => {
                if let Some(t) = self.focus {
                    self.activate(w, t, shift);
                }
                return;
            }
            usage::ESCAPE => {
                if self.loading.is_some() {
                    self.stop();
                } else {
                    self.focus = None;
                    self.found.clear();
                }
                return;
            }
            usage::F3 => return self.find_step(shift),
            usage::F5 => return self.reload(w),
            usage::BACKSPACE => return self.go(w, -1),
            usage::DOWN => return self.scroll_by(3 * step),
            usage::UP => return self.scroll_by(-3 * step),
            usage::PAGE_DOWN => return self.scroll_by(screen),
            usage::PAGE_UP => return self.scroll_by(-screen),
            usage::HOME => return self.scroll_by(i32::MIN / 2),
            usage::END => return self.scroll_by(i32::MAX / 2),
            _ => {}
        }
        match k.ch.filter(|_| !alt) {
            Some('o') => self.edit_address("", false),
            Some('O') => {
                let current = self.current();
                self.edit_address(&current, false);
            }
            Some('y') => self.copy_address(w),
            Some('f') => {
                self.make_hints();
                if self.hints.is_empty() {
                    self.warn("no links on the screen".into());
                } else {
                    self.mode = Mode::Hint(String::new());
                }
            }
            Some('H') => self.go(w, -1),
            Some('L') => self.go(w, 1),
            Some('r') => self.reload(w),
            Some('/') => self.mode = Mode::Find,
            Some('n') => self.find_step(false),
            Some('N') => self.find_step(true),
            Some('j') => self.scroll_by(3 * step),
            Some('k') => self.scroll_by(-3 * step),
            Some(' ') if shift => self.scroll_by(-screen),
            Some(' ') => self.scroll_by(screen),
            Some('b') => self.scroll_by(-screen),
            Some('g') => self.scroll_by(i32::MIN / 2),
            Some('G') => self.scroll_by(i32::MAX / 2),
            _ => {}
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut address = None;
    while let Some(a) = args.next() {
        if a == "--task" {
            args.next();
        } else {
            address = Some(a);
        }
    }
    let mut w = Window::open("web")?;
    let (tx, rx) = channel();
    let mut b = Browser {
        sh: Arc::new(net::Shared::default()),
        tx,
        rx,
        waker: w.waker().ok(),
        history: Vec::new(),
        at: 0,
        loading: None,
        mode: Mode::Read,
        address: Field::default(),
        fresh: false,
        find: Field::default(),
        edit: Field::default(),
        focus: None,
        hover: None,
        message: String::new(),
        warned: false,
        hints: Vec::new(),
        found: Vec::new(),
        found_at: 0,
        jump: None,
        star: false,
        buttons: Buttons::default(),
        help: false,
        quit: false,
        step: 20,
        view: Rect::new(0, 0, 1, 1),
        track: Rect::new(0, 0, 0, 0),
        thumb: None,
        drag: None,
    };
    println!("web: started");
    match address {
        Some(a) => b.open(&mut w, &start::typed(&a), None, How::New),
        None => {
            // The start page, and the address ready to be typed.
            b.open(&mut w, start::START, None, How::New);
            b.mode = Mode::Address;
        }
    }
    loop {
        // While threads work, look now and then even if no wake came.
        let deadline = b.busy().then(|| vros_app::clock_ns() + 250_000_000);
        match w.next(deadline) {
            Some(Input::Key(k)) => b.key(&mut w, k),
            Some(Input::Pointer(e)) => {
                if !b.pointer(&mut w, e) {
                    continue;
                }
            }
            Some(Input::Pasted) => match w.pasted() {
                Some(answer) => b.pasted(answer),
                None => continue,
            },
            Some(Input::Wake) => {
                if !b.arrived(&mut w) {
                    continue;
                }
            }
            Some(Input::Redraw) => {}
            Some(Input::Close) => return Ok(()),
            None if deadline.is_some() => {
                if !b.arrived(&mut w) {
                    continue;
                }
            }
            None => return Ok(()),
        }
        if b.quit {
            return Ok(());
        }
        w.paint(|p| paint(p, &mut b));
    }
}

/// The width of a toolbar button with `label`.
fn button_width(p: &Painter<'_, '_>, label: &str) -> i32 {
    p.measure(Face::Sans, Size::Small, label).ceil() as i32 + 2 * p.px(10.0)
}

fn paint(p: &mut Painter<'_, '_>, b: &mut Browser) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    let whole = Rect::new(0, 0, w, h);
    let gap = p.px(5.0);
    let pad = p.px(10.0);
    let bar = Buttons::height(p) + 2 * gap;
    let status = p.line(Size::Small) + p.px(6.0);
    let side = p.px(10.0);
    let view = Rect::new(0, bar, (w - side).max(1), (h - bar - status).max(1));
    b.view = view;
    b.step = p.line(Size::Body);
    b.buttons.clear();
    p.fill(whole, Paint::from(&t.surface.base));

    // The page: laid out when new, or for a new width.
    let mut relaid = false;
    if let Some(e) = b.history.get_mut(b.at)
        && let Some(page) = &e.page
        && !matches!(&e.laid, Some(l) if l.width == view.w && l.scale == p.scale)
    {
        let pics = &page.pics;
        let natural = |i: usize| match pics.get(i) {
            Some(Pic::Ready { pic, .. }) => Nat::Size(pic.w, pic.h),
            Some(Pic::Waiting) => Nat::Waiting,
            _ => Nat::Missing,
        };
        let start = std::time::Instant::now();
        if !matches!(&e.styled, Some(s) if s.width == view.w && s.scale == p.scale) {
            e.styled = Some(layout::styles(p, page, view.w, view.h));
        }
        let styled_in = start.elapsed().as_millis();
        if let Some(st) = &e.styled {
            let laid = layout::layout(p, page, st, &natural);
            println!(
                "web: laid out {} wide: {} things, {} high, styles {} ms, layout {} ms",
                view.w,
                laid.items.len(),
                laid.height,
                styled_in,
                start.elapsed().as_millis() - styled_in
            );
            e.laid = Some(laid);
        }
        relaid = true;
    }
    if relaid {
        // The lines are new: what was found is somewhere else now.
        let keep = b.found_at;
        b.refind();
        b.found_at = keep.min(b.found.len().saturating_sub(1));
        if let Some(name) = b.jump.take() {
            b.jump_to(&name);
        }
    }
    let mut total = 0;
    let mut pos = 0;
    p.clip(view);
    if let Some(e) = b.history.get_mut(b.at)
        && let (Some(page), Some(laid)) = (e.page.as_mut(), e.laid.as_ref())
    {
        e.scroll = e.scroll.clamp(0, (laid.height - view.h).max(0));
        let scroll = e.scroll;
        p.fill(view, laid.ground);
        let mut marks = Vec::new();
        for (n, &(item, from, to)) in b.found.iter().enumerate() {
            let r = laid.rect(item);
            if r.y + r.h <= scroll || r.y >= scroll + view.h {
                continue;
            }
            if let Some(it) = laid.items.get(item)
                && let What::Text { text, font, .. } = &it.what
                && let (Some(before), Some(with)) = (text.get(..from), text.get(..to))
            {
                let face = if font.mono { Face::Mono } else { Face::Sans };
                let weight = f32::from(font.weight);
                let a = p.measure_px(face, font.size, weight, before);
                let z = p.measure_px(face, font.size, weight, with);
                marks.push((item, a, z, n == b.found_at));
            }
        }
        // Drawing goes through the items once, in their order.
        marks.sort_by_key(|m| m.0);
        let Page { doc, pics, .. } = &mut **page;
        let mut look = Look {
            controls: &doc.controls,
            pictures: pics,
            focus: b.focus,
            caret: b.edit.at,
            hover: b.hover,
            found: &marks,
        };
        layout::draw(p, laid, view.y - scroll, scroll, view.h, &mut look);
        total = laid.height;
        pos = scroll;
        // Hints.
        if let Mode::Hint(typed) = &b.mode {
            let dy = view.y - scroll;
            for hint in b
                .hints
                .iter()
                .filter(|h| h.label.starts_with(typed.as_str()))
            {
                let tw = p.measure(Face::Mono, Size::Small, &hint.label);
                let top = hint.top + dy + (hint.h - p.line(Size::Small)) / 2;
                let r = Rect::new(
                    hint.x as i32 - p.px(2.0),
                    top,
                    tw as i32 + p.px(6.0),
                    p.line(Size::Small),
                );
                p.fill_rounded(r, 3.0, Paint::from(&t.state.warn));
                p.text(
                    Face::Mono,
                    Size::Small,
                    hint.x + p.px(1.0) as f32,
                    top,
                    &hint.label,
                    Paint::from(&t.text.inverse),
                );
            }
        }
    } else if b.loading.is_none() && !b.message.is_empty() {
        // Nothing to show but what went wrong.
        let m = b.message.clone();
        p.text(
            Face::Sans,
            Size::Body,
            (pad + gap) as f32,
            bar + pad,
            &m,
            Paint::from(&t.state.warn),
        );
    }
    p.clip(whole);
    b.track = Rect::new(w - side, bar, side, view.h);
    let inner = Rect::new(w - side + p.px(2.0), bar + 2, side - p.px(4.0), view.h - 4);
    b.thumb = scrollbar(p, inner, pos, view.h, total, b.drag.is_some())
        .map(|r| Rect::new(b.track.x, r.y, b.track.w, r.h));

    // The toolbar.
    p.fill(Rect::new(0, 0, w, bar), Paint::from(&t.surface.raised));
    p.fill(Rect::new(0, bar - 1, w, 1), Paint::from(&t.line.hairline));
    let has_page = b.entry().is_some();
    // A narrow window keeps the address readable: fewer, shorter buttons.
    let roomy = w >= p.px(820.0);
    let narrow = w < p.px(560.0);
    let mut x = gap;
    x = b.buttons.button(p, id::BACK, "Back", x, gap, b.at > 0) + gap;
    if !narrow {
        let forward = b.at + 1 < b.history.len();
        x = b.buttons.button(p, id::FORWARD, "Forward", x, gap, forward) + gap;
    }
    x = if b.loading.is_some() {
        b.buttons.button(p, id::RELOAD, "Stop", x, gap, true)
    } else {
        b.buttons.button(p, id::RELOAD, "Reload", x, gap, has_page)
    } + gap;
    if roomy {
        x = b.buttons.button(p, id::HOME, "Start", x, gap, true) + gap;
    }
    let mark = if b.star { "Bookmarked" } else { "Bookmark" };
    let keys = if roomy { "Keys (F1)" } else { "F1" };
    let keys_x = w - gap - button_width(p, keys);
    let mut right = keys_x;
    if !narrow {
        right -= gap + button_width(p, mark);
        b.buttons
            .button(p, id::BOOKMARK, mark, right, gap, has_page);
    }
    b.buttons.button(p, id::KEYS, keys, keys_x, gap, true);
    let field = Rect::new(
        x,
        gap,
        (right - gap - x).max(p.px(60.0)),
        Buttons::height(p),
    );
    let typing = b.mode == Mode::Address;
    let edge = if typing {
        &t.state.info
    } else {
        &t.line.hairline
    };
    p.fill_rounded(field, t.radius.small, Paint::from(edge));
    p.fill_rounded(
        Rect::new(field.x + 1, field.y + 1, field.w - 2, field.h - 2),
        t.radius.small,
        Paint::from(&t.surface.sunken),
    );
    let text_r = Rect::new(field.x + pad, field.y, field.w - 2 * pad, field.h);
    let text_top = field.y + (field.h - p.line(Size::Small)) / 2;
    if typing {
        if b.address.text.is_empty() {
            p.text(
                Face::Sans,
                Size::Small,
                (text_r.x + p.px(6.0)) as f32,
                text_top,
                "an address, or words to search for",
                Paint::from(&t.text.muted),
            );
        } else if b.fresh {
            let tw = p.measure(Face::Sans, Size::Small, &b.address.text).ceil() as i32;
            p.fill(
                Rect::new(
                    text_r.x - 1,
                    text_top,
                    tw.min(text_r.w) + 2,
                    p.line(Size::Small),
                ),
                Paint::from(&t.focus.selection),
            );
        }
        b.address.paint(
            p,
            text_r,
            Face::Sans,
            Size::Small,
            Paint::from(&t.text.primary),
            true,
            None,
        );
    } else {
        let shown = match &b.loading {
            Some(l) => l.address.clone(),
            None => b.current(),
        };
        p.clip(text_r);
        if shown.is_empty() || shown == start::START {
            p.text(
                Face::Sans,
                Size::Small,
                text_r.x as f32,
                text_top,
                "Click here (or press o) to type an address or search",
                Paint::from(&t.text.muted),
            );
        } else {
            p.text(
                Face::Sans,
                Size::Small,
                text_r.x as f32,
                text_top,
                &shown,
                Paint::from(&t.text.secondary),
            );
        }
        p.clip(whole);
    }
    b.buttons.spot(field, id::ADDRESS);

    // The line at the foot: what is going on, what a link goes to.
    let foot = Rect::new(0, h - status, w, status);
    p.fill(foot, Paint::from(&t.surface.raised));
    p.fill(Rect::new(0, foot.y, w, 1), Paint::from(&t.line.hairline));
    let foot_top = foot.y + (status - p.line(Size::Small)) / 2 + 1;
    let waiting = b.page().map_or(0, |pg| {
        pg.pics.iter().filter(|x| matches!(x, Pic::Waiting)).count()
    });
    let right_text = match (&b.mode, waiting) {
        (Mode::Find, _) if !b.find.text.is_empty() => match b.found.len() {
            0 => "not on this page".to_string(),
            n => format!("{} of {n}   Enter next   Esc done", b.found_at + 1),
        },
        (_, 0) => String::new(),
        (_, 1) => "1 picture to come".to_string(),
        (_, n) => format!("{n} pictures to come"),
    };
    let rw = p.measure(Face::Sans, Size::Small, &right_text).ceil() as i32;
    p.text(
        Face::Sans,
        Size::Small,
        (w - pad - rw) as f32,
        foot_top,
        &right_text,
        Paint::from(&t.text.muted),
    );
    let left = Rect::new(pad, foot.y, (w - 3 * pad - rw).max(1), status);
    p.clip(left);
    if b.mode == Mode::Find {
        let lw = p.text(
            Face::Sans,
            Size::Small,
            pad as f32,
            foot_top,
            "Find: ",
            Paint::from(&t.text.secondary),
        );
        let r = Rect::new(
            pad + lw.ceil() as i32,
            foot.y,
            left.w - lw.ceil() as i32,
            status,
        );
        b.find.paint(
            p,
            r,
            Face::Sans,
            Size::Small,
            Paint::from(&t.text.primary),
            true,
            None,
        );
    } else {
        let hovered = b
            .hover
            .and_then(|n| b.page().and_then(|pg| pg.doc.links.get(n)))
            .map(|href| b.resolve(href).unwrap_or_else(|_| href.trim().to_string()));
        let (text, ink) = match (&b.mode, hovered, &b.loading) {
            (Mode::Hint(_), ..) => (
                "type the letters of a link or field   Esc stop".to_string(),
                &t.text.secondary,
            ),
            (Mode::Edit(_), ..) => (
                "typing in the page   Enter send   Tab next field   Esc done".to_string(),
                &t.text.secondary,
            ),
            (_, Some(to), _) => (to, &t.text.secondary),
            (_, _, Some(l)) => (format!("loading {}…", l.address), &t.text.secondary),
            _ if !b.message.is_empty() => (
                b.message.clone(),
                if b.warned {
                    &t.state.warn
                } else {
                    &t.text.secondary
                },
            ),
            _ if !b.found.is_empty() => (
                format!(
                    "{} of {} for “{}”   n next   N previous   Esc clear",
                    b.found_at + 1,
                    b.found.len(),
                    b.find.text
                ),
                &t.text.muted,
            ),
            _ => (String::new(), &t.text.muted),
        };
        p.text(
            Face::Sans,
            Size::Small,
            pad as f32,
            foot_top,
            &text,
            Paint::from(ink),
        );
    }
    p.clip(whole);
    if b.help {
        help_card(p, "web: keys and mouse", HELP);
    }
}
