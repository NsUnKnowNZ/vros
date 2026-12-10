//! Tables: columns as wide as their cells need, shared out over the
//! width there is; rows as high as their tallest cell.

use crate::boxes::{Bx, Kind};
use crate::{BOTTOM, Deco, LEFT, Lay, Mark, RIGHT, TOP, What, ceil, round};
use alloc::vec::Vec;
use vros_css::style::VAlign;

struct Cell<'a> {
    bx: &'a Bx,
    row: usize,
    col: usize,
    /// Columns and rows it covers.
    cols: usize,
    rows: usize,
}

/// A table's rows and cells, each cell at its place.
struct Grid<'a> {
    rows: Vec<&'a Bx>,
    cells: Vec<Cell<'a>>,
    columns: usize,
    captions: Vec<&'a Bx>,
}

fn grid(b: &Bx) -> Grid<'_> {
    let mut g = Grid {
        rows: Vec::new(),
        cells: Vec::new(),
        columns: 0,
        captions: Vec::new(),
    };
    // Header rows first, footer rows last.
    for group in 0..3u8 {
        for c in &b.children {
            match c.kind {
                Kind::Caption if group == 0 => g.captions.push(c),
                Kind::Row if group == 1 => g.rows.push(c),
                Kind::RowGroup if c.group == group => {
                    g.rows
                        .extend(c.children.iter().filter(|r| r.kind == Kind::Row));
                }
                _ => {}
            }
        }
    }
    // Which places are taken by cells that reach down from above:
    // per column, the row they reach to.
    let mut taken: Vec<usize> = Vec::new();
    for (r, row) in g.rows.iter().enumerate() {
        let mut col = 0;
        for cell in row.children.iter().filter(|c| c.kind == Kind::Cell) {
            while taken.get(col).is_some_and(|&until| until > r) {
                col += 1;
            }
            let (cols, rows) = cell.span;
            let rows = rows.min(g.rows.len() - r);
            if taken.len() < col + cols {
                taken.resize(col + cols, 0);
            }
            for t in &mut taken[col..col + cols] {
                *t = r + rows;
            }
            g.cells.push(Cell {
                bx: cell,
                row: r,
                col,
                cols,
                rows,
            });
            col += cols;
            g.columns = g.columns.max(col);
        }
    }
    g
}

/// What is known of the columns: least and greatest widths, and the
/// share of the table a column asks for.
struct Columns {
    least: Vec<f32>,
    most: Vec<f32>,
    share: Vec<Option<f32>>,
    /// The page gave the column a width: it does not grow when there
    /// is room left over.
    fixed: Vec<bool>,
}

/// Shares `target` out over columns between their least and greatest
/// widths.
fn share_out(c: &Columns, target: f32) -> Vec<f32> {
    let n = c.least.len();
    let mut w = alloc::vec![0.0; n];
    let mut rest = target;
    let (mut lo, mut hi) = (0.0, 0.0);
    let mut free = 0;
    for i in 0..n {
        match c.share[i] {
            Some(p) => {
                w[i] = (target * p / 100.0).max(c.least[i]);
                rest -= w[i];
            }
            None => {
                lo += c.least[i];
                hi += c.most[i];
                free += 1;
            }
        }
    }
    if free == 0 {
        // Only shares: they fill the table.
        let sum: f32 = w.iter().sum();
        if sum > 0.0 && sum < target {
            for v in &mut w {
                *v *= target / sum;
            }
        }
        return w;
    }
    let rest = rest.max(lo);
    // Room left over goes to the columns that may grow, if any.
    let grows = |i: usize| c.share[i].is_none() && !c.fixed[i];
    let growing = (0..n).filter(|&i| grows(i)).count();
    let grow_hi: f32 = (0..n).filter(|&i| grows(i)).map(|i| c.most[i]).sum();
    for i in 0..n {
        if c.share[i].is_some() {
            continue;
        }
        w[i] = if rest >= hi {
            let extra = rest - hi;
            if growing > 0 {
                if !grows(i) {
                    c.most[i]
                } else if grow_hi > 0.0 {
                    c.most[i] + extra * c.most[i] / grow_hi
                } else {
                    extra / growing as f32
                }
            } else if hi > 0.0 {
                c.most[i] + extra * c.most[i] / hi
            } else {
                extra / free as f32
            }
        } else if hi > lo {
            c.least[i] + (c.most[i] - c.least[i]) * (rest - lo) / (hi - lo)
        } else {
            c.least[i]
        };
    }
    w
}

