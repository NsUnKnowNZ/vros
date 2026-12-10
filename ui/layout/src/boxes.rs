//! The box tree: which boxes a page's elements make, by their
//! `display`, with the boxes nobody wrote put in (a block around text
//! that stands beside blocks, a row around cells without one).

use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use vros_css::cascade::Styles;
use vros_css::style::{Display, Float, ListStyle, Overflow, Position, Style, Transform};
use vros_css::value::Len;
use vros_html::dom::{Data, NodeId, ROOT};
use vros_html::{ControlKind, Document, Role};

/// Elements nested deeper than this make no boxes.
const MAX_DEPTH: usize = 150;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    /// Holds blocks under one another, or lines of text.
    Block,
    /// Part of a line, around other parts.
    Inline,
    Text(String),
    /// `<br>`.
    Break,
    Image(usize),
    Control(usize),
    Table,
    RowGroup,
    Row,
    Cell,
    Caption,
}

/// A list item's mark.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Marker {
    Bullet(ListStyle),
    Text(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Bx {
    /// Its number among the page's boxes.
    pub id: usize,
    pub kind: Kind,
    pub style: Rc<Style>,
    pub node: NodeId,
    pub link: Option<usize>,
    pub children: Vec<Bx>,
    pub marker: Option<Marker>,
    /// Stands in a line of text (else: under what comes before it).
    pub inline_level: bool,
    /// Margins inside do not join margins outside.
    pub own_flow: bool,
    /// Painted (not `visibility: hidden`, not see-through).
    pub show: bool,
    /// Stands for its element: carries its `id`.
    pub anchor: bool,
    /// Lines up with the top of its line (a flex item).
    pub top: bool,
    /// A cell's columns and rows.
    pub span: (usize, usize),
    /// A row group's place: header 0, body 1, footer 2.
    pub group: u8,
}

impl Bx {
    /// Stands in a line as one thing (an inline block, a picture).
    pub fn atom(&self) -> bool {
        self.inline_level && !matches!(self.kind, Kind::Inline | Kind::Text(_) | Kind::Break)
    }

    /// Text that is only white space that collapses.
    fn blank(&self) -> bool {
        match &self.kind {
            Kind::Text(t) => {
                self.style.white_space.collapses() && t.bytes().all(|b| b.is_ascii_whitespace())
            }
            _ => false,
        }
    }

    fn table_part(&self) -> bool {
        matches!(
            self.kind,
            Kind::RowGroup | Kind::Row | Kind::Cell | Kind::Caption
        )
    }
}

struct Builder<'a> {
    doc: &'a Document,
    styles: &'a Styles,
    missing: &'a [bool],
    next: usize,
}

/// The boxes of the page (those of its root element) and how many
/// there are in all.
pub(crate) fn build(doc: &Document, styles: &Styles, missing: &[bool]) -> (Vec<Bx>, usize) {
    let mut b = Builder {
        doc,
        styles,
        missing,
        next: 0,
    };
    let mut out = Vec::new();
    let mut ordinal = 1;
    for &c in doc.dom.children(ROOT) {
        if doc.dom.element(c).is_some() {
            b.element(c, None, false, 0, &mut ordinal, &mut out);
        }
    }
    // Whatever the root made stands as blocks of its own flow.
    let mut roots = Vec::new();
    for mut r in out {
        if r.inline_level || r.table_part() {
            continue;
        }
        r.own_flow = true;
        roots.push(r);
    }
    (roots, b.next)
}

/// A box hidden by a trick rather than by `display: none`: moved far
/// off the page, or cut down to nothing.
fn tucked_away(s: &Style) -> bool {
    let fixed = |l: &Option<Len>| l.as_ref().filter(|l| !l.relative()).map(|l| l.resolve(0.0));
    if matches!(s.position, Position::Absolute | Position::Fixed)
        && (fixed(&s.inset[3]).is_some_and(|v| v < -400.0)
            || fixed(&s.inset[0]).is_some_and(|v| v < -400.0))
    {
        return true;
    }
    if s.overflow != Overflow::Visible {
        let tiny = |l: &Option<Len>| fixed(l).is_some_and(|v| v <= 1.0);
        if tiny(&s.width) || tiny(&s.height) || tiny(&s.max_height) || tiny(&s.max_width) {
            return true;
        }
    }
    false
}

