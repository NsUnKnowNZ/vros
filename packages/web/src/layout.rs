//! Lays a page's blocks out in lines for a window width: words wrapped
//! greedily, headings in the larger steps of the theme's type scale,
//! code and preformatted text in the monospace face, list items and
//! quotes indented. Done once per page and width; scrolling only moves
//! the lines.

use vros_app::{Face, Paint, Painter, Rect, Size};
use vros_html::{Document, Kind};

/// Text in one look on one line.
pub struct Piece {
    pub x: f32,
    pub width: f32,
    pub text: String,
    pub face: Face,
    pub size: Size,
    pub link: Option<usize>,
    pub code: bool,
}

/// One line: its top (from the page's top), height, text.
pub struct Line {
    pub top: i32,
    pub h: i32,
    pub pieces: Vec<Piece>,
    /// A horizontal rule instead of text.
    pub rule: bool,
    /// The x of a quote's bar.
    pub bar: Option<i32>,
}

struct Lines<'a, 'b, 'c> {
    p: &'a Painter<'b, 'c>,
    out: Vec<Line>,
    y: i32,
    left: f32,
    right: f32,
    x: f32,
    h: i32,
    bar: Option<i32>,
    pieces: Vec<Piece>,
}

impl Lines<'_, '_, '_> {
    fn end_line(&mut self) {
        let pieces = std::mem::take(&mut self.pieces);
        self.out.push(Line {
            top: self.y,
            h: self.h,
            pieces,
            rule: false,
            bar: self.bar,
        });
        self.y += self.h;
        self.x = self.left;
    }

    /// Adds `word` (after a space if `space`) in a look.
    fn word(
        &mut self,
        word: &str,
        space: bool,
        face: Face,
        size: Size,
        link: Option<usize>,
        code: bool,
    ) {
        let sw = if space && self.x > self.left {
            self.p.measure(face, size, " ")
        } else {
            0.0
        };
        let ww = self.p.measure(face, size, word);
        if self.x + sw + ww > self.right && self.x > self.left {
            self.end_line();
            return self.word(word, false, face, size, link, code);
        }
        if let Some(last) = self.pieces.last_mut()
            && last.face == face
            && last.size == size
            && last.link == link
            && last.code == code
            && (last.x + last.width - self.x).abs() < 0.5
        {
            if sw > 0.0 {
                last.text.push(' ');
            }
            last.text.push_str(word);
            last.width += sw + ww;
        } else {
            self.pieces.push(Piece {
                x: self.x + sw,
                width: ww,
                text: word.to_string(),
                face,
                size,
                link,
                code,
            });
        }
        self.x += sw + ww;
    }
}

/// The page's lines and its height.
pub fn layout(p: &Painter<'_, '_>, doc: &Document, width: i32) -> (Vec<Line>, i32) {
    let pad = p.px(16.0);
    let gap = p.px(8.0);
    let right = (width - pad).max(pad + p.px(120.0)) as f32;
    let mut l = Lines {
        p,
        out: Vec::new(),
        y: pad,
        left: pad as f32,
        right,
        x: pad as f32,
        h: p.line(Size::Body),
        bar: None,
        pieces: Vec::new(),
    };
    for block in &doc.blocks {
        let (size, indent) = match block.kind {
            Kind::Heading(1) => (Size::Heading, 0),
            Kind::Heading(2) => (Size::Title, 0),
            Kind::Heading(_) => (Size::Strong, 0),
            Kind::Item(d) => (Size::Body, p.px(22.0) * i32::from(d.max(1))),
            Kind::Quote => (Size::Body, p.px(16.0)),
            _ => (Size::Body, 0),
        };
        if matches!(block.kind, Kind::Heading(_)) && !l.out.is_empty() {
            l.y += gap;
        }
        l.left = (pad + indent) as f32;
        l.x = l.left;
        l.h = p.line(size);
        l.bar = (block.kind == Kind::Quote).then_some(pad + p.px(4.0));
        match block.kind {
            Kind::Rule => {
                l.out.push(Line {
                    top: l.y,
                    h: gap * 2,
                    pieces: Vec::new(),
                    rule: true,
                    bar: None,
                });
                l.y += gap * 2;
                continue;
            }
            Kind::Pre => {
                l.h = p.line(Size::Body);
                for text in block.text().split('\n') {
                    let text = text.replace('\t', "    ");
                    let width = p.measure(Face::Mono, Size::Body, &text);
                    l.pieces.push(Piece {
                        x: l.left,
                        width,
                        text,
                        face: Face::Mono,
                        size: Size::Body,
                        link: None,
                        code: false,
                    });
                    l.end_line();
                }
                l.y += gap;
                continue;
            }
            _ => {}
        }
        if let Kind::Item(_) = block.kind {
            let mw = p.measure(Face::Sans, size, &block.marker);
            l.pieces.push(Piece {
                x: l.left - mw - p.px(6.0) as f32,
                width: mw,
                text: block.marker.clone(),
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
            let (face, sz) = if st.code {
                (Face::Mono, Size::Body)
            } else if st.bold && size == Size::Body {
                (Face::Sans, Size::Strong)
            } else {
                (Face::Sans, size)
            };
            for (i, part) in run.text.split('\n').enumerate() {
                if i > 0 {
                    l.end_line();
                    space = false;
                }
                for (j, w) in part.split(' ').enumerate() {
                    space |= j > 0;
                    if !w.is_empty() {
                        l.word(w, space, face, sz, st.link, st.code);
                        space = false;
                    }
                }
            }
        }
        if !l.pieces.is_empty() || l.x > l.left {
            l.end_line();
        }
        l.y += gap;
    }
    let height = l.y + pad;
    (l.out, height)
}

/// Draws the lines that show in `view_h` from `scroll`, moved down by
/// `dy`.
pub fn draw(p: &mut Painter<'_, '_>, lines: &[Line], dy: i32, scroll: i32, view_h: i32) {
    let t = p.t;
    let first = lines.partition_point(|l| l.top + l.h <= scroll);
    for l in &lines[first..] {
        if l.top >= scroll + view_h {
            break;
        }
        let top = l.top + dy;
        if l.rule {
            let w = p.width();
            p.fill(
                Rect::new(p.px(16.0), top + l.h / 2, w - 2 * p.px(16.0), 1),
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
        for piece in &l.pieces {
            if piece.code {
                let r = Rect::new(
                    piece.x as i32 - p.px(2.0),
                    top + p.px(1.0),
                    piece.width as i32 + p.px(4.0),
                    l.h - p.px(2.0),
                );
                p.fill_rounded(r, 3.0, Paint::from(&t.surface.raised));
            }
            let color = if piece.link.is_some() {
                &t.state.info
            } else {
                &t.text.primary
            };
            let ph = p.line(piece.size);
            let ptop = top + (l.h - ph);
            p.text(
                piece.face,
                piece.size,
                piece.x,
                ptop,
                &piece.text,
                Paint::from(color),
            );
            if piece.link.is_some() {
                let r = Rect::new(
                    piece.x as i32,
                    ptop + ph - p.px(4.0),
                    piece.width as i32,
                    p.px(1.0).max(1),
                );
                p.fill(r, Paint::from(&t.state.info));
            }
        }
    }
}