impl<'a> Lay<'_> {
    fn columns(&mut self, g: &Grid<'a>) -> Columns {
        let n = g.columns;
        let mut c = Columns {
            least: alloc::vec![0.0; n],
            most: alloc::vec![0.0; n],
            share: alloc::vec![None; n],
            fixed: alloc::vec![false; n],
        };
        for cell in g.cells.iter().filter(|c| c.cols == 1) {
            let (lo, hi) = self.sizes(cell.bx);
            let i = cell.col;
            c.least[i] = c.least[i].max(lo);
            c.most[i] = c.most[i].max(hi);
            match &cell.bx.style.width {
                Some(l) if l.relative() && l.pct > 0.0 => {
                    c.share[i] = Some(c.share[i].unwrap_or(0.0).max(l.pct));
                }
                Some(l) if !l.relative() => c.fixed[i] = true,
                _ => {}
            }
        }
        // A cell over several columns widens them when they are too
        // narrow for it.
        for cell in g.cells.iter().filter(|c| c.cols > 1) {
            let (lo, hi) = self.sizes(cell.bx);
            let span = cell.col..(cell.col + cell.cols).min(n);
            let k = span.len() as f32;
            let have: f32 = c.least[span.clone()].iter().sum();
            if lo > have {
                for v in &mut c.least[span.clone()] {
                    *v += (lo - have) / k;
                }
            }
            let have: f32 = c.most[span.clone()].iter().sum();
            if hi > have {
                for v in &mut c.most[span.clone()] {
                    *v += (hi - have) / k;
                }
            }
        }
        for i in 0..n {
            c.most[i] = c.most[i].max(c.least[i]);
        }
        // Shares of more than the whole are cut back.
        let asked: f32 = c.share.iter().flatten().sum();
        if asked > 100.0 {
            for s in c.share.iter_mut().flatten() {
                *s *= 100.0 / asked;
            }
        }
        c
    }

    fn spacing(&self, b: &Bx) -> f32 {
        if b.style.border_collapse {
            0.0
        } else {
            round(b.style.border_spacing * self.scale)
        }
    }

    /// The least and greatest width of the content of table `b`.
    pub(crate) fn table_sizes(&mut self, b: &'a Bx) -> (f32, f32) {
        let g = grid(b);
        let c = self.columns(&g);
        let gaps = if g.columns == 0 {
            0.0
        } else {
            self.spacing(b) * (g.columns + 1) as f32
        };
        let mut lo: f32 = c.least.iter().sum::<f32>() + gaps;
        let mut hi: f32 = c.most.iter().sum::<f32>() + gaps;
        for cap in &g.captions {
            let (l, _) = self.sizes(cap);
            lo = lo.max(l);
            hi = hi.max(l);
        }
        (lo, hi)
    }

