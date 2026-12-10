//! Lays a page out for a window width: words wrapped greedily, headings
//! in the larger steps of the theme's type scale, code and preformatted
//! text in the monospace face, list items and quotes indented, tables
//! in columns sized by what their cells hold, pictures and form
//! controls standing in the text. Done once per page and width;
//! scrolling only moves the lines.

use std::collections::HashMap;
use vros_app::{Face, Paint, Painter, Rect, Size};
use vros_html::{Block, Control, ControlKind, Document, Kind, Object, Table};

/// What a piece of a line is.
pub enum What {
    Text(String),
    /// Picture `index` of the page, drawn `width` x `h`.
    Picture(usize),
    /// Form control `index` of the page.
    Control(usize),
}

/// One thing on one line: text in one look, a picture or a control.
pub struct Piece {
    pub x: f32,
    pub width: f32,
    /// Its own height (the line may be taller).
    pub h: i32,
    pub what: What,
    pub face: Face,
    pub size: Size,
    pub link: Option<usize>,
    pub code: bool,
}

/// One line: its top (from the page's top), height, pieces.
pub struct Line {
    pub top: i32,
    pub h: i32,
    pub pieces: Vec<Piece>,
    /// A horizontal rule instead of text: its left edge and width.
    pub rule: Option<(i32, i32)>,
    /// The x of a quote's bar.
    pub bar: Option<i32>,
}

/// Where Tab stops: a link or a control, at a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Link(usize),
    Control(usize),
}

/// A page laid out.
pub struct Laid {
    pub width: i32,
    pub scale: f32,
    /// In the order they were made; tops rise within a column only.
    pub lines: Vec<Line>,
    /// Hairlines (table rows).
    pub hairs: Vec<Rect>,
    pub height: i32,
    /// Where each `id` of the page is (its top).
    pub anchors: Vec<(String, i32)>,
    /// Links and controls in reading order: target, line, piece.
    pub stops: Vec<(Target, usize, usize)>,
}

impl Laid {
    /// The piece at (`x`, `y`) of the page: line and piece index.
    pub fn at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        for (li, l) in self.lines.iter().enumerate() {
            if y < l.top || y >= l.top + l.h {
                continue;
            }
            for (pi, piece) in l.pieces.iter().enumerate() {
                if x as f32 >= piece.x && (x as f32) < piece.x + piece.width {
                    return Some((li, pi));
                }
            }
        }
        None
    }

    /// What a click on that piece means.
    pub fn target(&self, line: usize, piece: usize) -> Option<Target> {
        let p = self.lines.get(line)?.pieces.get(piece)?;
        match p.what {
            What::Control(i) => Some(Target::Control(i)),
            _ => p.link.map(Target::Link),
        }
    }
}

/// What is known of a picture of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nat {
    /// Still on its way.
    Waiting,
    /// Loaded: its own width and height.
    Size(u32, u32),
    /// It will not come: its words stand for it.
    Missing,
}

/// How big the page's pictures are, as far as known.
pub type Natural<'a> = &'a dyn Fn(usize) -> Nat;

/// The page's pictures, for drawing.
pub trait Pictures {
    /// Picture `i` scaled to `w` x `h` (premultiplied pixels, `w` per
    /// row) and whether every pixel is opaque; `None` until loaded.
    fn scaled(&mut self, i: usize, w: i32, h: i32) -> Option<(&[u32], bool)>;
}

struct Flow<'a, 'b, 'c> {
    p: &'a Painter<'b, 'c>,
    doc: &'a Document,
    natural: Natural<'a>,
    lines: Vec<Line>,
    hairs: Vec<Rect>,
    anchors: Vec<(String, i32)>,
    /// Widths of words already measured, by face and size.
    seen: HashMap<(bool, u8, String), f32>,
    gap: i32,
}

/// A line being filled.
struct Row {
    left: f32,
    right: f32,
    x: f32,
    /// The least height of a line of this block.
    h: i32,
    bar: Option<i32>,
    pieces: Vec<Piece>,
    y: i32,
}

fn size_id(s: Size) -> u8 {
    match s {
        Size::Small => 0,
        Size::Body => 1,
        Size::Strong => 2,
        Size::Title => 3,
        Size::Heading => 4,
    }
}

