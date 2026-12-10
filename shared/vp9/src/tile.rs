//! Decoding the blocks of a tile: the partition tree, each block's modes
//! and motion vectors, its coefficients, and its samples (specification
//! sections 6.4, 6.5 and 9.3).

use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::Error;
use crate::bits::BoolDecoder;
use crate::consts::*;
use crate::frame::{Frame, Mi, Mv};
use crate::header::{Header, Segmentation};
use crate::probs::{Counts, Probs};
use crate::recon;
use crate::tables::*;

/// A reference frame as inter prediction uses it.
pub struct Reference {
    pub frame: Arc<Frame>,
    /// Its size relative to the current frame, with 14 fractional bits.
    pub x_scale: i32,
    pub y_scale: i32,
    /// Whether its size is within what prediction allows.
    pub usable: bool,
}

/// The transform block being read: its quantised coefficients after
/// dequantisation, and the size class of each for the next one's context.
struct Tokens {
    coefs: [i32; 1024],
    cache: [u8; 1024],
}

/// Everything decoding a frame's tiles reads and writes.
pub struct TileDecoder<'a> {
    pub h: &'a Header,
    pub seg: &'a Segmentation,
    pub probs: &'a Probs,
    pub counts: &'a mut Counts,
    pub cur: &'a mut Frame,
    /// The references of `LAST_FRAME`, `GOLDEN_FRAME` and `ALTREF_FRAME`.
    pub refs: &'a [Option<Reference>; 3],
    pub mi: &'a mut [Mi],
    pub prev_mi: &'a [Mi],
    pub use_prev_frame_mvs: bool,
    pub prev_segment_ids: &'a [u8],
    pub mi_rows: usize,
    pub mi_cols: usize,
    /// For each segment: the quantiser steps of luma DC, luma AC, chroma
    /// DC and chroma AC.
    pub quant: [[i32; 4]; 8],
    pub pareto: &'a [[u8; 8]; 256],

    // Contexts along the top of the frame and down the left of the
    // superblock row.
    pub above_nonzero: [Vec<u8>; 3],
    pub left_nonzero: [[u8; 16]; 3],
    pub above_partition: Vec<u8>,
    pub left_partition: [u8; 8],
    pub above_seg_pred: Vec<u8>,
    pub left_seg_pred: [u8; 8],

    // The tile.
    pub mi_col_start: usize,
    pub mi_col_end: usize,
    /// Which parts of the format the blocks used ([`crate::seen`]).
    pub seen: u32,

    tokens: Tokens,
    b: Block,
}

/// The block being decoded.
#[derive(Clone, Copy)]
struct Block {
    mi_row: usize,
    mi_col: usize,
    size: usize,
    avail_u: bool,
    avail_l: bool,
    left_ref: [i8; 2],
    above_ref: [i8; 2],
    left_intra: bool,
    above_intra: bool,
    left_single: bool,
    above_single: bool,
    segment_id: usize,
    skip: bool,
    is_inter: bool,
    tx_size: usize,
    y_mode: u8,
    uv_mode: u8,
    sub_modes: [u8; 4],
    ref_frame: [i8; 2],
    interp_filter: u8,
    block_mvs: [[Mv; 4]; 2],
    eob_total: u32,
    // Motion vector prediction.
    ref_list_mv: [Mv; 2],
    ref_mv_count: usize,
    mode_context: [u8; 4],
    nearest_mv: [Mv; 2],
    near_mv: [Mv; 2],
    best_mv: [Mv; 2],
}

impl Block {
    fn new() -> Self {
        Self {
            mi_row: 0,
            mi_col: 0,
            size: 0,
            avail_u: false,
            avail_l: false,
            left_ref: [INTRA_FRAME, NONE],
            above_ref: [INTRA_FRAME, NONE],
            left_intra: true,
            above_intra: true,
            left_single: true,
            above_single: true,
            segment_id: 0,
            skip: false,
            is_inter: false,
            tx_size: 0,
            y_mode: 0,
            uv_mode: 0,
            sub_modes: [0; 4],
            ref_frame: [INTRA_FRAME, NONE],
            interp_filter: 0,
            block_mvs: [[Mv::ZERO; 4]; 2],
            eob_total: 0,
            ref_list_mv: [Mv::ZERO; 2],
            ref_mv_count: 0,
            mode_context: [0; 4],
            nearest_mv: [Mv::ZERO; 2],
            near_mv: [Mv::ZERO; 2],
            best_mv: [Mv::ZERO; 2],
        }
    }
}

/// The parts of [`TileDecoder`] its maker fills in.
pub struct Setup<'a> {
    pub h: &'a Header,
    pub seg: &'a Segmentation,
    pub probs: &'a Probs,
    pub counts: &'a mut Counts,
    pub cur: &'a mut Frame,
    pub refs: &'a [Option<Reference>; 3],
    pub mi: &'a mut [Mi],
    pub prev_mi: &'a [Mi],
    pub use_prev_frame_mvs: bool,
    pub prev_segment_ids: &'a [u8],
    pub mi_rows: usize,
    pub mi_cols: usize,
    pub quant: [[i32; 4]; 8],
    pub pareto: &'a [[u8; 8]; 256],
}

impl<'a> TileDecoder<'a> {
    pub fn new(s: Setup<'a>) -> Self {
        let sb_cols = (s.mi_cols + 7) >> 3;
        let zeros = |n: usize| alloc::vec![0u8; n];
        Self {
            h: s.h,
            seg: s.seg,
            probs: s.probs,
            counts: s.counts,
            cur: s.cur,
            refs: s.refs,
            mi: s.mi,
            prev_mi: s.prev_mi,
            use_prev_frame_mvs: s.use_prev_frame_mvs,
            prev_segment_ids: s.prev_segment_ids,
            mi_rows: s.mi_rows,
            mi_cols: s.mi_cols,
            quant: s.quant,
            pareto: s.pareto,
            above_nonzero: [
                zeros(sb_cols * 16),
                zeros(sb_cols * 16),
                zeros(sb_cols * 16),
            ],
            left_nonzero: [[0; 16]; 3],
            above_partition: zeros(sb_cols * 8),
            left_partition: [0; 8],
            above_seg_pred: zeros(sb_cols * 8),
            left_seg_pred: [0; 8],
            mi_col_start: 0,
            mi_col_end: 0,
            seen: 0,
            tokens: Tokens {
                coefs: [0; 1024],
                cache: [0; 1024],
            },
            b: Block::new(),
        }
    }

    /// Section 6.4.2: one tile, rows `row_start..row_end` and columns
    /// `col_start..col_end` in 8x8 blocks.
    pub fn decode_tile(
        &mut self,
        d: &mut BoolDecoder,
        row_start: usize,
        row_end: usize,
        col_start: usize,
        col_end: usize,
    ) -> Result<(), Error> {
        self.mi_col_start = col_start;
        self.mi_col_end = col_end;
        let mut r = row_start;
        while r < row_end {
            self.left_nonzero = [[0; 16]; 3];
            self.left_partition = [0; 8];
            self.left_seg_pred = [0; 8];
            let mut c = col_start;
            while c < col_end {
                self.decode_partition(d, r, c, BLOCK_64X64)?;
                c += 8;
            }
            r += 8;
        }
        Ok(())
    }

