//! Tokens to a tree (docs/plans/browser.md, stage B1), by the rules the
//! HTML standard gives for broken and terse markup: `html`, `head` and
//! `body` are there whether written or not; a new paragraph, list item
//! or table cell ends the one before; table parts get the rows and
//! bodies they imply; content that may not stand in a table is put
//! before it; bold and the like are opened again after a block ends
//! inside them.
//!
//! Simpler than the standard in one place: when a formatting element is
//! closed across a block (`<b><p>x</b>y</p>`) the block is not split, so
//! `y` stays inside it.

use crate::Token;
use crate::dom::{Dom, NodeId, ROOT};
use alloc::string::String;
use alloc::vec::Vec;

/// Elements with no content and no end tag.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "keygen", "link", "meta", "param",
    "source", "track", "wbr", "frame",
];

/// What goes into the head while no body has begun.
const HEAD: &[&str] = &[
    "base", "link", "meta", "title", "style", "script", "noscript", "template",
];

/// A start tag of one of these ends an open paragraph.
const ENDS_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "section",
    "summary",
    "ul",
    "pre",
    "listing",
    "form",
    "table",
    "hr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
];

const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

/// Elements that are opened again when a block ended inside them.
const FORMATTING: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];

/// An end tag does not look past one of these for its start tag.
const SPECIAL: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "body",
    "button",
    "caption",
    "center",
    "colgroup",
    "dd",
    "details",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "html",
    "iframe",
    "li",
    "listing",
    "main",
    "marquee",
    "menu",
    "nav",
    "object",
    "ol",
    "p",
    "pre",
    "section",
    "select",
    "summary",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "ul",
    "xmp",
    "svg",
    "math",
];

/// Where a search down the stack of open elements stops.
const SCOPE: &[&str] = &[
    "html", "table", "td", "th", "caption", "marquee", "object", "template", "button",
];

/// Parts of a table that hold other parts, not content.
const TABLE_PARTS: &[&str] = &["table", "tbody", "thead", "tfoot", "tr", "colgroup"];

/// How many open formatting elements are opened again in a new block
/// (the standard sets no limit; pages made by hand stay far below).
const FORMATS: usize = 24;

/// An open formatting element, or the mark a cell or caption leaves so
/// what was open outside is not opened again inside.
enum Fmt {
    Mark,
    Open(String, Vec<(String, String)>, NodeId),
}

/// The tree and which form each control belongs to.
pub struct Built {
    pub dom: Dom,
    /// (control, form) for every `input`, `button`, `select` and
    /// `textarea` read while a form was open.
    pub owners: Vec<(NodeId, NodeId)>,
}

struct Builder {
    dom: Dom,
    /// Open elements, innermost last.
    stack: Vec<NodeId>,
    html: NodeId,
    head: Option<NodeId>,
    body: Option<NodeId>,
    formatting: Vec<Fmt>,
    form: Option<NodeId>,
    owners: Vec<(NodeId, NodeId)>,
}

fn blank(t: &str) -> bool {
    t.bytes().all(|b| b.is_ascii_whitespace())
}

/// Builds the tree of `html`.
pub fn build(html: &str) -> Built {
    let mut dom = Dom::new();
    let root = dom.create_element("html", Vec::new());
    dom.append(ROOT, root);
    let mut b = Builder {
        dom,
        stack: alloc::vec![root],
        html: root,
        head: None,
        body: None,
        formatting: Vec::new(),
        form: None,
        owners: Vec::new(),
    };
    for t in crate::tokens(html) {
        match t {
            Token::Start(name, attrs, closed) => b.start(&name, attrs, closed),
            Token::End(name) => b.end(&name),
            Token::Text(text) => b.text(&text),
        }
    }
    b.need_body();
    Built {
        dom: b.dom,
        owners: b.owners,
    }
}

impl Builder {
    fn current(&self) -> NodeId {
        self.stack.last().copied().unwrap_or(self.html)
    }