    /// Lays out table `b` with the top of its border box at `y`, in a
    /// containing block at `x` that is `cw` wide. Returns the width
    /// and height of its border box (with its captions).
    pub(crate) fn table(&mut self, b: &'a Bx, x: f32, y: f32, cw: f32) -> (f32, f32) {
        let s = &*b.style;
        let e = self.edges(s, cw);
        let centre = core::mem::take(&mut self.centre);
        let g = grid(b);
        let n = g.columns;
        let sp = self.spacing(b);
        let c = self.columns(&g);
        let gaps = if n == 0 { 0.0 } else { sp * (n + 1) as f32 };
        let frame = e.frame_w();
        let lo: f32 = c.least.iter().sum();
        let hi: f32 = c.most.iter().sum();
        let room = (cw - e.all_w() - gaps).max(0.0);
        let chosen = match &s.width {
            Some(l) if !l.relative() || cw > 0.0 => {
                let v = self.len(l, cw);
                Some(if s.border_box { v - frame } else { v } - gaps)
            }
            _ => None,
        };
        let target = match chosen {
            Some(v) => v.max(lo),
            None => hi.min(room).max(lo),
        };
        let widths: Vec<f32> = share_out(&c, target).into_iter().map(round).collect();
        let inner: f32 = widths.iter().sum::<f32>() + gaps;
        let mut inner = inner;
        if n == 0 {
            inner = chosen.unwrap_or(0.0).max(0.0);
        }
        let outer = inner + frame;
        let free = cw - outer - e.m[LEFT] - e.m[RIGHT];
        let mut tx = x + e.m[LEFT];
        if free > 0.0 {
            match (s.margin[LEFT].is_none(), s.margin[RIGHT].is_none()) {
                (true, true) => tx += free / 2.0,
                (true, false) => tx += free,
                (false, false) if centre => tx += free / 2.0,
                _ => {}
            }
        }
        let tx = round(tx);
        // Captions stand above the table, as wide as it is.
        let mut top = y;
        for cap in &g.captions {
            let above = self.top_margin(cap);
            let (h, below) = self.block(cap, tx, top + above, outer, None);
            top += above + h + below;
        }
        let top = round(top);
        self.anchor(b, top);
        let deco = self.frame(b, &e, tx, top, outer, 0.0);
        // Where each column starts, from the table's border box.
        let mut xs = Vec::with_capacity(n);
        let mut at = e.b[LEFT] + e.p[LEFT] + sp;
        for w in &widths {
            xs.push(at);
            at += w + sp;
        }
        // Rows' backgrounds lie under their cells: put out first,
        // placed when the rows' heights are known.
        let mut row_bg: Vec<Option<usize>> = Vec::with_capacity(g.rows.len());
        for row in &g.rows {
            row_bg.push((row.show && row.style.background.a > 0).then(|| {
                let what = What::Fill {
                    color: row.style.background,
                    radius: 0.0,
                };
                self.push(row, 0.0, 0.0, 0.0, 0.0, what)
            }));
        }
        // Every cell laid out at (0, 0) to learn its height.
        struct Laid {
            from: Mark,
            inside: Mark,
            to: Mark,
            h: f32,
            deco: Deco,
        }
        let mut laid: Vec<Laid> = Vec::with_capacity(g.cells.len());
        let mut heights = alloc::vec![0.0f32; g.rows.len()];
        for cell in &g.cells {
            let end = (cell.col + cell.cols).min(n);
            let w: f32 =
                widths[cell.col..end].iter().sum::<f32>() + sp * (end - cell.col - 1) as f32;
            let cs = &*cell.bx.style;
            let ce = self.edges(cs, w);
            let from = self.mark();
            self.anchor(cell.bx, 0.0);
            let deco = self.frame(cell.bx, &ce, 0.0, 0.0, w, 0.0);
            let inside = self.mark();
            let content_w = (w - ce.frame_w()).max(0.0);
            let (ih, _) = self.children(
                cell.bx,
                ce.b[LEFT] + ce.p[LEFT],
                ce.b[TOP] + ce.p[TOP],
                content_w,
                false,
                false,
            );
            let mut h = ih + ce.frame_h();
            if let Some(v) = self.fixed(&cs.height) {
                h = h.max(v);
            }
            let h = ceil(h);
            let to = self.mark();
            if cell.rows == 1 {
                heights[cell.row] = heights[cell.row].max(h);
            }
            laid.push(Laid {
                from,
                inside,
                to,
                h,
                deco,
            });
        }
        for (r, row) in g.rows.iter().enumerate() {
            if let Some(v) = self.fixed(&row.style.height) {
                heights[r] = heights[r].max(ceil(v));
            }
        }
        // A cell over several rows makes the last of them taller
        // when they are too low for it.
        for (cell, l) in g.cells.iter().zip(&laid) {
            if cell.rows > 1 {
                let span = cell.row..cell.row + cell.rows;
                let have: f32 =
                    heights[span.clone()].iter().sum::<f32>() + sp * (cell.rows - 1) as f32;
                if l.h > have {
                    heights[span.end - 1] += l.h - have;
                }
            }
        }
        let mut ys = Vec::with_capacity(g.rows.len());
        let mut at = e.b[TOP] + e.p[TOP] + sp;
        for h in &heights {
            ys.push(at);
            at += h + sp;
        }
        let total = if g.rows.is_empty() {
            e.frame_h()
        } else {
            at + e.p[BOTTOM] + e.b[BOTTOM]
        };
        for (cell, l) in g.cells.iter().zip(&laid) {
            let span = cell.row..cell.row + cell.rows;
            let h: f32 = heights[span].iter().sum::<f32>() + sp * (cell.rows - 1) as f32;
            self.set_height(&l.deco, h);
            if s.border_collapse {
                // Borders that meet are drawn once.
                if cell.col > 0 {
                    self.drop_side(&l.deco, LEFT);
                }
                if cell.row > 0 {
                    self.drop_side(&l.deco, TOP);
                }
            }
            let down = match cell.bx.style.vertical_align {
                VAlign::Top | VAlign::Baseline | VAlign::TextTop => 0.0,
                VAlign::Bottom | VAlign::TextBottom => h - l.h,
                _ => round((h - l.h) / 2.0),
            };
            self.shift(l.inside, l.to, 0.0, down);
            self.shift(
                l.from,
                l.to,
                tx + xs[cell.col.min(n - 1)],
                top + ys[cell.row],
            );
        }
        for (r, bg) in row_bg.iter().enumerate() {
            if let Some(i) = bg {
                let it = &mut self.items[*i];
                it.x = tx + e.b[LEFT] + e.p[LEFT] + sp;
                it.y = top + ys[r];
                it.w = inner - 2.0 * sp;
                it.h = heights[r];
            }
        }
        self.set_height(&deco, total);
        (outer, top + total - y)
    }
}
