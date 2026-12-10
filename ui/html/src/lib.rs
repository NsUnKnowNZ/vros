//! HTML for `web` (docs/plans/M16.md step 6). [`parse`] reads a page,
//! however broken, into a [`Document`]: its title, its links and blocks
//! of styled text (headings, paragraphs, list items, preformatted text,
//! quotes, rules). Scripts, styles and the head are left out; CSS is not
//! read. Layout (line breaking, fonts) is the app's.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod entities;
pub mod http;
pub mod url;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

/// How a run of text looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// Index into [`Document::links`].
    pub link: Option<usize>,
}

/// Text in one style. `\n` in `text` is a line break.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
}

/// What a block is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Paragraph,
    /// Level 1-6.
    Heading(u8),
    /// A list item at a depth (from 1), with its marker.
    Item(u8),
    /// Spaces and line breaks kept.
    Pre,
    Quote,
    /// A horizontal rule (no runs).
    Rule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    /// For list items: `•` or `3.`.
    pub marker: String,
    pub runs: Vec<Run>,
}

impl Block {
    /// The block's text, styles dropped.
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub title: String,
    pub blocks: Vec<Block>,
    /// Link targets as written (`href`), in order of appearance.
    pub links: Vec<String>,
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

fn attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Block-level elements: they end the block before them.
const BLOCKS: [&str; 31] = [
    "p",
    "div",
    "section",
    "article",
    "main",
    "header",
    "footer",
    "nav",
    "aside",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "pre",
    "blockquote",
    "table",
    "tr",
    "dl",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "form",
    "address",
    "details",
    "summary",
];

/// Whose content is not shown.
const HIDDEN: [&str; 9] = [
    "head", "script", "style", "noscript", "template", "svg", "iframe", "object", "select",
];

struct Reader {
    doc: Document,
    runs: Vec<Run>,
    kind: Kind,
    marker: String,
    style: Style,
    /// Open inline styles, innermost last: (tag, style before it).
    inline: Vec<(String, Style)>,
    /// Open lists: counter (None: bulleted).
    lists: Vec<Option<u32>>,
    hidden: usize,
    pre: usize,
    quote: usize,
    heading: Option<u8>,
    in_title: bool,
}

impl Reader {
    /// Ends the block being built.
    fn flush(&mut self) {
        // Trim the ends of a non-pre block.
        if self.kind != Kind::Pre {
            if let Some(r) = self.runs.first_mut() {
                r.text = r.text.trim_start().to_string();
            }
            if let Some(r) = self.runs.last_mut() {
                r.text = r.text.trim_end().to_string();
            }
            self.runs.retain(|r| !r.text.is_empty());
        }
        if !self.runs.is_empty() {
            self.doc.blocks.push(Block {
                kind: self.kind,
                marker: core::mem::take(&mut self.marker),
                runs: core::mem::take(&mut self.runs),
            });
        }
        self.runs.clear();
        self.marker.clear();
        self.kind = if self.pre > 0 {
            Kind::Pre
        } else if let Some(h) = self.heading {
            Kind::Heading(h)
        } else if self.quote > 0 {
            Kind::Quote
        } else {
            Kind::Paragraph
        };
    }

