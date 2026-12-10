//! Writing streams, for tests (the `generate` feature).
//!
//! The reference encoder uses only part of the format: no rows of tiles,
//! no frames predicted from a picture of another size, hardly any of the
//! per-segment settings. To check those parts against the reference
//! decoder all the same, the decoder here is run "backwards": the header
//! of a frame is made up within the format's rules, and then the frame is
//! decoded from bits that are made up one by one as the decoder asks for
//! them. Every bit is recorded with the probability it was asked with,
//! and the Boolean encoder turns that record into the data that says the
//! same. What comes out is a valid stream of noise that wanders through
//! the whole format, and whatever this decoder got wrong in reading it,
//! another decoder will read differently.
//!
//! The format forbids streams whose numbers overflow (transforms, motion
//! vectors); decoders may differ on those. A frame that would be such a
//! stream is thrown away and made again, more calmly.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use crate::bits::{BitWriter, Rng, Script};
use crate::consts::*;
use crate::{Decoder, Frame, recon};

/// A frame being written: what its made-up bits follow, and its coded
/// parts (the compressed header, then each tile).
pub struct Made {
    rng: Rng,
    cap: u32,
    floor: u32,
    wild: u32,
    pub parts: Vec<Vec<u8>>,
}

impl Made {
    pub fn script(&mut self) -> Script {
        let seed = u64::from(self.rng.bits()) << 32 | u64::from(self.rng.bits());
        Script::new(Rng::new(seed), self.cap, self.floor, self.wild)
    }
}

/// The uncompressed header of a frame to write (section 6.2), field by
/// field.
#[derive(Default)]
struct Plan {
    show_existing: Option<u32>,
    key_frame: bool,
    show_frame: bool,
    error_resilient: bool,
    intra_only: bool,
    reset_frame_context: u32,
    color_space: u32,
    full_range: bool,
    refresh: u32,
    ref_idx: [u32; 3],
    sign_bias: [bool; 3],
    /// The reference the size is taken from, if any.
    found_ref: Option<usize>,
    size: (u32, u32),
    render: Option<(u32, u32)>,
    allow_hp: bool,
    /// The interpolation filter as written; `None` for one per block.
    filter: Option<u32>,
    refresh_frame_context: bool,
    frame_parallel: bool,
    frame_context_idx: u32,
    lf_level: u32,
    lf_sharpness: u32,
    lf_delta_enabled: bool,
    lf_delta_update: bool,
    lf_ref_deltas: [Option<i32>; 4],
    lf_mode_deltas: [Option<i32>; 2],
    base_q: u32,
    delta_q: [i32; 3],
    seg_enabled: bool,
    seg_update_map: bool,
    seg_tree_probs: [Option<u32>; 7],
    seg_temporal: bool,
    seg_pred_probs: [Option<u32>; 3],
    seg_update_data: bool,
    seg_abs: bool,
    seg_features: [[Option<i32>; 4]; 8],
    tile_cols_log2: u32,
    tile_rows_log2: u32,
    /// Not in the header: whether the frame's coefficients are to be
    /// many and large (a busy picture) instead of few and small.
    busy: bool,
}

/// The least and most `tile_cols_log2` for a width (section 6.2.13).
fn tile_cols_limits(width: u32) -> (u32, u32) {
    let sb64_cols = (width as usize + 63) >> 6;
    let mut min = 0;
    while (MAX_TILE_WIDTH_B64 << min) < sb64_cols {
        min += 1;
    }
    let mut max = 1;
    while (sb64_cols >> max) >= MIN_TILE_WIDTH_B64 {
        max += 1;
    }
    (min, max - 1)
}

fn random_size(rng: &mut Rng) -> (u32, u32) {
    match rng.below(12) {
        0 => (rng.range(1, 16), rng.range(1, 16)),
        1..=6 => (rng.range(16, 96), rng.range(16, 96)),
        7..=9 => (rng.range(64, 200), rng.range(64, 136)),
        // Wide enough for columns of tiles.
        _ => (rng.range(512, 800), rng.range(8, 80)),
    }
}

