//! The probabilities syntax elements are decoded with, the counts of what
//! was decoded, and how the counts move the probabilities after a frame
//! (specification sections 8.3, 8.4 and 10.5).

use crate::consts::*;
use crate::tables::*;

/// `N` values for each transform size, plane type (luma or chroma),
/// reference type (intra or inter), band of the transform and context.
pub type Coef<T, const N: usize> = [[[[[[T; N]; 6]; 6]; 2]; 2]; 4];

/// One frame context: every probability table that is kept from frame to
/// frame.
#[derive(Clone)]
pub struct Probs {
    /// By largest transform size, context, tree node.
    pub tx: [[[u8; 3]; 2]; 4],
    /// By transform size, plane type, reference type, band, context, node.
    pub coef: Coef<u8, 3>,
    pub skip: [u8; 3],
    pub inter_mode: [[u8; 3]; 7],
    pub interp_filter: [[u8; 2]; 4],
    pub is_inter: [u8; 4],
    pub comp_mode: [u8; 5],
    pub single_ref: [[u8; 2]; 5],
    pub comp_ref: [u8; 5],
    pub y_mode: [[u8; 9]; 4],
    pub uv_mode: [[u8; 9]; 10],
    pub partition: [[u8; 3]; 16],
    pub mv_joint: [u8; 3],
    pub mv_sign: [u8; 2],
    pub mv_class: [[u8; 10]; 2],
    pub mv_class0_bit: [u8; 2],
    pub mv_bits: [[u8; 10]; 2],
    pub mv_class0_fr: [[[u8; 3]; 2]; 2],
    pub mv_fr: [[u8; 3]; 2],
    pub mv_class0_hp: [u8; 2],
    pub mv_hp: [u8; 2],
}

impl Default for Probs {
    /// The default tables of section 10.5.
    fn default() -> Self {
        Self {
            tx: DEFAULT_TX_PROBS,
            coef: DEFAULT_COEF_PROBS,
            skip: DEFAULT_SKIP_PROB,
            inter_mode: DEFAULT_INTER_MODE_PROBS,
            interp_filter: DEFAULT_INTERP_FILTER_PROBS,
            is_inter: DEFAULT_IS_INTER_PROB,
            comp_mode: DEFAULT_COMP_MODE_PROB,
            single_ref: DEFAULT_SINGLE_REF_PROB,
            comp_ref: DEFAULT_COMP_REF_PROB,
            y_mode: DEFAULT_Y_MODE_PROBS,
            uv_mode: DEFAULT_UV_MODE_PROBS,
            partition: DEFAULT_PARTITION_PROBS,
            mv_joint: DEFAULT_MV_JOINT_PROBS,
            mv_sign: DEFAULT_MV_SIGN_PROB,
            mv_class: DEFAULT_MV_CLASS_PROBS,
            mv_class0_bit: DEFAULT_MV_CLASS0_BIT_PROB,
            mv_bits: DEFAULT_MV_BITS_PROB,
            mv_class0_fr: DEFAULT_MV_CLASS0_FR_PROBS,
            mv_fr: DEFAULT_MV_FR_PROBS,
            mv_class0_hp: DEFAULT_MV_CLASS0_HP_PROB,
            mv_hp: DEFAULT_MV_HP_PROB,
        }
    }
}

/// How often each value of each syntax element was decoded in a frame.
#[derive(Clone, Default)]
pub struct Counts {
    pub intra_mode: [[u32; 10]; 4],
    pub uv_mode: [[u32; 10]; 10],
    pub partition: [[u32; 4]; 16],
    pub interp_filter: [[u32; 3]; 4],
    pub inter_mode: [[u32; 4]; 7],
    pub tx_size: [[[u32; 4]; 2]; 4],
    pub is_inter: [[u32; 2]; 4],
    pub comp_mode: [[u32; 2]; 5],
    pub single_ref: [[[u32; 2]; 2]; 5],
    pub comp_ref: [[u32; 2]; 5],
    pub skip: [[u32; 2]; 3],
    pub mv_joint: [u32; 4],
    pub mv_sign: [[u32; 2]; 2],
    pub mv_class: [[u32; 11]; 2],
    pub mv_class0_bit: [[u32; 2]; 2],
    pub mv_class0_fr: [[[u32; 4]; 2]; 2],
    pub mv_class0_hp: [[u32; 2]; 2],
    pub mv_bits: [[[u32; 2]; 10]; 2],
    pub mv_fr: [[u32; 4]; 2],
    pub mv_hp: [[u32; 2]; 2],
    pub token: Coef<u32, 3>,
    pub more_coefs: Coef<u32, 2>,
}

/// Section 8.4.1: `pre` moved towards the observed share of zeros.
fn merge_prob(pre: u8, ct0: u32, ct1: u32, count_sat: u32, max_update_factor: u32) -> u8 {
    let den = ct0 + ct1;
    // In 64 bits: a large frame's counts times 256 pass 32.
    let prob = (u64::from(ct0) * 256 + u64::from(den >> 1))
        .checked_div(u64::from(den))
        .map_or(128, |p| p.clamp(1, 255) as u32);
    let count = den.min(count_sat);
    let factor = max_update_factor * count / count_sat;
    ((u32::from(pre) * (256 - factor) + prob * factor + 128) >> 8) as u8
}

