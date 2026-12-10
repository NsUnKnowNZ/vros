//! Turning an address into a page: read from the network (`vros-fetch`), a
//! file of the home directory or the start page, parsed by `vros-html`;
//! and the page's pictures, fetched and decoded after it shows. Both
//! run in threads of their own and answer the window with a [`Msg`].

use crate::net::Shared;
use crate::start;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use vros_app::Waker;
use vros_app::picture::{self, Picture};
use vros_css::sheet::{MediaList, Sheet};
use vros_html::url::Url;
use vros_html::{Document, http};

/// Most bytes one page may have.
const PAGE_MAX: usize = 16 << 20;
/// Most bytes and pixels one picture may have, and how many pictures of
/// a page are fetched.
const PICTURE_MAX: usize = 6 << 20;
const PICTURE_PIXELS: u64 = 12 << 20;
const PICTURES: usize = 60;
/// A picture wider or higher than this is kept smaller.
const SIDE_MAX: u32 = 1600;
/// A page that sends the reader on within this many seconds is followed
/// at once (`<meta http-equiv="refresh">`).
const REFRESH_MAX: u32 = 5;

/// A picture of a page.
pub enum Pic {
    /// Still on its way.
    Waiting,
    /// It will not come (not found, not a picture read here, too large).
    Missing,
    Ready {
        pic: Arc<Picture>,
        /// Scaled to the size it is drawn at: width, height, pixels.
        scaled: Option<(i32, i32, Vec<u32>)>,
    },
}

/// A page read and parsed.
pub struct Page {
    /// Which load this is (pictures answer with it).
    pub id: u64,
    /// Where it came from, after redirects: a URL or a file path.
    pub address: String,
    /// What its links are relative to (`None`: a file or the start page).
    pub base: Option<Url>,
    pub doc: Document,
    /// What the server said when it was not `200 OK`.
    pub note: String,
    pub bytes: usize,
    /// One for each of `doc.images`.
    pub pics: Vec<Pic>,
    /// The page's style sheets, in order, those it links to among
    /// them.
    pub sheets: Vec<Sheet>,
}

/// What a load ended with.
pub enum Outcome {
    Page(Box<Page>),
    /// Not something to show: kept as a file. The line to tell.
    Saved(String),
}

/// From the threads to the window.
pub enum Msg {
    Page {
        id: u64,
        outcome: Result<Outcome, String>,
        took: Duration,
    },
    /// A picture of page `id` came (or will not).
    Picture {
        id: u64,
        indices: Vec<usize>,
        pic: Option<Arc<Picture>>,
    },
}