    fn text(&mut self, t: &str) {
        if self.hidden > 0 {
            return;
        }
        let t = if self.pre > 0 {
            t.to_string()
        } else {
            // Collapse white space; keep one space at the edges.
            let mut s = String::new();
            let mut space = false;
            for c in t.chars() {
                if c.is_whitespace() && c != '\u{a0}' {
                    space = true;
                } else {
                    if space {
                        s.push(' ');
                    }
                    space = false;
                    s.push(c);
                }
            }
            if space {
                s.push(' ');
            }
            // No double space across runs.
            if s.starts_with(' ')
                && self
                    .runs
                    .last()
                    .is_none_or(|r| r.text.ends_with(' ') || r.text.ends_with('\n'))
            {
                s.remove(0);
            }
            s
        };
        if t.is_empty() {
            return;
        }
        match self.runs.last_mut() {
            Some(r) if r.style == self.style => r.text.push_str(&t),
            _ => self.runs.push(Run {
                text: t,
                style: self.style,
            }),
        }
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)], closing: bool) {
        if HIDDEN.contains(&name) {
            if !closing {
                self.hidden += 1;
            }
            return;
        }
        if name == "title" {
            self.in_title = true;
            return;
        }
        if self.hidden > 0 {
            return;
        }
        if BLOCKS.contains(&name) {
            self.flush();
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name.as_bytes()[1] - b'0';
                self.heading = Some(level);
                self.kind = Kind::Heading(level);
            }
            "pre" => {
                self.pre += 1;
                self.kind = Kind::Pre;
            }
            "blockquote" => {
                self.quote += 1;
                self.kind = Kind::Quote;
            }
            "ul" | "menu" => self.lists.push(None),
            "ol" => {
                let start = attr(attrs, "start")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1);
                self.lists.push(Some(start));
            }
            "li" => {
                let depth = self.lists.len().max(1) as u8;
                self.kind = Kind::Item(depth);
                self.marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = alloc::format!("{n}.");
                        *n += 1;
                        m
                    }
                    _ => "•".into(),
                };
            }
            "hr" => {
                self.doc.blocks.push(Block {
                    kind: Kind::Rule,
                    marker: String::new(),
                    runs: Vec::new(),
                });
            }
            "br" => self.text_raw("\n"),
            "td" | "th" => {
                if self.runs.iter().any(|r| !r.text.trim().is_empty()) {
                    self.text_raw("   ");
                }
                if name == "th" {
                    self.open_inline(name, |s| s.bold = true);
                }
            }
            "img" => {
                let alt = attr(attrs, "alt").unwrap_or("").trim();
                if !alt.is_empty() {
                    let label = alloc::format!("[{alt}]");
                    self.text(&label);
                }
            }
            "b" | "strong" => self.open_inline(name, |s| s.bold = true),
            "i" | "em" | "cite" | "var" => self.open_inline(name, |s| s.italic = true),
            "code" | "kbd" | "samp" | "tt" => self.open_inline(name, |s| s.code = true),
            "a" => {
                if let Some(href) =
                    attr(attrs, "href").filter(|h| !h.is_empty() && !h.starts_with("javascript:"))
                {
                    let n = self.doc.links.len();
                    self.doc.links.push(href.to_string());
                    self.open_inline(name, |s| s.link = Some(n));
                }
            }
            _ => {}
        }
    }

    fn text_raw(&mut self, t: &str) {
        match self.runs.last_mut() {
            Some(r) if r.style == self.style => r.text.push_str(t),
            _ => self.runs.push(Run {
                text: t.to_string(),
                style: self.style,
            }),
        }
    }

    fn open_inline(&mut self, name: &str, f: impl FnOnce(&mut Style)) {
        self.inline.push((name.to_string(), self.style));
        f(&mut self.style);
    }

    fn end(&mut self, name: &str) {
        if HIDDEN.contains(&name) {
            self.hidden = self.hidden.saturating_sub(1);
            return;
        }
        if name == "title" {
            self.in_title = false;
            return;
        }
        if self.hidden > 0 {
            return;
        }
        // Close the innermost open inline element of that name (and what
        // was opened inside it).
        if let Some(at) = self.inline.iter().rposition(|(n, _)| n == name) {
            self.style = self.inline[at].1;
            self.inline.truncate(at);
            return;
        }
        if BLOCKS.contains(&name) || name == "br" {
            self.flush();
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.heading = None;
                self.flush();
            }
            "pre" => {
                self.pre = self.pre.saturating_sub(1);
                self.flush();
            }
            "blockquote" => {
                self.quote = self.quote.saturating_sub(1);
                self.flush();
            }
            "ul" | "ol" | "menu" => {
                self.lists.pop();
            }
            _ => {}
        }
    }
}

/// Reads a page.
pub fn parse(html: &str) -> Document {
    let mut r = Reader {
        doc: Document::default(),
        runs: Vec::new(),
        kind: Kind::Paragraph,
        marker: String::new(),
        style: Style::default(),
        inline: Vec::new(),
        lists: Vec::new(),
        hidden: 0,
        pre: 0,
        quote: 0,
        heading: None,
        in_title: false,
    };
    for t in tokens(html) {
        match t {
            Token::Start(name, attrs, closing) => {
                r.start(&name, &attrs, closing);
                // A self-closing (or void) element that is not a block
                // opens nothing.
                if closing
                    || matches!(
                        name.as_str(),
                        "br" | "img" | "hr" | "meta" | "link" | "input" | "wbr"
                    )
                {
                    if name == "title" {
                        r.in_title = false;
                    }
                    if HIDDEN.contains(&name.as_str()) && closing {
                        // Opened nothing.
                    }
                }
            }
            Token::End(name) => r.end(&name),
            Token::Text(t) if r.in_title => {
                let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                r.doc.title.push_str(&t);
            }
            Token::Text(t) => r.text(&t),
        }
    }
    r.flush();
    r.doc
}
