//! The two headers of a frame: the uncompressed header (specification
//! section 6.2) and the compressed header (section 6.3).

use crate::Error;
use crate::bits::{BitReader, BoolDecoder};
use crate::consts::*;
use crate::probs::Probs;
use crate::tables::INV_MAP_TABLE;

/// Loop filter settings. The deltas are kept from frame to frame.
#[derive(Clone)]
pub struct LoopFilter {
    pub level: u8,
    pub sharpness: u8,
    pub delta_enabled: bool,
    pub ref_deltas: [i8; 4],
    pub mode_deltas: [i8; 2],
}

impl LoopFilter {
    pub fn new() -> Self {
        Self {
            level: 0,
            sharpness: 0,
            delta_enabled: true,
            ref_deltas: [1, 0, -1, -1],
            mode_deltas: [0, 0],
        }
    }
}

/// Segmentation settings. The features are kept from frame to frame.
#[derive(Clone)]
pub struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal_update: bool,
    pub tree_probs: [u8; 7],
    pub pred_probs: [u8; 3],
    pub abs_or_delta_update: bool,
    pub feature_enabled: [[bool; 4]; 8],
    pub feature_data: [[i16; 4]; 8],
}

impl Segmentation {
    pub fn new() -> Self {
        Self {
            enabled: false,
            update_map: false,
            temporal_update: false,
            tree_probs: [255; 7],
            pred_probs: [255; 3],
            abs_or_delta_update: false,
            feature_enabled: [[false; 4]; 8],
            feature_data: [[0; 4]; 8],
        }
    }

    /// `seg_feature_active` (section 6.4.9).
    #[inline]
    pub fn active(&self, segment: usize, feature: usize) -> bool {
        self.enabled && self.feature_enabled[segment][feature]
    }
}

/// What the uncompressed header says, with what the compressed header
/// adds at the end.
#[derive(Clone)]
pub struct Header {
    pub show_existing_frame: bool,
    pub frame_to_show: usize,
    pub key_frame: bool,
    pub show_frame: bool,
    pub error_resilient: bool,
    pub intra_only: bool,
    pub reset_frame_context: u8,
    pub refresh_frame_flags: u8,
    pub ref_frame_idx: [usize; 3],
    /// Indexed by reference frame (`LAST_FRAME`..).
    pub sign_bias: [bool; 4],
    pub allow_high_precision_mv: bool,
    pub interp_filter: u8,
    pub refresh_frame_context: bool,
    pub frame_parallel: bool,
    pub frame_context_idx: usize,
    pub width: usize,
    pub height: usize,
    pub render_width: usize,
    pub render_height: usize,
    pub color_space: u8,
    pub full_range: bool,
    pub base_q_idx: i32,
    pub delta_q_y_dc: i32,
    pub delta_q_uv_dc: i32,
    pub delta_q_uv_ac: i32,
    pub lossless: bool,
    pub tile_cols_log2: u32,
    pub tile_rows_log2: u32,
    /// Bytes of the compressed header.
    pub header_size: usize,
    /// Bytes of the uncompressed header.
    pub uncompressed_size: usize,
    /// Whether the frame size came from frame_size() or a reference.
    pub frame_is_intra: bool,
    // From the compressed header.
    pub tx_mode: usize,
    pub reference_mode: u8,
    pub comp_fixed_ref: i8,
    pub comp_var_ref: [i8; 2],
}

/// What a header needs from earlier frames and may change.
pub struct Kept<'a> {
    pub lf: &'a mut LoopFilter,
    pub seg: &'a mut Segmentation,
    /// Width and height in each reference slot (0 when empty).
    pub ref_sizes: &'a [(usize, usize); 8],
}

fn eof<T>(v: Option<T>) -> Result<T, Error> {
    v.ok_or(Error::Truncated)
}