/// How a control is drawn: its width and height.
pub fn control_size(p: &Painter<'_, '_>, c: &Control, room: f32) -> (f32, i32) {
    let line = p.line(Size::Body);
    let h = line + p.px(6.0);
    let pad = p.px(10.0) as f32;
    let w = match c.kind {
        ControlKind::Hidden => return (0.0, 0),
        ControlKind::Text | ControlKind::Password => {
            let chars = if c.size == 0 { 20 } else { c.size.clamp(4, 80) };
            p.measure(Face::Sans, Size::Body, "n") * chars as f32 + pad
        }
        ControlKind::Checkbox | ControlKind::Radio => return ((line - p.px(4.0)) as f32, line),
        ControlKind::Submit | ControlKind::Button => {
            p.measure(Face::Sans, Size::Body, &c.label) + 2.0 * pad
        }
        ControlKind::Select => {
            let widest = c
                .options
                .iter()
                .map(|(label, _)| p.measure(Face::Sans, Size::Body, label))
                .fold(0.0, f32::max);
            widest + 2.0 * pad + p.px(14.0) as f32
        }
    };
    (w.min(room.max(p.px(40.0) as f32)), h)
}

impl Flow<'_, '_, '_> {
    fn measure(&mut self, face: Face, size: Size, s: &str) -> f32 {
        let key = (face == Face::Mono, size_id(size), s.to_string());
        if let Some(w) = self.seen.get(&key) {
            return *w;
        }
        let w = self.p.measure(face, size, s);
        self.seen.insert(key, w);
        w
    }

    /// The size picture `i` is shown at in `room` pixels of width, if
    /// anything says how large it is.
    fn picture_size(&self, i: usize, room: f32) -> Option<(f32, i32)> {
        let img = self.doc.images.get(i)?;
        let natural = match (self.natural)(i) {
            Nat::Missing => return None,
            Nat::Size(w, h) => Some((w, h)),
            Nat::Waiting => None,
        };
        let (w, h) = match (img.width, img.height, natural) {
            (Some(w), Some(h), _) => (w as f32, h as f32),
            (Some(w), None, Some((nw, nh))) => (w as f32, w as f32 * nh as f32 / nw.max(1) as f32),
            (None, Some(h), Some((nw, nh))) => (h as f32 * nw as f32 / nh.max(1) as f32, h as f32),
            (_, _, Some((nw, nh))) => (nw as f32, nh as f32),
            _ => return None,
        };
        let (mut w, mut h) = (w * self.p.scale, h * self.p.scale);
        let room = room.max(16.0);
        if w > room {
            h *= room / w;
            w = room;
        }
        Some((w.max(1.0), (h as i32).max(1)))
    }

    fn end_line(&mut self, r: &mut Row) {
        let pieces = std::mem::take(&mut r.pieces);
        let h = pieces.iter().map(|p| p.h).fold(r.h, i32::max);
        self.lines.push(Line {
            top: r.y,
            h,
            pieces,
            rule: None,
            bar: r.bar,
        });
        r.y += h;
        r.x = r.left;
    }

    /// Adds `word` (after a space if `space`) in a look.
    #[allow(clippy::too_many_arguments)]
    fn word(
        &mut self,
        r: &mut Row,
        word: &str,
        space: bool,
        face: Face,
        size: Size,
        link: Option<usize>,
        code: bool,
    ) {
        let sw = if space && r.x > r.left {
            self.measure(face, size, " ")
        } else {
            0.0
        };
        let ww = self.measure(face, size, word);
        let room = r.right - r.left;
        if ww > room && word.chars().count() > 1 {
            // Longer than a whole line (an address): cut where it fits.
            if r.x > r.left {
                self.end_line(r);
            }
            let n = word.chars().count();
            let fit = ((room / (ww / n as f32)) as usize).clamp(1, n - 1);
            let cut = word.char_indices().nth(fit).map_or(word.len(), |(i, _)| i);
            self.word(r, &word[..cut], false, face, size, link, code);
            self.end_line(r);
            return self.word(r, &word[cut..], false, face, size, link, code);
        }
        if r.x + sw + ww > r.right && r.x > r.left {
            self.end_line(r);
            return self.word(r, word, false, face, size, link, code);
        }
        let h = self.p.line(size);
        if let Some(last) = r.pieces.last_mut()
            && let What::Text(text) = &mut last.what
            && last.face == face
            && last.size == size
            && last.link == link
            && last.code == code
            && (last.x + last.width - r.x).abs() < 0.5
        {
            if sw > 0.0 {
                text.push(' ');
            }
            text.push_str(word);
            last.width += sw + ww;
        } else {
            r.pieces.push(Piece {
                x: r.x + sw,
                width: ww,
                h,
                what: What::Text(word.to_string()),
                face,
                size,
                link,
                code,
            });
        }
        r.x += sw + ww;
    }

    /// Adds a picture or a control `w` wide and `h` high.
    fn thing(&mut self, r: &mut Row, what: What, w: f32, h: i32, space: bool, link: Option<usize>) {
        let sw = if space && r.x > r.left {
            self.measure(Face::Sans, Size::Body, " ")
        } else {
            0.0
        };
        if r.x + sw + w > r.right && r.x > r.left {
            self.end_line(r);
            return self.thing(r, what, w, h, false, link);
        }
        r.pieces.push(Piece {
            x: r.x + sw,
            width: w,
            h,
            what,
            face: Face::Sans,
            size: Size::Body,
            link,
            code: false,
        });
        r.x += sw + w;
    }

    /// Lays `blocks` out between `left` and `right` from `y` down;
    /// returns the y below them.
    fn blocks(&mut self, blocks: &[Block], left: i32, right: i32, mut y: i32) -> i32 {
        for block in blocks {
            for id in &block.ids {
                self.anchors.push((id.clone(), y));
            }
            y = self.block(block, left, right, y);
        }
        y
    }

    fn block(&mut self, block: &Block, left: i32, right: i32, mut y: i32) -> i32 {
        let p = self.p;
        let gap = self.gap;
        let (size, indent) = match block.kind {
            Kind::Heading(1) => (Size::Heading, 0),
            Kind::Heading(2) => (Size::Title, 0),
            Kind::Heading(_) => (Size::Strong, 0),
            Kind::Item(d) => (Size::Body, p.px(22.0) * i32::from(d.clamp(1, 6))),
            Kind::Quote => (Size::Body, p.px(16.0)),
            _ => (Size::Body, 0),
        };
        if matches!(block.kind, Kind::Heading(_)) {
            y += gap;
        }
        let right = right.max(left + indent + p.px(60.0));
        let mut r = Row {
            left: (left + indent) as f32,
            right: right as f32,
            x: (left + indent) as f32,
            h: p.line(size),
            bar: (block.kind == Kind::Quote).then_some(left + p.px(4.0)),
            pieces: Vec::new(),
            y,
        };
        match block.kind {
            Kind::Rule => {
                self.lines.push(Line {
                    top: y,
                    h: gap * 2,
                    pieces: Vec::new(),
                    rule: Some((left, right - left)),
                    bar: None,
                });
                return y + gap * 2;
            }
            Kind::Table(n) => {
                return match self.doc.tables.get(n) {
                    Some(t) => self.table(t, left, right, y) + gap,
                    None => y,
                };
            }
            Kind::Pre => {
                let cell = self.measure(Face::Mono, Size::Body, "M").max(1.0);
                let fit = (((right - left) as f32 / cell) as usize).max(8);
                for text in block.text().split('\n') {
                    let text = text.replace('\t', "    ");
                    let chars: Vec<char> = text.chars().collect();
                    // A line longer than the window goes on below.
                    for part in chars.chunks(fit).chain(chars.is_empty().then_some(&[][..])) {
                        let part: String = part.iter().collect();
                        let width = cell * part.chars().count() as f32;
                        r.pieces.push(Piece {
                            x: r.left,
                            width,
                            h: r.h,
                            what: What::Text(part),
                            face: Face::Mono,
                            size: Size::Body,
                            link: None,
                            code: false,
                        });
                        self.end_line(&mut r);
                    }
                }
                return r.y + gap;
            }
            _ => {}
        }
        if let Kind::Item(_) = block.kind
            && !block.marker.is_empty()
        {
            let mw = self.measure(Face::Sans, size, &block.marker);
            r.pieces.push(Piece {
                x: r.left - mw - p.px(6.0) as f32,
                width: mw,
                h: r.h,
                what: What::Text(block.marker.clone()),
                face: Face::Sans,
                size,
                link: None,
                code: false,
            });
        }
        // A space between runs counts once.
        let mut space = false;
        for run in &block.runs {
            let st = run.style;
            let room = r.right - r.left;
            match run.object {
                Object::Image(i) => {
                    if let Some((w, h)) = self.picture_size(i, room) {
                        self.thing(&mut r, What::Picture(i), w, h, space, st.link);
                        space = false;
                        continue;
                    }
                    // Not known yet, or never to come: its words stand
                    // for it (nothing does for one that said nothing).
                    let alt = match (run.text.is_empty(), (self.natural)(i)) {
                        (true, Nat::Missing) if st.link.is_none() => continue,
                        (true, _) => "[picture]".to_string(),
                        (false, _) => format!("[{}]", run.text),
                    };
                    for (j, w) in alt.split(' ').filter(|w| !w.is_empty()).enumerate() {
                        self.word(
                            &mut r,
                            w,
                            space || j > 0,
                            Face::Sans,
                            Size::Small,
                            st.link,
                            false,
                        );
                        space = false;
                    }
                    continue;
                }
                Object::Control(i) => {
                    if let Some(c) = self.doc.controls.get(i) {
                        let (w, h) = control_size(p, c, room);
                        if h > 0 {
                            self.thing(&mut r, What::Control(i), w, h, space, None);
                            space = true;
                        }
                    }
                    continue;
                }
                Object::None => {}
            }
            let (face, sz) = if st.code {
                (Face::Mono, Size::Body)
            } else if st.bold && size == Size::Body {
                (Face::Sans, Size::Strong)
            } else {
                (Face::Sans, size)
            };
            for (i, part) in run.text.split('\n').enumerate() {
                if i > 0 {
                    self.end_line(&mut r);
                    space = false;
                }
                for (j, w) in part.split(' ').enumerate() {
                    space |= j > 0;
                    if !w.is_empty() {
                        self.word(&mut r, w, space, face, sz, st.link, st.code);
                        space = false;
                    }
                }
            }
        }
        if !r.pieces.is_empty() || r.x > r.left {
            self.end_line(&mut r);
        }
        r.y + gap
    }

    /// The narrowest `blocks` can be (their longest word) and the width
    /// they would like (nothing wrapped).
    fn extent(&mut self, blocks: &[Block]) -> (f32, f32) {
        let p = self.p;
        let (mut min, mut want) = (0.0f32, 0.0f32);
        for block in blocks {
            let indent = match block.kind {
                Kind::Item(d) => (p.px(22.0) * i32::from(d.clamp(1, 6))) as f32,
                Kind::Quote => p.px(16.0) as f32,
                _ => 0.0,
            };
            let size = match block.kind {
                Kind::Heading(1) => Size::Heading,
                Kind::Heading(2) => Size::Title,
                Kind::Heading(_) => Size::Strong,
                _ => Size::Body,
            };
            let (bmin, bwant) = match block.kind {
                Kind::Rule => (0.0, 0.0),
                Kind::Table(n) => match self.doc.tables.get(n) {
                    Some(t) => {
                        let cols = self.columns(t);
                        let pad = 2.0 * self.cell_pad() as f32 * cols.len() as f32;
                        (
                            cols.iter().map(|c| c.0).sum::<f32>() + pad,
                            cols.iter().map(|c| c.1).sum::<f32>() + pad,
                        )
                    }
                    None => (0.0, 0.0),
                },
                Kind::Pre => {
                    let cell = self.measure(Face::Mono, Size::Body, "M");
                    let longest = block
                        .text()
                        .split('\n')
                        .map(|l| l.chars().count())
                        .max()
                        .unwrap_or(0);
                    (
                        (cell * 16.0).min(cell * longest as f32),
                        cell * longest as f32,
                    )
                }
                _ => {
                    let (mut bmin, mut line, mut bwant) = (0.0f32, 0.0f32, 0.0f32);
                    for run in &block.runs {
                        let st = run.style;
                        match run.object {
                            Object::Image(i) => {
                                if let Some((w, _)) = self.picture_size(i, 4096.0) {
                                    bmin = bmin.max(w.min(p.px(64.0) as f32));
                                    line += w;
                                    continue;
                                }
                            }
                            Object::Control(i) => {
                                if let Some(c) = self.doc.controls.get(i) {
                                    let (w, _) = control_size(p, c, 4096.0);
                                    bmin = bmin.max(w.min(p.px(120.0) as f32));
                                    line += w;
                                }
                                continue;
                            }
                            Object::None => {}
                        }
                        let (face, sz) = if st.code {
                            (Face::Mono, Size::Body)
                        } else if st.bold && size == Size::Body {
                            (Face::Sans, Size::Strong)
                        } else {
                            (Face::Sans, size)
                        };
                        let space = self.measure(face, sz, " ");
                        for (i, part) in run.text.split('\n').enumerate() {
                            if i > 0 {
                                bwant = bwant.max(line);
                                line = 0.0;
                            }
                            for w in part.split(' ').filter(|w| !w.is_empty()) {
                                let ww = self.measure(face, sz, w);
                                bmin = bmin.max(ww);
                                line += ww + space;
                            }
                        }
                    }
                    (bmin, bwant.max(line))
                }
            };
            min = min.max(bmin + indent);
            want = want.max(bwant + indent);
        }
        (min, want)
    }

    fn cell_pad(&self) -> i32 {
        self.p.px(6.0)
    }

    /// Each column's narrowest and wished width.
    fn columns(&mut self, t: &Table) -> Vec<(f32, f32)> {
        let n = t
            .rows
            .iter()
            .map(|r| r.iter().map(|c| c.span as usize).sum::<usize>())
            .max()
            .unwrap_or(0)
            .min(64);
        let mut cols = vec![(0.0f32, 0.0f32); n];
        // Cells of one column first, then wide cells share what they
        // still lack among theirs.
        for wide in [false, true] {
            for row in &t.rows {
                let mut at = 0usize;
                for cell in row {
                    let span = (cell.span as usize).min(n.saturating_sub(at));
                    if span == 0 {
                        break;
                    }
                    if (span > 1) == wide {
                        let (min, want) = self.extent(&cell.blocks);
                        let have: (f32, f32) = cols[at..at + span]
                            .iter()
                            .fold((0.0, 0.0), |a, c| (a.0 + c.0, a.1 + c.1));
                        for c in &mut cols[at..at + span] {
                            if !wide {
                                c.0 = c.0.max(min);
                                c.1 = c.1.max(want);
                            } else {
                                c.0 += (min - have.0).max(0.0) / span as f32;
                                c.1 += (want - have.1).max(0.0) / span as f32;
                            }
                        }
                    }
                    at += span;
                }
            }
        }
        for c in &mut cols {
            c.1 = c.1.max(c.0);
        }
        cols
    }

    fn table(&mut self, t: &Table, left: i32, right: i32, mut y: i32) -> i32 {
        let cols = self.columns(t);
        if cols.is_empty() {
            return y;
        }
        let pad = self.cell_pad();
        let n = cols.len();
        let room = ((right - left) - 2 * pad * n as i32).max(n as i32) as f32;
        let want: f32 = cols.iter().map(|c| c.1).sum();
        let min: f32 = cols.iter().map(|c| c.0).sum();
        let widths: Vec<f32> = if want <= room {
            cols.iter().map(|c| c.1).collect()
        } else if min >= room {
            // Not even the longest words fit: shares of the room.
            cols.iter().map(|c| room * c.0 / min.max(1.0)).collect()
        } else {
            // The narrowest each, and the rest by how much more each
            // would like.
            let spare = room - min;
            let wish = (want - min).max(1.0);
            cols.iter()
                .map(|c| c.0 + spare * (c.1 - c.0) / wish)
                .collect()
        };
        let mut edges = vec![left];
        for w in &widths {
            edges.push(edges[edges.len() - 1] + *w as i32 + 2 * pad);
        }
        let table_right = edges[n];
        if t.lined {
            self.hairs.push(Rect::new(left, y, table_right - left, 1));
        }
        for row in &t.rows {
            let mut at = 0usize;
            let mut bottom = y + self.p.line(Size::Body) / 2;
            for cell in row {
                let span = (cell.span as usize).min(n - at);
                if span == 0 {
                    break;
                }
                let (x0, x1) = (edges[at] + pad, edges[at + span] - pad);
                let end = self.blocks(&cell.blocks, x0, x1.max(x0 + 1), y + pad / 2);
                // The gap after a cell's last block is not the row's.
                let end = if cell.blocks.is_empty() {
                    end
                } else {
                    end - self.gap
                };
                bottom = bottom.max(end + pad / 2);
                at += span;
            }
            y = bottom;
            if t.lined {
                self.hairs.push(Rect::new(left, y, table_right - left, 1));
            }
        }
        y
    }
}