    fn name(&self, n: NodeId) -> &str {
        self.dom.name(n)
    }

    fn current_is(&self, names: &[&str]) -> bool {
        names.contains(&self.name(self.current()))
    }

    /// The innermost open `name`, looking no further than a scope
    /// boundary (`extra` adds boundaries).
    fn in_scope(&self, names: &[&str], extra: &[&str]) -> Option<usize> {
        for (i, &n) in self.stack.iter().enumerate().rev() {
            let name = self.name(n);
            if names.contains(&name) {
                return Some(i);
            }
            if SCOPE.contains(&name) || extra.contains(&name) {
                return None;
            }
        }
        None
    }

    /// The innermost open table part named in `names`, looking no
    /// further than the table it is in.
    fn in_table_scope(&self, names: &[&str]) -> Option<usize> {
        for (i, &n) in self.stack.iter().enumerate().rev() {
            let name = self.name(n);
            if names.contains(&name) {
                return Some(i);
            }
            if name == "table" || name == "html" || name == "template" {
                return None;
            }
        }
        None
    }

    fn pop_to(&mut self, index: usize) {
        self.stack.truncate(index.max(1));
    }

    /// The head, made if the page did not write one.
    fn need_head(&mut self) -> NodeId {
        if let Some(h) = self.head {
            return h;
        }
        let h = self.dom.create_element("head", Vec::new());
        self.dom.append(self.html, h);
        self.head = Some(h);
        h
    }

    /// The body, made if the page did not write one; the head is closed.
    fn need_body(&mut self) -> NodeId {
        if let Some(b) = self.body {
            return b;
        }
        self.need_head();
        let b = self.dom.create_element("body", Vec::new());
        self.dom.append(self.html, b);
        self.body = Some(b);
        self.stack.truncate(1);
        self.stack.push(b);
        b
    }

    /// Whether what comes now goes into the head.
    fn in_head(&self) -> bool {
        self.body.is_none()
    }

    /// Where a node goes when the current element is a table part:
    /// before the table (`Some((parent, before))`).
    fn foster(&self) -> Option<(NodeId, NodeId)> {
        if !self.current_is(TABLE_PARTS) {
            return None;
        }
        let table = self
            .stack
            .iter()
            .rev()
            .copied()
            .find(|&n| self.name(n) == "table")?;
        let parent = self.dom.parent(table)?;
        Some((parent, table))
    }

    /// Makes an element, puts it where content goes now, and opens it.
    fn insert(&mut self, name: &str, attrs: Vec<(String, String)>) -> NodeId {
        let n = self.dom.create_element(name, attrs);
        self.place(n, name);
        self.stack.push(n);
        if matches!(name, "input" | "button" | "select" | "textarea")
            && let Some(f) = self.form
        {
            self.owners.push((n, f));
        }
        n
    }

    fn place(&mut self, n: NodeId, name: &str) {
        let table_part = matches!(
            name,
            "caption"
                | "colgroup"
                | "col"
                | "tbody"
                | "thead"
                | "tfoot"
                | "tr"
                | "td"
                | "th"
                | "script"
                | "style"
                | "template"
                | "form"
        );
        match self.foster() {
            Some((parent, table)) if !table_part => self.dom.insert_before(parent, n, table),
            _ => {
                let at = self.current();
                self.dom.append(at, n);
            }
        }
    }

    /// Opens again the formatting elements a closed block took with it.
    fn reconstruct(&mut self) {
        let from = self
            .formatting
            .iter()
            .rposition(|f| matches!(f, Fmt::Mark))
            .map_or(0, |i| i + 1);
        for i in from..self.formatting.len() {
            let Fmt::Open(name, attrs, node) = &self.formatting[i] else {
                continue;
            };
            if self.stack.contains(node) {
                continue;
            }
            let (name, attrs) = (name.clone(), attrs.clone());
            let n = self.dom.create_element(&name, attrs);
            self.place(n, &name);
            self.stack.push(n);
            if let Fmt::Open(_, _, node) = &mut self.formatting[i] {
                *node = n;
            }
        }
    }