    /// Section 6.4.3.
    fn decode_partition(
        &mut self,
        d: &mut BoolDecoder,
        r: usize,
        c: usize,
        bsize: usize,
    ) -> Result<(), Error> {
        if r >= self.mi_rows || c >= self.mi_cols {
            return Ok(());
        }
        let num8x8 = NUM_8X8_WIDE[bsize];
        let half = num8x8 >> 1;
        let has_rows = r + half < self.mi_rows;
        let has_cols = c + half < self.mi_cols;
        let (mut above, mut left) = (0u8, 0u8);
        for i in 0..num8x8 {
            above |= self.above_partition[c + i];
            left |= self.left_partition[(r + i) & 7];
        }
        let bsl = usize::from(MI_WIDTH_LOG2[bsize]);
        let boffset = 3 - bsl;
        let above = usize::from(above & (1 << boffset) != 0);
        let left = usize::from(left & (1 << boffset) != 0);
        let ctx = bsl * 4 + left * 2 + above;
        let probs = if self.h.frame_is_intra {
            &KF_PARTITION_PROBS[ctx]
        } else {
            &self.probs.partition[ctx]
        };
        let partition = if has_rows && has_cols {
            d.tree(&PARTITION_TREE, probs)
        } else if has_cols {
            if d.read(probs[1]) {
                PARTITION_SPLIT
            } else {
                PARTITION_HORZ
            }
        } else if has_rows {
            if d.read(probs[2]) {
                PARTITION_SPLIT
            } else {
                PARTITION_VERT
            }
        } else {
            PARTITION_SPLIT
        };
        self.counts.partition[ctx][partition] += 1;
        let subsize = usize::from(SUBSIZE_LOOKUP[partition][bsize]);
        if subsize == BLOCK_INVALID {
            return Err(Error::Invalid("partition"));
        }
        if subsize < BLOCK_8X8 || partition == PARTITION_NONE {
            self.decode_block(d, r, c, subsize)?;
        } else if partition == PARTITION_HORZ {
            self.decode_block(d, r, c, subsize)?;
            if has_rows {
                self.decode_block(d, r + half, c, subsize)?;
            }
        } else if partition == PARTITION_VERT {
            self.decode_block(d, r, c, subsize)?;
            if has_cols {
                self.decode_block(d, r, c + half, subsize)?;
            }
        } else {
            self.decode_partition(d, r, c, subsize)?;
            self.decode_partition(d, r, c + half, subsize)?;
            self.decode_partition(d, r + half, c, subsize)?;
            self.decode_partition(d, r + half, c + half, subsize)?;
        }
        if bsize == BLOCK_8X8 || partition != PARTITION_SPLIT {
            for i in 0..num8x8 {
                self.above_partition[c + i] = 15 >> B_WIDTH_LOG2[subsize];
                self.left_partition[(r + i) & 7] = 15 >> B_HEIGHT_LOG2[subsize];
            }
        }
        Ok(())
    }

    #[inline]
    fn mi_at(&self, r: usize, c: usize) -> &Mi {
        &self.mi[r * self.mi_cols + c]
    }

    /// Section 6.4.4.
    fn decode_block(
        &mut self,
        d: &mut BoolDecoder,
        r: usize,
        c: usize,
        subsize: usize,
    ) -> Result<(), Error> {
        self.b.mi_row = r;
        self.b.mi_col = c;
        self.b.size = subsize;
        self.b.avail_u = r > 0;
        self.b.avail_l = c > self.mi_col_start;
        self.b.block_mvs = [[Mv::ZERO; 4]; 2];
        self.b.interp_filter = 0;
        if self.h.frame_is_intra {
            self.intra_frame_mode_info(d);
        } else {
            self.inter_frame_mode_info(d)?;
        }
        self.b.eob_total = 0;
        self.note_block();
        self.residual(d)?;
        let b = &mut self.b;
        if b.is_inter && subsize >= BLOCK_8X8 && b.eob_total == 0 {
            b.skip = true;
        }
        let info = Mi {
            size: subsize as u8,
            y_mode: b.y_mode,
            skip: b.skip,
            tx_size: b.tx_size as u8,
            segment_id: b.segment_id as u8,
            interp_filter: b.interp_filter,
            ref_frame: b.ref_frame,
            sub_modes: b.sub_modes,
            mvs: b.block_mvs,
        };
        let rows = NUM_8X8_HIGH[subsize].min(self.mi_rows - r);
        let cols = NUM_8X8_WIDE[subsize].min(self.mi_cols - c);
        for y in 0..rows {
            let at = (r + y) * self.mi_cols + c;
            self.mi[at..at + cols].fill(info);
        }
        Ok(())
    }

    /// Records which parts of the format the block uses.
    fn note_block(&mut self) {
        use crate::seen::*;
        let b = &self.b;
        let mut seen = TX_4X4_USED << b.tx_size;
        if b.is_inter {
            seen |= FILTER_REGULAR << b.interp_filter;
            if b.ref_frame[1] > NONE {
                seen |= COMPOUND;
            }
            if b.size < BLOCK_8X8 {
                seen |= SMALL_INTER;
            }
            for &f in &b.ref_frame {
                if f > INTRA_FRAME
                    && let Some(r) = &self.refs[(f - LAST_FRAME) as usize]
                    && (r.x_scale != 1 << REF_SCALE_SHIFT || r.y_scale != 1 << REF_SCALE_SHIFT)
                {
                    seen |= SCALED_REFERENCE;
                }
            }
        } else {
            if b.size < BLOCK_8X8 {
                seen |= SMALL_INTRA;
            }
            if !self.h.frame_is_intra {
                seen |= INTRA_IN_INTER;
            }
        }
        self.seen |= seen;
    }

    /// Sections 6.4.8 and 9.3.2 (skip).
    fn read_skip(&mut self, d: &mut BoolDecoder) {
        let b = &self.b;
        if self.seg.active(b.segment_id, SEG_LVL_SKIP) {
            self.b.skip = true;
            return;
        }
        let mut ctx = 0;
        if b.avail_u {
            ctx += usize::from(self.mi_at(b.mi_row - 1, b.mi_col).skip);
        }
        if b.avail_l {
            ctx += usize::from(self.mi_at(b.mi_row, b.mi_col - 1).skip);
        }
        let skip = d.read(self.probs.skip[ctx]);
        self.counts.skip[ctx][usize::from(skip)] += 1;
        self.b.skip = skip;
    }

    /// Sections 6.4.10 and 9.3.2 (tx_size).
    fn read_tx_size(&mut self, d: &mut BoolDecoder, allow_select: bool) {
        let b = &self.b;
        let max_tx = MAX_TXSIZE[b.size];
        if !(allow_select && self.h.tx_mode == TX_MODE_SELECT && b.size >= BLOCK_8X8) {
            self.b.tx_size = max_tx.min(TX_MODE_TO_BIGGEST_TX_SIZE[self.h.tx_mode]);
            return;
        }
        let mut above = max_tx;
        let mut left = max_tx;
        if b.avail_u {
            let m = self.mi_at(b.mi_row - 1, b.mi_col);
            if !m.skip {
                above = usize::from(m.tx_size);
            }
        }
        if b.avail_l {
            let m = self.mi_at(b.mi_row, b.mi_col - 1);
            if !m.skip {
                left = usize::from(m.tx_size);
            }
        }
        if !b.avail_l {
            left = above;
        }
        if !b.avail_u {
            above = left;
        }
        let ctx = usize::from(above + left > max_tx);
        let probs = &self.probs.tx[max_tx][ctx];
        let tx = match max_tx {
            TX_32X32 => d.tree(&TX_SIZE_32_TREE, probs),
            TX_16X16 => d.tree(&TX_SIZE_16_TREE, probs),
            _ => d.tree(&TX_SIZE_8_TREE, probs),
        };
        self.counts.tx_size[max_tx][ctx][tx] += 1;
        self.b.tx_size = tx;
    }

