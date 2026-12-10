//! A VP9 video decoder, written from the format's specification ("VP9
//! Bitstream & Decoding Process Specification", version 0.6) with no code
//! from any other decoder (docs/plans/media.md, stage V1).
//!
//! It decodes profile 0: 8-bit samples with chroma at half size both ways
//! (4:2:0), which is what sites send to ordinary screens.
//!
//! ```ignore
//! let mut decoder = vros_vp9::Decoder::new();
//! let mut shown = Vec::new();
//! for chunk in chunks_of_the_container {
//!     decoder.decode(chunk, &mut shown)?;
//!     for frame in shown.drain(..) { /* a picture, in display order */ }
//! }
//! ```
//!
//! Every frame is checked sample for sample against the reference decoder
//! on the clips in `tests/` (see the README there).

#![no_std]
#![forbid(unsafe_code)]
// The code follows the specification's tables and loops index by index, so
// that each line can be read against the section it names.
#![allow(clippy::needless_range_loop)]

extern crate alloc;

mod bits;
mod consts;
mod frame;
#[cfg(feature = "generate")]
mod generate;
mod header;
pub mod ivf;
mod loopfilter;
mod probs;
mod recon;
mod tables;
#[cfg(test)]
mod tests;
mod tile;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use bits::BoolDecoder;
use consts::*;
use frame::Mi;
use header::{Kept, LoopFilter, Segmentation};
use probs::{Counts, Probs};
use tile::{Reference, Setup, TileDecoder};

#[cfg(feature = "generate")]
pub use bits::Rng;
pub use frame::{Frame, Plane};
#[cfg(feature = "generate")]
pub use generate::stream as made_stream;

/// Why a chunk could not be decoded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The data ends before the frame does.
    Truncated,
    /// The data breaks a rule of the format.
    Invalid(&'static str),
    /// The data uses a part of the format this decoder does not have.
    Unsupported(&'static str),
    /// The picture is larger than the decoder was told to accept.
    TooLarge,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Truncated => f.write_str("the video data ends too early"),
            Error::Invalid(what) => write!(f, "the video data is damaged ({what})"),
            Error::Unsupported(what) => {
                write!(f, "this kind of VP9 video is not supported: {what}")
            }
            Error::TooLarge => f.write_str("the picture is too large"),
        }
    }
}

impl core::error::Error for Error {}

/// Parts of the format, as bits of [`Decoder::seen`]: which of them the
/// frames decoded so far used. The tests use it to show that the clips
/// they compare with the reference decoder reach every part.
pub mod seen {
    pub const KEY_FRAME: u32 = 1 << 0;
    pub const INTER_FRAME: u32 = 1 << 1;
    pub const INTRA_ONLY_FRAME: u32 = 1 << 2;
    pub const HIDDEN_FRAME: u32 = 1 << 3;
    pub const SHOW_EXISTING: u32 = 1 << 4;
    pub const ERROR_RESILIENT: u32 = 1 << 5;
    /// Probabilities adapted after the frame.
    pub const ADAPTATION: u32 = 1 << 6;
    pub const LOSSLESS: u32 = 1 << 7;
    pub const SEGMENTS: u32 = 1 << 8;
    pub const SEGMENTS_PREDICTED: u32 = 1 << 9;
    pub const SEGMENT_QUANTISER: u32 = 1 << 10;
    pub const SEGMENT_FILTER: u32 = 1 << 11;
    pub const SEGMENT_REFERENCE: u32 = 1 << 12;
    pub const SEGMENT_SKIP: u32 = 1 << 13;
    pub const TILE_COLUMNS: u32 = 1 << 14;
    pub const TILE_ROWS: u32 = 1 << 15;
    pub const SCALED_REFERENCE: u32 = 1 << 16;
    pub const COMPOUND: u32 = 1 << 17;
    pub const FILTER_REGULAR: u32 = 1 << 18;
    pub const FILTER_SMOOTH: u32 = 1 << 19;
    pub const FILTER_SHARP: u32 = 1 << 20;
    pub const FILTER_BILINEAR: u32 = 1 << 21;
    pub const TX_4X4_USED: u32 = 1 << 22;
    pub const TX_8X8_USED: u32 = 1 << 23;
    pub const TX_16X16_USED: u32 = 1 << 24;
    pub const TX_32X32_USED: u32 = 1 << 25;
    pub const SMALL_INTER: u32 = 1 << 26;
    pub const SMALL_INTRA: u32 = 1 << 27;
    pub const INTRA_IN_INTER: u32 = 1 << 28;
    pub const PREVIOUS_MOTION: u32 = 1 << 29;
    pub const SUPERFRAME: u32 = 1 << 30;
    pub const SIZE_CHANGE: u32 = 1 << 31;

