//! HTML for `web` (docs/plans/browser.md, stage B1). [`parse`] reads a
//! page, however broken, into a [`Document`]: its tree ([`dom::Dom`],
//! built by [`tree`]), and what the browser needs by number: the links,
//! the pictures, the forms and their controls, the style sheets, the
//! title. Styles and layout are other crates' (`vros-css`,
//! `vros-layout`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod cookies;
pub mod dom;
mod entities;
pub mod form;
pub mod http;
pub mod tree;
pub mod url;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use dom::{Dom, NodeId};

#[cfg(test)]
mod tests;

/// A picture on the page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Image {
    /// As written (`src`).
    pub src: String,
    pub alt: String,
    /// The `width` and `height` attributes, in CSS pixels.
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// A form: where its fields go.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Form {
    /// As written (`action`; empty: the page itself).
    pub action: String,
    /// `method="post"` (else GET).
    pub post: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind {
    /// One line of text (also search, email, url, number and textarea).
    Text,
    Password,
    /// Sent, not shown.
    Hidden,
    Checkbox,
    Radio,
    /// Sends the form.
    Submit,
    /// A button that needs a script: shown, does nothing.
    Button,
    /// One of `options`.
    Select,
}

/// A form control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    /// Index into [`Document::forms`] (`None`: outside any form).
    pub form: Option<usize>,
    pub kind: ControlKind,
    pub name: String,
    /// The text typed, or what a checkbox, radio button or submit
    /// button sends.
    pub value: String,
    /// A button's text, or a text field's placeholder.
    pub label: String,
    pub checked: bool,
    /// For a select: (text shown, value sent) and which is chosen.
    pub options: Vec<(String, String)>,
    pub selected: usize,
    /// A text field's `size` (characters; 0: not given).
    pub size: u32,
}

/// What an element is to the browser, beyond its place in the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Role {
    #[default]
    None,
    /// `<a href>`: index into [`Document::links`].
    Link(usize),
    /// `<img>`: index into [`Document::images`].
    Image(usize),
    /// A form control: index into [`Document::controls`].
    Control(usize),
}

/// A style sheet of the page, in the order the page gives them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sheet {
    /// The text of a `<style>` element, and its `media` attribute.
    Text(String, String),
    /// `<link rel="stylesheet" href>` as written, and its `media`.
    Link(String, String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub dom: Dom,
    pub title: String,
    /// Link targets as written (`href`), in order of appearance.
    pub links: Vec<String>,
    pub images: Vec<Image>,
    pub forms: Vec<Form>,
    pub controls: Vec<Control>,
    /// One per node of `dom`.
    pub roles: Vec<Role>,
    pub sheets: Vec<Sheet>,
    /// `<base href>`: what the page's links are relative to.
    pub base: Option<String>,
    /// `<meta http-equiv="refresh">` with a target: (seconds, where).
    pub refresh: Option<(u32, String)>,
    /// `<meta name="color-scheme">` names `dark`: the page is content
    /// with light text on a dark ground.
    pub dark_ok: bool,
}

impl Document {
    pub fn role(&self, node: NodeId) -> Role {
        self.roles.get(node).copied().unwrap_or_default()
    }

    /// The link `node` is in, if any: the nearest `<a href>` at or
    /// above it.
    pub fn link_of(&self, node: NodeId) -> Option<usize> {
        let mut at = Some(node);
        while let Some(n) = at {
            if let Role::Link(i) = self.role(n) {
                return Some(i);
            }
            at = self.dom.parent(n);
        }
        None
    }

    /// The node of control `i`.
    pub fn control_node(&self, i: usize) -> Option<NodeId> {
        self.roles.iter().position(|r| *r == Role::Control(i))
    }
}