    /// Section 6.4.6.
    fn intra_frame_mode_info(&mut self, d: &mut BoolDecoder) {
        self.b.segment_id = if self.seg.enabled && self.seg.update_map {
            d.tree(&SEGMENT_TREE, &self.seg.tree_probs)
        } else {
            0
        };
        self.read_skip(d);
        self.read_tx_size(d, true);
        let b = self.b;
        let above = b
            .avail_u
            .then(|| self.mi_at(b.mi_row - 1, b.mi_col).sub_modes);
        let left = b
            .avail_l
            .then(|| self.mi_at(b.mi_row, b.mi_col - 1).sub_modes);
        let mut sub_modes = [DC_PRED; 4];
        let y_mode;
        if b.size >= BLOCK_8X8 {
            let above_mode = above.map_or(DC_PRED, |m| m[2]);
            let left_mode = left.map_or(DC_PRED, |m| m[1]);
            let probs = &KF_Y_MODE_PROBS[usize::from(above_mode)][usize::from(left_mode)];
            y_mode = d.tree(&INTRA_MODE_TREE, probs) as u8;
            sub_modes = [y_mode; 4];
        } else {
            let w = NUM_4X4_WIDE[b.size];
            let hh = NUM_4X4_HIGH[b.size];
            let mut mode = DC_PRED;
            for idy in (0..2).step_by(hh) {
                for idx in (0..2).step_by(w) {
                    let above_mode = if idy > 0 {
                        sub_modes[idx]
                    } else {
                        above.map_or(DC_PRED, |m| m[2 + idx])
                    };
                    let left_mode = if idx > 0 {
                        sub_modes[idy * 2]
                    } else {
                        left.map_or(DC_PRED, |m| m[1 + idy * 2])
                    };
                    let probs = &KF_Y_MODE_PROBS[usize::from(above_mode)][usize::from(left_mode)];
                    mode = d.tree(&INTRA_MODE_TREE, probs) as u8;
                    for y2 in 0..hh {
                        for x2 in 0..w {
                            sub_modes[(idy + y2) * 2 + idx + x2] = mode;
                        }
                    }
                }
            }
            y_mode = mode;
        }
        let uv_mode = d.tree(&INTRA_MODE_TREE, &KF_UV_MODE_PROBS[usize::from(y_mode)]) as u8;
        let b = &mut self.b;
        b.ref_frame = [INTRA_FRAME, NONE];
        b.is_inter = false;
        b.y_mode = y_mode;
        b.sub_modes = sub_modes;
        b.uv_mode = uv_mode;
    }

    /// Section 6.4.11.
    fn inter_frame_mode_info(&mut self, d: &mut BoolDecoder) -> Result<(), Error> {
        let (r, c) = (self.b.mi_row, self.b.mi_col);
        self.b.left_ref = if self.b.avail_l {
            self.mi_at(r, c - 1).ref_frame
        } else {
            [INTRA_FRAME, NONE]
        };
        self.b.above_ref = if self.b.avail_u {
            self.mi_at(r - 1, c).ref_frame
        } else {
            [INTRA_FRAME, NONE]
        };
        self.b.left_intra = self.b.left_ref[0] <= INTRA_FRAME;
        self.b.above_intra = self.b.above_ref[0] <= INTRA_FRAME;
        self.b.left_single = self.b.left_ref[1] <= NONE;
        self.b.above_single = self.b.above_ref[1] <= NONE;
        self.inter_segment_id(d);
        self.read_skip(d);
        // read_is_inter
        let b = &self.b;
        if self.seg.active(b.segment_id, SEG_LVL_REF_FRAME) {
            self.b.is_inter =
                self.seg.feature_data[b.segment_id][SEG_LVL_REF_FRAME] != i16::from(INTRA_FRAME);
        } else {
            let ctx = if b.avail_u && b.avail_l {
                if b.left_intra && b.above_intra {
                    3
                } else {
                    usize::from(b.left_intra || b.above_intra)
                }
            } else if b.avail_u || b.avail_l {
                2 * usize::from(if b.avail_u {
                    b.above_intra
                } else {
                    b.left_intra
                })
            } else {
                0
            };
            let is_inter = d.read(self.probs.is_inter[ctx]);
            self.counts.is_inter[ctx][usize::from(is_inter)] += 1;
            self.b.is_inter = is_inter;
        }
        self.read_tx_size(d, !self.b.skip || !self.b.is_inter);
        if self.b.is_inter {
            self.inter_block_mode_info(d)
        } else {
            self.intra_block_mode_info(d);
            Ok(())
        }
    }

    /// Sections 6.4.12 and 6.4.14.
    fn inter_segment_id(&mut self, d: &mut BoolDecoder) {
        if !self.seg.enabled {
            self.b.segment_id = 0;
            return;
        }
        let b = &self.b;
        let bw = NUM_8X8_WIDE[b.size];
        let bh = NUM_8X8_HIGH[b.size];
        let xmis = (self.mi_cols - b.mi_col).min(bw);
        let ymis = (self.mi_rows - b.mi_row).min(bh);
        let mut predicted = 7u8;
        for y in 0..ymis {
            let at = (b.mi_row + y) * self.mi_cols + b.mi_col;
            for &s in &self.prev_segment_ids[at..at + xmis] {
                predicted = predicted.min(s);
            }
        }
        let predicted = usize::from(predicted);
        if !self.seg.update_map {
            self.b.segment_id = predicted;
            return;
        }
        if !self.seg.temporal_update {
            self.b.segment_id = d.tree(&SEGMENT_TREE, &self.seg.tree_probs);
            return;
        }
        let (r, c) = (b.mi_row, b.mi_col);
        let ctx = usize::from(self.left_seg_pred[r & 7] + self.above_seg_pred[c]);
        let seg_id_predicted = d.read(self.seg.pred_probs[ctx]);
        self.b.segment_id = if seg_id_predicted {
            predicted
        } else {
            d.tree(&SEGMENT_TREE, &self.seg.tree_probs)
        };
        for i in 0..bw {
            self.above_seg_pred[c + i] = u8::from(seg_id_predicted);
        }
        for i in 0..bh {
            self.left_seg_pred[(r + i) & 7] = u8::from(seg_id_predicted);
        }
    }

    /// Section 6.4.15.
    fn intra_block_mode_info(&mut self, d: &mut BoolDecoder) {
        let size = self.b.size;
        let mut sub_modes = [DC_PRED; 4];
        let y_mode;
        if size >= BLOCK_8X8 {
            let ctx = SIZE_GROUP[size];
            let mode = d.tree(&INTRA_MODE_TREE, &self.probs.y_mode[ctx]);
            self.counts.intra_mode[ctx][mode] += 1;
            y_mode = mode as u8;
            sub_modes = [y_mode; 4];
        } else {
            let w = NUM_4X4_WIDE[size];
            let hh = NUM_4X4_HIGH[size];
            let mut mode = 0;
            for idy in (0..2).step_by(hh) {
                for idx in (0..2).step_by(w) {
                    mode = d.tree(&INTRA_MODE_TREE, &self.probs.y_mode[0]);
                    self.counts.intra_mode[0][mode] += 1;
                    for y2 in 0..hh {
                        for x2 in 0..w {
                            sub_modes[(idy + y2) * 2 + idx + x2] = mode as u8;
                        }
                    }
                }
            }
            y_mode = mode as u8;
        }
        let uv = d.tree(&INTRA_MODE_TREE, &self.probs.uv_mode[usize::from(y_mode)]);
        self.counts.uv_mode[usize::from(y_mode)][uv] += 1;
        let b = &mut self.b;
        b.ref_frame = [INTRA_FRAME, NONE];
        b.y_mode = y_mode;
        b.sub_modes = sub_modes;
        b.uv_mode = uv as u8;
    }