/// Reads the uncompressed header. `reset` is set when the header called
/// `setup_past_independence`: the caller resets what it keeps.
pub fn uncompressed(data: &[u8], kept: &mut Kept, reset: &mut bool) -> Result<Header, Error> {
    let mut r = BitReader::new(data);
    let mut h = Header {
        show_existing_frame: false,
        frame_to_show: 0,
        key_frame: false,
        show_frame: true,
        error_resilient: false,
        intra_only: false,
        reset_frame_context: 0,
        refresh_frame_flags: 0,
        ref_frame_idx: [0; 3],
        sign_bias: [false; 4],
        allow_high_precision_mv: false,
        interp_filter: EIGHTTAP,
        refresh_frame_context: false,
        frame_parallel: true,
        frame_context_idx: 0,
        width: 0,
        height: 0,
        render_width: 0,
        render_height: 0,
        color_space: 2,
        full_range: false,
        base_q_idx: 0,
        delta_q_y_dc: 0,
        delta_q_uv_dc: 0,
        delta_q_uv_ac: 0,
        lossless: false,
        tile_cols_log2: 0,
        tile_rows_log2: 0,
        header_size: 0,
        uncompressed_size: 0,
        frame_is_intra: false,
        tx_mode: 0,
        reference_mode: SINGLE_REFERENCE,
        comp_fixed_ref: ALTREF_FRAME,
        comp_var_ref: [LAST_FRAME, GOLDEN_FRAME],
    };
    *reset = false;
    if eof(r.bits(2))? != 2 {
        return Err(Error::Invalid("frame marker"));
    }
    let profile_low = eof(r.bit())?;
    let profile_high = eof(r.bit())?;
    let profile = (profile_high << 1) + profile_low;
    if profile == 3 && eof(r.bit())? != 0 {
        return Err(Error::Invalid("reserved bit"));
    }
    if eof(r.bit())? == 1 {
        h.show_existing_frame = true;
        h.frame_to_show = eof(r.bits(3))? as usize;
        h.uncompressed_size = r.bytes_read();
        return Ok(h);
    }
    if profile != 0 {
        return Err(Error::Unsupported("profiles above 0 (not 8-bit 4:2:0)"));
    }
    h.key_frame = eof(r.bit())? == 0;
    h.show_frame = eof(r.bit())? == 1;
    h.error_resilient = eof(r.bit())? == 1;
    if h.key_frame {
        sync_code(&mut r)?;
        color_config(&mut r, &mut h)?;
        frame_size(&mut r, &mut h)?;
        render_size(&mut r, &mut h)?;
        h.refresh_frame_flags = 0xff;
        h.frame_is_intra = true;
    } else {
        h.intra_only = if h.show_frame {
            false
        } else {
            eof(r.bit())? == 1
        };
        h.frame_is_intra = h.intra_only;
        h.reset_frame_context = if h.error_resilient {
            0
        } else {
            eof(r.bits(2))? as u8
        };
        if h.intra_only {
            sync_code(&mut r)?;
            // Profile 0: BT.601, 4:2:0, 8 bits.
            h.color_space = 1;
            h.refresh_frame_flags = eof(r.bits(8))? as u8;
            frame_size(&mut r, &mut h)?;
            render_size(&mut r, &mut h)?;
        } else {
            h.refresh_frame_flags = eof(r.bits(8))? as u8;
            for i in 0..3 {
                h.ref_frame_idx[i] = eof(r.bits(3))? as usize;
                h.sign_bias[LAST_FRAME as usize + i] = eof(r.bit())? == 1;
            }
            // frame_size_with_refs
            let mut found = false;
            for i in 0..3 {
                if eof(r.bit())? == 1 {
                    let (w, hh) = kept.ref_sizes[h.ref_frame_idx[i]];
                    if w == 0 {
                        return Err(Error::Invalid("size from an empty reference"));
                    }
                    h.width = w;
                    h.height = hh;
                    found = true;
                    break;
                }
            }
            if !found {
                frame_size(&mut r, &mut h)?;
            }
            render_size(&mut r, &mut h)?;
            h.allow_high_precision_mv = eof(r.bit())? == 1;
            h.interp_filter = if eof(r.bit())? == 1 {
                SWITCHABLE
            } else {
                LITERAL_TO_TYPE[eof(r.bits(2))? as usize]
            };
        }
    }
    if h.error_resilient {
        h.refresh_frame_context = false;
        h.frame_parallel = true;
    } else {
        h.refresh_frame_context = eof(r.bit())? == 1;
        h.frame_parallel = eof(r.bit())? == 1;
    }
    h.frame_context_idx = eof(r.bits(2))? as usize;
    if h.frame_is_intra || h.error_resilient {
        // setup_past_independence: the caller resets probabilities and
        // the segmentation map; the kept settings are reset here.
        *reset = true;
        kept.seg.feature_enabled = [[false; 4]; 8];
        kept.seg.feature_data = [[0; 4]; 8];
        kept.seg.abs_or_delta_update = false;
        kept.lf.delta_enabled = true;
        kept.lf.ref_deltas = [1, 0, -1, -1];
        kept.lf.mode_deltas = [0, 0];
        h.sign_bias = [false; 4];
    }

    // loop_filter_params
    let lf = &mut *kept.lf;
    lf.level = eof(r.bits(6))? as u8;
    lf.sharpness = eof(r.bits(3))? as u8;
    lf.delta_enabled = eof(r.bit())? == 1;
    if lf.delta_enabled && eof(r.bit())? == 1 {
        for d in &mut lf.ref_deltas {
            if eof(r.bit())? == 1 {
                *d = eof(r.signed(6))? as i8;
            }
        }
        for d in &mut lf.mode_deltas {
            if eof(r.bit())? == 1 {
                *d = eof(r.signed(6))? as i8;
            }
        }
    }

    // quantization_params
    h.base_q_idx = eof(r.bits(8))? as i32;
    let delta_q = |r: &mut BitReader| -> Result<i32, Error> {
        if eof(r.bit())? == 1 {
            eof(r.signed(4))
        } else {
            Ok(0)
        }
    };
    h.delta_q_y_dc = delta_q(&mut r)?;
    h.delta_q_uv_dc = delta_q(&mut r)?;
    h.delta_q_uv_ac = delta_q(&mut r)?;
    h.lossless =
        h.base_q_idx == 0 && h.delta_q_y_dc == 0 && h.delta_q_uv_dc == 0 && h.delta_q_uv_ac == 0;

    // segmentation_params
    let seg = &mut *kept.seg;
    seg.update_map = false;
    seg.temporal_update = false;
    seg.enabled = eof(r.bit())? == 1;
    if seg.enabled {
        seg.update_map = eof(r.bit())? == 1;
        if seg.update_map {
            let prob = |r: &mut BitReader| -> Result<u8, Error> {
                if eof(r.bit())? == 1 {
                    Ok(eof(r.bits(8))? as u8)
                } else {
                    Ok(255)
                }
            };
            for p in &mut seg.tree_probs {
                *p = prob(&mut r)?;
            }
            seg.temporal_update = eof(r.bit())? == 1;
            for p in &mut seg.pred_probs {
                *p = if seg.temporal_update {
                    prob(&mut r)?
                } else {
                    255
                };
            }
        }
        if eof(r.bit())? == 1 {
            seg.abs_or_delta_update = eof(r.bit())? == 1;
            for i in 0..8 {
                for j in 0..4 {
                    let mut value = 0i16;
                    let enabled = eof(r.bit())? == 1;
                    seg.feature_enabled[i][j] = enabled;
                    if enabled {
                        value = eof(r.bits(SEGMENTATION_FEATURE_BITS[j]))? as i16;
                        if SEGMENTATION_FEATURE_SIGNED[j] && eof(r.bit())? == 1 {
                            value = -value;
                        }
                    }
                    seg.feature_data[i][j] = value;
                }
            }
        }
    }

    // tile_info
    let sb64_cols = (h.width + 63) >> 6;
    let mut min_log2 = 0;
    while (MAX_TILE_WIDTH_B64 << min_log2) < sb64_cols {
        min_log2 += 1;
    }
    let mut max_log2 = 1;
    while (sb64_cols >> max_log2) >= MIN_TILE_WIDTH_B64 {
        max_log2 += 1;
    }
    max_log2 -= 1;
    h.tile_cols_log2 = min_log2;
    while h.tile_cols_log2 < max_log2 {
        if eof(r.bit())? == 1 {
            h.tile_cols_log2 += 1;
        } else {
            break;
        }
    }
    h.tile_rows_log2 = eof(r.bit())?;
    if h.tile_rows_log2 == 1 {
        h.tile_rows_log2 += eof(r.bit())?;
    }
    h.header_size = eof(r.bits(16))? as usize;
    if h.header_size == 0 {
        return Err(Error::Invalid("empty compressed header"));
    }
    h.uncompressed_size = r.bytes_read();
    Ok(h)
}