/// White space collapsed to single spaces and trimmed.
fn squeeze(t: &str) -> String {
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `<meta http-equiv="refresh" content>`: (seconds, where).
fn refresh(content: &str) -> Option<(u32, String)> {
    let (secs, rest) = content.split_once([';', ',']).unwrap_or((content, ""));
    let rest = rest.trim();
    let lower = rest.to_ascii_lowercase();
    let url = match lower.strip_prefix("url") {
        Some(after) => {
            let skipped = rest.len() - after.trim_start().len();
            rest[skipped..].trim_start_matches('=').trim()
        }
        None => rest,
    };
    let url = url.trim_matches(['"', '\'']);
    if url.is_empty() {
        return None;
    }
    let secs = secs.trim().parse::<f32>().map_or(0, |s| s.max(0.0) as u32);
    Some((secs, url.to_string()))
}

/// Reads a page.
pub fn parse(html: &str) -> Document {
    let built = tree::build(html);
    let dom = built.dom;
    let mut doc = Document {
        roles: alloc::vec![Role::None; dom.nodes.len()],
        ..Document::default()
    };
    // Forms first, so controls can name theirs.
    let order = dom.subtree(dom::ROOT);
    let mut form_nodes: Vec<NodeId> = Vec::new();
    for &n in &order {
        if let Some(e) = dom.element(n).filter(|e| e.name == "form") {
            form_nodes.push(n);
            doc.forms.push(Form {
                action: e.attr("action").unwrap_or("").to_string(),
                post: e
                    .attr("method")
                    .is_some_and(|m| m.eq_ignore_ascii_case("post")),
            });
        }
    }
    let form_of = |n: NodeId| -> Option<usize> {
        let by_attr = dom
            .element(n)
            .and_then(|e| e.attr("form"))
            .and_then(|id| dom.by_id(id));
        let owner = by_attr
            .or_else(|| dom.parent(n).and_then(|p| dom.closest(p, "form")))
            .or_else(|| built.owners.iter().find(|(c, _)| *c == n).map(|(_, f)| *f))?;
        form_nodes.iter().position(|&f| f == owner)
    };
    for &n in &order {
        let Some(e) = dom.element(n) else { continue };
        match e.name.as_str() {
            "title" if doc.title.is_empty() && dom.closest(n, "svg").is_none() => {
                doc.title = squeeze(&dom.text_content(n));
            }
            "base" => {
                if let (None, Some(h)) = (&doc.base, e.attr("href")) {
                    doc.base = Some(h.to_string());
                }
            }
            "meta" => {
                let content = e.attr("content").unwrap_or("");
                if e.attr("http-equiv")
                    .is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
                    && doc.refresh.is_none()
                {
                    doc.refresh = refresh(content);
                }
                if e.attr("name")
                    .is_some_and(|v| v.eq_ignore_ascii_case("color-scheme"))
                {
                    doc.dark_ok = content
                        .split_ascii_whitespace()
                        .any(|w| w.eq_ignore_ascii_case("dark"));
                }
            }
            "style" => {
                let kind = e.attr("type").unwrap_or("");
                if kind.is_empty() || kind.eq_ignore_ascii_case("text/css") {
                    doc.sheets.push(Sheet::Text(
                        dom.text_content(n),
                        e.attr("media").unwrap_or("").to_string(),
                    ));
                }
            }
            "link" => {
                let rel = e.attr("rel").unwrap_or("");
                let sheet = rel
                    .split_ascii_whitespace()
                    .any(|w| w.eq_ignore_ascii_case("stylesheet"))
                    && !rel
                        .split_ascii_whitespace()
                        .any(|w| w.eq_ignore_ascii_case("alternate"));
                if let (true, Some(href)) = (sheet, e.attr("href").filter(|h| !h.is_empty())) {
                    doc.sheets.push(Sheet::Link(
                        href.to_string(),
                        e.attr("media").unwrap_or("").to_string(),
                    ));
                }
            }
            "a" | "area" => {
                if let Some(href) = e.attr("href") {
                    doc.roles[n] = Role::Link(doc.links.len());
                    doc.links.push(href.to_string());
                }
            }
            "img" => {
                let px = |name: &str| {
                    e.attr(name)
                        .and_then(|v| v.trim().trim_end_matches("px").parse::<u32>().ok())
                };
                // A page that sets pictures by script keeps the real
                // address in `data-src`.
                let src = e
                    .attr("src")
                    .filter(|s| !s.is_empty())
                    .or_else(|| e.attr("data-src"))
                    .unwrap_or("");
                doc.roles[n] = Role::Image(doc.images.len());
                doc.images.push(Image {
                    src: src.to_string(),
                    alt: e.attr("alt").unwrap_or("").to_string(),
                    width: px("width"),
                    height: px("height"),
                });
            }
            "input" | "button" | "select" | "textarea" => {
                let kind = match e.name.as_str() {
                    "input" => match e
                        .attr("type")
                        .unwrap_or("text")
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "hidden" => Some(ControlKind::Hidden),
                        "password" => Some(ControlKind::Password),
                        "checkbox" => Some(ControlKind::Checkbox),
                        "radio" => Some(ControlKind::Radio),
                        "submit" | "image" => Some(ControlKind::Submit),
                        "button" | "reset" => Some(ControlKind::Button),
                        "file" | "color" | "range" => None,
                        _ => Some(ControlKind::Text),
                    },
                    "button" => match e.attr("type").map(str::to_ascii_lowercase).as_deref() {
                        Some("button" | "reset") => Some(ControlKind::Button),
                        _ => Some(ControlKind::Submit),
                    },
                    "select" => Some(ControlKind::Select),
                    _ => Some(ControlKind::Text),
                };
                let Some(kind) = kind else { continue };
                let mut c = Control {
                    form: form_of(n),
                    kind,
                    name: e.attr("name").unwrap_or("").to_string(),
                    value: e.attr("value").unwrap_or("").to_string(),
                    label: e.attr("placeholder").unwrap_or("").to_string(),
                    checked: e.has("checked"),
                    options: Vec::new(),
                    selected: 0,
                    size: e
                        .attr("size")
                        .and_then(|s| s.trim().parse().ok())
                        .unwrap_or(0),
                };
                match (e.name.as_str(), kind) {
                    ("input", ControlKind::Submit | ControlKind::Button) => {
                        c.label = if c.value.is_empty() {
                            e.attr("alt").unwrap_or("Submit").to_string()
                        } else {
                            c.value.clone()
                        };
                    }
                    ("input", ControlKind::Checkbox | ControlKind::Radio) if c.value.is_empty() => {
                        c.value = "on".into();
                    }
                    ("button", _) => c.label = squeeze(&dom.text_content(n)),
                    ("textarea", _) => {
                        // One line for now: line breaks become spaces.
                        c.value = squeeze(&dom.text_content(n));
                        c.size = 40;
                    }
                    ("select", _) => {
                        for o in dom.subtree(n) {
                            let Some(oe) = dom.element(o).filter(|x| x.name == "option") else {
                                continue;
                            };
                            let label = squeeze(&dom.text_content(o));
                            if oe.has("selected") {
                                c.selected = c.options.len();
                            }
                            let value =
                                oe.attr("value").map_or_else(|| label.clone(), String::from);
                            c.options.push((label, value));
                        }
                    }
                    _ => {}
                }
                doc.roles[n] = Role::Control(doc.controls.len());
                doc.controls.push(c);
            }
            _ => {}
        }
    }
    doc.dom = dom;
    doc
}
/// One token of HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// A start tag: lower-case name, attributes (lower-case names,
    /// entities decoded), self-closing.
    Start(String, Vec<(String, String)>, bool),
    End(String),
    Text(String),
}