    /// Section 6.4.16.
    fn inter_block_mode_info(&mut self, d: &mut BoolDecoder) -> Result<(), Error> {
        self.read_ref_frames(d)?;
        for j in 0..2 {
            let f = self.b.ref_frame[j];
            if f > INTRA_FRAME {
                if !self.refs[(f - LAST_FRAME) as usize]
                    .as_ref()
                    .is_some_and(|r| r.usable)
                {
                    return Err(Error::Invalid("reference frame missing or of a wrong size"));
                }
                self.find_mv_refs(f, -1);
                self.find_best_ref_mvs(j);
            }
        }
        let is_compound = self.b.ref_frame[1] > INTRA_FRAME;
        let size = self.b.size;
        let mode_ctx = usize::from(self.b.mode_context[self.b.ref_frame[0] as usize]);
        if self.seg.active(self.b.segment_id, SEG_LVL_SKIP) {
            self.b.y_mode = ZEROMV;
            if size < BLOCK_8X8 {
                return Err(Error::Invalid("skip segment on a small block"));
            }
        } else if size >= BLOCK_8X8 {
            let m = d.tree(&INTER_MODE_TREE, &self.probs.inter_mode[mode_ctx]);
            self.counts.inter_mode[mode_ctx][m] += 1;
            self.b.y_mode = NEARESTMV + m as u8;
        }
        if self.h.interp_filter == SWITCHABLE {
            let b = &self.b;
            let left = if b.avail_l && b.left_ref[0] > INTRA_FRAME {
                usize::from(self.mi_at(b.mi_row, b.mi_col - 1).interp_filter)
            } else {
                3
            };
            let above = if b.avail_u && b.above_ref[0] > INTRA_FRAME {
                usize::from(self.mi_at(b.mi_row - 1, b.mi_col).interp_filter)
            } else {
                3
            };
            let ctx = if left == above {
                left
            } else if left == 3 && above != 3 {
                above
            } else if left != 3 && above == 3 {
                left
            } else {
                3
            };
            let f = d.tree(&INTERP_FILTER_TREE, &self.probs.interp_filter[ctx]);
            self.counts.interp_filter[ctx][f] += 1;
            self.b.interp_filter = f as u8;
        } else {
            self.b.interp_filter = self.h.interp_filter;
        }
        if size < BLOCK_8X8 {
            let w = NUM_4X4_WIDE[size];
            let hh = NUM_4X4_HIGH[size];
            for idy in (0..2).step_by(hh) {
                for idx in (0..2).step_by(w) {
                    let m = d.tree(&INTER_MODE_TREE, &self.probs.inter_mode[mode_ctx]);
                    self.counts.inter_mode[mode_ctx][m] += 1;
                    self.b.y_mode = NEARESTMV + m as u8;
                    if self.b.y_mode == NEARESTMV || self.b.y_mode == NEARMV {
                        for j in 0..1 + usize::from(is_compound) {
                            self.append_sub8x8_mvs((idy * 2 + idx) as i32, j);
                        }
                    }
                    let mv = self.assign_mv(d, is_compound);
                    for y2 in 0..hh {
                        for x2 in 0..w {
                            let block = (idy + y2) * 2 + idx + x2;
                            for list in 0..1 + usize::from(is_compound) {
                                self.b.block_mvs[list][block] = mv[list];
                            }
                        }
                    }
                }
            }
        } else {
            let mv = self.assign_mv(d, is_compound);
            for list in 0..1 + usize::from(is_compound) {
                self.b.block_mvs[list] = [mv[list]; 4];
            }
        }
        Ok(())
    }

