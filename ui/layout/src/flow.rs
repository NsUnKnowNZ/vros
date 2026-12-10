//! Blocks: boxes under one another, each as wide as its place allows
//! and as high as what it holds, with margins that join where they
//! meet.

use crate::boxes::{Bx, Kind, Marker};
use crate::{BOTTOM, Edges, LEFT, Lay, Nat, RIGHT, TOP, What, round};
use vros_css::style::{Align, Position, Style};

/// Two margins that meet come to the larger one (a negative one pulls
/// back).
pub(crate) fn join(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a < 0.0 && b < 0.0 {
        a.min(b)
    } else {
        a + b
    }
}

fn no_edge(s: &Style, side: usize) -> bool {
    let p = &s.padding[side];
    s.border[side].px() == 0.0 && p.px == 0.0 && p.pct == 0.0
}

/// Whether the top margin of the first block inside `b` joins the top
/// margin of `b` itself.
fn joins_top(b: &Bx) -> bool {
    b.kind == Kind::Block
        && !b.own_flow
        && no_edge(&b.style, TOP)
        && b.children.first().is_some_and(|c| !c.inline_level)
}

fn joins_bottom(b: &Bx) -> bool {
    b.kind == Kind::Block
        && !b.own_flow
        && no_edge(&b.style, BOTTOM)
        && b.style.height.is_none()
        && b.style.min_height.px == 0.0
        && b.children.last().is_some_and(|c| !c.inline_level)
}

/// A block with nothing in it and nothing around it: its margins
/// join each other.
fn empty(b: &Bx) -> bool {
    b.kind == Kind::Block
        && !b.own_flow
        && b.children.is_empty()
        && no_edge(&b.style, TOP)
        && no_edge(&b.style, BOTTOM)
        && b.style.height.is_none()
        && b.style.min_height.px == 0.0
}

impl<'a> Lay<'_> {
    /// The margin above `b`, with those of the first blocks inside
    /// that join it.
    pub(crate) fn top_margin(&self, b: &Bx) -> f32 {
        let own = b.style.margin[TOP]
            .as_ref()
            .map_or(0.0, |l| self.len(l, 0.0));
        if joins_top(b) {
            join(own, self.top_margin(&b.children[0]))
        } else {
            own
        }
    }

    /// Lays out what is inside `b`, whose content box is at (`x`,
    /// `y`) and `w` wide. Returns the height, and the margin left
    /// over below the last block when it joins the margin of `b`
    /// (`bottom`).
    pub(crate) fn children(
        &mut self,
        b: &'a Bx,
        x: f32,
        y: f32,
        w: f32,
        top: bool,
        bottom: bool,
    ) -> (f32, f32) {
        if b.children.is_empty() {
            return (0.0, 0.0);
        }
        if b.children.iter().all(|c| c.inline_level) {
            return (self.inline(b, &b.children, x, y, w), 0.0);
        }
        let mut at = y;
        let mut waiting: f32 = 0.0;
        let mut first = true;
        for c in &b.children {
            if c.inline_level {
                continue;
            }
            let above = self.top_margin(c);
            // The first block's margin is already above `b`.
            let gap = if first && top {
                0.0
            } else {
                join(waiting, above)
            };
            first = false;
            self.centre = b.style.text_align == Align::CenterAll;
            let (h, below) = self.block(c, x, at + gap, w, None);
            if h == 0.0 && empty(c) {
                waiting = join(gap, below);
                continue;
            }
            at += gap + h;
            waiting = below;
        }
        if bottom {
            (at - y, waiting)
        } else {
            (at + waiting - y, 0.0)
        }
    }

