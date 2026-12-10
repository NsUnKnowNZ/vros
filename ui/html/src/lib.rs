//! HTML for `web` (docs/plans/M16.md step 6). [`parse`] reads a page,
//! however broken, into a [`Document`]: its title, its links and blocks
//! of styled text (headings, paragraphs, list items, preformatted text,
//! quotes, rules, tables), with the pictures and form controls that
//! stand in the text and the `id`s links within the page go to. Scripts,
//! styles and the head are left out; CSS is not read beyond
//! `display: none`. Layout (line breaking, fonts) is the app's.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod cookies;
mod entities;
pub mod form;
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

/// What a run is besides text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Object {
    #[default]
    None,
    /// A picture: index into [`Document::images`] (the run's text is its
    /// `alt`).
    Image(usize),
    /// A form control: index into [`Document::controls`].
    Control(usize),
}

/// Text in one style, or a picture or form control in the text. `\n` in
/// `text` is a line break.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub style: Style,
    pub object: Object,
}

impl Run {
    pub fn text(text: &str) -> Run {
        Run {
            text: text.to_string(),
            style: Style::default(),
            object: Object::None,
        }
    }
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
    /// A table: index into [`Document::tables`] (no runs).
    Table(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    /// For list items: `•` or `3.`.
    pub marker: String,
    pub runs: Vec<Run>,
    /// The `id`s (and `<a name>`s) at this block: where `#id` links go.
    pub ids: Vec<String>,
}

impl Block {
    pub fn new(kind: Kind, runs: Vec<Run>) -> Block {
        Block {
            kind,
            marker: String::new(),
            runs,
            ids: Vec::new(),
        }
    }