/// Elements whose content is raw text (not parsed, and not shown).
const RAW: [&str; 5] = ["script", "style", "textarea", "title", "xmp"];

/// Splits HTML into tokens. Comments, doctypes and processing
/// instructions are dropped; the content of `script`, `style` and
/// `title` is one text token.
pub fn tokens(html: &str) -> Vec<Token> {
    let b = html.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut text_from = 0;
    let flush = |out: &mut Vec<Token>, from: usize, to: usize| {
        if from < to {
            out.push(Token::Text(entities::decode(&html[from..to])));
        }
    };
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &html[i..];
        if rest.starts_with("<!--") {
            flush(&mut out, text_from, i);
            i = rest.find("-->").map_or(b.len(), |e| i + e + 3);
            text_from = i;
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            flush(&mut out, text_from, i);
            i = rest.find('>').map_or(b.len(), |e| i + e + 1);
            text_from = i;
            continue;
        }
        let end = rest.starts_with("</");
        let name_at = i + if end { 2 } else { 1 };
        if !b.get(name_at).is_some_and(|c| c.is_ascii_alphabetic()) {
            // A `<` that starts no tag is text.
            i += 1;
            continue;
        }
        flush(&mut out, text_from, i);
        let (tag, after) = tag(html, name_at);
        i = after;
        text_from = i;
        match tag {
            Some((name, attrs, closing)) if end => {
                let _ = (attrs, closing);
                out.push(Token::End(name));
            }
            Some((name, attrs, closing)) => {
                let raw = RAW.contains(&name.as_str()) && !closing;
                out.push(Token::Start(name.clone(), attrs, closing));
                if raw {
                    // Up to the matching end tag, as text.
                    let close = alloc::format!("</{name}");
                    let lower = html[i..].to_ascii_lowercase();
                    let stop = lower.find(&close).map_or(b.len(), |e| i + e);
                    let body = &html[i..stop];
                    out.push(Token::Text(if name == "title" {
                        entities::decode(body)
                    } else {
                        body.to_string()
                    }));
                    out.push(Token::End(name));
                    i = html[stop..].find('>').map_or(b.len(), |e| stop + e + 1);
                    text_from = i;
                }
            }
            None => {}
        }
    }
    flush(&mut out, text_from, b.len());
    out
}

/// A tag from its name at `at`: (name, attributes, self-closing) and
/// where it ends.
#[allow(clippy::type_complexity)]
fn tag(html: &str, at: usize) -> (Option<(String, Vec<(String, String)>, bool)>, usize) {
    let b = html.as_bytes();
    let mut i = at;
    while i < b.len() && !(b[i].is_ascii_whitespace() || b[i] == b'>' || b[i] == b'/') {
        i += 1;
    }
    let name = html[at..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    let mut closing = false;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return (Some((name, attrs, closing)), i);
        }
        match b[i] {
            b'>' => return (Some((name, attrs, closing)), i + 1),
            b'/' => {
                closing = true;
                i += 1;
                continue;
            }
            _ => {}
        }
        closing = false;
        let n0 = i;
        while i < b.len() && !(b[i].is_ascii_whitespace() || matches!(b[i], b'=' | b'>' | b'/')) {
            i += 1;
        }
        let key = html[n0..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let v0 = i + 1;
                i = v0;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                value = entities::decode(&html[v0..i.min(b.len())]);
                i += 1;
            } else {
                let v0 = i;
                while i < b.len() && !(b[i].is_ascii_whitespace() || b[i] == b'>') {
                    i += 1;
                }
                value = entities::decode(&html[v0..i]);
            }
        }
        if n0 == i && key.is_empty() {
            i += 1;
        }
        if !key.is_empty() {
            attrs.push((key, value));
        }
    }
}