    /// Sections 6.4.17 and 9.3.2 (comp_mode, comp_ref, single_ref_p1,
    /// single_ref_p2).
    fn read_ref_frames(&mut self, d: &mut BoolDecoder) -> Result<(), Error> {
        let b = self.b;
        if self.seg.active(b.segment_id, SEG_LVL_REF_FRAME) {
            let f = self.seg.feature_data[b.segment_id][SEG_LVL_REF_FRAME] as i8;
            self.b.ref_frame = [f, NONE];
            return Ok(());
        }
        let h = self.h;
        let fixed = h.comp_fixed_ref;
        let var = h.comp_var_ref;
        let (au, al) = (b.avail_u, b.avail_l);
        let (a, l) = (b.above_ref, b.left_ref);
        let (a_intra, l_intra) = (b.above_intra, b.left_intra);
        let (a_single, l_single) = (b.above_single, b.left_single);
        let n = usize::from;
        let compound = if h.reference_mode == REFERENCE_MODE_SELECT {
            let ctx = if au && al {
                if a_single && l_single {
                    n(a[0] == fixed) ^ n(l[0] == fixed)
                } else if a_single {
                    2 + n(a[0] == fixed || a_intra)
                } else if l_single {
                    2 + n(l[0] == fixed || l_intra)
                } else {
                    4
                }
            } else if au {
                if a_single { n(a[0] == fixed) } else { 3 }
            } else if al {
                if l_single { n(l[0] == fixed) } else { 3 }
            } else {
                1
            };
            let v = d.read(self.probs.comp_mode[ctx]);
            self.counts.comp_mode[ctx][n(v)] += 1;
            v
        } else {
            h.reference_mode == COMPOUND_REFERENCE
        };
        if compound {
            let fix_ref_idx = n(h.sign_bias[fixed as usize]);
            let var_ref_idx = 1 - fix_ref_idx;
            let ctx = if au && al {
                if a_intra && l_intra {
                    2
                } else if l_intra {
                    if a_single {
                        1 + 2 * n(a[0] != var[1])
                    } else {
                        1 + 2 * n(a[var_ref_idx] != var[1])
                    }
                } else if a_intra {
                    if l_single {
                        1 + 2 * n(l[0] != var[1])
                    } else {
                        1 + 2 * n(l[var_ref_idx] != var[1])
                    }
                } else {
                    let vrfa = if a_single { a[0] } else { a[var_ref_idx] };
                    let vrfl = if l_single { l[0] } else { l[var_ref_idx] };
                    if vrfa == vrfl && var[1] == vrfa {
                        0
                    } else if l_single && a_single {
                        if (vrfa == fixed && vrfl == var[0]) || (vrfl == fixed && vrfa == var[0]) {
                            4
                        } else if vrfa == vrfl {
                            3
                        } else {
                            1
                        }
                    } else if l_single || a_single {
                        let vrfc = if l_single { vrfa } else { vrfl };
                        let rfs = if a_single { vrfa } else { vrfl };
                        if vrfc == var[1] && rfs != var[1] {
                            1
                        } else if rfs == var[1] && vrfc != var[1] {
                            2
                        } else {
                            4
                        }
                    } else if vrfa == vrfl {
                        4
                    } else {
                        2
                    }
                }
            } else if au {
                if a_intra {
                    2
                } else if a_single {
                    3 * n(a[0] != var[1])
                } else {
                    4 * n(a[var_ref_idx] != var[1])
                }
            } else if al {
                if l_intra {
                    2
                } else if l_single {
                    3 * n(l[0] != var[1])
                } else {
                    4 * n(l[var_ref_idx] != var[1])
                }
            } else {
                2
            };
            let comp_ref = d.read(self.probs.comp_ref[ctx]);
            self.counts.comp_ref[ctx][n(comp_ref)] += 1;
            self.b.ref_frame[fix_ref_idx] = fixed;
            self.b.ref_frame[var_ref_idx] = var[n(comp_ref)];
            return Ok(());
        }
        // single_ref_p1
        let has = |r: [i8; 2], f: i8| r[0] == f || r[1] == f;
        let ctx = if au && al {
            if a_intra && l_intra {
                2
            } else if l_intra {
                if a_single {
                    4 * n(a[0] == LAST_FRAME)
                } else {
                    1 + n(has(a, LAST_FRAME))
                }
            } else if a_intra {
                if l_single {
                    4 * n(l[0] == LAST_FRAME)
                } else {
                    1 + n(has(l, LAST_FRAME))
                }
            } else if a_single && l_single {
                2 * n(a[0] == LAST_FRAME) + 2 * n(l[0] == LAST_FRAME)
            } else if !a_single && !l_single {
                1 + n(has(a, LAST_FRAME) || has(l, LAST_FRAME))
            } else {
                let rfs = if a_single { a[0] } else { l[0] };
                let crf = if a_single { l } else { a };
                if rfs == LAST_FRAME {
                    3 + n(has(crf, LAST_FRAME))
                } else {
                    n(has(crf, LAST_FRAME))
                }
            }
        } else if au {
            if a_intra {
                2
            } else if a_single {
                4 * n(a[0] == LAST_FRAME)
            } else {
                1 + n(has(a, LAST_FRAME))
            }
        } else if al {
            if l_intra {
                2
            } else if l_single {
                4 * n(l[0] == LAST_FRAME)
            } else {
                1 + n(has(l, LAST_FRAME))
            }
        } else {
            2
        };
        let p1 = d.read(self.probs.single_ref[ctx][0]);
        self.counts.single_ref[ctx][0][n(p1)] += 1;
        if !p1 {
            self.b.ref_frame = [LAST_FRAME, NONE];
            return Ok(());
        }
        // single_ref_p2
        let ctx = if au && al {
            if a_intra && l_intra {
                2
            } else if l_intra {
                if a_single {
                    if a[0] == LAST_FRAME {
                        3
                    } else {
                        4 * n(a[0] == GOLDEN_FRAME)
                    }
                } else {
                    1 + 2 * n(has(a, GOLDEN_FRAME))
                }
            } else if a_intra {
                if l_single {
                    if l[0] == LAST_FRAME {
                        3
                    } else {
                        4 * n(l[0] == GOLDEN_FRAME)
                    }
                } else {
                    1 + 2 * n(has(l, GOLDEN_FRAME))
                }
            } else if a_single && l_single {
                if a[0] == LAST_FRAME && l[0] == LAST_FRAME {
                    3
                } else if a[0] == LAST_FRAME {
                    4 * n(l[0] == GOLDEN_FRAME)
                } else if l[0] == LAST_FRAME {
                    4 * n(a[0] == GOLDEN_FRAME)
                } else {
                    2 * n(a[0] == GOLDEN_FRAME) + 2 * n(l[0] == GOLDEN_FRAME)
                }
            } else if !a_single && !l_single {
                if a[0] == l[0] && a[1] == l[1] {
                    3 * n(has(a, GOLDEN_FRAME))
                } else {
                    2
                }
            } else {
                let rfs = if a_single { a[0] } else { l[0] };
                let crf = if a_single { l } else { a };
                if rfs == GOLDEN_FRAME {
                    3 + n(has(crf, GOLDEN_FRAME))
                } else if rfs == ALTREF_FRAME {
                    n(has(crf, GOLDEN_FRAME))
                } else {
                    1 + 2 * n(has(crf, GOLDEN_FRAME))
                }
            }
        } else if au {
            if a_intra || (a[0] == LAST_FRAME && a_single) {
                2
            } else if a_single {
                4 * n(a[0] == GOLDEN_FRAME)
            } else {
                3 * n(has(a, GOLDEN_FRAME))
            }
        } else if al {
            if l_intra || (l[0] == LAST_FRAME && l_single) {
                2
            } else if l_single {
                4 * n(l[0] == GOLDEN_FRAME)
            } else {
                3 * n(has(l, GOLDEN_FRAME))
            }
        } else {
            2
        };
        let p2 = d.read(self.probs.single_ref[ctx][1]);
        self.counts.single_ref[ctx][1][n(p2)] += 1;
        self.b.ref_frame = [if p2 { ALTREF_FRAME } else { GOLDEN_FRAME }, NONE];
        Ok(())
    }

    /// Section 6.4.18: the motion vectors of the mode just read.
    fn assign_mv(&mut self, d: &mut BoolDecoder, is_compound: bool) -> [Mv; 2] {
        let mut mv = [Mv::ZERO; 2];
        for i in 0..1 + usize::from(is_compound) {
            mv[i] = match self.b.y_mode {
                NEWMV => self.read_mv(d, i),
                NEARESTMV => self.b.nearest_mv[i],
                NEARMV => self.b.near_mv[i],
                _ => Mv::ZERO,
            };
        }
        mv
    }

    /// Section 6.4.19.
    fn read_mv(&mut self, d: &mut BoolDecoder, list: usize) -> Mv {
        let best = self.b.best_mv[list];
        let use_hp = self.h.allow_high_precision_mv && use_mv_hp(best);
        let joint = d.tree(&MV_JOINT_TREE, &self.probs.mv_joint);
        self.counts.mv_joint[joint] += 1;
        let mut diff = [0i32; 2];
        if joint == MV_JOINT_HZVNZ || joint == MV_JOINT_HNZVNZ {
            diff[0] = self.read_mv_component(d, 0, use_hp);
        }
        if joint == MV_JOINT_HNZVZ || joint == MV_JOINT_HNZVNZ {
            diff[1] = self.read_mv_component(d, 1, use_hp);
        }
        let sum = [i32::from(best.row) + diff[0], i32::from(best.col) + diff[1]];
        // The format requires these to stay inside 15 bits.
        #[cfg(feature = "generate")]
        if sum.iter().any(|v| !(-(1 << 14) < *v && *v < (1 << 14) - 1)) {
            recon::OUT_OF_RANGE.store(true, core::sync::atomic::Ordering::Relaxed);
        }
        Mv {
            row: sum[0] as i16,
            col: sum[1] as i16,
        }
    }

    /// Section 6.4.20.
    fn read_mv_component(&mut self, d: &mut BoolDecoder, comp: usize, use_hp: bool) -> i32 {
        let p = self.probs;
        let sign = d.read(p.mv_sign[comp]);
        self.counts.mv_sign[comp][usize::from(sign)] += 1;
        let class = d.tree(&MV_CLASS_TREE, &p.mv_class[comp]);
        self.counts.mv_class[comp][class] += 1;

        let mag = if class == 0 {
            let bit = usize::from(d.read(p.mv_class0_bit[comp]));
            self.counts.mv_class0_bit[comp][bit] += 1;
            let fr = d.tree(&MV_FR_TREE, &p.mv_class0_fr[comp][bit]);
            self.counts.mv_class0_fr[comp][bit][fr] += 1;
            let hp = if use_hp {
                usize::from(d.read(p.mv_class0_hp[comp]))
            } else {
                1
            };
            self.counts.mv_class0_hp[comp][hp] += 1;
            ((bit << 3) | (fr << 1) | hp) + 1
        } else {
            let mut bits = 0usize;
            for i in 0..class {
                let bit = usize::from(d.read(p.mv_bits[comp][i]));
                self.counts.mv_bits[comp][i][bit] += 1;
                bits |= bit << i;
            }
            let fr = d.tree(&MV_FR_TREE, &p.mv_fr[comp]);
            self.counts.mv_fr[comp][fr] += 1;
            let hp = if use_hp {
                usize::from(d.read(p.mv_hp[comp]))
            } else {
                1
            };
            self.counts.mv_hp[comp][hp] += 1;
            (2usize << (class + 2)) + ((bits << 3) | (fr << 1) | hp) + 1
        };
        if sign { -(mag as i32) } else { mag as i32 }
    }