    /// Notes an open formatting element. Of elements that are alike
    /// only the last three are kept (the standard's "Noah's Ark"
    /// rule), and of all of them the last [`FORMATS`]: a page that
    /// never closes its `<b>` does not get deeper with every
    /// paragraph.
    fn push_formatting(&mut self, name: &str, attrs: Vec<(String, String)>, node: NodeId) {
        let from = self
            .formatting
            .iter()
            .rposition(|f| matches!(f, Fmt::Mark))
            .map_or(0, |i| i + 1);
        let alike = |f: &Fmt| match f {
            Fmt::Open(n, a, _) => {
                n == name && a.len() == attrs.len() && a.iter().all(|pair| attrs.contains(pair))
            }
            Fmt::Mark => false,
        };
        let same = self.formatting[from..].iter().filter(|f| alike(f)).count();
        if same >= 3
            && let Some(first) = self.formatting[from..].iter().position(alike)
        {
            self.formatting.remove(from + first);
        }
        if self.formatting.len() - from >= FORMATS {
            self.formatting.remove(from);
        }
        self.formatting.push(Fmt::Open(name.into(), attrs, node));
    }

    fn clear_to_mark(&mut self) {
        while let Some(f) = self.formatting.pop() {
            if matches!(f, Fmt::Mark) {
                break;
            }
        }
    }

    fn close_p(&mut self) {
        if let Some(i) = self.in_scope(&["p"], &[]) {
            self.pop_to(i);
        }
    }

    /// Ends the innermost open `names` element, looking no further than
    /// `stop`.
    fn close_item(&mut self, names: &[&str], stop: &[&str]) {
        for (i, &n) in self.stack.iter().enumerate().rev() {
            let name = self.name(n);
            if names.contains(&name) {
                self.pop_to(i);
                return;
            }
            if stop.contains(&name)
                || (SPECIAL.contains(&name) && !matches!(name, "address" | "div" | "p"))
            {
                return;
            }
        }
    }

    /// Pops until the current element is one of `names` (or the root).
    fn back_to(&mut self, names: &[&str]) {
        while self.stack.len() > 1 && !self.current_is(names) {
            self.stack.pop();
        }
    }

    fn in_select(&self) -> bool {
        self.current_is(&["select", "option", "optgroup"])
    }