    pub const NAMES: [&str; 32] = [
        "key frame",
        "inter frame",
        "intra-only frame",
        "hidden frame",
        "show existing frame",
        "error resilient",
        "adaptation",
        "lossless",
        "segments",
        "segments predicted",
        "segment quantiser",
        "segment filter",
        "segment reference",
        "segment skip",
        "tile columns",
        "tile rows",
        "scaled reference",
        "compound",
        "regular filter",
        "smooth filter",
        "sharp filter",
        "bilinear filter",
        "4x4 transform",
        "8x8 transform",
        "16x16 transform",
        "32x32 transform",
        "inter blocks under 8x8",
        "intra blocks under 8x8",
        "intra block in an inter frame",
        "motion of the frame before",
        "superframe",
        "size change without a key frame",
    ];
}

/// The most samples in a picture a decoder accepts unless told otherwise:
/// 8192 x 4320.
pub const PIXELS_MAX: usize = 8192 * 4320;

/// What a frame being written (the `generate` feature) is made from, and
/// its coded parts as they come to be. Without the feature there is no
/// such thing.
#[cfg(feature = "generate")]
use generate::Made;
#[cfg(not(feature = "generate"))]
type Made = core::convert::Infallible;

/// The decoder of one coded part: of `data`, or one that makes its bits
/// up when a frame is being written.
fn open<'d>(data: &'d [u8], made: &mut Option<&mut Made>) -> Option<BoolDecoder<'d>> {
    #[cfg(feature = "generate")]
    if let Some(made) = made {
        return Some(BoolDecoder::scripted(made.script()));
    }
    let _ = made;
    BoolDecoder::new(data)
}

/// Ends a coded part: when a frame is being written, keeps the part's
/// data.
fn close(d: BoolDecoder, made: &mut Option<&mut Made>) {
    #[cfg(feature = "generate")]
    if let Some(made) = made {
        made.parts.push(d.written());
        return;
    }
    let _ = (d, made);
}