    /// Lays out the block-level box `b` with the top of its border
    /// box at `y`, in a containing block at `x` that is `cw` wide.
    /// `content`: its content width, when the caller chose it (a box
    /// sized by what it holds). Returns the height of the border box
    /// and the margin below it.
    pub(crate) fn block(
        &mut self,
        b: &'a Bx,
        x: f32,
        y: f32,
        cw: f32,
        content: Option<f32>,
    ) -> (f32, f32) {
        let s = &*b.style;
        let e = self.edges(s, cw);
        let centre = core::mem::take(&mut self.centre);
        match b.kind {
            Kind::Table => {
                self.centre = centre;
                let (_, h) = self.table(b, x, y, cw);
                return (h, e.m[BOTTOM]);
            }
            Kind::Image(_) | Kind::Control(_) => {
                let from = self.mark();
                let (w, h, _) = self.atom(b, cw);
                let to = self.mark();
                let free = cw - w;
                let dx = match (s.margin[LEFT].is_none(), s.margin[RIGHT].is_none()) {
                    (true, true) if free > 0.0 => free / 2.0,
                    (true, false) if free > 0.0 => free,
                    (false, false) if free > 0.0 && centre => free / 2.0,
                    _ => 0.0,
                };
                self.shift(from, to, round(x + dx), round(y - e.m[TOP]));
                self.anchor(b, y);
                return (h - e.m[TOP] - e.m[BOTTOM], e.m[BOTTOM]);
            }
            _ => {}
        }
        let frame = e.frame_w();
        let mut chosen = false;
        let mut w = match content {
            Some(w) => w,
            None => match &s.width {
                Some(l) => {
                    chosen = true;
                    let v = self.len(l, cw);
                    if s.border_box { v - frame } else { v }
                }
                None => cw - e.all_w(),
            },
        };
        if content.is_none() {
            if let Some(l) = &s.max_width {
                let v = self.len(l, cw) - if s.border_box { frame } else { 0.0 };
                if w > v {
                    w = v;
                    chosen = true;
                }
            }
            let v = self.len(&s.min_width, cw) - if s.border_box { frame } else { 0.0 };
            if w < v {
                w = v;
            }
        }
        let w = w.max(0.0);
        let outer = w + frame;
        let mut bx = x + e.m[LEFT];
        if chosen {
            let free = cw - outer - e.m[LEFT] - e.m[RIGHT];
            if free > 0.0 {
                match (s.margin[LEFT].is_none(), s.margin[RIGHT].is_none()) {
                    (true, true) => bx += free / 2.0,
                    (true, false) => bx += free,
                    (false, false) if centre => bx += free / 2.0,
                    _ => {}
                }
            }
        }
        self.anchor(b, y);
        let from = self.mark();
        let deco = self.frame(b, &e, bx, y, outer, 0.0);
        let cx = bx + e.b[LEFT] + e.p[LEFT];
        let cy = y + e.b[TOP] + e.p[TOP];
        let inside = self.mark();
        let own = content.is_some();
        let bottom = !own && joins_bottom(b);
        let (inner, left_over) = self.children(b, cx, cy, w, !own && joins_top(b), bottom);
        let mut h = inner;
        let edge = if s.border_box { e.frame_h() } else { 0.0 };
        if let Some(v) = self.fixed(&s.height) {
            h = h.max(v - edge);
        }
        let least = self.len(&s.min_height, 0.0) - edge;
        if !s.min_height.relative() && h < least {
            h = least;
        }
        let total = h + e.frame_h();
        self.set_height(&deco, total);
        if let Some(m) = &b.marker
            && b.show
        {
            self.marker(b, m, inside, cx, cy);
        }
        if s.position == Position::Relative {
            let dx = match (&s.inset[LEFT], &s.inset[RIGHT]) {
                (Some(l), _) => self.len(l, cw),
                (None, Some(r)) => -self.len(r, cw),
                _ => 0.0,
            };
            let dy = match (&s.inset[TOP], &s.inset[BOTTOM]) {
                (Some(t), _) if !t.relative() => self.len(t, 0.0),
                (None, Some(b)) if !b.relative() => -self.len(b, 0.0),
                _ => 0.0,
            };
            let to = self.mark();
            self.shift(from, to, dx, dy);
        }
        let below = if bottom {
            join(e.m[BOTTOM], left_over)
        } else {
            e.m[BOTTOM]
        };
        (total, below)
    }

    /// The mark of list item `b`, left of its first line.
    fn marker(&mut self, b: &Bx, m: &Marker, inside: crate::Mark, cx: f32, cy: f32) {
        let s = &*b.style;
        let font = self.font(s);
        let (asc, _) = self.host.metrics(&font);
        let first = self.items[inside.items..]
            .iter()
            .find_map(|it| match it.what {
                What::Text { base, .. } => Some(base),
                _ => None,
            });
        let base = first.unwrap_or_else(|| round(cy) + round(self.strut(s).0));
        match m {
            Marker::Bullet(kind) => {
                let side = round(font.size * 0.32).max(3.0);
                let x = cx - round(font.size * 0.55) - side;
                let y = base - round(asc * 0.36) - side / 2.0;
                let what = What::Bullet {
                    kind: *kind,
                    color: s.color,
                };
                self.push(b, round(x), round(y), side, side, what);
            }
            Marker::Text(t) => {
                let w = self.host.width(&font, t);
                let (asc, desc) = self.host.metrics(&font);
                let x = cx - round(font.size * 0.4) - w;
                let what = What::Text {
                    text: t.clone(),
                    font,
                    color: s.color,
                    base,
                    underline: false,
                    strike: false,
                };
                let i = self.push(b, x, base - round(asc), w, round(asc + desc), what);
                // The mark is not part of a link the item is in.
                self.items[i].link = None;
            }
        }
    }

