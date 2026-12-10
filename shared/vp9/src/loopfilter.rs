//! The loop filter: smoothing across block edges once a frame's blocks
//! are all decoded (specification section 8.8). Later frames predict from
//! the filtered picture, so every step here is part of the format.

use crate::consts::*;
use crate::frame::{Frame, Mi, Plane};
use crate::header::{LoopFilter, Segmentation};
use crate::tables::SS_SIZE_LOOKUP;

/// `get_uv_tx_size` (section 6.4.22) for a block of size `size` with luma
/// transform size `tx_size`.
#[inline]
pub fn uv_tx_size(size: usize, tx_size: usize) -> usize {
    if size < BLOCK_8X8 {
        return TX_4X4;
    }
    let uv = usize::from(SS_SIZE_LOOKUP[size][1][1]);
    tx_size.min(MAX_TXSIZE[uv])
}

/// Section 8.8.1: the filter level of each segment, reference frame and
/// kind of mode.
fn levels(lf: &LoopFilter, seg: &Segmentation) -> [[[u8; 2]; 4]; 8] {
    let mut out = [[[0u8; 2]; 4]; 8];
    let shift = lf.level >> 5;
    for (segment, out) in out.iter_mut().enumerate() {
        let mut lvl = i32::from(lf.level);
        if seg.active(segment, SEG_LVL_ALT_L) {
            let data = i32::from(seg.feature_data[segment][SEG_LVL_ALT_L]);
            lvl = if seg.abs_or_delta_update {
                data
            } else {
                lvl + data
            };
            lvl = lvl.clamp(0, MAX_LOOP_FILTER);
        }
        if !lf.delta_enabled {
            *out = [[lvl as u8; 2]; 4];
            continue;
        }
        let intra = lvl + (i32::from(lf.ref_deltas[0]) << shift);
        out[0][0] = intra.clamp(0, MAX_LOOP_FILTER) as u8;
        out[0][1] = out[0][0];
        for r in 1..4 {
            for mode in 0..2 {
                let inter = lvl
                    + (i32::from(lf.ref_deltas[r]) << shift)
                    + (i32::from(lf.mode_deltas[mode]) << shift);
                out[r][mode] = inter.clamp(0, MAX_LOOP_FILTER) as u8;
            }
        }
    }
    out
}

/// What the filter needs to know about the frame.
struct Filter<'a> {
    mi: &'a [Mi],
    mi_rows: usize,
    mi_cols: usize,
    levels: [[[u8; 2]; 4]; 8],
    sharpness: i32,
}

/// Filters the whole frame.
pub fn filter_frame(
    frame: &mut Frame,
    mi: &[Mi],
    mi_rows: usize,
    mi_cols: usize,
    lf: &LoopFilter,
    seg: &Segmentation,
) {
    let f = Filter {
        mi,
        mi_rows,
        mi_cols,
        levels: levels(lf, seg),
        sharpness: i32::from(lf.sharpness),
    };
    for row in (0..mi_rows).step_by(8) {
        for col in (0..mi_cols).step_by(8) {
            for plane in 0..3 {
                for pass in 0..2 {
                    f.superblock(&mut frame.planes[plane], plane, pass, row, col);
                }
            }
        }
    }
}

impl Filter<'_> {
    /// Section 8.8.2: the edges of one direction (`pass` 0: vertical
    /// edges, 1: horizontal) in one plane of the superblock at 8x8 block
    /// (`row`, `col`).
    fn superblock(&self, out: &mut Plane, plane: usize, pass: usize, row: usize, col: usize) {
        // Both chroma directions are halved (4:2:0).
        let sub = usize::from(plane > 0);
        let edges = 16 >> sub;
        // Along an edge the work goes one 8x8 luma block at a time: that
        // is as far as anything the rules look at stays the same.
        let run = 8 >> sub;
        let stride = out.stride;
        for edge in 0..edges {
            for k in 0..8 {
                // The place in luma samples.
                let (x, y) = if pass == 0 {
                    (col * 8 + edge * (4 << sub), row * 8 + k * 8)
                } else {
                    (col * 8 + k * 8, row * 8 + edge * (4 << sub))
                };
                // Step 13: both sides must be in the picture.
                if x >= 8 * self.mi_cols || y >= 8 * self.mi_rows {
                    continue;
                }
                if (pass == 0 && x == 0) || (pass == 1 && y == 0) {
                    continue;
                }
                let loop_col = ((x >> 3) >> sub) << sub;
                let loop_row = ((y >> 3) >> sub) << sub;
                let m = &self.mi[loop_row * self.mi_cols + loop_col];
                let mi_size = usize::from(m.size);
                let tx_size = usize::from(m.tx_size);
                let tx_sz = if plane > 0 {
                    uv_tx_size(mi_size, tx_size)
                } else {
                    tx_size
                };
                let sb_size = if sub == 0 {
                    mi_size
                } else {
                    mi_size.max(BLOCK_16X16)
                };
                let is_intra = m.ref_frame[0] <= INTRA_FRAME;
                let is_block_edge = if pass == 0 {
                    x % (8 * NUM_8X8_WIDE[sb_size]) == 0
                } else {
                    y % (8 * NUM_8X8_HIGH[sb_size]) == 0
                };
                let is_tx_edge = if pass == 1
                    && sub == 1
                    && self.mi_cols & 1 == 1
                    && edge & 1 == 1
                    && x + 8 >= self.mi_cols * 8
                {
                    false
                } else {
                    edge % (1 << tx_sz) == 0
                };
                let is_32_edge = edge % 8 == 0;
                let apply = is_block_edge || (is_tx_edge && (is_intra || !m.skip));
                if !apply {
                    continue;
                }
                // Section 8.8.3.
                let base_size = if tx_sz == TX_4X4 && is_32_edge {
                    TX_8X8
                } else {
                    tx_sz.min(TX_16X16)
                };
                let filter_size = if base_size == TX_16X16
                    && sub == 1
                    && ((pass == 0 && x >> 3 == self.mi_cols - 1)
                        || (pass == 1 && y >> 3 == self.mi_rows - 1))
                {
                    TX_8X8
                } else {
                    base_size
                };
                // Section 8.8.4.
                let mode_type = usize::from(matches!(m.y_mode, NEARESTMV | NEARMV | NEWMV));
                let reference = m.ref_frame[0].max(0) as usize;
                let lvl =
                    i32::from(self.levels[usize::from(m.segment_id) & 7][reference][mode_type]);
                if lvl == 0 {
                    continue;
                }
                let shift = if self.sharpness > 4 {
                    2
                } else {
                    i32::from(self.sharpness > 0)
                };
                let limit = if self.sharpness > 0 {
                    (lvl >> shift).clamp(1, 9 - self.sharpness)
                } else {
                    (lvl >> shift).max(1)
                };
                let blimit = 2 * (lvl + 2) + limit;
                let thresh = lvl >> 4;
                // Section 8.8.5 for each sample along this piece of edge.
                let (px, py) = (x >> sub, y >> sub);
                let (across, along) = if pass == 0 { (1, stride) } else { (stride, 1) };
                let start = py * stride + px;
                for j in 0..run {
                    filter_sample(
                        &mut out.data,
                        start + j * along,
                        across,
                        limit,
                        blimit,
                        thresh,
                        filter_size,
                    );
                }
            }
        }
    }
}