fn sync_code(r: &mut BitReader) -> Result<(), Error> {
    if eof(r.bits(24))? != 0x49_83_42 {
        return Err(Error::Invalid("frame sync code"));
    }
    Ok(())
}

/// color_config for profile 0.
fn color_config(r: &mut BitReader, h: &mut Header) -> Result<(), Error> {
    h.color_space = eof(r.bits(3))? as u8;
    if h.color_space == 7 {
        return Err(Error::Invalid("RGB in profile 0"));
    }
    h.full_range = eof(r.bit())? == 1;
    Ok(())
}

fn frame_size(r: &mut BitReader, h: &mut Header) -> Result<(), Error> {
    h.width = eof(r.bits(16))? as usize + 1;
    h.height = eof(r.bits(16))? as usize + 1;
    Ok(())
}

fn render_size(r: &mut BitReader, h: &mut Header) -> Result<(), Error> {
    if eof(r.bit())? == 1 {
        h.render_width = eof(r.bits(16))? as usize + 1;
        h.render_height = eof(r.bits(16))? as usize + 1;
    } else {
        h.render_width = h.width;
        h.render_height = h.height;
    }
    Ok(())
}

/// Section 6.3.3 to 6.3.6: a probability with its coded change applied.
fn diff_update_prob(d: &mut BoolDecoder, prob: &mut u8) -> Result<(), Error> {
    if !d.read(252) {
        return Ok(());
    }
    // decode_term_subexp
    let delta = if !d.read(128) {
        d.literal(4)
    } else if !d.read(128) {
        d.literal(4) + 16
    } else if !d.read(128) {
        d.literal(5) + 32
    } else {
        let v = d.literal(7);
        if v < 65 {
            v + 64
        } else {
            (v << 1) - 1 + d.literal(1)
        }
    };
    if delta as usize >= INV_MAP_TABLE.len() {
        return Err(Error::Invalid("probability change out of range"));
    }
    // inv_remap_prob
    let v = i32::from(INV_MAP_TABLE[delta as usize]);
    let m = i32::from(*prob) - 1;
    let recenter = |v: i32, m: i32| -> i32 {
        if v > 2 * m {
            v
        } else if v & 1 == 1 {
            m - ((v + 1) >> 1)
        } else {
            m + (v >> 1)
        }
    };
    let out = if (m << 1) <= 255 {
        1 + recenter(v, m)
    } else {
        255 - recenter(v, 255 - 1 - m)
    };
    *prob = out.clamp(1, 255) as u8;
    Ok(())
}

