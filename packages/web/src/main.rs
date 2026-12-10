//! `web`: a web browser (docs/plans/M16.md step 6). Plain HTTP/1.1 over
//! the network service (permission `network`) and HTML files in the home
//! directory (permission `home`). Pages are read by `vros-html` into
//! blocks of text and links and laid out here: no CSS, no scripts, no
//! pictures. HTTPS through `vros-tls` (TLS 1.3), with the roots in
//! `roots.bin` and `certs/` in the home directory.
//!
//! `web [ADDRESS]`. Keys: o (or Ctrl+L) address, f follow a link by its
//! letters, H or Backspace back, L forward, r reload, j k scroll, Space
//! and b a page, g G top and end.
#![forbid(unsafe_code)]
// `std::os::vros::rt` (random numbers for TLS) is std's own dependency.
#![feature(rustc_private)]

mod layout;
mod tls;

use layout::Line;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use vros_app::{Face, Input, Paint, Painter, Rect, Size, Window, modifier, usage};
use vros_html::url::Url;
use vros_html::{Block, Document, Kind, Run, http};

/// Most bytes one page may have.
const PAGE_MAX: usize = 16 << 20;
/// HID usage of the L key (Ctrl+L).
const KEY_L: u16 = 0x0F;
const KEY_V: u16 = 0x19;
/// Letters of link hints.
const HINT_KEYS: &[u8] = b"asdfghjkl";

fn main() {
    if let Err(why) = run() {
        println!("web: {why}");
        std::process::exit(1);
    }
}

/// A page read and parsed.
struct Page {
    /// Where it came from, after redirects: a URL or a file path.
    address: String,
    base: Option<Url>,
    doc: Document,
    /// What the server said when it was not `200 OK`.
    note: String,
    bytes: usize,
}

/// Reads `address`: an `http://` URL (or a bare host), or a file path
/// starting with `/`.
fn load(address: &str) -> Result<Page, String> {
    if address.starts_with('/') {
        let data = std::fs::read(address).map_err(|e| format!("cannot read {address}: {e}"))?;
        let ct = if address.ends_with(".html") || address.ends_with(".htm") {
            "text/html"
        } else {
            "text/plain"
        };
        let text = String::from_utf8_lossy(&data).into_owned();
        return Ok(page(
            address.to_string(),
            None,
            ct,
            &text,
            data.len(),
            String::new(),
        ));
    }
    let mut url = Url::parse(address).ok_or_else(|| format!("{address} is not a web address"))?;
    for _ in 0..8 {
        let r = get(&url)?;
        if let Some(to) = r.redirect() {
            url = url
                .join(to)
                .ok_or_else(|| format!("{url} sends to {to}, which web cannot open"))?;
            continue;
        }
        let note = if r.status == 200 && !r.reason.contains("not checked") {
            String::new()
        } else {
            format!("{} {}", r.status, r.reason)
        };
        let text = r.text();
        return Ok(page(
            url.to_string(),
            Some(url),
            &r.content_type,
            &text,
            r.body.len(),
            note,
        ));
    }
    Err(format!("{address}: too many redirects"))
}

/// `GET url` on a new connection, read to its end.
fn get(url: &Url) -> Result<http::Response, String> {
    let at = format!("{}:{}", url.host, url.port);
    let addr = at
        .to_socket_addrs()
        .map_err(|e| format!("cannot find {}: {e}", url.host))?
        .next()
        .ok_or_else(|| format!("cannot find {}", url.host))?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .map_err(|e| format!("cannot connect to {at}: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(20)));
    let default = if url.scheme == "https" { 443 } else { 80 };
    let host = if url.port == default {
        url.host.as_str()
    } else {
        at.as_str()
    };
    let request = http::request(host, &url.path);
    if url.scheme == "https" {
        let (raw, dated) = tls::exchange(&mut s, &url.host, request.as_bytes(), PAGE_MAX)
            .map_err(|e| format!("{url}: {e}"))?;
        let mut r = http::parse(&raw).map_err(|e| format!("{url}: {e}"))?;
        if !dated {
            r.reason
                .push_str(" (certificate dates not checked: VROS has no wall clock yet)");
        }
        return Ok(r);
    }
    s.write_all(request.as_bytes())
        .map_err(|e| format!("cannot send to {at}: {e}"))?;
    let mut raw = Vec::new();
    let mut chunk = vec![0u8; 32 * 1024];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > PAGE_MAX {
                    return Err(format!("{url} is larger than {} MiB", PAGE_MAX >> 20));
                }
            }
            Err(e) => return Err(format!("{url}: {e}")),
        }
    }
    http::parse(&raw).map_err(|e| format!("{url}: {e}"))
}