impl Plan {
    fn random(decoder: &Decoder, rng: &mut Rng, attempt: u32) -> Self {
        let mut p = Plan::default();
        let first = decoder.refs.iter().any(|r| r.is_none());
        let kind = if first { 0 } else { rng.below(100) };
        if (6..13).contains(&kind) {
            p.show_existing = Some(rng.below(8));
            return p;
        }
        p.key_frame = kind < 6;
        p.intra_only = !p.key_frame && kind < 24;
        p.show_frame = !p.intra_only && rng.chance(if p.key_frame { 9 } else { 8 }, 10);
        p.error_resilient = rng.chance(1, 8);
        p.reset_frame_context = rng.below(4);
        p.color_space = rng.below(7);
        p.full_range = rng.chance(1, 2);
        p.refresh = if rng.chance(1, 3) {
            1 << rng.below(8)
        } else {
            rng.below(256)
        };
        let sizes = decoder.ref_sizes;
        if p.key_frame || p.intra_only {
            p.size = random_size(rng);
        } else {
            for i in 0..3 {
                p.ref_idx[i] = rng.below(8);
                p.sign_bias[i] = rng.chance(1, 2);
            }
            if rng.chance(1, 2) {
                p.sign_bias = [false; 3];
            }
            let refs = p.ref_idx.map(|i| sizes[i as usize]);
            p.found_ref = Some(rng.below(3) as usize);
            if rng.chance(3, 10) && attempt < 6 {
                // A size of its own, such that every reference can be
                // predicted from: none more than twice as large, none
                // less than a sixteenth.
                let span = |f: fn(&(usize, usize)) -> usize, rng: &mut Rng| -> Option<u32> {
                    let largest = refs.iter().map(f).max().unwrap_or(1) as u32;
                    let smallest = refs.iter().map(f).min().unwrap_or(1) as u32;
                    let (low, high) = (largest.div_ceil(2).max(1), (16 * smallest).min(800));
                    if low > high {
                        return None;
                    }
                    Some(if rng.chance(1, 2) {
                        // Near a reference's own size.
                        (smallest + rng.below(9)).saturating_sub(4).clamp(low, high)
                    } else {
                        rng.range(low, high.min(low * 4))
                    })
                };
                if let (Some(w), Some(h)) = (span(|s| s.0, rng), span(|s| s.1, rng)) {
                    p.found_ref = None;
                    p.size = (w, h);
                }
            }
            if let Some(i) = p.found_ref {
                p.size = (refs[i].0 as u32, refs[i].1 as u32);
            }
            p.allow_hp = rng.chance(1, 2);
            p.filter = if rng.chance(2, 5) {
                None
            } else {
                Some(rng.below(4))
            };
        }
        if rng.chance(1, 4) {
            p.render = Some((rng.range(1, 400), rng.range(1, 400)));
        }
        p.refresh_frame_context = rng.chance(7, 10);
        p.frame_parallel = rng.chance(2, 5);
        p.frame_context_idx = rng.below(4);

        p.lf_level = if rng.chance(1, 5) { 0 } else { rng.below(64) };
        p.lf_sharpness = if rng.chance(3, 5) { 0 } else { rng.below(8) };
        p.lf_delta_enabled = rng.chance(7, 10);
        p.lf_delta_update = rng.chance(2, 5);
        let delta = |rng: &mut Rng, wide: i32| -> Option<i32> {
            rng.chance(1, 2).then(|| {
                let reach = if rng.chance(1, 5) { wide } else { wide / 6 };
                rng.range(0, 2 * reach as u32) as i32 - reach
            })
        };
        for d in &mut p.lf_ref_deltas {
            *d = delta(rng, 63);
        }
        for d in &mut p.lf_mode_deltas {
            *d = delta(rng, 63);
        }

        // Large quantisers make made-up coefficients overflow, so later
        // attempts keep them small.
        p.base_q = match rng.below(10) {
            0 => 0,
            1..=5 => rng.range(1, 60),
            6..=8 => rng.range(60, 160),
            _ => rng.range(160, 255),
        };
        if attempt >= 3 {
            p.base_q = p.base_q.min(40);
        }
        // Many coefficients only fit the transforms at small steps.
        p.busy = attempt < 3 && rng.chance(1, 2);
        if p.busy {
            p.base_q = p.base_q.min(rng.range(4, 48));
        }
        if rng.chance(2, 5) {
            for d in &mut p.delta_q {
                *d = delta(rng, 15).unwrap_or(0);
            }
        }

        p.seg_enabled = rng.chance(2, 5);
        p.seg_update_map = rng.chance(7, 10);
        for prob in &mut p.seg_tree_probs {
            *prob = rng.chance(3, 5).then(|| rng.range(1, 255));
        }
        p.seg_temporal = rng.chance(1, 2);
        for prob in &mut p.seg_pred_probs {
            *prob = rng.chance(3, 5).then(|| rng.range(1, 255));
        }
        p.seg_update_data = rng.chance(3, 5);
        p.seg_abs = rng.chance(3, 10);
        let abs = p.seg_abs;
        for features in &mut p.seg_features {
            let signed = |v: Option<i32>, rng: &mut Rng| -> Option<i32> {
                // Absolute values carry no sign (section 7.2.10).
                v.map(|v| {
                    if abs || rng.chance(1, 2) {
                        v.abs()
                    } else {
                        -v.abs()
                    }
                })
            };
            let reach = if rng.chance(1, 4) {
                (256, 64)
            } else {
                (40, 20)
            };
            features[SEG_LVL_ALT_Q] =
                signed(rng.chance(2, 5).then(|| rng.below(reach.0) as i32), rng);
            features[SEG_LVL_ALT_L] =
                signed(rng.chance(2, 5).then(|| rng.below(reach.1) as i32), rng);
            features[SEG_LVL_REF_FRAME] = rng.chance(1, 7).then(|| rng.below(4) as i32);
            // A segment that skips may not hold blocks under 8x8, which
            // made-up partitions seldom respect: rare, and not at all
            // once attempts have failed.
            features[SEG_LVL_SKIP] = (attempt < 2 && rng.chance(1, 12)).then_some(0);
        }

        let (min, max) = tile_cols_limits(p.size.0);
        p.tile_cols_log2 = rng.range(min, max);
        p.tile_rows_log2 = if rng.chance(3, 5) { 0 } else { rng.range(1, 2) };
        p
    }