    fn start(&mut self, name: &str, attrs: Vec<(String, String)>, closed: bool) {
        match name {
            "html" => {
                self.merge(self.html, attrs);
                return;
            }
            "head" => {
                if self.head.is_none() && self.body.is_none() {
                    let h = self.need_head();
                    self.merge(h, attrs);
                    self.stack.push(h);
                }
                return;
            }
            "body" => {
                if self.body.is_none() {
                    let b = self.need_body();
                    self.merge(b, attrs);
                } else if let Some(b) = self.body {
                    self.merge(b, attrs);
                }
                return;
            }
            "frameset" => return,
            _ => {}
        }
        if self.in_head() {
            if HEAD.contains(&name) {
                // Into the head (or the `noscript` open in it).
                if self.head.is_none() || self.stack.len() == 1 {
                    let h = self.need_head();
                    self.stack.truncate(1);
                    self.stack.push(h);
                }
                let n = self.dom.create_element(name, attrs);
                let at = self.current();
                self.dom.append(at, n);
                if !VOID.contains(&name) && !closed {
                    self.stack.push(n);
                }
                return;
            }
            self.need_body();
        }
        // Inside svg and math a tag closed with `/>` has no content.
        let foreign = self
            .stack
            .iter()
            .any(|&n| matches!(self.name(n), "svg" | "math"));
        if foreign {
            let n = self.insert(name, attrs);
            if closed {
                self.stack.retain(|&x| x != n);
            }
            return;
        }
        if self.in_select() {
            match name {
                "option" => {
                    if self.current_is(&["option"]) {
                        self.stack.pop();
                    }
                    self.insert(name, attrs);
                }
                "optgroup" => {
                    if self.current_is(&["option"]) {
                        self.stack.pop();
                    }
                    if self.current_is(&["optgroup"]) {
                        self.stack.pop();
                    }
                    self.insert(name, attrs);
                }
                "hr" => {
                    self.back_to(&["select"]);
                    self.insert(name, attrs);
                    self.stack.pop();
                }
                "select" | "input" | "textarea" | "keygen" => {
                    self.back_to(&["select"]);
                    self.stack.pop();
                    if name != "select" {
                        self.start(name, attrs, closed);
                    }
                }
                _ => {}
            }
            return;
        }
        match name {
            "caption" | "colgroup" | "col" | "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" => {
                self.table_part(name, attrs);
            }
            "table" => {
                // A table straight inside a table's parts ends that one.
                if self.current_is(TABLE_PARTS)
                    && let Some(i) = self.in_table_scope(&["table"]).or_else(|| {
                        self.stack
                            .iter()
                            .rposition(|&n| self.dom.name(n) == "table")
                    })
                {
                    self.pop_to(i);
                }
                self.close_p();
                self.insert(name, attrs);
            }
            "li" => {
                self.close_item(&["li"], &["ul", "ol", "menu", "dir"]);
                self.close_p();
                self.insert(name, attrs);
            }
            "dd" | "dt" => {
                self.close_item(&["dd", "dt"], &["dl"]);
                self.close_p();
                self.insert(name, attrs);
            }
            "form" => {
                if self.form.is_some() && self.stack.iter().any(|&n| self.dom.name(n) == "form") {
                    return;
                }
                self.close_p();
                let n = self.insert(name, attrs);
                self.form = Some(n);
                // In a table's parts a form holds nothing: it only names
                // the form the fields that follow belong to.
                if self
                    .dom
                    .parent(n)
                    .is_some_and(|p| TABLE_PARTS.contains(&self.dom.name(p)))
                {
                    self.stack.pop();
                }
            }
            "button" => {
                if let Some(i) = self.in_scope(&["button"], &[]) {
                    self.pop_to(i);
                }
                self.reconstruct();
                self.insert(name, attrs);
            }
            "a" => {
                let open = self
                    .formatting
                    .iter()
                    .rev()
                    .take_while(|f| !matches!(f, Fmt::Mark))
                    .any(|f| matches!(f, Fmt::Open(n, _, _) if n == "a"));
                if open {
                    self.end("a");
                }
                self.reconstruct();
                let n = self.insert(name, attrs.clone());
                self.push_formatting(name, attrs, n);
            }
            "hr" => {
                self.close_p();
                self.insert(name, attrs);
                self.stack.pop();
            }
            "p" if self.current_is(TABLE_PARTS) => {
                self.insert(name, attrs);
            }
            n if HEADINGS.contains(&n) => {
                self.close_p();
                if self.current_is(HEADINGS) {
                    self.stack.pop();
                }
                self.insert(name, attrs);
            }
            n if ENDS_P.contains(&n) => {
                self.close_p();
                self.insert(name, attrs);
            }
            n if FORMATTING.contains(&n) => {
                self.reconstruct();
                let node = self.insert(name, attrs.clone());
                self.push_formatting(name, attrs, node);
            }
            n if VOID.contains(&n) => {
                self.reconstruct();
                self.insert(name, attrs);
                self.stack.pop();
            }
            "option" | "optgroup" => {
                if self.current_is(&["option"]) {
                    self.stack.pop();
                }
                self.reconstruct();
                self.insert(name, attrs);
            }
            "marquee" | "object" => {
                self.reconstruct();
                self.insert(name, attrs);
                self.formatting.push(Fmt::Mark);
            }
            _ => {
                self.reconstruct();
                self.insert(name, attrs);
            }
        }
    }