/// Lays the page out for `width`.
pub fn layout(p: &Painter<'_, '_>, doc: &Document, width: i32, natural: Natural<'_>) -> Laid {
    let pad = p.px(16.0);
    let right = (width - pad - p.px(8.0)).max(pad + p.px(120.0));
    let mut f = Flow {
        p,
        doc,
        natural,
        lines: Vec::new(),
        hairs: Vec::new(),
        anchors: Vec::new(),
        seen: HashMap::new(),
        gap: p.px(8.0),
    };
    let end = f.blocks(&doc.blocks, pad, right, pad);
    let mut stops: Vec<(Target, usize, usize)> = Vec::new();
    for (li, l) in f.lines.iter().enumerate() {
        for (pi, piece) in l.pieces.iter().enumerate() {
            let target = match piece.what {
                What::Control(i) => Target::Control(i),
                _ => match piece.link {
                    Some(n) => Target::Link(n),
                    None => continue,
                },
            };
            // A link that wraps is one stop.
            if stops.last().is_none_or(|s| s.0 != target) {
                stops.push((target, li, pi));
            }
        }
    }
    Laid {
        width,
        scale: p.scale,
        lines: f.lines,
        hairs: f.hairs,
        height: end + pad,
        anchors: f.anchors,
        stops,
    }
}