    // ---- Motion vector prediction (section 6.5) ----

    fn is_inside(&self, r: isize, c: isize) -> bool {
        r >= 0
            && (r as usize) < self.mi_rows
            && c >= self.mi_col_start as isize
            && (c as usize) < self.mi_col_end
    }

    fn clamp_mv_row(&self, v: i32, border: i32) -> i32 {
        let bh = NUM_8X8_HIGH[self.b.size] as i32;
        let to_top = -((self.b.mi_row as i32 * 8) * 8);
        let to_bottom = ((self.mi_rows as i32 - bh - self.b.mi_row as i32) * 8) * 8;
        v.clamp(to_top - border, to_bottom + border)
    }

    fn clamp_mv_col(&self, v: i32, border: i32) -> i32 {
        let bw = NUM_8X8_WIDE[self.b.size] as i32;
        let to_left = -((self.b.mi_col as i32 * 8) * 8);
        let to_right = ((self.mi_cols as i32 - bw - self.b.mi_col as i32) * 8) * 8;
        v.clamp(to_left - border, to_right + border)
    }

    fn add_mv_ref_list(&mut self, mv: Mv) {
        let b = &mut self.b;
        if b.ref_mv_count >= 2 {
            return;
        }
        if b.ref_mv_count > 0 && mv == b.ref_list_mv[0] {
            return;
        }
        b.ref_list_mv[b.ref_mv_count] = mv;
        b.ref_mv_count += 1;
    }

    /// The motion vectors and reference frames of a candidate position,
    /// from this frame or the previous one.
    fn candidate(&self, r: usize, c: usize, use_prev: bool) -> ([Mv; 2], [i8; 2]) {
        let m = if use_prev {
            &self.prev_mi[r * self.mi_cols + c]
        } else {
            self.mi_at(r, c)
        };
        ([m.mvs[0][3], m.mvs[1][3]], m.ref_frame)
    }

    fn if_same_ref_frame_add_mv(&mut self, r: usize, c: usize, ref_frame: i8, use_prev: bool) {
        let (mvs, frames) = self.candidate(r, c, use_prev);
        for j in 0..2 {
            if frames[j] == ref_frame {
                self.add_mv_ref_list(mvs[j]);
                return;
            }
        }
    }

    fn if_diff_ref_frame_add_mv(&mut self, r: usize, c: usize, ref_frame: i8, use_prev: bool) {
        let (mvs, frames) = self.candidate(r, c, use_prev);
        let same = mvs[0] == mvs[1];
        let bias = self.h.sign_bias;
        let scale = |mv: Mv, frame: i8| {
            if bias[frame as usize] != bias[ref_frame as usize] {
                Mv {
                    row: mv.row.wrapping_neg(),
                    col: mv.col.wrapping_neg(),
                }
            } else {
                mv
            }
        };
        if frames[0] > INTRA_FRAME && frames[0] != ref_frame {
            self.add_mv_ref_list(scale(mvs[0], frames[0]));
        }
        if frames[1] > INTRA_FRAME && frames[1] != ref_frame && !same {
            self.add_mv_ref_list(scale(mvs[1], frames[1]));
        }
    }

    /// Section 6.5.1. `block` is the 4x4 block within the 8x8, or -1.
    fn find_mv_refs(&mut self, ref_frame: i8, block: i32) {
        self.b.ref_mv_count = 0;
        self.b.ref_list_mv = [Mv::ZERO; 2];
        let mut different_ref_found = false;
        let mut context_counter = 0usize;
        let search = &MV_REF_BLOCKS[self.b.size];
        let (row, col) = (self.b.mi_row as isize, self.b.mi_col as isize);
        for s in &search[..2] {
            let (r, c) = (row + isize::from(s[0]), col + isize::from(s[1]));
            if !self.is_inside(r, c) {
                continue;
            }
            let cand = *self.mi_at(r as usize, c as usize);
            different_ref_found = true;
            context_counter += usize::from(MODE_2_COUNTER[usize::from(cand.y_mode)]);
            for j in 0..2 {
                if cand.ref_frame[j] == ref_frame {
                    let idx = if block >= 0 {
                        IDX_N_COLUMN_TO_SUBBLOCK[block as usize][usize::from(s[1] == 0)]
                    } else {
                        3
                    };
                    self.add_mv_ref_list(cand.mvs[j][idx]);
                    break;
                }
            }
        }
        for s in &search[2..] {
            let (r, c) = (row + isize::from(s[0]), col + isize::from(s[1]));
            if self.is_inside(r, c) {
                different_ref_found = true;
                self.if_same_ref_frame_add_mv(r as usize, c as usize, ref_frame, false);
            }
        }
        if self.use_prev_frame_mvs {
            self.if_same_ref_frame_add_mv(self.b.mi_row, self.b.mi_col, ref_frame, true);
        }
        if different_ref_found {
            for s in search {
                let (r, c) = (row + isize::from(s[0]), col + isize::from(s[1]));
                if self.is_inside(r, c) {
                    self.if_diff_ref_frame_add_mv(r as usize, c as usize, ref_frame, false);
                }
            }
        }
        if self.use_prev_frame_mvs {
            self.if_diff_ref_frame_add_mv(self.b.mi_row, self.b.mi_col, ref_frame, true);
        }
        self.b.mode_context[ref_frame as usize] = COUNTER_TO_CONTEXT[context_counter];
        for i in 0..2 {
            let mv = self.b.ref_list_mv[i];
            self.b.ref_list_mv[i] = Mv {
                row: self.clamp_mv_row(i32::from(mv.row), MV_BORDER) as i16,
                col: self.clamp_mv_col(i32::from(mv.col), MV_BORDER) as i16,
            };
        }
    }

    /// Section 6.5.12.
    fn find_best_ref_mvs(&mut self, list: usize) {
        let border = (BORDERINPIXELS - INTERP_EXTEND) << 3;
        for i in 0..2 {
            let mv = self.b.ref_list_mv[i];
            let mut row = i32::from(mv.row);
            let mut col = i32::from(mv.col);
            if !self.h.allow_high_precision_mv || !use_mv_hp(mv) {
                if row & 1 != 0 {
                    row += if row > 0 { -1 } else { 1 };
                }
                if col & 1 != 0 {
                    col += if col > 0 { -1 } else { 1 };
                }
            }
            self.b.ref_list_mv[i] = Mv {
                row: self.clamp_mv_row(row, border) as i16,
                col: self.clamp_mv_col(col, border) as i16,
            };
        }
        self.b.nearest_mv[list] = self.b.ref_list_mv[0];
        self.b.near_mv[list] = self.b.ref_list_mv[1];
        self.b.best_mv[list] = self.b.ref_list_mv[0];
    }