/// A VP9 decoder: everything the format keeps from one frame to the next.
#[derive(Clone)]
pub struct Decoder {
    pixels_max: usize,
    /// The eight reference slots.
    refs: [Option<Arc<Frame>>; 8],
    ref_sizes: [(usize, usize); 8],
    /// The four saved sets of probabilities.
    saved: Box<[Probs; 4]>,
    lf: LoopFilter,
    seg: Segmentation,
    /// Per 8x8 block: the frame being decoded, and the one before it.
    mi: Vec<Mi>,
    prev_mi: Vec<Mi>,
    prev_segment_ids: Vec<u8>,
    mi_rows: usize,
    mi_cols: usize,
    /// The size, visibility and kind of the last decoded frame.
    last_size: (usize, usize),
    last_show_frame: bool,
    last_was_key: bool,
    pareto: Box<[[u8; 8]; 256]>,
    seen: u32,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self::with_limit(PIXELS_MAX)
    }

    /// A decoder that refuses pictures of more than `pixels_max` samples.
    pub fn with_limit(pixels_max: usize) -> Self {
        // Section 9.3.2: the probabilities of the larger tokens follow
        // from one probability by a fixed table.
        let mut pareto = Box::new([[0u8; 8]; 256]);
        for prob in 1..256usize {
            let x = (prob - 1) / 2;
            for node in 0..8 {
                let a = u16::from(tables::PARETO_TABLE[x][node]);
                pareto[prob][node] = if (prob - 1) & 1 == 1 {
                    ((a + u16::from(tables::PARETO_TABLE[x + 1][node])) >> 1) as u8
                } else {
                    a as u8
                };
            }
        }
        Self {
            pixels_max,
            refs: Default::default(),
            ref_sizes: [(0, 0); 8],
            saved: Box::new(core::array::from_fn(|_| Probs::default())),
            lf: LoopFilter::new(),
            seg: Segmentation::new(),
            mi: Vec::new(),
            prev_mi: Vec::new(),
            prev_segment_ids: Vec::new(),
            mi_rows: 0,
            mi_cols: 0,
            last_size: (0, 0),
            last_show_frame: false,
            last_was_key: false,
            pareto,
            seen: 0,
        }
    }

    /// Which parts of the format the frames so far used: bits of
    /// [`seen`].
    pub fn seen(&self) -> u32 {
        self.seen
    }

    /// Decodes one chunk as a container stores it: one frame, or several
    /// packed as a "superframe" (specification annex B). Every picture to
    /// show is added to `shown`, in order.
    ///
    /// After an error the decoder can go on with later chunks; pictures
    /// are right again from the next key frame.
    pub fn decode(&mut self, chunk: &[u8], shown: &mut Vec<Arc<Frame>>) -> Result<(), Error> {
        let Some(&last) = chunk.last() else {
            return Err(Error::Truncated);
        };
        if last & 0xe0 == 0xc0 {
            let size_bytes = usize::from((last >> 3) & 3) + 1;
            let frames = usize::from(last & 7) + 1;
            let index = 2 + frames * size_bytes;
            if chunk.len() >= index && chunk[chunk.len() - index] == last {
                self.seen |= seen::SUPERFRAME;
                let mut sizes = &chunk[chunk.len() - index + 1..chunk.len() - 1];
                let mut rest = &chunk[..chunk.len() - index];
                for _ in 0..frames {
                    let mut size = 0usize;
                    for (i, &b) in sizes[..size_bytes].iter().enumerate() {
                        size |= usize::from(b) << (8 * i);
                    }
                    sizes = &sizes[size_bytes..];
                    if size > rest.len() {
                        return Err(Error::Truncated);
                    }
                    let (frame, after) = rest.split_at(size);
                    rest = after;
                    // A frame of no bytes is a skipped frame.
                    if !frame.is_empty() {
                        self.frame(frame, shown, None)?;
                    }
                }
                return Ok(());
            }
        }
        self.frame(chunk, shown, None)
    }

    /// The parts of the format a frame's headers show.
    fn note_frame(&self, h: &header::Header, same_size: bool, prev_mvs: bool) -> u32 {
        use seen::*;
        let seg = &self.seg;
        let feature = |f: usize| seg.enabled && (0..8).any(|s| seg.feature_enabled[s][f]);
        let flags = [
            (h.key_frame, KEY_FRAME),
            (!h.frame_is_intra, INTER_FRAME),
            (h.intra_only, INTRA_ONLY_FRAME),
            (!h.show_frame, HIDDEN_FRAME),
            (h.error_resilient, ERROR_RESILIENT),
            (!h.error_resilient && !h.frame_parallel, ADAPTATION),
            (h.lossless, LOSSLESS),
            (seg.enabled, SEGMENTS),
            (seg.enabled && seg.temporal_update, SEGMENTS_PREDICTED),
            (feature(SEG_LVL_ALT_Q), SEGMENT_QUANTISER),
            (feature(SEG_LVL_ALT_L), SEGMENT_FILTER),
            (feature(SEG_LVL_REF_FRAME), SEGMENT_REFERENCE),
            (feature(SEG_LVL_SKIP), SEGMENT_SKIP),
            (h.tile_cols_log2 > 0, TILE_COLUMNS),
            (h.tile_rows_log2 > 0, TILE_ROWS),
            (prev_mvs, PREVIOUS_MOTION),
            (!same_size && !h.key_frame, SIZE_CHANGE),
        ];
        flags.iter().filter(|f| f.0).fold(0, |all, f| all | f.1)
    }

    /// Section 6.1: one frame. When a frame is being written (`made`),
    /// `data` is its uncompressed header alone.
    fn frame(
        &mut self,
        data: &[u8],
        shown: &mut Vec<Arc<Frame>>,
        mut made: Option<&mut Made>,
    ) -> Result<(), Error> {
        let mut reset = false;
        // The header changes the kept loop filter and segmentation
        // settings as it reads, so a header that fails half way must not
        // leave them changed.
        let mut lf = self.lf.clone();
        let mut seg = self.seg.clone();
        let mut h = header::uncompressed(
            data,
            &mut Kept {
                lf: &mut lf,
                seg: &mut seg,
                ref_sizes: &self.ref_sizes,
            },
            &mut reset,
        )?;
        if h.show_existing_frame {
            let frame = self.refs[h.frame_to_show]
                .as_ref()
                .ok_or(Error::Invalid("showing an empty reference"))?;
            shown.push(frame.clone());
            self.seen |= seen::SHOW_EXISTING;
            return Ok(());
        }
        if h.width
            .checked_mul(h.height)
            .is_none_or(|n| n > self.pixels_max)
        {
            return Err(Error::TooLarge);
        }
        let after_headers = h.uncompressed_size + h.header_size;
        if made.is_none() && after_headers > data.len() {
            return Err(Error::Truncated);
        }
        let (compressed, tile_data) = if made.is_none() {
            (
                &data[h.uncompressed_size..after_headers],
                &data[after_headers..],
            )
        } else {
            (&data[..0], &data[..0])
        };

        // The references of an inter frame.
        let mut refs: [Option<Reference>; 3] = [None, None, None];
        if !h.frame_is_intra {
            let mut any = false;
            for (i, out) in refs.iter_mut().enumerate() {
                let Some(frame) = &self.refs[h.ref_frame_idx[i]] else {
                    return Err(Error::Invalid("an empty reference"));
                };
                let (rw, rh) = (frame.width, frame.height);
                let usable = 2 * h.width >= rw
                    && 2 * h.height >= rh
                    && h.width <= 16 * rw
                    && h.height <= 16 * rh;
                any |= usable;
                *out = Some(Reference {
                    frame: frame.clone(),
                    x_scale: ((rw << REF_SCALE_SHIFT) / h.width) as i32,
                    y_scale: ((rh << REF_SCALE_SHIFT) / h.height) as i32,
                    usable,
                });
            }
            if !any {
                return Err(Error::Invalid("no reference of a usable size"));
            }
        }

        // From here the frame changes what is kept.
        self.lf = lf;
        self.seg = seg;
        let mi_cols = (h.width + 7) >> 3;
        let mi_rows = (h.height + 7) >> 3;
        let same_size = self.last_size == (h.width, h.height);
        // Section 7.2.6.
        if !same_size {
            self.mi_cols = mi_cols;
            self.mi_rows = mi_rows;
            self.mi = vec![Mi::default(); mi_rows * mi_cols];
            self.prev_mi = vec![Mi::default(); mi_rows * mi_cols];
            self.prev_segment_ids = vec![0; mi_rows * mi_cols];
        }
        let use_prev_frame_mvs =
            same_size && self.last_show_frame && !h.error_resilient && !h.frame_is_intra;
        let last_was_key = self.last_was_key;
        self.last_size = (h.width, h.height);
        self.last_show_frame = h.show_frame;
        self.last_was_key = h.key_frame;
        if reset {
            // setup_past_independence (section 7.2).
            self.prev_segment_ids.fill(0);
            let defaults = Probs::default();
            if h.key_frame || h.error_resilient || h.reset_frame_context == 3 {
                for saved in self.saved.iter_mut() {
                    *saved = defaults.clone();
                }
            } else if h.reset_frame_context == 2 {
                self.saved[h.frame_context_idx] = defaults;
            }
            h.frame_context_idx = 0;
        }

        // The compressed header: changes to the probabilities.
        let mut probs = self.saved[h.frame_context_idx].clone();
        let mut d = open(compressed, &mut made).ok_or(Error::Invalid("compressed header start"))?;
        header::compressed(&mut d, &mut h, &mut probs)?;
        close(d, &mut made);

        // Section 8.6.1: the quantiser steps of each segment.
        let mut quant = [[0i32; 4]; 8];
        for (segment, q) in quant.iter_mut().enumerate() {
            let mut index = h.base_q_idx;
            if self.seg.active(segment, SEG_LVL_ALT_Q) {
                let data = i32::from(self.seg.feature_data[segment][SEG_LVL_ALT_Q]);
                index = if self.seg.abs_or_delta_update {
                    data
                } else {
                    index + data
                };
                index = index.clamp(0, 255);
            }
            let dc = |i: i32| tables::DC_QLOOKUP[0][i.clamp(0, 255) as usize];
            let ac = |i: i32| tables::AC_QLOOKUP[0][i.clamp(0, 255) as usize];
            *q = [
                dc(index + h.delta_q_y_dc),
                ac(index),
                dc(index + h.delta_q_uv_dc),
                ac(index + h.delta_q_uv_ac),
            ];
        }

        // Section 6.4: the tiles.
        let mut cur = Frame::new(h.width, h.height);
        cur.render_width = h.render_width;
        cur.render_height = h.render_height;
        cur.color_space = h.color_space;
        cur.full_range = h.full_range;
        self.mi.fill(Mi::default());
        let mut counts = Box::new(Counts::default());
        {
            let mut tiles = TileDecoder::new(Setup {
                h: &h,
                seg: &self.seg,
                probs: &probs,
                counts: &mut counts,
                cur: &mut cur,
                refs: &refs,
                mi: &mut self.mi,
                prev_mi: &self.prev_mi,
                use_prev_frame_mvs,
                prev_segment_ids: &self.prev_segment_ids,
                mi_rows,
                mi_cols,
                quant,
                pareto: &self.pareto,
            });
            let tile_cols = 1usize << h.tile_cols_log2;
            let tile_rows = 1usize << h.tile_rows_log2;
            let offset = |n: usize, mis: usize, log2: u32| -> usize {
                let sbs = (mis + 7) >> 3;
                (((n * sbs) >> log2) << 3).min(mis)
            };
            let seen = &mut self.seen;
            let mut rest = tile_data;
            for tile_row in 0..tile_rows {
                for tile_col in 0..tile_cols {
                    let last = tile_row == tile_rows - 1 && tile_col == tile_cols - 1;
                    let tile = if last || made.is_some() {
                        rest
                    } else {
                        let Some((size, after)) = rest.split_first_chunk::<4>() else {
                            return Err(Error::Truncated);
                        };
                        let size = u32::from_be_bytes(*size) as usize;
                        if size > after.len() {
                            return Err(Error::Truncated);
                        }
                        let (tile, after) = after.split_at(size);
                        rest = after;
                        tile
                    };
                    let mut d = open(tile, &mut made).ok_or(Error::Invalid("tile start"))?;
                    tiles.decode_tile(
                        &mut d,
                        offset(tile_row, mi_rows, h.tile_rows_log2),
                        offset(tile_row + 1, mi_rows, h.tile_rows_log2),
                        offset(tile_col, mi_cols, h.tile_cols_log2),
                        offset(tile_col + 1, mi_cols, h.tile_cols_log2),
                    )?;
                    *seen |= tiles.seen;
                    close(d, &mut made);
                }
            }
        }

        self.seen |= self.note_frame(&h, same_size, use_prev_frame_mvs);

        // Section 8.8.
        if self.lf.level != 0 {
            loopfilter::filter_frame(&mut cur, &self.mi, mi_rows, mi_cols, &self.lf, &self.seg);
        }

        // Section 6.1.2: the probabilities learn from what was decoded.
        if !h.error_resilient && !h.frame_parallel {
            let before = &self.saved[h.frame_context_idx];
            let mut adapted = before.clone();
            adapted.tx = probs.tx;
            adapted.skip = probs.skip;
            adapted.adapt_coef(&counts, h.frame_is_intra, last_was_key);
            if !h.frame_is_intra {
                adapted.tx = before.tx;
                adapted.skip = before.skip;
                adapted.adapt_noncoef(
                    &counts,
                    h.interp_filter == SWITCHABLE,
                    h.tx_mode == TX_MODE_SELECT,
                    h.allow_high_precision_mv,
                );
            }
            probs = adapted;
        }
        if h.refresh_frame_context {
            self.saved[h.frame_context_idx] = probs;
        }

        // Section 8.1, step 3.
        if self.seg.enabled && self.seg.update_map {
            for (prev, mi) in self.prev_segment_ids.iter_mut().zip(&self.mi) {
                *prev = mi.segment_id;
            }
        }

        // Sections 8.9 and 8.10.
        let cur = Arc::new(cur);
        if h.show_frame {
            shown.push(cur.clone());
        }
        for i in 0..8 {
            if (h.refresh_frame_flags >> i) & 1 == 1 {
                self.refs[i] = Some(cur.clone());
                self.ref_sizes[i] = (h.width, h.height);
            }
        }
        core::mem::swap(&mut self.mi, &mut self.prev_mi);
        Ok(())
    }
}