/// What drawing needs to know beyond the lines.
pub struct Look<'a> {
    pub controls: &'a [Control],
    pub pictures: &'a mut dyn Pictures,
    /// The link or control keys go to.
    pub focus: Option<Target>,
    /// The caret of the focused text control (a byte offset).
    pub caret: usize,
    /// The link the pointer is over.
    pub hover: Option<usize>,
    /// Found text to mark: line, piece, from and to (pixels within the
    /// piece), and whether it is the current one.
    pub found: &'a [(usize, usize, f32, f32, bool)],
}

/// Draws the lines that show in `view_h` from `scroll`, moved down by
/// `dy`.
pub fn draw(
    p: &mut Painter<'_, '_>,
    laid: &Laid,
    dy: i32,
    scroll: i32,
    view_h: i32,
    look: &mut Look,
) {
    let t = p.t;
    for r in &laid.hairs {
        if r.y >= scroll - 1 && r.y < scroll + view_h {
            p.fill(
                Rect::new(r.x, r.y + dy, r.w, 1),
                Paint::from(&t.line.hairline),
            );
        }
    }
    for (li, l) in laid.lines.iter().enumerate() {
        if l.top + l.h <= scroll || l.top >= scroll + view_h {
            continue;
        }
        let top = l.top + dy;
        if let Some((x, w)) = l.rule {
            p.fill(
                Rect::new(x, top + l.h / 2, w, 1),
                Paint::from(&t.line.strong),
            );
            continue;
        }
        if let Some(x) = l.bar {
            p.fill(
                Rect::new(x, top, p.px(3.0), l.h),
                Paint::from(&t.line.strong),
            );
        }
        for &(fl, fp, from, to, current) in look.found {
            if fl == li
                && let Some(piece) = l.pieces.get(fp)
            {
                let ptop = top + (l.h - piece.h);
                let ink = if current {
                    &t.state.warn
                } else {
                    &t.focus.selection
                };
                p.fill_rounded(
                    Rect::new(
                        (piece.x + from) as i32 - 1,
                        ptop,
                        (to - from) as i32 + 2,
                        piece.h,
                    ),
                    2.0,
                    Paint::from(ink).scaled(if current { 150 } else { 255 }),
                );
            }
        }
        for piece in &l.pieces {
            let ptop = top + (l.h - piece.h);
            let rect = Rect::new(piece.x as i32, ptop, piece.width.ceil() as i32, piece.h);
            let focused = match piece.what {
                What::Control(i) => look.focus == Some(Target::Control(i)),
                _ => piece.link.is_some() && piece.link.map(Target::Link) == look.focus,
            };
            match &piece.what {
                What::Text(text) => {
                    if piece.code {
                        let r = Rect::new(
                            rect.x - p.px(2.0),
                            top + p.px(1.0),
                            rect.w + p.px(4.0),
                            l.h - p.px(2.0),
                        );
                        p.fill_rounded(r, 3.0, Paint::from(&t.surface.raised));
                    }
                    if focused {
                        p.fill_rounded(
                            Rect::new(rect.x - p.px(2.0), ptop, rect.w + p.px(4.0), piece.h),
                            3.0,
                            Paint::from(&t.focus.selection),
                        );
                    }
                    let color = if piece.link.is_some() {
                        &t.state.info
                    } else {
                        &t.text.primary
                    };
                    p.text(
                        piece.face,
                        piece.size,
                        piece.x,
                        ptop,
                        text,
                        Paint::from(color),
                    );
                    if piece.link.is_some() {
                        let thick = if piece.link == look.hover { 2.0 } else { 1.0 };
                        let r = Rect::new(
                            rect.x,
                            ptop + piece.h - p.px(4.0),
                            rect.w,
                            p.px(thick).max(1),
                        );
                        p.fill(r, Paint::from(&t.state.info));
                    }
                }
                What::Picture(i) => {
                    match look.pictures.scaled(*i, rect.w, rect.h) {
                        Some((px, opaque)) => {
                            p.c.blit(
                                px,
                                rect.w,
                                rect.h,
                                rect.w as usize,
                                rect.x,
                                rect.y,
                                255,
                                opaque,
                            );
                        }
                        None => {
                            // Still on its way: its place, kept.
                            p.fill(rect, Paint::from(&t.surface.raised));
                        }
                    }
                    if piece.link.is_some() && (focused || piece.link == look.hover) {
                        let edge = p.px(2.0).max(1);
                        let ink = Paint::from(&t.state.info);
                        p.fill(Rect::new(rect.x, rect.y + rect.h - edge, rect.w, edge), ink);
                    }
                }
                What::Control(i) => {
                    if let Some(c) = look.controls.get(*i) {
                        control(p, c, rect, focused, look.caret);
                    }
                }
            }
        }
    }
}