    /// Section 6.5.14.
    fn append_sub8x8_mvs(&mut self, block: i32, list: usize) {
        self.find_mv_refs(self.b.ref_frame[list], block);
        let found = self.b.ref_list_mv;
        let own = self.b.block_mvs[list];
        let mut out = [Mv::ZERO; 2];
        let mut dst;
        if block == 0 {
            out = found;
            dst = 2;
        } else if block <= 2 {
            out[0] = own[0];
            dst = 1;
        } else {
            out[0] = own[2];
            dst = 1;
            for idx in [1, 0] {
                if dst < 2 && own[idx] != out[0] {
                    out[dst] = own[idx];
                    dst += 1;
                }
            }
        }
        for mv in found {
            if dst < 2 && mv != out[0] {
                out[dst] = mv;
                dst += 1;
            }
        }
        // A list still short ends with the zero vector, which `out`
        // already holds.
        self.b.nearest_mv[list] = out[0];
        self.b.near_mv[list] = out[1];
    }

    // ---- Residual (sections 6.4.21 to 6.4.26) ----

    fn uv_tx_size(&self) -> usize {
        crate::loopfilter::uv_tx_size(self.b.size, self.b.tx_size)
    }

    fn residual(&mut self, d: &mut BoolDecoder) -> Result<(), Error> {
        let b = self.b;
        let bsize = b.size.max(BLOCK_8X8);
        for plane in 0..3 {
            let tx_sz = if plane > 0 {
                self.uv_tx_size()
            } else {
                b.tx_size
            };
            let step = 1usize << tx_sz;
            let sub = usize::from(plane > 0);
            let plane_sz = usize::from(SS_SIZE_LOOKUP[bsize][sub][sub]);
            if plane_sz == BLOCK_INVALID {
                return Err(Error::Invalid("block shape"));
            }
            let w4 = NUM_4X4_WIDE[plane_sz];
            let h4 = NUM_4X4_HIGH[plane_sz];
            let base_x = (b.mi_col * 8) >> sub;
            let base_y = (b.mi_row * 8) >> sub;
            if b.is_inter {
                if b.size < BLOCK_8X8 {
                    for y in 0..h4 {
                        for x in 0..w4 {
                            self.predict_inter(
                                plane,
                                base_x + 4 * x,
                                base_y + 4 * y,
                                4,
                                4,
                                y * w4 + x,
                            );
                        }
                    }
                } else {
                    self.predict_inter(plane, base_x, base_y, w4 * 4, h4 * 4, 0);
                }
            }
            let max_x = (self.mi_cols * 8) >> sub;
            let max_y = (self.mi_rows * 8) >> sub;
            let mut block_idx = 0;
            for y in (0..h4).step_by(step) {
                for x in (0..w4).step_by(step) {
                    let start_x = base_x + 4 * x;
                    let start_y = base_y + 4 * y;
                    let mut nonzero = false;
                    if start_x < max_x && start_y < max_y {
                        if !b.is_inter {
                            let mode = if plane > 0 {
                                b.uv_mode
                            } else if b.size >= BLOCK_8X8 {
                                b.y_mode
                            } else {
                                b.sub_modes[block_idx]
                            };
                            recon::predict_intra(
                                &mut self.cur.planes[plane],
                                start_x,
                                start_y,
                                b.avail_l || x > 0,
                                b.avail_u || y > 0,
                                x + step < w4,
                                tx_sz,
                                mode,
                                max_x - 1,
                                max_y - 1,
                            );
                        }
                        if !b.skip {
                            nonzero = self.tokens(d, plane, start_x, start_y, tx_sz, block_idx);
                        }
                    }
                    let (ax, ly) = (start_x >> 2, (start_y >> 2) & 15);
                    for i in 0..step {
                        if let Some(a) = self.above_nonzero[plane].get_mut(ax + i) {
                            *a = u8::from(nonzero);
                        }
                        self.left_nonzero[plane][(ly + i) & 15] = u8::from(nonzero);
                    }
                    block_idx += 1;
                }
            }
        }
        Ok(())
    }

    /// Sections 6.4.24 to 6.4.26 and 8.6.2: reads one transform block's
    /// coefficients and, if any, adds its residual to the picture.
    fn tokens(
        &mut self,
        d: &mut BoolDecoder,
        plane: usize,
        start_x: usize,
        start_y: usize,
        tx_sz: usize,
        block_idx: usize,
    ) -> bool {
        #[cfg(feature = "generate")]
        d.calm(true);
        let b = &self.b;
        let seg_eob = 16usize << (tx_sz << 1);
        // get_scan
        let tx_type = if plane > 0 || tx_sz == TX_32X32 {
            DCT_DCT
        } else if tx_sz == TX_4X4 {
            if self.h.lossless || b.is_inter {
                DCT_DCT
            } else {
                let mode = if b.size < BLOCK_8X8 {
                    b.sub_modes[block_idx]
                } else {
                    b.y_mode
                };
                MODE2TXFM_MAP[usize::from(mode)]
            }
        } else {
            MODE2TXFM_MAP[usize::from(b.y_mode)]
        };
        let scan: &[u16] = match (tx_sz, tx_type) {
            (TX_4X4, ADST_DCT) => &ROW_SCAN_4X4,
            (TX_4X4, DCT_ADST) => &COL_SCAN_4X4,
            (TX_4X4, _) => &DEFAULT_SCAN_4X4,
            (TX_8X8, ADST_DCT) => &ROW_SCAN_8X8,
            (TX_8X8, DCT_ADST) => &COL_SCAN_8X8,
            (TX_8X8, _) => &DEFAULT_SCAN_8X8,
            (TX_16X16, ADST_DCT) => &ROW_SCAN_16X16,
            (TX_16X16, DCT_ADST) => &COL_SCAN_16X16,
            (TX_16X16, _) => &DEFAULT_SCAN_16X16,
            _ => &DEFAULT_SCAN_32X32,
        };
        let sub = usize::from(plane > 0);
        let quant = &self.quant[b.segment_id];
        let (dc_q, ac_q) = (quant[sub * 2], quant[sub * 2 + 1]);
        let dq_shift = u32::from(tx_sz == TX_32X32);
        let ref_type = usize::from(b.is_inter);
        let probs = &self.probs.coef[tx_sz][sub][ref_type];
        let counts_token = &mut self.counts.token[tx_sz][sub][ref_type];
        let counts_more = &mut self.counts.more_coefs[tx_sz][sub][ref_type];
        let n = 4usize << tx_sz;
        let coefs = &mut self.tokens.coefs;
        let cache = &mut self.tokens.cache;

        // The context of the first coefficient: whether the blocks above
        // and to the left had any.
        let max_x4 = (2 * self.mi_cols) >> sub;
        let max_y4 = (2 * self.mi_rows) >> sub;
        let (x4, y4) = (start_x >> 2, start_y >> 2);
        let (mut above, mut left) = (0u8, 0u8);
        for i in 0..1usize << tx_sz {
            if x4 + i < max_x4 {
                above |= self.above_nonzero[plane][x4 + i];
            }
            if y4 + i < max_y4 {
                left |= self.left_nonzero[plane][(y4 + i) & 15];
            }
        }
        let mut ctx = usize::from(above + left);

        let mut check_eob = true;
        let mut c = 0;
        // The last row holding a coefficient.
        let mut last_row = 0;
        while c < seg_eob {
            let pos = usize::from(scan[c]);
            let band = usize::from(if tx_sz == TX_4X4 {
                COEFBAND_4X4[c]
            } else {
                COEFBAND_8X8PLUS[c]
            });
            if c > 0 {
                let (i, j) = (pos / n, pos % n);
                let (nb0, nb1) = if i > 0 && j > 0 {
                    let a = (i - 1) * n + j;
                    let a2 = i * n + j - 1;
                    match tx_type {
                        DCT_ADST => (a, a),
                        ADST_DCT => (a2, a2),
                        _ => (a, a2),
                    }
                } else if i > 0 {
                    ((i - 1) * n + j, (i - 1) * n + j)
                } else {
                    (i * n + j - 1, i * n + j - 1)
                };
                ctx = usize::from((1 + cache[nb0] + cache[nb1]) >> 1);
            }
            let p = &probs[band][ctx];
            if check_eob {
                let more = d.read(p[0]);
                counts_more[band][ctx][usize::from(more)] += 1;
                if !more {
                    break;
                }
            }
            // The token tree of section 9.3.1, with the probabilities of
            // its later nodes from the Pareto table.
            if !d.read(p[1]) {
                counts_token[band][ctx][0] += 1;
                cache[pos] = 0;
                coefs[pos] = 0;
                check_eob = false;
                c += 1;
                continue;
            }

            let token = if !d.read(p[2]) {
                counts_token[band][ctx][1] += 1;
                1
            } else {
                counts_token[band][ctx][2] += 1;
                let pareto = &self.pareto[usize::from(p[2])];
                if !d.read(pareto[0]) {
                    if !d.read(pareto[1]) {
                        2
                    } else if !d.read(pareto[2]) {
                        3
                    } else {
                        4
                    }
                } else if !d.read(pareto[3]) {
                    if !d.read(pareto[4]) { 5 } else { 6 }
                } else if !d.read(pareto[5]) {
                    if !d.read(pareto[6]) { 7 } else { 8 }
                } else if !d.read(pareto[7]) {
                    9
                } else {
                    10
                }
            };
            cache[pos] = ENERGY_CLASS[token];
            // read_coef
            let [cat, num_extra, base] = EXTRA_BITS[token];
            let mut coef = i32::from(base);
            for e in 0..usize::from(num_extra) {
                let bit = d.read(CAT_PROBS[usize::from(cat)][e]);
                coef += i32::from(bit) << (usize::from(num_extra) - 1 - e);
            }
            let q = if pos == 0 { dc_q } else { ac_q };
            let value = recon::fits((coef.wrapping_mul(q)) >> dq_shift);
            coefs[pos] = if d.read(128) { -value } else { value };
            last_row = last_row.max(pos / n);
            check_eob = true;
            c += 1;
        }
        let nonzero = c > 0;
        self.b.eob_total += u32::from(nonzero);
        for &pos in &scan[c..seg_eob] {
            coefs[usize::from(pos)] = 0;
        }
        if nonzero {
            let log2 = tx_sz + 2;
            recon::inverse_transform(
                &mut coefs[..n * n],
                log2,
                tx_type,
                self.h.lossless,
                last_row + 1,
            );
            recon::add_residual(
                &mut self.cur.planes[plane],
                start_x,
                start_y,
                n,
                &coefs[..n * n],
            );
        }
        #[cfg(feature = "generate")]
        d.calm(false);
        nonzero
    }