    fn table_part(&mut self, name: &str, attrs: Vec<(String, String)>) {
        if self.in_table_scope(&["table"]).is_none()
            && !self.stack.iter().any(|&n| self.dom.name(n) == "table")
        {
            // No table is open: the tag means nothing.
            return;
        }
        // A cell or caption that is open ends here.
        if let Some(i) = self.in_table_scope(&["td", "th", "caption"]) {
            self.pop_to(i);
            self.clear_to_mark();
        }
        match name {
            "caption" => {
                self.back_to(&["table"]);
                self.insert(name, attrs);
                self.formatting.push(Fmt::Mark);
            }
            "colgroup" => {
                self.back_to(&["table"]);
                self.insert(name, attrs);
            }
            "col" => {
                if !self.current_is(&["colgroup"]) {
                    self.back_to(&["table"]);
                    self.insert("colgroup", Vec::new());
                }
                self.insert(name, attrs);
                self.stack.pop();
            }
            "tbody" | "thead" | "tfoot" => {
                self.back_to(&["table"]);
                self.insert(name, attrs);
            }
            "tr" => {
                self.back_to(&["table", "tbody", "thead", "tfoot"]);
                if self.current_is(&["table"]) {
                    self.insert("tbody", Vec::new());
                }
                self.insert(name, attrs);
            }
            _ => {
                self.back_to(&["table", "tbody", "thead", "tfoot", "tr"]);
                if self.current_is(&["table"]) {
                    self.insert("tbody", Vec::new());
                }
                if !self.current_is(&["tr"]) {
                    self.insert("tr", Vec::new());
                }
                self.insert(name, attrs);
                self.formatting.push(Fmt::Mark);
            }
        }
    }

    fn end(&mut self, name: &str) {
        match name {
            "html" | "body" => return,
            "head" => {
                if self.body.is_none() && self.head.is_some() {
                    self.stack.truncate(1);
                }
                return;
            }
            "br" => {
                self.start("br", Vec::new(), false);
                return;
            }
            _ => {}
        }
        if self.in_head() {
            // An end tag for what is open in the head.
            if let Some(i) = self.stack.iter().rposition(|&n| self.dom.name(n) == name)
                && i > 0
            {
                self.stack.truncate(i);
            }
            return;
        }
        match name {
            "p" => {
                if self.in_scope(&["p"], &[]).is_none() {
                    self.start("p", Vec::new(), false);
                }
                self.close_p();
            }
            "li" => {
                if let Some(i) = self.in_scope(&["li"], &["ul", "ol"]) {
                    self.pop_to(i);
                }
            }
            "dd" | "dt" => {
                if let Some(i) = self.in_scope(&[name], &[]) {
                    self.pop_to(i);
                }
            }
            n if HEADINGS.contains(&n) => {
                if let Some(i) = self.in_scope(HEADINGS, &[]) {
                    self.pop_to(i);
                }
            }
            "form" => {
                self.form = None;
                if let Some(i) = self.in_scope(&["form"], &[]) {
                    self.pop_to(i);
                }
            }
            "table" => {
                if let Some(i) = self
                    .stack
                    .iter()
                    .rposition(|&n| self.dom.name(n) == "table")
                {
                    // Cells and captions inside it end with it.
                    while self.stack.len() > i {
                        if let Some(n) = self.stack.pop()
                            && matches!(self.dom.name(n), "td" | "th" | "caption")
                        {
                            self.clear_to_mark();
                        }
                    }
                    self.stack.truncate(i.max(1));
                }
            }
            "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" | "caption" | "colgroup" => {
                if let Some(i) = self.in_table_scope(&[name]) {
                    let cell = self.stack[i..]
                        .iter()
                        .any(|&n| matches!(self.dom.name(n), "td" | "th" | "caption"));
                    self.pop_to(i);
                    if cell {
                        self.clear_to_mark();
                    }
                }
            }
            n if ENDS_P.contains(&n) || matches!(n, "ul" | "ol" | "dl" | "option" | "optgroup") => {
                if let Some(i) = self.in_scope(&[n], &[]) {
                    self.pop_to(i);
                }
            }
            "select" => {
                if let Some(i) = self
                    .stack
                    .iter()
                    .rposition(|&n| self.dom.name(n) == "select")
                {
                    self.pop_to(i);
                }
            }
            n if FORMATTING.contains(&n) => self.end_formatting(name),
            "marquee" | "object" | "button" => {
                if let Some(i) = self.in_scope(&[name], &[]) {
                    self.pop_to(i);
                    if name != "button" {
                        self.clear_to_mark();
                    }
                } else if let Some(i) = self.stack.iter().rposition(|&n| self.dom.name(n) == name) {
                    self.pop_to(i);
                }
            }
            _ => {
                for (i, &n) in self.stack.iter().enumerate().rev() {
                    let open = self.dom.name(n);
                    if open == name {
                        self.pop_to(i);
                        return;
                    }
                    if SPECIAL.contains(&open) {
                        return;
                    }
                }
            }
        }
    }