/// Loads `address` in a thread of its own; the answer is a [`Msg::Page`]
/// with `id`.
pub fn start_page(
    sh: &Arc<Shared>,
    tx: &Sender<Msg>,
    waker: Option<Waker>,
    id: u64,
    address: String,
    form: Option<String>,
) -> Result<(), String> {
    let (sh, tx) = (sh.clone(), tx.clone());
    std::thread::Builder::new()
        .name("page".into())
        .spawn(move || {
            let start = Instant::now();
            let outcome = load(&sh, id, &address, form.as_deref());
            let took = start.elapsed();
            let _ = tx.send(Msg::Page { id, outcome, took });
            if let Some(w) = waker {
                w.wake();
            }
        })
        .map(|_| ())
        .map_err(|e| format!("cannot start a thread: {e}"))
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// What pages this program writes itself start with: they stand on
/// the theme's ground, light or dark.
pub const OWN_HEAD: &str = "<meta name=\"color-scheme\" content=\"light dark\">";

/// A document of one preformatted block.
fn plain(title: &str, text: &str) -> Document {
    let mut d = vros_html::parse(&format!(
        "{OWN_HEAD}<body><pre style=\"white-space: pre-wrap\">{}</pre>",
        escape(text)
    ));
    d.title = title.to_string();
    d
}

/// A document that is one picture.
fn picture_page(title: &str, src: &str) -> Document {
    let mut d = vros_html::parse(&format!(
        "{OWN_HEAD}<body><p><img src=\"{}\" alt=\"{}\"></p>",
        escape(src),
        escape(title)
    ));
    d.title = title.to_string();
    d
}

/// The last part of a path, for a title or a file name.
fn last_part(path: &str) -> &str {
    let path = path.split(['?', '#']).next().unwrap_or("");
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

fn is_html(ct: &str, body: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
    ct.starts_with("text/html")
        || ct.starts_with("application/xhtml")
        || ((ct.is_empty() || ct.starts_with("text/plain") && head.trim_start().starts_with('<'))
            && (head.contains("<html") || head.contains("<!doctype html")))
}

/// A page from what was read.
fn page(id: u64, address: String, base: Option<Url>, ct: &str, body: &[u8], note: String) -> Page {
    let name = match last_part(&address) {
        "" => address.clone(),
        n => n.to_string(),
    };
    let (doc, first) = if picture::kind(body).is_some() {
        let pic = match decode(body) {
            Some(p) => Pic::Ready {
                pic: p,
                scaled: None,
            },
            None => Pic::Missing,
        };
        (picture_page(&name, &address), Some(pic))
    } else if is_html(ct, body) {
        let mut d = vros_html::parse(&http::text(ct, body));
        if d.title.is_empty() {
            d.title = address.clone();
        }
        (d, None)
    } else {
        (plain(&address, &http::text(ct, body)), None)
    };
    // `<base href>` moves what links are relative to.
    let base = match (&base, &doc.base) {
        (Some(b), Some(href)) => b.join(href).or(base),
        _ => base,
    };
    let mut pics: Vec<Pic> = doc.images.iter().map(|_| Pic::Waiting).collect();
    if let Some(p) = first {
        pics[0] = p;
    }
    Page {
        id,
        address,
        base,
        doc,
        note,
        bytes: body.len(),
        pics,
        sheets: Vec::new(),
    }
}

/// Whether `ct` (or the bytes) is something `web` shows.
fn shown(ct: &str, body: &[u8]) -> bool {
    ct.is_empty()
        || ct.starts_with("text/")
        || ct.starts_with("application/xhtml")
        || ct.starts_with("application/json")
        || ct.starts_with("application/xml")
        || picture::kind(body).is_some()
}

/// Keeps `body` as a file in `downloads/` of the home directory.
fn save(name: &str, body: &[u8]) -> Result<String, String> {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_matches(['.', ' ']).to_string();
    let clean = if clean.is_empty() {
        "download".to_string()
    } else {
        clean
    };
    let dir = vros_fetch::place::downloads();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (clean.clone(), String::new()),
    };
    let mut path = dir.join(&clean);
    let mut n = 2;
    while std::fs::metadata(&path).is_ok() {
        path = dir.join(format!("{stem}-{n}{ext}"));
        n += 1;
    }
    std::fs::write(&path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(format!("saved {} ({} bytes)", path.display(), body.len()))
}

/// Reads `address` and the style sheets of the page it is.
fn load(sh: &Shared, id: u64, address: &str, form: Option<&str>) -> Result<Outcome, String> {
    let mut outcome = read(sh, id, address, form)?;
    if let Outcome::Page(p) = &mut outcome {
        styles(sh, p);
    }
    Ok(outcome)
}

/// Most style sheets one page may have fetched for it, most bytes
/// each, and how deep one may bring in another.
const SHEETS: usize = 24;
const SHEET_MAX: usize = 2 << 20;
const IMPORTS_DEEP: usize = 3;

/// Reads the page's style sheets: those written in it and those it
/// links to, each with what it brings in (`@import`) before it.
fn styles(sh: &Shared, p: &mut Page) {
    let start = Instant::now();
    let mut left = SHEETS;
    let mut out = Vec::new();
    let home = Source::home(p);
    for s in &p.doc.sheets {
        let (css, media, at) = match s {
            vros_html::Sheet::Text(css, media) => (css.clone(), media, home.clone()),
            vros_html::Sheet::Link(href, media) => {
                if left == 0 || sh.page.load(Ordering::Relaxed) != p.id {
                    continue;
                }
                left -= 1;
                let Some(at) = home
                    .as_ref()
                    .and_then(|h| h.join(href))
                    .or_else(|| Source::alone(href))
                else {
                    continue;
                };
                match at.text(sh) {
                    Some(css) => (css, media, Some(at)),
                    None => {
                        println!("web: style sheet {href} did not come");
                        continue;
                    }
                }
            }
        };
        let media = MediaList::from_text(media);
        sheet(
            sh,
            p.id,
            &css,
            &[media],
            at.as_ref(),
            0,
            &mut left,
            &mut out,
        );
    }
    let rules: usize = out.iter().map(|s| s.rules.len()).sum();
    if rules > 0 {
        println!(
            "web: {} style sheets, {rules} rules, read in {} ms",
            out.len(),
            start.elapsed().as_millis()
        );
    }
    p.sheets = out;
}

/// Parses `css`, which counts where all of `media` hold and was found
/// at `at`; what it brings in goes before it.
#[allow(clippy::too_many_arguments)]
fn sheet(
    sh: &Shared,
    id: u64,
    css: &str,
    media: &[MediaList],
    at: Option<&Source>,
    depth: usize,
    left: &mut usize,
    out: &mut Vec<Sheet>,
) {
    let mut s = vros_css::parse(css);
    for (href, list) in std::mem::take(&mut s.imports) {
        if depth >= IMPORTS_DEEP || *left == 0 || sh.page.load(Ordering::Relaxed) != id {
            break;
        }
        *left -= 1;
        let Some(from) = at
            .and_then(|a| a.join(&href))
            .or_else(|| Source::alone(&href))
        else {
            continue;
        };
        if let Some(css) = from.text(sh) {
            let mut all = media.to_vec();
            all.push(list);
            sheet(sh, id, &css, &all, Some(&from), depth + 1, left, out);
        }
    }
    for m in media {
        if *m == MediaList::default() {
            continue;
        }
        let i = s.conditions.len();
        s.conditions.push(m.clone());
        for r in &mut s.rules {
            r.conditions.push(i);
        }
    }
    out.push(s);
}

/// Reads `address`: `about:start`, a file path starting with `/`, or a
/// web address.
fn read(sh: &Shared, id: u64, address: &str, form: Option<&str>) -> Result<Outcome, String> {
    if address == start::START {
        let html = start::html();
        let mut p = page(
            id,
            address.to_string(),
            None,
            "text/html",
            html.as_bytes(),
            String::new(),
        );
        p.doc.title = "Start".into();
        return Ok(Outcome::Page(Box::new(p)));
    }
    if start::is_path(address) {
        let data = std::fs::read(address).map_err(|e| format!("cannot read {address}: {e}"))?;
        let ct = if address.ends_with(".html") || address.ends_with(".htm") {
            "text/html"
        } else {
            "text/plain"
        };
        let p = page(id, address.to_string(), None, ct, &data, String::new());
        return Ok(Outcome::Page(Box::new(p)));
    }
    let mut url = Url::parse(address).ok_or_else(|| format!("{address} is not a web address"))?;
    let mut form = form.map(str::to_string);
    for _ in 0..4 {
        let got = sh.net.fetch(&url, form.as_deref(), false, PAGE_MAX)?;
        form = None;
        let mut note = if got.status == 200 {
            String::new()
        } else {
            format!("{} {}", got.status, got.reason)
        };
        if !got.dated {
            if !note.is_empty() {
                note.push_str(", ");
            }
            note.push_str("certificate dates not checked: the clock is not set");
        }
        if !shown(&got.content_type, &got.body) && got.status / 100 == 2 {
            let name = got
                .file_name
                .clone()
                .unwrap_or_else(|| last_part(&got.url.path).to_string());
            return save(&name, &got.body).map(Outcome::Saved);
        }
        let at = got.url.clone();
        let p = page(
            id,
            at.to_string(),
            Some(at.clone()),
            &got.content_type,
            &got.body,
            note,
        );
        match &p.doc.refresh {
            Some((secs, to)) if *secs <= REFRESH_MAX => match at.join(to) {
                Some(next) if next != at => url = next,
                _ => return Ok(Outcome::Page(Box::new(p))),
            },
            _ => return Ok(Outcome::Page(Box::new(p))),
        }
    }
    Err(format!("{address}: the page keeps sending the reader on"))
}

/// Decodes a picture, turned down when it is huge and kept no larger
/// than [`SIDE_MAX`]; `None` for one that is no use (a single dot).
fn decode(data: &[u8]) -> Option<Arc<Picture>> {
    let (w, h) = picture::size(data)?;
    if u64::from(w) * u64::from(h) > PICTURE_PIXELS || (w <= 2 && h <= 2) {
        return None;
    }
    let pic = picture::decode(data).ok()?;
    let most = pic.w.max(pic.h);
    if most <= SIDE_MAX {
        return Some(Arc::new(pic));
    }
    let (sw, sh) = (
        (u64::from(pic.w) * u64::from(SIDE_MAX) / u64::from(most)).max(1) as i32,
        (u64::from(pic.h) * u64::from(SIDE_MAX) / u64::from(most)).max(1) as i32,
    );
    let (px, vw, vh) = pic.scaled(sw, sh, sw, sh, 0, 0);
    Some(Arc::new(Picture {
        w: vw as u32,
        h: vh as u32,
        px,
        opaque: pic.opaque,
    }))
}

/// Where a picture's or a style sheet's bytes are.
#[derive(Clone)]
enum Source {
    Web(Url),
    File(String),
    /// A `data:` address: the bytes themselves.
    Data(Vec<u8>),
}

impl Source {
    /// Where `page` itself is.
    fn home(page: &Page) -> Option<Source> {
        match &page.base {
            Some(b) => Some(Source::Web(b.clone())),
            None if start::is_path(&page.address) => Some(Source::File(page.address.clone())),
            None => None,
        }
    }

    /// What `src` names without anything to be relative to.
    fn alone(src: &str) -> Option<Source> {
        let src = src.trim();
        if src.starts_with("data:") {
            data_url(src).map(Source::Data)
        } else if src.contains("://") {
            Url::parse(src).map(Source::Web)
        } else if start::is_path(src) {
            Some(Source::File(src.to_string()))
        } else {
            None
        }
    }

    /// What `src` names when written in what is at `self`.
    fn join(&self, src: &str) -> Option<Source> {
        let src = src.trim();
        if src.is_empty() {
            return None;
        }
        if src.starts_with("data:") {
            return data_url(src).map(Source::Data);
        }
        match self {
            Source::Web(base) => base.join(src).map(Source::Web),
            Source::File(_) if src.contains("://") => Url::parse(src).map(Source::Web),
            Source::File(_) if start::is_path(src) => Some(Source::File(src.to_string())),
            Source::File(path) => {
                let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
                Some(Source::File(format!("{dir}/{src}")))
            }
            Source::Data(_) => Source::alone(src),
        }
    }

    /// A style sheet's text from there.
    fn text(&self, sh: &Shared) -> Option<String> {
        match self {
            Source::Data(d) => Some(String::from_utf8_lossy(d).into_owned()),
            Source::File(path) => {
                let bytes = std::fs::read(path).ok()?;
                (bytes.len() <= SHEET_MAX).then(|| String::from_utf8_lossy(&bytes).into_owned())
            }
            Source::Web(url) => sh
                .net
                .fetch(url, None, false, SHEET_MAX)
                .ok()
                .filter(|g| g.status == 200)
                .map(|g| http::text(&g.content_type, &g.body)),
        }
    }
}

/// The bytes a `data:` address holds.
fn data_url(src: &str) -> Option<Vec<u8>> {
    let (head, body) = src.strip_prefix("data:")?.split_once(',')?;
    if head.ends_with(";base64") {
        vros_fetch::base64(body.trim())
    } else {
        Some(body.as_bytes().to_vec())
    }
}

/// Fetches the pictures of `page` still waiting, in a thread of its
/// own: a [`Msg::Picture`] for each address. Returns the pictures that
/// will not be fetched (too many on the page, or nowhere to get them).
pub fn start_pictures(
    sh: &Arc<Shared>,
    tx: &Sender<Msg>,
    waker: Option<Waker>,
    page: &Page,
) -> Vec<usize> {
    let mut jobs: Vec<(String, Source, Vec<usize>)> = Vec::new();
    let mut missing = Vec::new();
    let home = Source::home(page);
    for (i, img) in page.doc.images.iter().enumerate() {
        if !matches!(page.pics.get(i), Some(Pic::Waiting)) {
            continue;
        }
        let src = img.src.trim();
        if let Some(job) = jobs.iter_mut().find(|j| j.0 == src) {
            job.2.push(i);
            continue;
        }
        let source = match &home {
            Some(h) => h.join(src),
            None => Source::alone(src),
        };
        match source {
            Some(s) if jobs.len() < PICTURES && !src.is_empty() => {
                jobs.push((src.to_string(), s, vec![i]));
            }
            _ => missing.push(i),
        }
    }
    if jobs.is_empty() {
        return missing;
    }
    let (sh, tx, id) = (sh.clone(), tx.clone(), page.id);
    let all: Vec<usize> = jobs.iter().flat_map(|j| j.2.clone()).collect();
    let spawned = std::thread::Builder::new()
        .name("pictures".into())
        .spawn(move || {
            for (_, source, indices) in jobs {
                // Another page was asked for: these are not wanted.
                if sh.page.load(Ordering::Relaxed) != id {
                    return;
                }
                let bytes = match source {
                    Source::Data(d) => Some(d),
                    Source::File(path) => std::fs::read(path).ok(),
                    Source::Web(url) => sh
                        .net
                        .fetch(&url, None, true, PICTURE_MAX)
                        .ok()
                        .filter(|g| g.status == 200)
                        .map(|g| g.body),
                };
                let pic = bytes.as_deref().and_then(decode);
                if tx.send(Msg::Picture { id, indices, pic }).is_err() {
                    return;
                }
                if let Some(w) = waker {
                    w.wake();
                }
            }
        });
    if spawned.is_err() {
        missing.extend(all);
    }
    missing
}