fn update_mv_prob(d: &mut BoolDecoder, prob: &mut u8) {
    if d.read(252) {
        *prob = ((d.literal(7) << 1) | 1) as u8;
    }
}

/// Reads the compressed header: the transform mode, the reference mode,
/// and the changes to `probs`.
pub fn compressed(d: &mut BoolDecoder, h: &mut Header, probs: &mut Probs) -> Result<(), Error> {
    // read_tx_mode
    if h.lossless {
        h.tx_mode = ONLY_4X4;
    } else {
        h.tx_mode = d.literal(2) as usize;
        if h.tx_mode == ALLOW_32X32 {
            h.tx_mode += d.literal(1) as usize;
        }
    }
    if h.tx_mode == TX_MODE_SELECT {
        for i in 0..2 {
            diff_update_prob(d, &mut probs.tx[TX_8X8][i][0])?;
        }
        for i in 0..2 {
            for j in 0..2 {
                diff_update_prob(d, &mut probs.tx[TX_16X16][i][j])?;
            }
        }
        for i in 0..2 {
            for j in 0..3 {
                diff_update_prob(d, &mut probs.tx[TX_32X32][i][j])?;
            }
        }
    }
    // read_coef_probs
    let max_tx = TX_MODE_TO_BIGGEST_TX_SIZE[h.tx_mode];
    for tx in 0..=max_tx {
        if d.literal(1) == 1 {
            for i in 0..2 {
                for j in 0..2 {
                    for k in 0..6 {
                        let max_l = if k == 0 { 3 } else { 6 };
                        for l in 0..max_l {
                            for m in 0..3 {
                                diff_update_prob(d, &mut probs.coef[tx][i][j][k][l][m])?;
                            }
                        }
                    }
                }
            }
        }
    }
    for p in &mut probs.skip {
        diff_update_prob(d, p)?;
    }
    if h.frame_is_intra {
        return Ok(());
    }
    for row in &mut probs.inter_mode {
        for p in row {
            diff_update_prob(d, p)?;
        }
    }
    if h.interp_filter == SWITCHABLE {
        for row in &mut probs.interp_filter {
            for p in row {
                diff_update_prob(d, p)?;
            }
        }
    }
    for p in &mut probs.is_inter {
        diff_update_prob(d, p)?;
    }
    // frame_reference_mode
    let compound_allowed = (1..3).any(|i| h.sign_bias[i + 1] != h.sign_bias[1]);
    h.reference_mode = SINGLE_REFERENCE;
    if compound_allowed && d.literal(1) == 1 {
        h.reference_mode = if d.literal(1) == 0 {
            COMPOUND_REFERENCE
        } else {
            REFERENCE_MODE_SELECT
        };
        // setup_compound_reference_mode
        let bias = |f: i8| h.sign_bias[f as usize];
        if bias(LAST_FRAME) == bias(GOLDEN_FRAME) {
            h.comp_fixed_ref = ALTREF_FRAME;
            h.comp_var_ref = [LAST_FRAME, GOLDEN_FRAME];
        } else if bias(LAST_FRAME) == bias(ALTREF_FRAME) {
            h.comp_fixed_ref = GOLDEN_FRAME;
            h.comp_var_ref = [LAST_FRAME, ALTREF_FRAME];
        } else {
            h.comp_fixed_ref = LAST_FRAME;
            h.comp_var_ref = [GOLDEN_FRAME, ALTREF_FRAME];
        }
    }
    // frame_reference_mode_probs
    if h.reference_mode == REFERENCE_MODE_SELECT {
        for p in &mut probs.comp_mode {
            diff_update_prob(d, p)?;
        }
    }
    if h.reference_mode != COMPOUND_REFERENCE {
        for row in &mut probs.single_ref {
            diff_update_prob(d, &mut row[0])?;
            diff_update_prob(d, &mut row[1])?;
        }
    }
    if h.reference_mode != SINGLE_REFERENCE {
        for p in &mut probs.comp_ref {
            diff_update_prob(d, p)?;
        }
    }
    for row in &mut probs.y_mode {
        for p in row {
            diff_update_prob(d, p)?;
        }
    }
    for row in &mut probs.partition {
        for p in row {
            diff_update_prob(d, p)?;
        }
    }
    // mv_probs
    for p in &mut probs.mv_joint {
        update_mv_prob(d, p);
    }
    for i in 0..2 {
        update_mv_prob(d, &mut probs.mv_sign[i]);
        for p in &mut probs.mv_class[i] {
            update_mv_prob(d, p);
        }
        update_mv_prob(d, &mut probs.mv_class0_bit[i]);
        for p in &mut probs.mv_bits[i] {
            update_mv_prob(d, p);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            for p in &mut probs.mv_class0_fr[i][j] {
                update_mv_prob(d, p);
            }
        }
        for p in &mut probs.mv_fr[i] {
            update_mv_prob(d, p);
        }
    }
    if h.allow_high_precision_mv {
        for i in 0..2 {
            update_mv_prob(d, &mut probs.mv_class0_hp[i]);
            update_mv_prob(d, &mut probs.mv_hp[i]);
        }
    }
    Ok(())
}