/// Section 8.4.2: adapts the probabilities of a whole tree; returns how
/// often the subtree at `i` was reached.
fn merge_probs(
    tree: &[i8],
    i: usize,
    probs: &mut [u8],
    counts: &[u32],
    count_sat: u32,
    max_update_factor: u32,
) -> u32 {
    let side = |entry: i8, probs: &mut [u8]| {
        if entry <= 0 {
            counts[(-entry) as usize]
        } else {
            merge_probs(
                tree,
                entry as usize,
                probs,
                counts,
                count_sat,
                max_update_factor,
            )
        }
    };
    let left = side(tree[i], probs);
    let right = side(tree[i + 1], probs);
    probs[i >> 1] = merge_prob(probs[i >> 1], left, right, count_sat, max_update_factor);
    left + right
}

fn adapt_probs(tree: &[i8], probs: &mut [u8], counts: &[u32]) {
    merge_probs(tree, 0, probs, counts, COUNT_SAT, MAX_UPDATE_FACTOR);
}

fn adapt_prob(prob: &mut u8, counts: &[u32; 2]) {
    *prob = merge_prob(*prob, counts[0], counts[1], COUNT_SAT, MAX_UPDATE_FACTOR);
}

impl Probs {
    /// Section 8.4.3. `self` holds the probabilities the frame started
    /// from.
    pub fn adapt_coef(&mut self, counts: &Counts, frame_is_intra: bool, last_was_key: bool) {
        let update_factor = if frame_is_intra {
            112
        } else if last_was_key {
            128
        } else {
            112
        };
        for t in 0..4 {
            for i in 0..2 {
                for j in 0..2 {
                    for k in 0..6 {
                        let max_l = if k == 0 { 3 } else { 6 };
                        for l in 0..max_l {
                            let p = &mut self.coef[t][i][j][k][l];
                            let c = &counts.token[t][i][j][k][l];
                            // The tree { -ZERO_TOKEN, 4, -ONE_TOKEN, -TWO_TOKEN }
                            // at probabilities 1 and 2.
                            p[2] = merge_prob(p[2], c[1], c[2], 24, update_factor);
                            p[1] = merge_prob(p[1], c[0], c[1] + c[2], 24, update_factor);
                            let m = &counts.more_coefs[t][i][j][k][l];
                            p[0] = merge_prob(p[0], m[0], m[1], 24, update_factor);
                        }
                    }
                }
            }
        }
    }

    /// Section 8.4.4.
    pub fn adapt_noncoef(
        &mut self,
        counts: &Counts,
        interp_switchable: bool,
        tx_mode_select: bool,
        allow_high_precision_mv: bool,
    ) {
        for i in 0..4 {
            adapt_prob(&mut self.is_inter[i], &counts.is_inter[i]);
        }
        for i in 0..5 {
            adapt_prob(&mut self.comp_mode[i], &counts.comp_mode[i]);
            adapt_prob(&mut self.comp_ref[i], &counts.comp_ref[i]);
            for j in 0..2 {
                adapt_prob(&mut self.single_ref[i][j], &counts.single_ref[i][j]);
            }
        }
        for i in 0..7 {
            adapt_probs(
                &INTER_MODE_TREE,
                &mut self.inter_mode[i],
                &counts.inter_mode[i],
            );
        }
        for i in 0..4 {
            adapt_probs(&INTRA_MODE_TREE, &mut self.y_mode[i], &counts.intra_mode[i]);
        }
        for i in 0..10 {
            adapt_probs(&INTRA_MODE_TREE, &mut self.uv_mode[i], &counts.uv_mode[i]);
        }
        for i in 0..16 {
            adapt_probs(
                &PARTITION_TREE,
                &mut self.partition[i],
                &counts.partition[i],
            );
        }
        for i in 0..3 {
            adapt_prob(&mut self.skip[i], &counts.skip[i]);
        }
        if interp_switchable {
            for i in 0..4 {
                adapt_probs(
                    &INTERP_FILTER_TREE,
                    &mut self.interp_filter[i],
                    &counts.interp_filter[i],
                );
            }
        }
        if tx_mode_select {
            for i in 0..2 {
                adapt_probs(
                    &TX_SIZE_8_TREE,
                    &mut self.tx[TX_8X8][i],
                    &counts.tx_size[TX_8X8][i],
                );
                adapt_probs(
                    &TX_SIZE_16_TREE,
                    &mut self.tx[TX_16X16][i],
                    &counts.tx_size[TX_16X16][i],
                );
                adapt_probs(
                    &TX_SIZE_32_TREE,
                    &mut self.tx[TX_32X32][i],
                    &counts.tx_size[TX_32X32][i],
                );
            }
        }
        adapt_probs(&MV_JOINT_TREE, &mut self.mv_joint, &counts.mv_joint);
        for i in 0..2 {
            adapt_prob(&mut self.mv_sign[i], &counts.mv_sign[i]);
            adapt_probs(&MV_CLASS_TREE, &mut self.mv_class[i], &counts.mv_class[i]);
            adapt_prob(&mut self.mv_class0_bit[i], &counts.mv_class0_bit[i]);
            for j in 0..10 {
                adapt_prob(&mut self.mv_bits[i][j], &counts.mv_bits[i][j]);
            }
            for j in 0..2 {
                adapt_probs(
                    &MV_FR_TREE,
                    &mut self.mv_class0_fr[i][j],
                    &counts.mv_class0_fr[i][j],
                );
            }
            adapt_probs(&MV_FR_TREE, &mut self.mv_fr[i], &counts.mv_fr[i]);
            if allow_high_precision_mv {
                adapt_prob(&mut self.mv_class0_hp[i], &counts.mv_class0_hp[i]);
                adapt_prob(&mut self.mv_hp[i], &counts.mv_hp[i]);
            }
        }
    }
}