    /// The size picture `i` is shown at (its content box), in a place
    /// `room` wide if that is known.
    pub(crate) fn image_size(&mut self, i: usize, s: &Style, room: Option<f32>) -> (f32, f32) {
        let nat = match self.host.image(i) {
            Nat::Size(w, h) if w > 0 && h > 0 => {
                Some((w as f32 * self.scale, h as f32 * self.scale))
            }
            _ => None,
        };
        let rel = |l: &vros_css::value::Len, lay: &Self| -> Option<f32> {
            if l.relative() {
                room.map(|r| lay.len(l, r))
            } else {
                Some(lay.len(l, 0.0))
            }
        };
        let sw = s.width.as_ref().and_then(|l| rel(l, self));
        let sh = self.fixed(&s.height);
        let (mut w, mut h) = match (sw, sh, nat) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some((nw, nh))) => (w, w * nh / nw),
            (None, Some(h), Some((nw, nh))) => (h * nw / nh, h),
            (None, None, Some(n)) => n,
            // Its shape is not known yet: a guess, so the text
            // around it moves less when it comes.
            (Some(w), None, None) => (w, w * 0.5625),
            (None, Some(h), None) => (h, h),
            (None, None, None) => (0.0, 0.0),
        };
        let mut most = s.max_width.as_ref().and_then(|l| rel(l, self));
        // Nothing scrolls sideways: a picture is never wider than
        // its place.
        if let Some(r) = room {
            most = Some(most.map_or(r, |m| m.min(r)));
        }
        if let Some(m) = most
            && w > m
            && w > 0.0
        {
            h *= m.max(1.0) / w;
            w = m.max(1.0);
        }
        let least = self.len(&s.min_width, room.unwrap_or(0.0));
        if w < least && w > 0.0 && room.is_none_or(|r| least <= r) {
            h *= least / w;
            w = least;
        }
        (round(w), round(h))
    }

    /// The size control `i` is drawn at.
    pub(crate) fn control_size(&mut self, i: usize, s: &Style, room: Option<f32>) -> (f32, f32) {
        let font = self.font(s);
        let (mut w, h) = self.host.control(i, &font);
        let chosen = match &s.width {
            Some(l) if l.relative() => room.map(|r| self.len(l, r)),
            Some(l) => Some(self.len(l, 0.0)),
            None => None,
        };
        let boxed = self.doc.controls.get(i).is_some_and(|c| {
            !matches!(
                c.kind,
                vros_html::ControlKind::Checkbox | vros_html::ControlKind::Radio
            )
        });
        if let Some(v) = chosen
            && boxed
            && v >= h
        {
            w = v;
        }
        if let Some(r) = room
            && w > r
            && boxed
        {
            w = r.max(h);
        }
        (round(w), round(h))
    }

    /// Lays out a box that stands in a line as one thing, with the
    /// top left of its margin box at (0, 0). Returns the width and
    /// height of the margin box and where its baseline is from the
    /// top.
    pub(crate) fn atom(&mut self, b: &'a Bx, cw: f32) -> (f32, f32, f32) {
        let s = &*b.style;
        let e: Edges = self.edges(s, cw);
        let room = (cw - e.all_w()).max(0.0);
        match b.kind {
            Kind::Image(i) => {
                let (w, h) = self.image_size(i, s, Some(room));
                let (x, y) = (e.m[LEFT], e.m[TOP]);
                self.frame(b, &e, x, y, w + e.frame_w(), h + e.frame_h());
                if b.show && w > 0.0 && h > 0.0 {
                    self.push(
                        b,
                        x + e.b[LEFT] + e.p[LEFT],
                        y + e.b[TOP] + e.p[TOP],
                        w,
                        h,
                        What::Image(i),
                    );
                }
                let total = h + e.all_h();
                (w + e.all_w(), total, total - e.m[BOTTOM])
            }
            Kind::Control(i) => {
                // A control draws its own frame.
                let (w, h) = self.control_size(i, s, Some((cw - e.m[LEFT] - e.m[RIGHT]).max(0.0)));
                if b.show {
                    self.push(b, e.m[LEFT], e.m[TOP], w, h, What::Control(i));
                }
                let font = self.font(s);
                let (asc, desc) = self.host.metrics(&font);
                let base = e.m[TOP] + round((h + asc - desc) / 2.0);
                (w + e.m[LEFT] + e.m[RIGHT], h + e.m[TOP] + e.m[BOTTOM], base)
            }
            Kind::Table => {
                let (w, h) = self.table(b, 0.0, e.m[TOP], cw);
                let total = h + e.m[TOP] + e.m[BOTTOM];
                (w + e.m[LEFT] + e.m[RIGHT], total, total)
            }
            _ => {
                let frame = e.frame_w();
                let w = match &s.width {
                    Some(l) if !l.relative() || cw > 0.0 => {
                        let v = self.len(l, cw);
                        if s.border_box { v - frame } else { v }
                    }
                    _ => {
                        let (least, most) = self.inner_sizes(b);
                        most.min(room.max(least))
                    }
                };
                let mut w = w;
                if let Some(l) = &s.max_width {
                    w = w.min(self.len(l, cw) - if s.border_box { frame } else { 0.0 });
                }
                w = w.max(self.len(&s.min_width, cw) - if s.border_box { frame } else { 0.0 });
                let w = crate::ceil(w.max(0.0));
                self.last_base = None;
                let (h, _) = self.block(b, 0.0, e.m[TOP], cw, Some(w));
                let total = h + e.m[TOP] + e.m[BOTTOM];
                let base = self.last_base.unwrap_or(total - e.m[BOTTOM]);
                (w + e.all_w(), total, base)
            }
        }
    }
}