    // ---- Inter prediction (section 8.5.2) ----

    fn predict_inter(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        block_idx: usize,
    ) {
        let b = &self.b;
        let is_compound = b.ref_frame[1] > NONE;
        let sub = u32::from(plane > 0);
        let mut preds = [[0u8; 64 * 64]; 2];
        for list in 0..1 + usize::from(is_compound) {
            // 8.5.2.1: the motion vector.
            let mvs = &b.block_mvs[list];
            let mv = if plane == 0 || b.size >= BLOCK_8X8 {
                [i32::from(mvs[block_idx].row), i32::from(mvs[block_idx].col)]
            } else {
                let sum = |f: fn(&Mv) -> i16| -> i32 { mvs.iter().map(|m| i32::from(f(m))).sum() };
                let q4 = |v: i32| (if v < 0 { v - 2 } else { v + 2 }) / 4;
                [q4(sum(|m| m.row)), q4(sum(|m| m.col))]
            };
            // 8.5.2.2: clamping.
            let bh = NUM_8X8_HIGH[b.size] as i32;
            let bw = NUM_8X8_WIDE[b.size] as i32;
            let (mi_row, mi_col) = (b.mi_row as i32, b.mi_col as i32);
            let to_top = -((mi_row * 8) * 16) >> sub;
            let to_bottom = (((self.mi_rows as i32 - bh - mi_row) * 8) * 16) >> sub;
            let to_left = -((mi_col * 8) * 16) >> sub;
            let to_right = (((self.mi_cols as i32 - bw - mi_col) * 8) * 16) >> sub;
            let spel_left = (INTERP_EXTEND + ((bw * 8) >> sub)) << 4;
            let spel_right = spel_left - 16;
            let spel_top = (INTERP_EXTEND + ((bh * 8) >> sub)) << 4;
            let spel_bottom = spel_top - 16;
            let clamped = [
                ((2 * mv[0]) >> sub).clamp(to_top - spel_top, to_bottom + spel_bottom),
                ((2 * mv[1]) >> sub).clamp(to_left - spel_left, to_right + spel_right),
            ];
            // 8.5.2.3: scaling to the reference's size.
            let Some(reference) = &self.refs[(b.ref_frame[list] - LAST_FRAME) as usize] else {
                return;
            };
            let (xs, ys) = (i64::from(reference.x_scale), i64::from(reference.y_scale));
            let (x, y) = (x as i64, y as i64);
            let base_x = (x * xs) >> REF_SCALE_SHIFT;
            let base_y = (y * ys) >> REF_SCALE_SHIFT;
            let luma_x = x << sub;
            let luma_y = y << sub;
            let frac_x = ((16 * luma_x * xs) >> REF_SCALE_SHIFT) & 15;
            let frac_y = ((16 * luma_y * ys) >> REF_SCALE_SHIFT) & 15;
            let dx = ((i64::from(clamped[1]) * xs) >> REF_SCALE_SHIFT) + frac_x;
            let dy = ((i64::from(clamped[0]) * ys) >> REF_SCALE_SHIFT) + frac_y;
            let step_x = ((16 * xs) >> REF_SCALE_SHIFT) as i32;
            let step_y = ((16 * ys) >> REF_SCALE_SHIFT) as i32;
            let start_x = ((base_x << 4) + dx) as i32;
            let start_y = ((base_y << 4) + dy) as i32;
            recon::predict_inter(
                &reference.frame.planes[plane],
                start_x,
                start_y,
                step_x,
                step_y,
                w,
                h,
                b.interp_filter,
                &mut preds[list],
            );
        }
        let out = &mut self.cur.planes[plane];
        for i in 0..h {
            let at = (y + i) * out.stride + x;
            let row = &mut out.data[at..at + w];
            if is_compound {
                for (j, p) in row.iter_mut().enumerate() {
                    let k = i * w + j;
                    *p = ((u16::from(preds[0][k]) + u16::from(preds[1][k]) + 1) >> 1) as u8;
                }
            } else {
                row.copy_from_slice(&preds[0][i * w..(i + 1) * w]);
            }
        }
    }
}

/// Section 6.5.13.
fn use_mv_hp(mv: Mv) -> bool {
    (i32::from(mv.row).abs() >> 3) < COMPANDED_MVREF_THRESH
        && (i32::from(mv.col).abs() >> 3) < COMPANDED_MVREF_THRESH
}