    fn end_formatting(&mut self, name: &str) {
        let from = self
            .formatting
            .iter()
            .rposition(|f| matches!(f, Fmt::Mark))
            .map_or(0, |i| i + 1);
        let Some(at) = (from..self.formatting.len())
            .rev()
            .find(|&i| matches!(&self.formatting[i], Fmt::Open(n, _, _) if n == name))
        else {
            // Not a formatting element that is open: like any end tag.
            for (i, &n) in self.stack.iter().enumerate().rev() {
                let open = self.dom.name(n);
                if open == name {
                    self.pop_to(i);
                    return;
                }
                if SPECIAL.contains(&open) {
                    return;
                }
            }
            return;
        };
        let Fmt::Open(_, _, node) = self.formatting.remove(at) else {
            return;
        };
        let Some(i) = self.stack.iter().position(|&n| n == node) else {
            return;
        };
        let across_block = self.stack[i + 1..]
            .iter()
            .any(|&n| SPECIAL.contains(&self.dom.name(n)));
        if across_block {
            // The block stays open; only the formatting element stops
            // taking new content.
            self.stack.remove(i);
        } else {
            self.pop_to(i);
        }
    }

    fn text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.in_head() {
            // Inside `title`, `style`, `script`: theirs. Elsewhere white
            // space before the body is nothing.
            if self.stack.len() > 1 && !matches!(self.name(self.current()), "head" | "noscript") {
                let at = self.current();
                self.dom.append_text(at, text);
                return;
            }
            if blank(text) {
                return;
            }
            self.need_body();
        }
        if blank(text) {
            // White space between a table's parts stays where it is.
            let at = self.current();
            self.dom.append_text(at, text);
            return;
        }
        if self.in_select() && self.current_is(&["select", "optgroup"]) {
            return;
        }
        let raw = matches!(
            self.name(self.current()),
            "script" | "style" | "textarea" | "title" | "xmp" | "option"
        );
        if !raw {
            self.reconstruct();
        }
        match self.foster() {
            Some((parent, table)) => self.dom.insert_text_before(parent, text, table),
            None => {
                let at = self.current();
                self.dom.append_text(at, text);
            }
        }
    }

    /// Adds to `node` the attributes it does not have yet.
    fn merge(&mut self, node: NodeId, attrs: Vec<(String, String)>) {
        if let Some(e) = self.dom.element_mut(node) {
            for (k, v) in attrs {
                if !e.has(&k) {
                    e.attrs.push((k, v));
                }
            }
        }
    }
}