/// Draws one form control in `r`.
fn control(p: &mut Painter<'_, '_>, c: &Control, r: Rect, focused: bool, caret: usize) {
    let t = p.t;
    let edge = if focused {
        Paint::from(&t.state.info)
    } else {
        Paint::from(&t.line.strong)
    };
    let pad = p.px(5.0);
    let line = p.line(Size::Body);
    let ty = r.y + (r.h - line) / 2;
    let frame = |p: &mut Painter<'_, '_>, r: Rect, radius: f32, inside: Paint| {
        p.fill_rounded(r, radius, edge);
        let w = if focused { 2 } else { 1 };
        p.fill_rounded(
            Rect::new(r.x + w, r.y + w, r.w - 2 * w, r.h - 2 * w),
            radius,
            inside,
        );
    };
    match c.kind {
        ControlKind::Hidden => {}
        ControlKind::Text | ControlKind::Password => {
            frame(p, r, t.radius.small, Paint::from(&t.surface.sunken));
            let inner = Rect::new(r.x + pad, r.y, r.w - 2 * pad, r.h);
            if c.value.is_empty() && !focused {
                p.text(
                    Face::Sans,
                    Size::Body,
                    inner.x as f32,
                    ty,
                    &fit(p, &c.label, inner.w),
                    Paint::from(&t.text.muted),
                );
                return;
            }
            let dots: String;
            let (text, at) = if c.kind == ControlKind::Password {
                dots = "•".repeat(c.value.chars().count());
                let at = "•".len() * c.value[..caret.min(c.value.len())].chars().count();
                (dots.as_str(), at)
            } else {
                (c.value.as_str(), caret.min(c.value.len()))
            };
            // Keep the caret in sight: show the text's end part when it
            // is longer than the box.
            let before = p.measure(Face::Sans, Size::Body, &text[..at]);
            let shift = (before - (inner.w - p.px(3.0)) as f32).max(0.0);
            let mut from = 0;
            if shift > 0.0 {
                for (i, _) in text.char_indices() {
                    if p.measure(Face::Sans, Size::Body, &text[..i]) >= shift {
                        from = i;
                        break;
                    }
                }
            }
            let shown = fit(p, &text[from..], inner.w);
            p.text(
                Face::Sans,
                Size::Body,
                inner.x as f32,
                ty,
                &shown,
                Paint::from(&t.text.primary),
            );
            if focused {
                let cx = p.measure(Face::Sans, Size::Body, &text[from..at.max(from)]);
                p.fill(
                    Rect::new(
                        inner.x + cx as i32,
                        ty + p.px(3.0),
                        p.px(2.0).max(1),
                        line - p.px(6.0),
                    ),
                    Paint::from(&t.text.primary),
                );
            }
        }
        ControlKind::Checkbox | ControlKind::Radio => {
            let side = r.w.min(r.h) - p.px(2.0);
            let b = Rect::new(r.x, r.y + (r.h - side) / 2, side, side);
            let radius = if c.kind == ControlKind::Radio {
                side as f32
            } else {
                t.radius.small
            };
            frame(p, b, radius, Paint::from(&t.surface.sunken));
            if c.checked {
                let m = (side / 4).max(2);
                p.fill_rounded(
                    Rect::new(b.x + m, b.y + m, side - 2 * m, side - 2 * m),
                    radius,
                    Paint::from(&t.state.info),
                );
            }
        }
        ControlKind::Submit | ControlKind::Button => {
            frame(p, r, t.radius.small, Paint::from(&t.surface.raised));
            let ink = if c.kind == ControlKind::Submit {
                &t.text.primary
            } else {
                &t.text.muted
            };
            let label = fit(p, &c.label, r.w - 2 * pad);
            let tw = p.measure(Face::Sans, Size::Body, &label);
            p.text(
                Face::Sans,
                Size::Body,
                r.x as f32 + (r.w as f32 - tw) / 2.0,
                ty,
                &label,
                Paint::from(ink),
            );
        }
        ControlKind::Select => {
            frame(p, r, t.radius.small, Paint::from(&t.surface.raised));
            let label = c.options.get(c.selected).map_or("", |o| o.0.as_str());
            let label = fit(p, label, r.w - 3 * pad - p.px(10.0));
            p.text(
                Face::Sans,
                Size::Body,
                (r.x + pad) as f32,
                ty,
                &label,
                Paint::from(&t.text.primary),
            );
            // A small arrow: there is more to choose.
            let (ax, ay) = (r.x + r.w - pad - p.px(9.0), r.y + r.h / 2 - p.px(2.0));
            for i in 0..4 {
                let step = p.px(1.0).max(1);
                p.fill(
                    Rect::new(ax + i * step, ay + i * step, p.px(9.0) - 2 * i * step, step),
                    Paint::from(&t.text.secondary),
                );
            }
        }
    }
}

/// `s` cut to fit `w` pixels (in the body face).
fn fit(p: &Painter<'_, '_>, s: &str, w: i32) -> String {
    if p.measure(Face::Sans, Size::Body, s) <= w as f32 {
        return s.to_string();
    }
    let mut end = s.len();
    while end > 0 {
        end = s[..end].char_indices().next_back().map_or(0, |(i, _)| i);
        if p.measure(Face::Sans, Size::Body, &s[..end]) <= w as f32 {
            break;
        }
    }
    s[..end].to_string()
}