fn transform(t: &str, how: Transform) -> String {
    match how {
        Transform::None => t.to_string(),
        Transform::Upper => t.to_uppercase(),
        Transform::Lower => t.to_lowercase(),
        Transform::Capitalize => {
            let mut out = String::with_capacity(t.len());
            let mut start = true;
            for c in t.chars() {
                if start && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                } else {
                    out.push(c);
                }
                start = !c.is_alphanumeric() && c != '\'' && c != '’';
            }
            out
        }
    }
}

fn roman(mut n: i32, upper: bool) -> String {
    if !(1..4000).contains(&n) {
        return n.to_string();
    }
    const STEPS: [(i32, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (v, s) in STEPS {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    if upper { out.to_uppercase() } else { out }
}

fn alpha(mut n: i32, upper: bool) -> String {
    if n < 1 {
        return n.to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push((if upper { b'A' } else { b'a' }) + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn marker(kind: ListStyle, n: i32) -> Option<Marker> {
    Some(match kind {
        ListStyle::None => return None,
        ListStyle::Disc | ListStyle::Circle | ListStyle::Square => Marker::Bullet(kind),
        ListStyle::Decimal => Marker::Text(alloc::format!("{n}.")),
        ListStyle::LowerAlpha => Marker::Text(alloc::format!("{}.", alpha(n, false))),
        ListStyle::UpperAlpha => Marker::Text(alloc::format!("{}.", alpha(n, true))),
        ListStyle::LowerRoman => Marker::Text(alloc::format!("{}.", roman(n, false))),
        ListStyle::UpperRoman => Marker::Text(alloc::format!("{}.", roman(n, true))),
    })
}

impl Builder<'_> {
    fn bx(&mut self, kind: Kind, style: Rc<Style>, node: NodeId, link: Option<usize>) -> Bx {
        self.next += 1;
        let show = style.visible;
        Bx {
            id: self.next - 1,
            kind,
            style,
            node,
            link,
            children: Vec::new(),
            marker: None,
            inline_level: false,
            own_flow: false,
            show,
            anchor: false,
            top: false,
            span: (1, 1),
            group: 1,
        }
    }

    /// A box nobody wrote, inside a box of style `around`.
    fn anon(&mut self, kind: Kind, around: &Bx, display: Display, children: Vec<Bx>) -> Bx {
        let mut style = around.style.child();
        style.display = display;
        let mut b = self.bx(kind, Rc::new(style), around.node, around.link);
        b.children = children;
        b.show = around.show;
        b
    }

    fn text(
        &mut self,
        t: &str,
        style: &Rc<Style>,
        node: NodeId,
        link: Option<usize>,
        faded: bool,
    ) -> Bx {
        let text = transform(t, style.text_transform);
        let mut b = self.bx(Kind::Text(text), style.clone(), node, link);
        b.inline_level = true;
        b.show = style.visible && !faded;
        b
    }

    /// `::before` or `::after` of an element.
    fn pseudo(
        &mut self,
        style: &Rc<Style>,
        node: NodeId,
        link: Option<usize>,
        faded: bool,
    ) -> Option<Bx> {
        let content = style.content.as_ref()?;
        let text = self.text(content, style, node, link, faded);
        let mut b = self.bx(Kind::Inline, style.clone(), node, link);
        b.show = style.visible && !faded;
        b.children.push(text);
        if style.display.inline_level() {
            b.inline_level = true;
        } else {
            b.kind = Kind::Block;
        }
        Some(b)
    }

    /// The boxes of what is inside `node`.
    fn kids(
        &mut self,
        node: NodeId,
        style: &Rc<Style>,
        link: Option<usize>,
        faded: bool,
        depth: usize,
    ) -> Vec<Bx> {
        let doc = self.doc;
        let mut out = Vec::new();
        if let Some(s) = self.styles.before.get(&node).cloned()
            && let Some(b) = self.pseudo(&s, node, link, faded)
        {
            out.push(b);
        }
        let mut ordinal = doc
            .dom
            .element(node)
            .and_then(|e| e.attr("start"))
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(1);
        for &c in doc.dom.children(node) {
            match &doc.dom.nodes[c].data {
                Data::Text(t) => {
                    if !t.is_empty() {
                        let b = self.text(t, style, c, link, faded);
                        out.push(b);
                    }
                }
                Data::Element(_) => self.element(c, link, faded, depth + 1, &mut ordinal, &mut out),
                Data::Document => {}
            }
        }
        if let Some(s) = self.styles.after.get(&node).cloned()
            && let Some(b) = self.pseudo(&s, node, link, faded)
        {
            out.push(b);
        }
        out
    }

    fn element(
        &mut self,
        node: NodeId,
        link: Option<usize>,
        faded: bool,
        depth: usize,
        ordinal: &mut i32,
        out: &mut Vec<Bx>,
    ) {
        let doc = self.doc;
        let Some(style) = self.styles.get(node).cloned() else {
            return;
        };
        let Some(e) = doc.dom.element(node) else {
            return;
        };
        if style.display == Display::None || depth > MAX_DEPTH || tucked_away(&style) {
            return;
        }
        let role = doc.role(node);
        let link = match role {
            Role::Link(i) => Some(i),
            _ => link,
        };
        let faded = faded || style.opacity < 0.02;
        let show = style.visible && !faded;
        let floated = style.float != Float::None;
        let in_line = style.display.inline_level() || floated;
        match role {
            Role::Image(i) => {
                if self.missing.get(i).copied().unwrap_or(false) {
                    // It will not come: its words stand for it.
                    let alt = doc.images.get(i).map_or("", |im| im.alt.as_str());
                    if !alt.trim().is_empty() {
                        let text = self.text(alt, &style, node, link, faded);
                        let mut b = self.bx(Kind::Inline, style.clone(), node, link);
                        b.inline_level = true;
                        b.anchor = true;
                        b.show = show;
                        b.children.push(text);
                        out.push(b);
                    }
                    return;
                }
                let mut b = self.bx(Kind::Image(i), style, node, link);
                b.inline_level = in_line;
                b.anchor = true;
                b.show = show;
                out.push(b);
                return;
            }
            Role::Control(i) => {
                if doc
                    .controls
                    .get(i)
                    .is_none_or(|c| c.kind == ControlKind::Hidden)
                {
                    return;
                }
                let mut b = self.bx(Kind::Control(i), style, node, link);
                b.inline_level = in_line;
                b.anchor = true;
                b.show = show;
                out.push(b);
                return;
            }
            _ => {}
        }
        match e.name.as_str() {
            "br" => {
                let mut b = self.bx(Kind::Break, style, node, link);
                b.inline_level = true;
                out.push(b);
                return;
            }
            "wbr" => {
                // A place where the line may break.
                let b = self.text("\u{200B}", &style, node, link, faded);
                out.push(b);
                return;
            }
            _ => {}
        }
        if style.display == Display::Contents {
            let kids = self.kids(node, &style, link, faded, depth);
            out.extend(kids);
            return;
        }
        let kids = self.kids(node, &style, link, faded, depth);
        // A floated box is a block, whatever it was.
        let display = match style.display {
            Display::Inline if floated => Display::Block,
            d => d,
        };
        let mut b = self.bx(Kind::Block, style.clone(), node, link);
        b.anchor = true;
        b.show = show;
        match display {
            Display::Inline => {
                b.kind = Kind::Inline;
                b.inline_level = true;
                if kids.iter().all(|k| k.inline_level) {
                    b.children = kids;
                    out.push(b);
                    return;
                }
                // A block inside: the inline box ends before it and
                // goes on after it.
                let mut part = b.clone();
                for k in kids {
                    if k.inline_level {
                        part.children.push(k);
                        continue;
                    }
                    if !part.children.is_empty() {
                        let mut next = b.clone();
                        self.next += 1;
                        next.id = self.next - 1;
                        next.anchor = false;
                        out.push(core::mem::replace(&mut part, next));
                    }
                    out.push(k);
                }
                if !part.children.is_empty() {
                    out.push(part);
                }
                return;
            }
            Display::TableColumn | Display::TableColumnGroup => return,
            Display::Table | Display::InlineTable => {
                b.kind = Kind::Table;
                b.inline_level = in_line;
                b.own_flow = true;
                b.children = self.fix_table(kids, &b);
            }
            Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
                b.kind = Kind::RowGroup;
                b.group = match display {
                    Display::TableHeaderGroup => 0,
                    Display::TableFooterGroup => 2,
                    _ => 1,
                };
                b.children = self.fix_rows(kids, &b);
            }
            Display::TableRow => {
                b.kind = Kind::Row;
                b.children = self.fix_row(kids, &b);
            }
            Display::TableCell => {
                b.kind = Kind::Cell;
                b.own_flow = true;
                let span = |name: &str, most: usize| {
                    e.attr(name)
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, most)
                };
                b.span = (span("colspan", 100), span("rowspan", 200));
                b.children = self.fix_block(kids, &b);
            }
            Display::TableCaption => {
                b.kind = Kind::Caption;
                b.own_flow = true;
                b.children = self.fix_block(kids, &b);
            }
            Display::Flex | Display::InlineFlex if !style.flex_column => {
                b.inline_level = in_line;
                b.own_flow = true;
                b.children = self.flex_items(kids, &b);
            }
            _ => {
                b.inline_level = in_line;
                let positioned = matches!(style.position, Position::Absolute | Position::Fixed);
                b.own_flow = in_line
                    || positioned
                    || style.overflow != Overflow::Visible
                    || !matches!(display, Display::Block | Display::ListItem);
                if display == Display::ListItem {
                    let n = e
                        .attr("value")
                        .and_then(|v| v.trim().parse::<i32>().ok())
                        .unwrap_or(*ordinal);
                    *ordinal = n + 1;
                    b.marker = marker(style.list_style, n);
                }
                b.children = self.fix_block(kids, &b);
            }
        }
        out.push(b);
    }

    /// Puts table parts that stand without a table into one.
    fn wrap_table_parts(&mut self, kids: Vec<Bx>, around: &Bx) -> Vec<Bx> {
        if !kids.iter().any(Bx::table_part) {
            return kids;
        }
        let mut out = Vec::new();
        let mut run: Vec<Bx> = Vec::new();
        let mut held: Vec<Bx> = Vec::new();
        for k in kids {
            if k.table_part() {
                // White space between parts is nothing.
                held.clear();
                run.push(k);
            } else if k.blank() && !run.is_empty() {
                held.push(k);
            } else {
                if !run.is_empty() {
                    let rows = self.fix_table(core::mem::take(&mut run), around);
                    out.push(self.anon(Kind::Table, around, Display::Table, rows));
                    out.last_mut().unwrap().own_flow = true;
                }
                out.append(&mut held);
                out.push(k);
            }
        }
        if !run.is_empty() {
            let rows = self.fix_table(run, around);
            out.push(self.anon(Kind::Table, around, Display::Table, rows));
            out.last_mut().unwrap().own_flow = true;
        }
        out
    }

    /// What a block holds: blocks only, or parts of lines only.
    fn fix_block(&mut self, kids: Vec<Bx>, around: &Bx) -> Vec<Bx> {
        let kids = self.wrap_table_parts(kids, around);
        if kids.iter().all(|k| k.inline_level) {
            return kids;
        }
        let mut out = Vec::new();
        let mut run: Vec<Bx> = Vec::new();
        for k in kids {
            if k.inline_level {
                run.push(k);
                continue;
            }
            self.close_run(&mut run, around, &mut out);
            out.push(k);
        }
        self.close_run(&mut run, around, &mut out);
        out
    }

    /// Text between blocks gets a block of its own.
    fn close_run(&mut self, run: &mut Vec<Bx>, around: &Bx, out: &mut Vec<Bx>) {
        if run.iter().all(Bx::blank) {
            run.clear();
            return;
        }
        let kids = core::mem::take(run);
        let b = self.anon(Kind::Block, around, Display::Block, kids);
        out.push(b);
    }

    /// What a flex row holds: every child is one thing in the line.
    fn flex_items(&mut self, kids: Vec<Bx>, around: &Bx) -> Vec<Bx> {
        let kids = self.wrap_table_parts(kids, around);
        let mut out = Vec::new();
        let mut run: Vec<Bx> = Vec::new();
        for mut k in kids {
            if k.inline_level && !k.atom() {
                run.push(k);
                continue;
            }
            self.close_run(&mut run, around, &mut out);
            k.inline_level = true;
            k.own_flow = true;
            out.push(k);
        }
        self.close_run(&mut run, around, &mut out);
        for k in &mut out {
            k.inline_level = true;
            k.own_flow = true;
            k.top = true;
        }
        out
    }

    /// A cell nobody wrote, around `run`.
    fn wrap_cell(&mut self, run: &mut Vec<Bx>, around: &Bx, out: &mut Vec<Bx>) {
        if run.iter().all(Bx::blank) {
            run.clear();
            return;
        }
        let kids = core::mem::take(run);
        let mut cell = self.anon(Kind::Cell, around, Display::TableCell, Vec::new());
        cell.own_flow = true;
        cell.children = self.fix_block(kids, &cell.clone());
        out.push(cell);
    }

    /// What a row holds: cells.
    fn fix_row(&mut self, kids: Vec<Bx>, around: &Bx) -> Vec<Bx> {
        let mut out = Vec::new();
        let mut run = Vec::new();
        for k in kids {
            if k.kind == Kind::Cell {
                self.wrap_cell(&mut run, around, &mut out);
                out.push(k);
            } else {
                run.push(k);
            }
        }
        self.wrap_cell(&mut run, around, &mut out);
        out
    }

    /// A row nobody wrote, around `run`.
    fn wrap_row(&mut self, run: &mut Vec<Bx>, around: &Bx, out: &mut Vec<Bx>) {
        if run.iter().all(Bx::blank) {
            run.clear();
            return;
        }
        let kids = core::mem::take(run);
        let cells = self.fix_row(kids, around);
        let row = self.anon(Kind::Row, around, Display::TableRow, cells);
        out.push(row);
    }

    /// What a row group holds: rows.
    fn fix_rows(&mut self, kids: Vec<Bx>, around: &Bx) -> Vec<Bx> {
        let mut out = Vec::new();
        let mut run = Vec::new();
        for k in kids {
            if k.kind == Kind::Row {
                self.wrap_row(&mut run, around, &mut out);
                out.push(k);
            } else {
                run.push(k);
            }
        }
        self.wrap_row(&mut run, around, &mut out);
        out
    }

    /// What a table holds: row groups, rows and captions.
    fn fix_table(&mut self, kids: Vec<Bx>, around: &Bx) -> Vec<Bx> {
        let mut out = Vec::new();
        let mut run = Vec::new();
        for k in kids {
            if matches!(k.kind, Kind::Row | Kind::RowGroup | Kind::Caption) {
                self.wrap_row(&mut run, around, &mut out);
                out.push(k);
            } else {
                run.push(k);
            }
        }
        self.wrap_row(&mut run, around, &mut out);
        out
    }
}