    /// The block's text, styles dropped.
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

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

/// A table cell.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
    pub blocks: Vec<Block>,
    /// `<th>`.
    pub header: bool,
    /// Columns it covers (`colspan`, at least 1).
    pub span: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Table {
    pub rows: Vec<Vec<Cell>>,
    /// Has header cells or a `border`: drawn with lines between rows.
    pub lined: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub title: String,
    pub blocks: Vec<Block>,
    /// Link targets as written (`href`), in order of appearance.
    pub links: Vec<String>,
    pub images: Vec<Image>,
    pub forms: Vec<Form>,
    pub controls: Vec<Control>,
    pub tables: Vec<Table>,
    /// `<base href>`: what the page's links are relative to.
    pub base: Option<String>,
    /// `<meta http-equiv="refresh">` with a target: (seconds, where).
    pub refresh: Option<(u32, String)>,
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
const BLOCKS: [&str; 36] = [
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
    "td",
    "th",
    "caption",
    "dl",
    "dt",
    "dd",
    "figure",
    "figcaption",
    "form",
    "address",
    "details",
    "summary",
    "center",
    "fieldset",
];

/// Whose content is not shown. (`noscript` is shown: no script runs
/// here, so its content is the page's own fallback.)
const HIDDEN: [&str; 14] = [
    "head", "script", "style", "template", "svg", "iframe", "object", "datalist", "audio", "video",
    "canvas", "map", "dialog", "math",
];

/// Elements with no content and no end tag.
const VOID: [&str; 13] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

/// Elements a new one of the same name ends (their end tag is often
/// left out).
const IMPLIED: [&str; 8] = ["p", "li", "dt", "dd", "option", "tr", "td", "th"];

/// A table being read.
struct TableCtx {
    /// The blocks around the table, kept while its cells are read.
    outside: Vec<Block>,
    /// What stood in the table but in no cell: shown before it.
    stray: Vec<Block>,
    rows: Vec<Vec<Cell>>,
    row: Option<Vec<Cell>>,
    /// The cell being read: header, span.
    cell: Option<(bool, u32)>,
    lined: bool,
    /// The table's own `id`.
    ids: Vec<String>,
}

struct Reader {
    doc: Document,
    /// The blocks read so far, of the page or of the table cell being
    /// read.
    out: Vec<Block>,
    runs: Vec<Run>,
    kind: Kind,
    marker: String,
    style: Style,
    /// Open inline styles, innermost last: (tag, style before it).
    inline: Vec<(String, Style)>,
    /// Open lists: counter (None: bulleted).
    lists: Vec<Option<u32>>,
    /// Open elements whose content is not shown, innermost last.
    hide: Vec<String>,
    pre: usize,
    quote: usize,
    heading: Option<u8>,
    in_title: bool,
    /// `id`s seen since the last block ended.
    ids: Vec<String>,
    tables: Vec<TableCtx>,
    form: Option<usize>,
    /// The `<button>` whose text is being read.
    button: Option<usize>,
    /// The `<select>` being read, and its `<option>`: text, value,
    /// chosen.
    select: Option<usize>,
    option: Option<(String, Option<String>, bool)>,
    /// The `<textarea>` whose text comes next.
    textarea: Option<usize>,
}

/// White space collapsed to single spaces (kept at the edges).
fn collapse(t: &str) -> String {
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
    s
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
            self.runs
                .retain(|r| !r.text.is_empty() || r.object != Object::None);
        }
        if !self.runs.is_empty() {
            self.out.push(Block {
                kind: self.kind,
                marker: core::mem::take(&mut self.marker),
                runs: core::mem::take(&mut self.runs),
                ids: core::mem::take(&mut self.ids),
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
        if !self.hide.is_empty() {
            return;
        }
        if let Some(i) = self.textarea {
            // A text area's first line break is not part of its text.
            let t = t.strip_prefix("\r\n").or(t.strip_prefix('\n')).unwrap_or(t);
            self.doc.controls[i].value = t.lines().collect::<Vec<_>>().join(" ");
            return;
        }
        if let Some((label, ..)) = &mut self.option {
            label.push_str(t);
            return;
        }
        if self.select.is_some() {
            return;
        }
        if let Some(i) = self.button {
            let label = &mut self.doc.controls[i].label;
            label.push_str(&collapse(t));
            return;
        }
        let t = if self.pre > 0 {
            t.to_string()
        } else {
            let mut s = collapse(t);
            // No double space across runs.
            if s.starts_with(' ')
                && self.runs.last().is_none_or(|r| {
                    r.object == Object::None && (r.text.ends_with(' ') || r.text.ends_with('\n'))
                })
            {
                s.remove(0);
            }
            s
        };
        if t.is_empty() {
            return;
        }
        self.text_raw(&t);
    }

    fn text_raw(&mut self, t: &str) {
        match self.runs.last_mut() {
            Some(r) if r.style == self.style && r.object == Object::None => r.text.push_str(t),
            _ => self.runs.push(Run {
                text: t.to_string(),
                style: self.style,
                object: Object::None,
            }),
        }
    }

    /// A picture or control in the text.
    fn object(&mut self, text: &str, object: Object) {
        self.runs.push(Run {
            text: text.to_string(),
            style: self.style,
            object,
        });
    }

    fn control(&mut self, kind: ControlKind, attrs: &[(String, String)]) -> usize {
        self.doc.controls.push(Control {
            form: self.form,
            kind,
            name: attr(attrs, "name").unwrap_or("").to_string(),
            value: attr(attrs, "value").unwrap_or("").to_string(),
            label: attr(attrs, "placeholder").unwrap_or("").to_string(),
            checked: attr(attrs, "checked").is_some(),
            options: Vec::new(),
            selected: 0,
            size: attr(attrs, "size")
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0),
        });
        self.doc.controls.len() - 1
    }

    /// Ends the `<option>` being read.
    fn end_option(&mut self) {
        let (Some((label, value, chosen)), Some(i)) = (self.option.take(), self.select) else {
            return;
        };
        let label = collapse(&label).trim().to_string();
        let c = &mut self.doc.controls[i];
        if chosen {
            c.selected = c.options.len();
        }
        let value = value.unwrap_or_else(|| label.clone());
        c.options.push((label, value));
    }

    /// Ends the table cell being read (or keeps what stood between
    /// cells).
    fn end_cell(&mut self) {
        self.flush();
        let blocks = core::mem::take(&mut self.out);
        let Some(t) = self.tables.last_mut() else {
            self.out = blocks;
            return;
        };
        match t.cell.take() {
            Some((header, span)) => t.row.get_or_insert_with(Vec::new).push(Cell {
                blocks,
                header,
                span,
            }),
            None => t.stray.extend(blocks),
        }
    }

    fn end_row(&mut self) {
        self.end_cell();
        if let Some(t) = self.tables.last_mut()
            && let Some(row) = t.row.take()
            && !row.is_empty()
        {
            t.rows.push(row);
        }
    }

    fn end_table(&mut self) {
        self.end_row();
        let Some(t) = self.tables.pop() else {
            return;
        };
        self.out = t.outside;
        self.out.extend(t.stray);
        if !t.rows.is_empty() {
            let n = self.doc.tables.len();
            self.doc.tables.push(Table {
                rows: t.rows,
                lined: t.lined,
            });
            self.out.push(Block {
                kind: Kind::Table(n),
                marker: String::new(),
                runs: Vec::new(),
                ids: t.ids,
            });
        }
    }

    /// `<base>` and `<meta>`: read even in the head.
    fn head(&mut self, name: &str, attrs: &[(String, String)]) {
        match name {
            "base" => {
                if self.doc.base.is_none()
                    && let Some(href) = attr(attrs, "href").filter(|h| !h.is_empty())
                {
                    self.doc.base = Some(href.to_string());
                }
            }
            "meta" => {
                let refresh =
                    attr(attrs, "http-equiv").is_some_and(|v| v.eq_ignore_ascii_case("refresh"));
                if let (true, Some(content)) = (refresh, attr(attrs, "content")) {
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
                    if !url.is_empty() && self.doc.refresh.is_none() {
                        let secs = secs.trim().parse::<f32>().map_or(0, |s| s.max(0.0) as u32);
                        self.doc.refresh = Some((secs, url.to_string()));
                    }
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, name: &str, attrs: &[(String, String)], closing: bool) {
        let void = closing || VOID.contains(&name);
        if matches!(name, "base" | "meta") {
            self.head(name, attrs);
            return;
        }
        if name == "title" {
            self.in_title = !closing;
            return;
        }
        if let Some(top) = self.hide.last() {
            if top == name && IMPLIED.contains(&name) {
                // A sibling: the hidden one ended.
                self.hide.pop();
            } else {
                if top == name && !void {
                    self.hide.push(name.to_string());
                }
                return;
            }
        }
        if !self.hide.is_empty() {
            return;
        }
        let unseen = attr(attrs, "hidden").is_some()
            || attr(attrs, "style").is_some_and(|s| {
                let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
                let s = s.to_ascii_lowercase();
                s.contains("display:none") || s.contains("visibility:hidden")
            });
        if HIDDEN.contains(&name) || (unseen && name != "input") {
            if !void {
                self.hide.push(name.to_string());
            }
            return;
        }
        if BLOCKS.contains(&name) {
            self.flush();
        }
        if let Some(id) = attr(attrs, "id").filter(|i| !i.is_empty()) {
            self.ids.push(id.to_string());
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
            "dd" => self.kind = Kind::Item(1),
            "dt" => self.open_inline(name, |s| s.bold = true),
            "hr" => {
                self.out.push(Block {
                    kind: Kind::Rule,
                    marker: String::new(),
                    runs: Vec::new(),
                    ids: core::mem::take(&mut self.ids),
                });
            }
            "br" => self.text_raw("\n"),
            "table" => {
                let lined = attr(attrs, "border").is_some_and(|b| b.trim() != "0");
                self.tables.push(TableCtx {
                    outside: core::mem::take(&mut self.out),
                    stray: Vec::new(),
                    rows: Vec::new(),
                    row: None,
                    cell: None,
                    lined,
                    ids: core::mem::take(&mut self.ids),
                });
            }
            "tr" if !self.tables.is_empty() => {
                self.end_row();
                if let Some(t) = self.tables.last_mut() {
                    t.row = Some(Vec::new());
                }
            }
            "td" | "th" if !self.tables.is_empty() => {
                self.end_cell();
                let span = attr(attrs, "colspan")
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .unwrap_or(1)
                    .clamp(1, 100);
                if let Some(t) = self.tables.last_mut() {
                    t.cell = Some((name == "th", span));
                    t.lined |= name == "th";
                }
                if name == "th" {
                    self.open_inline(name, |s| s.bold = true);
                }
            }
            "img" => {
                let src = attr(attrs, "src").unwrap_or("").trim();
                let alt = attr(attrs, "alt").unwrap_or("").trim();
                let px = |k: &str| {
                    attr(attrs, k).and_then(|v| v.trim().trim_end_matches("px").parse::<u32>().ok())
                };
                let (width, height) = (px("width"), px("height"));
                // A dot of a picture is there to count readers, not to
                // be seen.
                let dot = width.is_some_and(|w| w <= 2) || height.is_some_and(|h| h <= 2);
                if src.is_empty() || dot {
                    if !alt.is_empty() && !dot {
                        let label = alloc::format!("[{alt}]");
                        self.text(&label);
                    }
                } else {
                    let n = self.doc.images.len();
                    self.doc.images.push(Image {
                        src: src.to_string(),
                        alt: alt.to_string(),
                        width,
                        height,
                    });
                    self.object(alt, Object::Image(n));
                }
            }
            "form" => {
                self.doc.forms.push(Form {
                    action: attr(attrs, "action").unwrap_or("").trim().to_string(),
                    post: attr(attrs, "method")
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("post")),
                });
                self.form = Some(self.doc.forms.len() - 1);
            }
            "input" => {
                let kind = attr(attrs, "type").unwrap_or("text").to_ascii_lowercase();
                let kind = match kind.as_str() {
                    "hidden" => Some(ControlKind::Hidden),
                    "password" => Some(ControlKind::Password),
                    "checkbox" => Some(ControlKind::Checkbox),
                    "radio" => Some(ControlKind::Radio),
                    "submit" | "image" => Some(ControlKind::Submit),
                    "button" | "reset" => Some(ControlKind::Button),
                    "file" | "color" | "range" => None,
                    _ => Some(ControlKind::Text),
                };
                if let Some(kind) = kind {
                    let i = self.control(kind, attrs);
                    let c = &mut self.doc.controls[i];
                    match kind {
                        ControlKind::Submit | ControlKind::Button => {
                            c.label = if c.value.is_empty() {
                                attr(attrs, "alt").unwrap_or("Submit").to_string()
                            } else {
                                c.value.clone()
                            };
                        }
                        ControlKind::Checkbox | ControlKind::Radio if c.value.is_empty() => {
                            c.value = "on".into();
                        }
                        _ => {}
                    }
                    if kind != ControlKind::Hidden && !unseen {
                        self.object("", Object::Control(i));
                    } else {
                        self.doc.controls[i].kind = ControlKind::Hidden;
                    }
                }
            }
            "button" => {
                let kind = match attr(attrs, "type").map(str::to_ascii_lowercase).as_deref() {
                    Some("button" | "reset") => ControlKind::Button,
                    _ => ControlKind::Submit,
                };
                let i = self.control(kind, attrs);
                self.doc.controls[i].label.clear();
                self.button = Some(i);
            }
            "select" => {
                let i = self.control(ControlKind::Select, attrs);
                self.select = Some(i);
            }
            "option" if self.select.is_some() => {
                self.end_option();
                self.option = Some((
                    String::new(),
                    attr(attrs, "value").map(String::from),
                    attr(attrs, "selected").is_some(),
                ));
            }
            "textarea" => {
                let i = self.control(ControlKind::Text, attrs);
                self.doc.controls[i].size = 40;
                self.textarea = Some(i);
            }
            "q" => self.text_raw("“"),
            "b" | "strong" => self.open_inline(name, |s| s.bold = true),
            "i" | "em" | "cite" | "var" | "dfn" => self.open_inline(name, |s| s.italic = true),
            "code" | "kbd" | "samp" | "tt" => self.open_inline(name, |s| s.code = true),
            "a" => {
                if let Some(anchor) = attr(attrs, "name").filter(|n| !n.is_empty()) {
                    self.ids.push(anchor.to_string());
                }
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

    fn open_inline(&mut self, name: &str, f: impl FnOnce(&mut Style)) {
        self.inline.push((name.to_string(), self.style));
        f(&mut self.style);
    }

    fn end(&mut self, name: &str) {
        if name == "title" {
            self.in_title = false;
            return;
        }
        if let Some(top) = self.hide.last() {
            if top == name {
                self.hide.pop();
            }
            return;
        }
        match name {
            "button" => {
                if let Some(i) = self.button.take() {
                    let c = &mut self.doc.controls[i];
                    c.label = c.label.trim().to_string();
                    if c.label.is_empty() {
                        c.label = if c.value.is_empty() {
                            "Submit".into()
                        } else {
                            c.value.clone()
                        };
                    }
                    self.object("", Object::Control(i));
                }
                return;
            }
            "option" => {
                self.end_option();
                return;
            }
            "select" => {
                self.end_option();
                if let Some(i) = self.select.take() {
                    self.object("", Object::Control(i));
                }
                return;
            }
            "textarea" => {
                if let Some(i) = self.textarea.take() {
                    self.object("", Object::Control(i));
                }
                return;
            }
            "q" => {
                self.text_raw("”");
                return;
            }
            _ => {}
        }
        // Close the innermost open inline element of that name (and what
        // was opened inside it).
        if let Some(at) = self.inline.iter().rposition(|(n, _)| n == name) {
            self.style = self.inline[at].1;
            self.inline.truncate(at);
            if name != "th" && name != "dt" {
                return;
            }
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
            "form" => self.form = None,
            "td" | "th" if self.tables.last().is_some_and(|t| t.cell.is_some()) => self.end_cell(),
            "tr" if !self.tables.is_empty() => self.end_row(),
            "table" => self.end_table(),
            _ => {}
        }
    }
}

/// Reads a page.
pub fn parse(html: &str) -> Document {
    let mut r = Reader {
        doc: Document::default(),
        out: Vec::new(),
        runs: Vec::new(),
        kind: Kind::Paragraph,
        marker: String::new(),
        style: Style::default(),
        inline: Vec::new(),
        lists: Vec::new(),
        hide: Vec::new(),
        pre: 0,
        quote: 0,
        heading: None,
        in_title: false,
        ids: Vec::new(),
        tables: Vec::new(),
        form: None,
        button: None,
        select: None,
        option: None,
        textarea: None,
    };
    for t in tokens(html) {
        match t {
            Token::Start(name, attrs, closing) => r.start(&name, &attrs, closing),
            Token::End(name) => r.end(&name),
            Token::Text(t) if r.in_title => {
                let t: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                r.doc.title.push_str(&t);
            }
            Token::Text(t) => r.text(&t),
        }
    }
    r.flush();
    while !r.tables.is_empty() {
        r.end_table();
    }
    r.doc.blocks = core::mem::take(&mut r.out);
    r.doc
}