/// Section 8.8.5: filters the samples either side of the edge just before
/// `at`; `step` is the distance between samples across the edge.
#[inline]
fn filter_sample(
    data: &mut [u8],
    at: usize,
    step: usize,
    limit: i32,
    blimit: i32,
    thresh: i32,
    filter_size: usize,
) {
    // The samples: s[8 + k] is q(k), s[7 - k] is p(k). Only as many as the
    // filter size uses are read.
    let reach = if filter_size >= TX_16X16 { 8 } else { 4 };
    if at < reach * step || at + (reach - 1) * step >= data.len() {
        return;
    }
    let mut s = [0i32; 16];
    for k in 0..reach {
        s[8 + k] = i32::from(data[at + k * step]);
        s[7 - k] = i32::from(data[at - (k + 1) * step]);
    }
    let q = |k: usize| s[8 + k];
    let p = |k: usize| s[7 - k];
    let far = |a: i32, b: i32, by: i32| (a - b).abs() > by;

    // Section 8.8.5.1.
    let hev = far(p(1), p(0), thresh) || far(q(1), q(0), thresh);
    let blocked = far(p(3), p(2), limit)
        || far(p(2), p(1), limit)
        || far(p(1), p(0), limit)
        || far(q(1), q(0), limit)
        || far(q(2), q(1), limit)
        || far(q(3), q(2), limit)
        || (p(0) - q(0)).abs() * 2 + (p(1) - q(1)).abs() / 2 > blimit;
    if blocked {
        return;
    }
    let flat = filter_size >= TX_8X8
        && !(far(p(1), p(0), 1)
            || far(q(1), q(0), 1)
            || far(p(2), p(0), 1)
            || far(q(2), q(0), 1)
            || far(p(3), p(0), 1)
            || far(q(3), q(0), 1));
    if !flat {
        // Section 8.8.5.2: the narrow filter.
        let clamp = |v: i32| v.clamp(-128, 127);
        let (ps1, ps0, qs0, qs1) = (p(1) - 128, p(0) - 128, q(0) - 128, q(1) - 128);
        let mut filter = if hev { clamp(ps1 - qs1) } else { 0 };
        filter = clamp(filter + 3 * (qs0 - ps0));
        let filter1 = clamp(filter + 4) >> 3;
        let filter2 = clamp(filter + 3) >> 3;
        data[at] = (clamp(qs0 - filter1) + 128) as u8;
        data[at - step] = (clamp(ps0 + filter2) + 128) as u8;
        if !hev {
            let filter = (filter1 + 1) >> 1;
            data[at + step] = (clamp(qs1 - filter) + 128) as u8;
            data[at - 2 * step] = (clamp(ps1 + filter) + 128) as u8;
        }
        return;
    }
    let flat2 = filter_size >= TX_16X16
        && !(far(p(7), p(0), 1)
            || far(q(7), q(0), 1)
            || far(p(6), p(0), 1)
            || far(q(6), q(0), 1)
            || far(p(5), p(0), 1)
            || far(q(5), q(0), 1)
            || far(p(4), p(0), 1)
            || far(q(4), q(0), 1));
    // Section 8.8.5.3: the wide filter over 2 * (n + 1) samples.
    let (log2, n) = if flat2 { (4u32, 7i32) } else { (3, 3) };
    let at_offset = |i: i32| -> i32 { s[(8 + i) as usize] };
    let mut filtered = [0u8; 14];
    for i in -n..n {
        let mut t = at_offset(i);
        for j in -n..=n {
            t += at_offset((i + j).clamp(-(n + 1), n));
        }
        filtered[(i + n) as usize] = ((t + (1 << (log2 - 1))) >> log2) as u8;
    }
    for i in -n..n {
        let pos = if i >= 0 {
            at + i as usize * step
        } else {
            at - (-i) as usize * step
        };
        data[pos] = filtered[(i + n) as usize];
    }
}