    /// The header's bytes, saying the compressed header is `header_size`
    /// bytes.
    fn write(&self, header_size: usize) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(2, 2); // frame_marker
        w.put(0, 2); // profile 0
        w.flag(self.show_existing.is_some());
        if let Some(slot) = self.show_existing {
            w.put(slot, 3);
            return w.bytes;
        }
        w.flag(!self.key_frame);
        w.flag(self.show_frame);
        w.flag(self.error_resilient);
        let sync = |w: &mut BitWriter| w.put(0x49_83_42, 24);
        let size = |w: &mut BitWriter| {
            w.put(self.size.0 - 1, 16);
            w.put(self.size.1 - 1, 16);
        };
        let render = |w: &mut BitWriter| {
            w.flag(self.render.is_some());
            if let Some((rw, rh)) = self.render {
                w.put(rw - 1, 16);
                w.put(rh - 1, 16);
            }
        };
        if self.key_frame {
            sync(&mut w);
            w.put(self.color_space, 3);
            w.flag(self.full_range);
            size(&mut w);
            render(&mut w);
        } else {
            if !self.show_frame {
                w.flag(self.intra_only);
            }
            if !self.error_resilient {
                w.put(self.reset_frame_context, 2);
            }
            if self.intra_only {
                sync(&mut w);
                w.put(self.refresh, 8);
                size(&mut w);
                render(&mut w);
            } else {
                w.put(self.refresh, 8);
                for i in 0..3 {
                    w.put(self.ref_idx[i], 3);
                    w.flag(self.sign_bias[i]);
                }
                match self.found_ref {
                    Some(i) => {
                        for _ in 0..i {
                            w.flag(false);
                        }
                        w.flag(true);
                    }
                    None => {
                        w.put(0, 3);
                        size(&mut w);
                    }
                }
                render(&mut w);
                w.flag(self.allow_hp);
                w.flag(self.filter.is_none());
                if let Some(filter) = self.filter {
                    w.put(filter, 2);
                }
            }
        }
        if !self.error_resilient {
            w.flag(self.refresh_frame_context);
            w.flag(self.frame_parallel);
        }
        w.put(self.frame_context_idx, 2);

        w.put(self.lf_level, 6);
        w.put(self.lf_sharpness, 3);
        w.flag(self.lf_delta_enabled);
        if self.lf_delta_enabled {
            w.flag(self.lf_delta_update);
            if self.lf_delta_update {
                for d in self.lf_ref_deltas.iter().chain(&self.lf_mode_deltas) {
                    w.flag(d.is_some());
                    if let Some(d) = d {
                        w.signed(*d, 6);
                    }
                }
            }
        }

        w.put(self.base_q, 8);
        for d in self.delta_q {
            w.flag(d != 0);
            if d != 0 {
                w.signed(d, 4);
            }
        }

        w.flag(self.seg_enabled);
        if self.seg_enabled {
            w.flag(self.seg_update_map);
            if self.seg_update_map {
                let prob = |w: &mut BitWriter, p: &Option<u32>| {
                    w.flag(p.is_some());
                    if let Some(p) = p {
                        w.put(*p, 8);
                    }
                };
                for p in &self.seg_tree_probs {
                    prob(&mut w, p);
                }
                w.flag(self.seg_temporal);
                if self.seg_temporal {
                    for p in &self.seg_pred_probs {
                        prob(&mut w, p);
                    }
                }
            }
            w.flag(self.seg_update_data);
            if self.seg_update_data {
                w.flag(self.seg_abs);
                for features in &self.seg_features {
                    for (j, feature) in features.iter().enumerate() {
                        w.flag(feature.is_some());
                        if let Some(value) = feature {
                            w.put(value.unsigned_abs(), SEGMENTATION_FEATURE_BITS[j]);
                            if SEGMENTATION_FEATURE_SIGNED[j] {
                                w.flag(*value < 0);
                            }
                        }
                    }
                }
            }
        }

