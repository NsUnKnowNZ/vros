//! Lines: the text of a block and what stands in it, broken where the
//! width ends, each line as high as what it holds.

use crate::boxes::{Bx, Kind};
use crate::{BOTTOM, Edges, LEFT, Lay, Mark, RIGHT, TOP, What, ceil, round};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use vros_css::style::{Align, Float, VAlign};

/// One step along a block's text.
pub(crate) enum Piece<'a> {
    /// An inline box begins: the width of its left edge.
    Open(&'a Bx, f32),
    Close(&'a Bx, f32),
    /// Text that stays together. `brk`: the line may break before it.
    Text {
        bx: &'a Bx,
        text: String,
        w: f32,
        brk: bool,
    },
    /// A space that collapses. `wrap`: the line may break here.
    Space {
        bx: &'a Bx,
        w: f32,
        wrap: bool,
    },
    /// The line ends here.
    Newline,
    /// One thing in the line. `wrap`: the line may break around it.
    Atom(&'a Bx, bool),
}

/// Characters a line may break before and after without a space.
fn breaks_anywhere(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

impl<'a> Lay<'_> {
    /// The pieces of `kids`, in order. `cw` is what percentages of
    /// inline boxes' edges are measured against.
    pub(crate) fn pieces(
        &mut self,
        kids: &'a [Bx],
        cw: f32,
        out: &mut Vec<Piece<'a>>,
        spaced: &mut bool,
    ) {
        for b in kids {
            match &b.kind {
                Kind::Text(t) => self.text_pieces(b, t, out, spaced),
                Kind::Break => {
                    out.push(Piece::Newline);
                    *spaced = true;
                }
                Kind::Inline => {
                    let e = self.edges(&b.style, cw);
                    out.push(Piece::Open(b, e.m[LEFT] + e.b[LEFT] + e.p[LEFT]));
                    self.pieces(&b.children, cw, out, spaced);
                    out.push(Piece::Close(b, e.m[RIGHT] + e.b[RIGHT] + e.p[RIGHT]));
                }
                _ => {
                    out.push(Piece::Atom(b, b.style.white_space.wraps()));
                    *spaced = false;
                }
            }
        }
    }

    /// One word: cut where it may break without a space.
    fn word(&mut self, b: &'a Bx, word: &str, mut brk: bool, out: &mut Vec<Piece<'a>>) {
        let font = self.font(&b.style);
        let mut push = |lay: &mut Self, text: &str, brk: bool| {
            if text.is_empty() {
                return;
            }
            let w = lay.host.width(&font, text);
            out.push(Piece::Text {
                bx: b,
                text: String::from(text),
                w,
                brk,
            });
        };
        if !word
            .chars()
            .any(|c| breaks_anywhere(c) || c == '\u{200B}' || c == '\u{AD}')
        {
            return push(self, word, brk);
        }
        let mut part = String::new();
        for c in word.chars() {
            if c == '\u{AD}' {
                continue;
            }
            if c == '\u{200B}' {
                push(self, &part, brk);
                part.clear();
                brk = true;
            } else if breaks_anywhere(c) {
                push(self, &part, brk);
                part.clear();
                part.push(c);
                push(self, &part, true);
                part.clear();
                brk = true;
            } else {
                part.push(c);
            }
        }
        push(self, &part, brk);
    }

    fn text_pieces(&mut self, b: &'a Bx, t: &str, out: &mut Vec<Piece<'a>>, spaced: &mut bool) {
        let ws = b.style.white_space;
        let font = self.font(&b.style);
        if ws.collapses() {
            let space_w = self.host.width(&font, " ");
            let mut from = None;
            for (i, c) in t.char_indices() {
                if !matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c') {
                    from.get_or_insert(i);
                    continue;
                }
                if let Some(f) = from.take() {
                    self.word(b, &t[f..i], false, out);
                    *spaced = false;
                }
                if c == '\n' && ws.keeps_breaks() {
                    // A space before a kept line end is nothing.
                    if matches!(out.last(), Some(Piece::Space { .. })) {
                        out.pop();
                    }
                    out.push(Piece::Newline);
                    *spaced = true;
                } else if !*spaced {
                    out.push(Piece::Space {
                        bx: b,
                        w: space_w,
                        wrap: ws.wraps(),
                    });
                    *spaced = true;
                }
            }
            if let Some(f) = from {
                self.word(b, &t[f..], false, out);
                *spaced = false;
            }
            return;
        }
        // Kept as written. A line too long for the width still breaks
        // after its spaces, since nothing scrolls sideways yet.
        for (n, line) in t.split('\n').enumerate() {
            if n > 0 {
                out.push(Piece::Newline);
            }
            let mut text = String::new();
            let mut col = 0;
            for c in line.chars() {
                match c {
                    '\r' => {}
                    '\t' => {
                        let to = (col / 8 + 1) * 8;
                        while col < to {
                            text.push(' ');
                            col += 1;
                        }
                    }
                    c => {
                        text.push(c);
                        col += 1;
                    }
                }
            }
            let mut rest = text.as_str();
            let mut brk = false;
            while !rest.is_empty() {
                let spaces = rest.len() - rest.trim_start_matches(' ').len();
                if spaces > 0 {
                    let w = self.host.width(&font, &rest[..spaces]);
                    out.push(Piece::Text {
                        bx: b,
                        text: String::from(&rest[..spaces]),
                        w,
                        brk: false,
                    });
                    rest = &rest[spaces..];
                    brk = true;
                    continue;
                }
                let end = rest.find(' ').unwrap_or(rest.len());
                self.word(b, &rest[..end], brk, out);
                rest = &rest[end..];
            }
            *spaced = false;
        }
    }
}

/// One thing placed on a line. `x` is from the line's start.
struct Frag<'a> {
    x: f32,
    w: f32,
    what: FragWhat<'a>,
}

enum FragWhat<'a> {
    Text(&'a Bx, String),
    Space(&'a Bx),
    Open(&'a Bx),
    Close(&'a Bx),
    Atom {
        bx: &'a Bx,
        from: Mark,
        to: Mark,
        /// The height of its margin box and where its baseline is in
        /// it.
        h: f32,
        base: f32,
    },
}

/// A block's lines being made.
struct Lines<'a> {
    /// The block's content box.
    x: f32,
    w: f32,
    /// The top of the line being filled.
    y: f32,
    frags: Vec<Frag<'a>>,
    /// Where the next thing goes on the line.
    at: f32,
    /// Something other than spaces and edges is on the line.
    content: bool,
    /// The line being filled starts this far in.
    indent: f32,
    /// Inline boxes begun on earlier lines and not ended.
    open: Vec<&'a Bx>,
    align: Align,
    /// What every line holds at least: the block's own text height.
    strut: (f32, f32),
    cw: f32,
}

/// How far an inline box's text is raised.
fn raise(lay: &Lay<'_>, b: &Bx) -> f32 {
    let size = b.style.font_size * lay.scale;
    match b.style.vertical_align {
        VAlign::Super => 0.4 * size,
        VAlign::Sub => -0.2 * size,
        VAlign::Px(v) => v * lay.scale,
        _ => 0.0,
    }
}

impl<'a> Lay<'_> {
    /// Lays the inline content `kids` of block `b` out in the content
    /// box at (`x`, `y`), `w` wide; returns its height.
    pub(crate) fn inline(&mut self, b: &'a Bx, kids: &'a [Bx], x: f32, y: f32, w: f32) -> f32 {
        let mut pieces = Vec::new();
        let mut spaced = true;
        self.pieces(kids, w, &mut pieces, &mut spaced);
        let top = round(y);
        let mut l = Lines {
            x,
            w,
            y: top,
            frags: Vec::new(),
            at: 0.0,
            content: false,
            indent: self.len(&b.style.text_indent, w),
            open: Vec::new(),
            align: b.style.text_align,
            strut: self.strut(&b.style),
            cw: w,
        };
        // Pieces between two places a line may break go on a line
        // together.
        let mut from = 0;
        let mut may_break = false;
        for i in 0..pieces.len() {
            match &pieces[i] {
                Piece::Space { bx, w, wrap: true } => {
                    self.place(&mut l, &pieces[from..i], may_break);
                    from = i + 1;
                    may_break = true;
                    if l.content {
                        l.frags.push(Frag {
                            x: l.at,
                            w: *w,
                            what: FragWhat::Space(bx),
                        });
                        l.at += *w;
                    }
                }
                Piece::Text { brk: true, .. } => {
                    self.place(&mut l, &pieces[from..i], may_break);
                    from = i;
                    may_break = true;
                }
                Piece::Atom(bx, wrap) => {
                    self.place(&mut l, &pieces[from..i], may_break);
                    from = i + 1;
                    self.place_atom(&mut l, bx, may_break || *wrap);
                    may_break = *wrap;
                }
                Piece::Newline => {
                    self.place(&mut l, &pieces[from..i], may_break);
                    from = i + 1;
                    may_break = false;
                    self.end_line(&mut l, true);
                }
                _ => {}
            }
        }
        self.place(&mut l, &pieces[from..], may_break);
        self.end_line(&mut l, false);
        l.y - y
    }

    /// How much of the line's width is left.
    fn room(l: &Lines<'_>) -> f32 {
        l.w - l.indent - l.at
    }

    fn place(&mut self, l: &mut Lines<'a>, unit: &[Piece<'a>], may_break: bool) {
        if unit.is_empty() {
            return;
        }
        let width: f32 = unit
            .iter()
            .map(|p| match p {
                Piece::Open(_, w) | Piece::Close(_, w) => *w,
                Piece::Text { w, .. } | Piece::Space { w, .. } => *w,
                _ => 0.0,
            })
            .sum();
        if l.content && may_break && width > Self::room(l) + 0.01 {
            self.end_line(l, false);
        }
        for p in unit {
            match p {
                Piece::Open(bx, w) => {
                    l.frags.push(Frag {
                        x: l.at,
                        w: *w,
                        what: FragWhat::Open(bx),
                    });
                    l.at += *w;
                }
                Piece::Close(bx, w) => {
                    l.frags.push(Frag {
                        x: l.at,
                        w: *w,
                        what: FragWhat::Close(bx),
                    });
                    l.at += *w;
                }
                Piece::Space { bx, w, .. } => {
                    if l.content {
                        l.frags.push(Frag {
                            x: l.at,
                            w: *w,
                            what: FragWhat::Space(bx),
                        });
                        l.at += *w;
                    }
                }
                Piece::Text { bx, text, w, .. } => {
                    self.place_text(l, bx, text, *w);
                }
                _ => {}
            }
        }
    }

    /// Puts `text` on the line; text longer than a whole line is cut
    /// where the line ends.
    fn place_text(&mut self, l: &mut Lines<'a>, bx: &'a Bx, text: &str, w: f32) {
        let mut text = text;
        let mut w = w;
        let font = self.font(&bx.style);
        let wraps = bx.style.white_space.wraps() || !bx.style.white_space.collapses();
        while wraps && w > Self::room(l) + 0.01 && text.chars().count() > 1 {
            if l.content && w <= l.w + 0.01 {
                // It fits on a line of its own.
                self.end_line(l, false);
                continue;
            }
            let room = Self::room(l).max(0.0);
            let n = text.chars().count();
            // About as many letters as fit, then fewer until they do.
            let mut fit = ((room / (w / n as f32)) as usize).min(n - 1);
            let mut cut = 0;
            let mut cut_w = 0.0;
            while fit > 0 {
                cut = text.char_indices().nth(fit).map_or(text.len(), |(i, _)| i);
                cut_w = self.host.width(&font, &text[..cut]);
                if cut_w <= room + 0.01 {
                    break;
                }
                fit -= 1;
            }
            if fit == 0 {
                if l.content {
                    // Nothing more fits here: try a whole line.
                    self.end_line(l, false);
                    continue;
                }
                cut = text.char_indices().nth(1).map_or(text.len(), |(i, _)| i);
                cut_w = self.host.width(&font, &text[..cut]);
            }
            l.frags.push(Frag {
                x: l.at,
                w: cut_w,
                what: FragWhat::Text(bx, String::from(&text[..cut])),
            });
            l.at += cut_w;
            l.content = true;
            self.end_line(l, false);
            text = &text[cut..];
            w = self.host.width(&font, text);
        }
        l.frags.push(Frag {
            x: l.at,
            w,
            what: FragWhat::Text(bx, String::from(text)),
        });
        l.at += w;
        l.content = true;
    }

    fn place_atom(&mut self, l: &mut Lines<'a>, bx: &'a Bx, may_break: bool) {
        let from = self.mark();
        let (w, h, base) = self.atom(bx, l.cw);
        let to = self.mark();
        if l.content && may_break && w > Self::room(l) + 0.01 {
            self.end_line(l, false);
        }
        l.frags.push(Frag {
            x: l.at,
            w,
            what: FragWhat::Atom {
                bx,
                from,
                to,
                h,
                base,
            },
        });
        l.at += w;
        l.content = true;
    }

    /// Finishes the line being filled: how high it is, where its
    /// baseline is, and everything on it put out. `forced`: the line
    /// was ended by the page (`<br>`), so it counts even when empty.
    fn end_line(&mut self, l: &mut Lines<'a>, forced: bool) {
        // Spaces at the end are nothing.
        let mut frags = core::mem::take(&mut l.frags);
        let mut start = frags.len();
        while start > 0
            && !matches!(
                frags[start - 1].what,
                FragWhat::Text(..) | FragWhat::Atom { .. }
            )
        {
            start -= 1;
        }
        let mut cut = 0.0;
        for f in &mut frags[start..] {
            f.x -= cut;
            if matches!(f.what, FragWhat::Space(_)) {
                cut += f.w;
                f.w = 0.0;
            }
        }
        let used = l.at - cut;
        frags.retain(|f| !matches!(f.what, FragWhat::Space(_)) || f.w > 0.0);
        let edges_only = !l.content && frags.iter().all(|f| f.w == 0.0);
        if edges_only && !forced {
            // Nothing to see: no line. Names still point here.
            for f in &frags {
                match f.what {
                    FragWhat::Open(bx) => {
                        self.anchor(bx, l.y);
                        l.open.push(bx);
                    }
                    FragWhat::Close(_) => {
                        l.open.pop();
                    }
                    _ => {}
                }
            }
            l.at = 0.0;
            return;
        }
        // How far the line reaches above and below its baseline.
        let (mut above, mut below) = l.strut;
        let mut stack: Vec<&Bx> = l.open.clone();
        let lift = |lay: &Self, stack: &[&Bx]| -> f32 { stack.iter().map(|b| raise(lay, b)).sum() };
        // Atoms that line up with the line's top or bottom wait.
        let mut tall: f32 = 0.0;
        for f in &frags {
            match &f.what {
                FragWhat::Open(bx) => stack.push(bx),
                FragWhat::Close(_) => {
                    stack.pop();
                }
                FragWhat::Text(bx, _) => {
                    let (a, d) = self.strut(&bx.style);
                    let up = lift(self, &stack);
                    above = above.max(a + up);
                    below = below.max(d - up);
                }
                FragWhat::Space(_) => {}
                FragWhat::Atom { bx, h, base, .. } => {
                    let up = lift(self, &stack);
                    match atom_align(bx) {
                        VAlign::Top | VAlign::Bottom => tall = tall.max(*h),
                        VAlign::Middle => {
                            let mid = 0.25 * l.strut.0 + up;
                            above = above.max(h / 2.0 + mid);
                            below = below.max(h / 2.0 - mid);
                        }
                        VAlign::TextTop => below = below.max(h - l.strut.0),
                        VAlign::TextBottom => above = above.max(h - l.strut.1),
                        _ => {
                            let up = up + raise(self, bx);
                            above = above.max(base + up);
                            below = below.max(h - base - up);
                        }
                    }
                }
            }
        }
        // Whole pixels, so every baseline is on one.
        let height = round(above + below).max(ceil(tall - 0.01)).max(0.0);
        let above = round(above);
        let base = l.y + above;
        let mut free = l.w - l.indent - used;
        let mut used = used;
        // Boxes floated right stand at the line's right end, the
        // first one outermost; what follows them closes up.
        let right = |f: &Frag<'_>| matches!(f.what, FragWhat::Atom { bx, .. } if bx.style.float == Float::Right);
        if free > 0.0 && frags.iter().any(right) {
            let mut gone = 0.0;
            let mut end = l.w - l.indent;
            for f in &mut frags {
                if right(f) {
                    end -= f.w;
                    gone += f.w;
                    f.x = end;
                } else {
                    f.x -= gone;
                }
            }
            used -= gone;
            free = 0.0;
        }
        let dx = l.x
            + l.indent
            + match l.align {
                Align::Center | Align::CenterAll if free > 0.0 => free / 2.0,
                Align::Right if free > 0.0 => free,
                _ => 0.0,
            };
        // Inline boxes' backgrounds lie under the line's text.
        let under = self.mark();
        let mut over: Vec<crate::Item> = Vec::new();
        // The text being gathered: box, start, width, words, raise.
        let mut run: Option<(&Bx, f32, f32, String, f32)> = None;
        // Inline boxes on this line: box, where it starts, begun here.
        let mut boxes: Vec<(&Bx, f32, bool)> = l.open.iter().map(|b| (*b, 0.0, false)).collect();
        let mut stack: Vec<&Bx> = l.open.clone();
        let end_x = used;
        for f in frags {
            let same = |run: &Option<(&Bx, f32, f32, String, f32)>, bx: &Bx, up: f32| {
                run.as_ref().is_some_and(|r| {
                    Rc::ptr_eq(&r.0.style, &bx.style)
                        && r.0.link == bx.link
                        && r.4 == up
                        && r.0.show == bx.show
                })
            };
            match f.what {
                FragWhat::Text(bx, text) => {
                    let up = lift(self, &stack);
                    if same(&run, bx, up) {
                        let r = run.as_mut().unwrap();
                        r.3.push_str(&text);
                        r.2 = f.x + f.w - r.1;
                    } else {
                        self.text_item(run.take(), dx, base, &mut over);
                        run = Some((bx, f.x, f.w, text, up));
                    }
                }
                FragWhat::Space(bx) => {
                    let up = lift(self, &stack);
                    if same(&run, bx, up) {
                        let r = run.as_mut().unwrap();
                        r.3.push(' ');
                        r.2 = f.x + f.w - r.1;
                    } else {
                        self.text_item(run.take(), dx, base, &mut over);
                        run = Some((bx, f.x, f.w, String::from(" "), up));
                    }
                }
                FragWhat::Open(bx) => {
                    if f.w > 0.0 {
                        self.text_item(run.take(), dx, base, &mut over);
                    }
                    self.anchor(bx, l.y);
                    let e = self.edges(&bx.style, l.cw);
                    boxes.push((bx, f.x + e.m[LEFT], true));
                    stack.push(bx);
                }
                FragWhat::Close(bx) => {
                    if f.w > 0.0 {
                        self.text_item(run.take(), dx, base, &mut over);
                    }
                    stack.pop();
                    if let Some((open, start, begun)) = boxes.pop() {
                        let e = self.edges(&bx.style, l.cw);
                        let end = f.x + f.w - e.m[RIGHT];
                        let up = lift(self, &stack) + raise(self, open);
                        self.inline_frame(open, &e, dx + start, dx + end, base - up, begun, true);
                    }
                }
                FragWhat::Atom {
                    bx,
                    from,
                    to,
                    h,
                    base: b,
                } => {
                    self.text_item(run.take(), dx, base, &mut over);
                    let up = lift(self, &stack);
                    let top = match atom_align(bx) {
                        VAlign::Top => l.y,
                        VAlign::Bottom => l.y + height - h,
                        VAlign::Middle => base - 0.25 * l.strut.0 - up - h / 2.0,
                        VAlign::TextTop => base - l.strut.0,
                        VAlign::TextBottom => base + l.strut.1 - h,
                        _ => base - up - raise(self, bx) - b,
                    };
                    self.shift(from, to, round(dx + f.x), round(top));
                }
            }
        }
        self.text_item(run.take(), dx, base, &mut over);
        // Boxes that go on to the next line.
        for (i, (open, start, begun)) in boxes.iter().enumerate().rev() {
            let e = self.edges(&open.style, l.cw);
            let up: f32 = boxes[..=i].iter().map(|b| raise(self, b.0)).sum();
            self.inline_frame(open, &e, dx + start, dx + end_x, base - up, *begun, false);
        }
        let _ = under;
        self.items.append(&mut over);
        l.open = stack;
        self.last_base = Some(base);
        l.y += height;
        l.at = 0.0;
        l.content = false;
        l.indent = 0.0;
    }

    /// Puts gathered text out.
    fn text_item(
        &mut self,
        run: Option<(&Bx, f32, f32, String, f32)>,
        dx: f32,
        base: f32,
        over: &mut Vec<crate::Item>,
    ) {
        let Some((bx, x, w, text, up)) = run else {
            return;
        };
        if !bx.show {
            return;
        }
        let s = &*bx.style;
        let font = self.font(s);
        let (asc, desc) = self.host.metrics(&font);
        let base = round(base - up);
        over.push(crate::Item {
            x: dx + x,
            y: base - round(asc),
            w,
            h: round(asc + desc),
            what: What::Text {
                text,
                font,
                color: s.color,
                base,
                underline: s.underline,
                strike: s.strike,
            },
            link: bx.link,
            node: bx.node,
        });
    }

    /// The background and border of an inline box's part on one line,
    /// from `x0` to `x1` around the baseline `base`. `begun` and
    /// `ended`: the box starts and ends on this line.
    #[allow(clippy::too_many_arguments)]
    fn inline_frame(
        &mut self,
        bx: &Bx,
        e: &Edges,
        x0: f32,
        x1: f32,
        base: f32,
        begun: bool,
        ended: bool,
    ) {
        let s = &*bx.style;
        if !bx.show || (s.background.a == 0 && e.b.iter().all(|v| *v == 0.0)) || x1 <= x0 {
            return;
        }
        let font = self.font(s);
        let (asc, desc) = self.host.metrics(&font);
        let top = round(base - asc - e.p[TOP] - e.b[TOP]);
        let bottom = round(base + desc + e.p[BOTTOM] + e.b[BOTTOM]);
        let mut e = *e;
        if !begun {
            e.b[LEFT] = 0.0;
        }
        if !ended {
            e.b[RIGHT] = 0.0;
        }
        self.frame(bx, &e, x0, top, x1 - x0, bottom - top);
    }
}

/// How an atom stands on its line.
fn atom_align(bx: &Bx) -> VAlign {
    if bx.top {
        VAlign::Top
    } else {
        bx.style.vertical_align
    }
}