/// A page from its text and type.
fn page(
    address: String,
    base: Option<Url>,
    ct: &str,
    text: &str,
    bytes: usize,
    note: String,
) -> Page {
    let head = text.get(..512).unwrap_or(text).to_ascii_lowercase();
    let html = ct.starts_with("text/html")
        || ct.starts_with("application/xhtml")
        || (ct.is_empty() && (head.contains("<html") || head.contains("<!doctype")));
    let plain = |s: &str| Document {
        title: address.clone(),
        blocks: vec![Block {
            kind: Kind::Pre,
            marker: String::new(),
            runs: vec![Run {
                text: s.to_string(),
                style: Default::default(),
            }],
        }],
        links: Vec::new(),
    };
    let doc = if html {
        let mut d = vros_html::parse(text);
        if d.title.is_empty() {
            d.title = address.clone();
        }
        d
    } else if ct.starts_with("text/") || ct.is_empty() {
        plain(text)
    } else {
        plain(&format!(
            "This is {ct} ({bytes} bytes), which web does not show."
        ))
    };
    Page {
        address,
        base,
        doc,
        note,
        bytes,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Read,
    /// Typing an address.
    Address(String),
    /// Following a link: the letters typed so far.
    Hint(String),
}

/// A link hint on the screen: letters, link, where.
struct Hint {
    label: String,
    link: usize,
    x: f32,
    top: i32,
    h: i32,
}

/// A load that takes this long ends with a notification (M17).
const SLOW: std::time::Duration = std::time::Duration::from_secs(3);

struct Browser {
    page: Option<Page>,
    /// Addresses visited, with where they were scrolled to.
    history: Vec<(String, i32)>,
    at: usize,
    mode: Mode,
    message: String,
    scroll: i32,
    /// The page laid out for a width and scale.
    layout: Option<(i32, f32, Vec<Line>, i32)>,
    hints: Vec<Hint>,
    /// From the last frame: one line, the content area's height.
    step: i32,
    view_h: i32,
}

impl Browser {
    /// Opens `address` (a new history entry unless `back` is set).
    fn open(&mut self, w: &mut Window, address: &str, history: bool) {
        let address = address.trim();
        if address.is_empty() {
            return;
        }
        self.message = format!("loading {address}…");
        self.mode = Mode::Read;
        w.paint(|p| paint(p, self));
        let start = std::time::Instant::now();
        let loaded = load(address);
        // A slow load: the user may be elsewhere by now, so say it ended.
        if start.elapsed() >= SLOW {
            match &loaded {
                Ok(page) => w.notify(&format!("Loaded: {}", page.doc.title)),
                Err(e) => w.notify(&format!("Not loaded: {e}")),
            }
        }
        match loaded {
            Ok(page) => {
                println!(
                    "web: loaded {} (title {}, {} links, {} bytes{}{})",
                    page.address,
                    page.doc.title,
                    page.doc.links.len(),
                    page.bytes,
                    if page.note.is_empty() { "" } else { ", " },
                    page.note
                );
                self.message = page.note.clone();
                w.set_title(&format!("web {}", page.doc.title));
                if history {
                    if let Some(h) = self.history.get_mut(self.at) {
                        h.1 = self.scroll;
                    }
                    self.history
                        .truncate(self.at + usize::from(!self.history.is_empty()));
                    self.history.push((page.address.clone(), 0));
                    self.at = self.history.len() - 1;
                    self.scroll = 0;
                }
                self.page = Some(page);
                self.layout = None;
            }
            Err(e) => {
                println!("web: {e}");
                self.message = e;
            }
        }
    }

    /// Moves `by` entries in the history.
    fn go(&mut self, w: &mut Window, by: isize) {
        let Some(to) = self
            .at
            .checked_add_signed(by)
            .filter(|&i| i < self.history.len())
        else {
            self.message = if by < 0 {
                "nothing to go back to"
            } else {
                "nothing to go forward to"
            }
            .into();
            return;
        };
        if let Some(h) = self.history.get_mut(self.at) {
            h.1 = self.scroll;
        }
        self.at = to;
        let (address, scroll) = self.history[to].clone();
        println!(
            "web: {} to {address}",
            if by < 0 { "back" } else { "forward" }
        );
        self.open(w, &address, false);
        self.scroll = scroll;
    }

    /// The address link `i` of the page points to.
    fn link(&self, i: usize) -> Result<String, String> {
        let page = self.page.as_ref().ok_or("no page")?;
        let href = page.doc.links.get(i).ok_or("no such link")?.trim();
        if href.starts_with('#') {
            return Err("links within a page are not followed yet".into());
        }
        match &page.base {
            Some(base) => base
                .join(href)
                .map(|u| u.to_string())
                .ok_or_else(|| format!("web cannot open {href}")),
            None if href.contains("://") => Ok(href.to_string()),
            None if href.starts_with('/') => Ok(href.to_string()),
            None => {
                let dir = page.address.rsplit_once('/').map_or("", |(d, _)| d);
                Ok(format!("{dir}/{href}"))
            }
        }
    }

    /// Labels the links on the screen.
    fn make_hints(&mut self) {
        self.hints.clear();
        let Some((.., lines, _)) = &self.layout else {
            return;
        };
        let mut seen = Vec::new();
        for l in lines {
            if l.top + l.h <= self.scroll || l.top >= self.scroll + self.view_h {
                continue;
            }
            for piece in &l.pieces {
                if let Some(link) = piece.link
                    && !seen.contains(&(link, l.top))
                {
                    seen.push((link, l.top));
                    self.hints.push(Hint {
                        label: String::new(),
                        link,
                        x: piece.x,
                        top: l.top,
                        h: l.h,
                    });
                }
            }
        }
        let n = HINT_KEYS.len();
        self.hints.truncate(n * n);
        let two = self.hints.len() > n;
        for (i, h) in self.hints.iter_mut().enumerate() {
            h.label = if two {
                [HINT_KEYS[i / n] as char, HINT_KEYS[i % n] as char]
                    .iter()
                    .collect()
            } else {
                (HINT_KEYS[i] as char).to_string()
            };
        }
    }

    fn max_scroll(&self) -> i32 {
        self.layout
            .as_ref()
            .map_or(0, |(.., h)| (*h - self.view_h).max(0))
    }

    /// The shell's answer to Ctrl+V in the address line: the clipboard's
    /// first line is typed there.
    fn pasted(&mut self, answer: Result<String, String>) {
        match (answer, &mut self.mode) {
            (Ok(text), Mode::Address(s)) => {
                let line = text.lines().next().unwrap_or("").trim();
                s.extend(line.chars().filter(|c| !c.is_control()));
                println!("web: pasted {} byte(s) into the address", line.len());
            }
            (Err(why), _) => self.message = format!("no clipboard: {why}"),
            _ => {}
        }
    }

    /// Handles a key.
    fn key(&mut self, w: &mut Window, k: vros_app::Key) {
        let ctrl = k.modifiers & modifier::CTRL != 0;
        match self.mode.clone() {
            Mode::Address(mut s) => match (k.usage, k.ch) {
                (usage::ESCAPE, _) => self.mode = Mode::Read,
                // Ctrl+V: the clipboard's first line (see `pasted`).
                (KEY_V, _) if ctrl => w.ask_paste(),
                (usage::ENTER, _) => self.open(w, &s, true),
                (usage::BACKSPACE, _) => {
                    s.pop();
                    self.mode = Mode::Address(s);
                }
                (_, Some(c)) if !c.is_control() => {
                    s.push(c);
                    self.mode = Mode::Address(s);
                }
                _ => {}
            },
            Mode::Hint(mut s) => match (k.usage, k.ch) {
                (usage::ESCAPE, _) => self.mode = Mode::Read,
                (usage::BACKSPACE, _) => {
                    s.pop();
                    self.mode = Mode::Hint(s);
                }
                (_, Some(c)) if HINT_KEYS.contains(&(c as u8)) => {
                    s.push(c);
                    let matching: Vec<usize> = self
                        .hints
                        .iter()
                        .filter(|h| h.label.starts_with(&s))
                        .map(|h| h.link)
                        .collect();
                    match self.hints.iter().find(|h| h.label == s).map(|h| h.link) {
                        Some(link) => {
                            self.mode = Mode::Read;
                            match self.link(link) {
                                Ok(to) => {
                                    println!("web: following link {} to {to}", link + 1);
                                    self.open(w, &to, true);
                                }
                                Err(e) => self.message = e,
                            }
                        }
                        None if matching.is_empty() => self.mode = Mode::Read,
                        None => self.mode = Mode::Hint(s),
                    }
                }
                _ => self.mode = Mode::Read,
            },
            Mode::Read => {
                self.message.clear();
                let page = (self.view_h - 2 * self.step).max(self.step);
                match (k.usage, k.ch) {
                    (KEY_L, _) if ctrl => self.mode = Mode::Address(String::new()),
                    (_, Some('o')) => self.mode = Mode::Address(String::new()),
                    (_, Some('y')) => match self.history.get(self.at).map(|h| h.0.clone()) {
                        Some(a) if w.copy(&a) => {
                            println!("web: copied {a}");
                            self.message = format!("copied {a}");
                        }
                        _ => self.message = "no address to copy".into(),
                    },
                    (_, Some('O')) => {
                        let current = self.history.get(self.at).map(|h| h.0.clone());
                        self.mode = Mode::Address(current.unwrap_or_default());
                    }
                    (_, Some('f')) => {
                        self.make_hints();
                        if self.hints.is_empty() {
                            self.message = "no links on the screen".into();
                        } else {
                            self.mode = Mode::Hint(String::new());
                        }
                    }
                    (usage::BACKSPACE, _) | (_, Some('H')) => self.go(w, -1),
                    (_, Some('L')) => self.go(w, 1),
                    (usage::F5, _) | (_, Some('r')) => {
                        if let Some((a, _)) = self.history.get(self.at).cloned() {
                            let keep = self.scroll;
                            self.open(w, &a, false);
                            self.scroll = keep;
                        }
                    }
                    (usage::DOWN, _) | (_, Some('j')) => self.scroll += 3 * self.step,
                    (usage::UP, _) | (_, Some('k')) => self.scroll -= 3 * self.step,
                    (usage::PAGE_DOWN, _) | (_, Some(' ')) => self.scroll += page,
                    (usage::PAGE_UP, _) | (_, Some('b')) => self.scroll -= page,
                    (usage::HOME, _) | (_, Some('g')) => self.scroll = 0,
                    (usage::END, _) | (_, Some('G')) => self.scroll = self.max_scroll(),
                    _ => return,
                }
                self.scroll = self.scroll.clamp(0, self.max_scroll());
            }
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
    let mut b = Browser {
        page: None,
        history: Vec::new(),
        at: 0,
        mode: Mode::Read,
        message: String::new(),
        scroll: 0,
        layout: None,
        hints: Vec::new(),
        step: 20,
        view_h: 400,
    };
    let mut w = Window::open("web")?;
    println!("web: started");
    match address {
        Some(a) => {
            // Wait for the window's size before loading.
            loop {
                match w.next(None) {
                    Some(Input::Redraw) => break,
                    Some(Input::Close) | None => return Ok(()),
                    Some(Input::Key(_) | Input::Pasted) => {}
                }
            }
            b.open(&mut w, &a, true);
            w.paint(|p| paint(p, &mut b));
        }
        None => b.mode = Mode::Address(String::new()),
    }
    loop {
        match w.next(None) {
            Some(Input::Key(k)) => {
                b.key(&mut w, k);
                w.paint(|p| paint(p, &mut b));
            }
            Some(Input::Pasted) => {
                if let Some(answer) = w.pasted() {
                    b.pasted(answer);
                    w.paint(|p| paint(p, &mut b));
                }
            }
            Some(Input::Redraw) => w.paint(|p| paint(p, &mut b)),
            Some(Input::Close) | None => return Ok(()),
        }
    }
}

fn paint(p: &mut Painter<'_, '_>, b: &mut Browser) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    let pad = p.px(12.0);
    let bar = p.line(Size::Body) + p.px(8.0);
    // The page.
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let stale = !matches!(&b.layout, Some((lw, ls, ..)) if *lw == w && *ls == p.scale);
    if stale && let Some(page) = &b.page {
        let (lines, height) = layout::layout(p, &page.doc, w);
        b.layout = Some((w, p.scale, lines, height));
    }
    b.step = p.line(Size::Body);
    b.view_h = h - bar;
    b.scroll = b.scroll.clamp(0, b.max_scroll());
    p.clip(Rect::new(0, bar, w, h - bar));
    let dy = bar - b.scroll;
    if let Some((.., lines, _)) = &b.layout {
        layout::draw(p, lines, dy, b.scroll, b.view_h);
    }
    // Hints.
    if let Mode::Hint(typed) = &b.mode {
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
    p.clip(Rect::new(0, 0, w, h));
    // The address bar.
    p.fill(Rect::new(0, 0, w, bar), Paint::from(&t.surface.raised));
    p.fill(Rect::new(0, bar - 1, w, 1), Paint::from(&t.line.hairline));
    let top = (bar - p.line(Size::Body)) / 2;
    let (text, paint) = match &b.mode {
        Mode::Address(s) => (format!("go to: {s}"), Paint::from(&t.text.primary)),
        _ => (
            b.history.get(b.at).map(|h| h.0.clone()).unwrap_or_default(),
            Paint::from(&t.text.secondary),
        ),
    };
    let aw = p.text(Face::Sans, Size::Body, pad as f32, top, &text, paint);
    if matches!(b.mode, Mode::Address(_)) {
        let r = Rect::new(
            pad + aw as i32 + p.px(1.0),
            top + p.px(3.0),
            p.px(2.0),
            p.line(Size::Body) - p.px(6.0),
        );
        p.fill(r, Paint::from(&t.text.primary));
    }
    let right = match &b.mode {
        Mode::Hint(_) => "type a link's letters   Esc stop".to_string(),
        _ if !b.message.is_empty() => b.message.clone(),
        Mode::Address(_) => "Enter go   Esc stop".to_string(),
        Mode::Read => "o address   f follow   H back   L forward   j k scroll".to_string(),
    };
    let rw = p.measure(Face::Sans, Size::Small, &right);
    let sm_top = (bar - p.line(Size::Small)) / 2;
    if aw + rw + 3.0 * pad as f32 <= w as f32 {
        let color = if b.message.is_empty() {
            &t.text.muted
        } else {
            &t.state.warn
        };
        p.text(
            Face::Sans,
            Size::Small,
            w as f32 - rw - pad as f32,
            sm_top,
            &right,
            Paint::from(color),
        );
    }
    if b.page.is_none() && !b.message.is_empty() && aw + rw + 3.0 * pad as f32 > w as f32 {
        let m = b.message.clone();
        p.text(
            Face::Sans,
            Size::Body,
            pad as f32,
            bar + pad,
            &m,
            Paint::from(&t.state.warn),
        );
    }
}