        let (min, max) = tile_cols_limits(self.size.0);
        for _ in min..self.tile_cols_log2 {
            w.flag(true);
        }
        if self.tile_cols_log2 < max {
            w.flag(false);
        }
        w.flag(self.tile_rows_log2 > 0);
        if self.tile_rows_log2 > 0 {
            w.flag(self.tile_rows_log2 > 1);
        }
        w.put(header_size as u32, 16);
        w.bytes
    }
}

impl Decoder {
    /// Makes up one more frame of a stream, decodes it, and returns its
    /// data: [`Decoder::decode`] on a fresh decoder, given the returned
    /// frames in order, shows the same pictures as were added to `shown`
    /// here.
    pub fn generate(&mut self, rng: &mut Rng, shown: &mut Vec<Arc<Frame>>) -> Vec<u8> {
        for attempt in 0u32.. {
            let plan = Plan::random(self, rng, attempt);
            let before = self.clone();
            let shown_before = shown.len();
            let header = plan.write(1);
            let calm = attempt.min(5) as usize;
            let mut made = Made {
                rng: Rng::new(u64::from(rng.bits()) << 32 | u64::from(rng.bits())),
                cap: if plan.busy {
                    160
                } else {
                    [90, 60, 40, 25, 15, 8][calm]
                },
                floor: if plan.busy {
                    [56, 40, 28][calm.min(2)]
                } else {
                    0
                },
                wild: [2, 1, 1, 0, 0, 0][calm],
                parts: Vec::new(),
            };
            recon::OUT_OF_RANGE.store(false, Ordering::Relaxed);
            let result = self.frame(&header, shown, Some(&mut made));
            if result.is_ok() && !recon::OUT_OF_RANGE.load(Ordering::Relaxed) {
                if plan.show_existing.is_some() {
                    return header;
                }
                let mut parts = made.parts.into_iter();
                let compressed = parts.next().unwrap_or_default();
                if compressed.len() < 1 << 16 {
                    let mut out = plan.write(compressed.len());
                    out.extend_from_slice(&compressed);
                    let tiles: Vec<Vec<u8>> = parts.collect();
                    for (i, tile) in tiles.iter().enumerate() {
                        if i + 1 < tiles.len() {
                            out.extend_from_slice(&(tile.len() as u32).to_be_bytes());
                        }
                        out.extend_from_slice(tile);
                    }
                    return out;
                }
            }
            *self = before;
            shown.truncate(shown_before);
        }
        unreachable!()
    }
}

/// A made-up stream of `frames` frames from `seed`: its chunks as a
/// container would hold them (hidden frames packed with the next shown
/// one into a superframe, half of the time), and the pictures it shows.
pub fn stream(seed: u64, frames: usize) -> (Vec<Vec<u8>>, Vec<Arc<Frame>>, u32) {
    let mut rng = Rng::new(seed);
    let mut decoder = Decoder::new();
    let mut shown = Vec::new();
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut waiting: Vec<Vec<u8>> = Vec::new();
    for _ in 0..frames {
        let before = shown.len();
        let frame = decoder.generate(&mut rng, &mut shown);
        let is_shown = shown.len() > before;
        waiting.push(frame);
        let pack = rng.chance(1, 2);
        if !is_shown && pack && waiting.len() < 8 {
            continue;
        }
        if waiting.len() == 1 || !is_shown || !pack {
            chunks.append(&mut waiting);
            continue;
        }
        // Annex B: the frames, then their sizes between two marker bytes.
        let largest = waiting.iter().map(Vec::len).max().unwrap_or(0);
        let bytes = (1..=4).find(|n| largest < 1usize << (8 * n)).unwrap_or(4);
        let marker = 0xc0 | ((bytes as u8 - 1) << 3) | (waiting.len() as u8 - 1);
        let mut chunk: Vec<u8> = waiting.concat();
        chunk.push(marker);
        for frame in &waiting {
            chunk.extend_from_slice(&(frame.len() as u32).to_le_bytes()[..bytes]);
        }
        chunk.push(marker);
        chunks.push(chunk);
        waiting.clear();
    }
    chunks.append(&mut waiting);
    (chunks, shown, decoder.seen())
}
