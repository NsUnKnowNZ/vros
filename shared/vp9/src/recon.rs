//! Making samples: intra prediction (specification section 8.5.1), inter
//! prediction from a reference frame (8.5.2.4) and the inverse transforms
//! (8.7), each written as the specification states it.

use crate::consts::*;
use crate::frame::Plane;
use crate::tables::{COS64_LOOKUP, SUBPEL_FILTERS};

/// Set when a value left the range the format requires of a stream (16
/// bits in the transforms, 15 in motion vectors): the generator then
/// throws the frame away, because decoders may differ on such streams.
#[cfg(feature = "generate")]
pub static OUT_OF_RANGE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Where the specification requires a value to fit in 16 bits.
#[inline(always)]
pub fn fits(v: i32) -> i32 {
    #[cfg(feature = "generate")]
    if i32::from(v as i16) != v {
        OUT_OF_RANGE.store(true, core::sync::atomic::Ordering::Relaxed);
    }
    v
}

#[inline]
fn round2(x: i32, n: u32) -> i32 {
    x.wrapping_add(1 << (n - 1)) >> n
}

#[inline]
fn round2_64(x: i64, n: u32) -> i32 {
    ((x + (1 << (n - 1))) >> n) as i32
}

fn brev(bits: u32, x: usize) -> usize {
    let mut t = 0;
    for i in 0..bits {
        t += ((x >> i) & 1) << (bits - 1 - i);
    }
    t
}

fn cos64(angle: i32) -> i64 {
    let a = (angle & 127) as usize;
    i64::from(if a <= 32 {
        COS64_LOOKUP[a]
    } else if a <= 64 {
        -COS64_LOOKUP[64 - a]
    } else if a <= 96 {
        -COS64_LOOKUP[a - 64]
    } else {
        COS64_LOOKUP[128 - a]
    })
}

fn sin64(angle: i32) -> i64 {
    cos64(angle - 32)
}

/// The butterfly rotation `B( a, b, angle, flip )`.
fn bfly(t: &mut [i32], a: usize, b: usize, angle: i32, flip: bool) {
    let (ta, tb) = (i64::from(t[a]), i64::from(t[b]));
    let x = ta * cos64(angle) - tb * sin64(angle);
    let y = ta * sin64(angle) + tb * cos64(angle);
    t[a] = fits(round2_64(x, 14));
    t[b] = fits(round2_64(y, 14));
    if flip {
        t.swap(a, b);
    }
}

/// The Hadamard rotation `H( a, b, flip )`.
fn had(t: &mut [i32], a: usize, b: usize, flip: bool) {
    let (a, b) = if flip { (b, a) } else { (a, b) };
    let (x, y) = (t[a], t[b]);
    t[a] = fits(x.wrapping_add(y));
    t[b] = fits(x.wrapping_sub(y));
}

/// Section 8.7.1.3 on the already permuted `t` of length `1 << n`.
fn idct_steps(t: &mut [i32], n: usize) {
    let n0 = 1usize << n;
    let n1 = n0 >> 1;
    let n2 = n0 >> 2;
    let n3 = n0 >> 3;
    if n == 2 {
        bfly(t, 0, 1, 16, true);
    } else {
        idct_steps(t, n - 1);
    }
    for i in 0..n2 {
        bfly(t, n1 + i, n0 - 1 - i, 32 - brev(5, n1 + i) as i32, false);
    }
    if n >= 3 {
        for i in 0..n3 {
            for j in 0..2 {
                had(t, n1 + 4 * i + 2 * j, n1 + 1 + 4 * i + 2 * j, j == 1);
            }
        }
    }
    if n == 5 {
        for i in 0..2 {
            for j in 0..2 {
                bfly(
                    t,
                    n0 - n + 3 - n2 * j - 4 * i,
                    n1 + n - 4 + n2 * j + 4 * i,
                    28 - 16 * i as i32 + 56 * j as i32,
                    true,
                );
            }
        }
        for i in 0..2 {
            for j in 0..4 {
                had(t, n1 + n3 * j + i, n1 + n2 - 5 + n3 * j - i, j & 1 == 1);
            }
        }
    }
    if n >= 4 {
        for i in 0..=usize::from(n == 5) {
            for j in 0..2 {
                bfly(
                    t,
                    n0 - n + 2 - i - n2 * j,
                    n1 + n - 3 + i + n2 * j,
                    24 + 48 * j as i32,
                    true,
                );
            }
        }
        for i in 0..(2 * n - 6) {
            for j in 0..2 {
                had(t, n1 + n2 * j + i, n1 + n2 - 1 + n2 * j - i, j & 1 == 1);
            }
        }
    }
    if n >= 3 {
        for i in 0..n3 {
            bfly(t, n0 - n3 - 1 - i, n1 + n3 + i, 16, true);
        }
    }
    for i in 0..n1 {
        had(t, i, n0 - 1 - i, false);
    }
}

/// The inverse DCT of `t` (length `1 << n`, `n` from 2 to 5), in place.
fn idct(t: &mut [i32], n: usize) {
    let n0 = 1usize << n;
    let mut copy = [0i32; 32];
    copy[..n0].copy_from_slice(&t[..n0]);
    for (i, v) in t[..n0].iter_mut().enumerate() {
        *v = copy[brev(n as u32, i)];
    }
    idct_steps(t, n);
}

const SINPI_1_9: i64 = 5283;
const SINPI_2_9: i64 = 9929;
const SINPI_3_9: i64 = 13377;
const SINPI_4_9: i64 = 15212;

fn iadst4(t: &mut [i32]) {
    let (t0, t1, t2, t3) = (
        i64::from(t[0]),
        i64::from(t[1]),
        i64::from(t[2]),
        i64::from(t[3]),
    );
    let s0 = SINPI_1_9 * t0;
    let s1 = SINPI_2_9 * t0;
    let s2 = SINPI_3_9 * t1;
    let s3 = SINPI_4_9 * t2;
    let s4 = SINPI_1_9 * t2;
    let s5 = SINPI_2_9 * t3;
    let s6 = SINPI_4_9 * t3;
    let v = t0 - t2 + t3;
    fits(v as i32);
    let s7 = SINPI_3_9 * v;
    let x0 = s0 + s3 + s5;
    let x1 = s1 - s4 - s6;
    let x2 = s7;
    let x3 = s2;
    t[0] = fits(round2_64(x0 + x3, 14));
    t[1] = fits(round2_64(x1 + x3, 14));
    t[2] = fits(round2_64(x2, 14));
    t[3] = fits(round2_64(x0 + x1 - x3, 14));
}

/// `SB( a, b, angle, 1 )`: a rotation into the wider array, flipped.
fn sb(t: &[i32], s: &mut [i64], a: usize, b: usize, angle: i32) {
    let (ta, tb) = (i64::from(t[a]), i64::from(t[b]));
    s[b] = ta * cos64(angle) - tb * sin64(angle);
    s[a] = ta * sin64(angle) + tb * cos64(angle);
}

/// `SH( a, b )`.
fn sh(t: &mut [i32], s: &[i64], a: usize, b: usize) {
    t[a] = fits(round2_64(s[a] + s[b], 14));
    t[b] = fits(round2_64(s[a] - s[b], 14));
}

/// Section 8.7.1.4.
fn adst_permute_in(t: &mut [i32], n0: usize) {
    let mut copy = [0i32; 16];
    copy[..n0].copy_from_slice(&t[..n0]);
    for i in 0..n0 / 2 {
        t[2 * i] = copy[n0 - 1 - 2 * i];
        t[2 * i + 1] = copy[2 * i];
    }
}

fn iadst8(t: &mut [i32]) {
    let mut s = [0i64; 8];
    adst_permute_in(t, 8);
    for i in 0..4 {
        sb(t, &mut s, 2 * i, 1 + 2 * i, 30 - 8 * i as i32);
    }
    for i in 0..4 {
        sh(t, &s, i, 4 + i);
    }
    for i in 0..2 {
        sb(t, &mut s, 4 + 3 * i, 5 + i, 24 - 16 * i as i32);
    }
    for i in 0..2 {
        sh(t, &s, 4 + i, 6 + i);
    }
    for i in 0..2 {
        had(t, i, 2 + i, false);
    }
    for i in 0..2 {
        bfly(t, 2 + 4 * i, 3 + 4 * i, 16, true);
    }
    let mut copy = [0i32; 8];
    copy.copy_from_slice(&t[..8]);
    for a in 0..2 {
        for b in 0..2 {
            for c in 0..2 {
                t[4 * a + 2 * b + c] = copy[4 * (c ^ b) + 2 * (b ^ a) + a];
            }
        }
    }
    for i in 0..4 {
        t[1 + 2 * i] = t[1 + 2 * i].wrapping_neg();
    }
}

fn iadst16(t: &mut [i32]) {
    let mut s = [0i64; 16];
    adst_permute_in(t, 16);
    for i in 0..8 {
        sb(t, &mut s, 2 * i, 1 + 2 * i, 31 - 4 * i as i32);
    }
    for i in 0..8 {
        sh(t, &s, i, 8 + i);
    }
    for i in 0..4 {
        sb(t, &mut s, 8 + 2 * i, 9 + 2 * i, 28 - 16 * i as i32);
    }
    for i in 0..4 {
        sh(t, &s, 8 + i, 12 + i);
    }
    for i in 0..4 {
        had(t, i, 4 + i, false);
    }
    for i in 0..2 {
        for j in 0..2 {
            sb(
                t,
                &mut s,
                4 + 8 * i + 3 * j,
                5 + 8 * i + j,
                24 - 16 * j as i32,
            );
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            sh(t, &s, 4 + 8 * j + i, 6 + 8 * j + i);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            had(t, 8 * j + i, 2 + 8 * j + i, false);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            bfly(
                t,
                2 + 4 * j + 8 * i,
                3 + 4 * j + 8 * i,
                48 + 64 * (i ^ j) as i32,
                false,
            );
        }
    }
    let mut copy = [0i32; 16];
    copy.copy_from_slice(&t[..16]);
    for a in 0..2 {
        for b in 0..2 {
            for c in 0..2 {
                for d in 0..2 {
                    t[8 * a + 4 * b + 2 * c + d] =
                        copy[8 * (d ^ c) + 4 * (c ^ b) + 2 * (b ^ a) + a];
                }
            }
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            let k = 1 + 12 * j + 2 * i;
            t[k] = t[k].wrapping_neg();
        }
    }
}

fn iadst(t: &mut [i32], n: usize) {
    match n {
        2 => iadst4(t),
        3 => iadst8(t),
        _ => iadst16(t),
    }
}

/// Section 8.7.1.10.
fn iwht(t: &mut [i32], shift: u32) {
    let mut a = t[0] >> shift;
    let mut c = t[1] >> shift;
    let mut d = t[2] >> shift;
    let mut b = t[3] >> shift;
    a = a.wrapping_add(c);
    d = d.wrapping_sub(b);
    let e = a.wrapping_sub(d) >> 1;
    b = e.wrapping_sub(b);
    c = e.wrapping_sub(c);
    a = a.wrapping_sub(b);
    d = d.wrapping_add(c);
    t[0] = fits(a);
    t[1] = fits(b);
    t[2] = fits(c);
    t[3] = fits(d);
}

/// Section 8.7.2: the 2D inverse transform of the `1 << n` square block
/// in `block` (row after row), in place. Rows from `rows` on are known to
/// be zero.
pub fn inverse_transform(block: &mut [i32], n: usize, tx_type: u8, lossless: bool, rows: usize) {
    let n0 = 1usize << n;
    for row in block.chunks_exact_mut(n0).take(rows.min(n0)) {
        if lossless {
            iwht(row, 2);
        } else if tx_type == DCT_DCT || tx_type == ADST_DCT {
            idct(row, n);
        } else {
            iadst(row, n);
        }
    }
    let mut t = [0i32; 32];
    let shift = (n as u32 + 2).min(6);
    for j in 0..n0 {
        for i in 0..n0 {
            t[i] = block[i * n0 + j];
        }
        if lossless {
            iwht(&mut t, 0);
        } else if tx_type == DCT_DCT || tx_type == DCT_ADST {
            idct(&mut t, n);
        } else {
            iadst(&mut t, n);
        }
        for i in 0..n0 {
            block[i * n0 + j] = if lossless { t[i] } else { round2(t[i], shift) };
        }
    }
}

/// Adds the residual `block` to the samples at (`x`, `y`).
pub fn add_residual(plane: &mut Plane, x: usize, y: usize, n0: usize, block: &[i32]) {
    for i in 0..n0 {
        let at = (y + i) * plane.stride + x;
        let row = &mut plane.data[at..at + n0];
        for (p, r) in row.iter_mut().zip(&block[i * n0..(i + 1) * n0]) {
            *p = (i32::from(*p).wrapping_add(*r)).clamp(0, 255) as u8;
        }
    }
}

/// Section 8.5.1: predicts the `4 << tx_sz` square at (`x`, `y`) from the
/// samples above and to the left of it. `max_x` and `max_y` are the last
/// decoded column and row of the plane.
#[allow(clippy::too_many_arguments)]
pub fn predict_intra(
    plane: &mut Plane,
    x: usize,
    y: usize,
    have_left: bool,
    have_above: bool,
    not_on_right: bool,
    tx_sz: usize,
    mode: u8,
    max_x: usize,
    max_y: usize,
) {
    let log2 = tx_sz + 2;
    let size = 1usize << log2;
    let stride = plane.stride;
    // above[1 + i] is aboveRow[ i ], for i from -1.
    let mut above = [0u8; 65];
    let mut left = [0u8; 32];
    if have_above {
        let at = (y - 1) * stride;
        for i in 0..size {
            above[1 + i] = plane.data[at + (x + i).min(max_x)];
        }
        if not_on_right && tx_sz == 0 {
            for i in size..2 * size {
                above[1 + i] = plane.data[at + (x + i).min(max_x)];
            }
        } else {
            let last = above[size];
            above[1 + size..1 + 2 * size].fill(last);
        }
        above[0] = if have_left {
            plane.data[at + (x - 1).min(max_x)]
        } else {
            129
        };
    } else {
        above[..1 + 2 * size].fill(127);
    }
    if have_left {
        for (i, l) in left[..size].iter_mut().enumerate() {
            *l = plane.data[(y + i).min(max_y) * stride + x - 1];
        }
    } else {
        left[..size].fill(129);
    }
    let a = |i: isize| i32::from(above[(1 + i) as usize]);
    let l = |i: usize| i32::from(left[i]);
    let mut pred = [0u8; 32 * 32];
    let px = |i: usize, j: usize| i * size + j;
    match mode {
        V_PRED => {
            for i in 0..size {
                pred[px(i, 0)..px(i, size)].copy_from_slice(&above[1..1 + size]);
            }
        }
        H_PRED => {
            for i in 0..size {
                pred[px(i, 0)..px(i, size)].fill(left[i]);
            }
        }
        D207_PRED => {
            for j in 0..size {
                pred[px(size - 1, j)] = left[size - 1];
            }
            for i in 0..size - 1 {
                pred[px(i, 0)] = round2(l(i) + l(i + 1), 1) as u8;
            }
            for i in 0..size - 2 {
                pred[px(i, 1)] = round2(l(i) + 2 * l(i + 1) + l(i + 2), 2) as u8;
            }
            pred[px(size - 2, 1)] = round2(l(size - 2) + 3 * l(size - 1), 2) as u8;
            for i in (0..size - 1).rev() {
                for j in 2..size {
                    pred[px(i, j)] = pred[px(i + 1, j - 2)];
                }
            }
        }
        D45_PRED => {
            for i in 0..size {
                for j in 0..size {
                    let k = (i + j) as isize;
                    pred[px(i, j)] = if i + j + 2 < size * 2 {
                        round2(a(k) + a(k + 1) * 2 + a(k + 2), 2) as u8
                    } else {
                        above[2 * size]
                    };
                }
            }
        }
        D63_PRED => {
            for i in 0..size {
                for j in 0..size {
                    let k = (i / 2 + j) as isize;
                    pred[px(i, j)] = if i & 1 == 1 {
                        round2(a(k) + a(k + 1) * 2 + a(k + 2), 2) as u8
                    } else {
                        round2(a(k) + a(k + 1), 1) as u8
                    };
                }
            }
        }
        D117_PRED => {
            for j in 0..size {
                let k = j as isize;
                pred[px(0, j)] = round2(a(k - 1) + a(k), 1) as u8;
            }
            pred[px(1, 0)] = round2(l(0) + 2 * a(-1) + a(0), 2) as u8;
            for j in 1..size {
                let k = j as isize;
                pred[px(1, j)] = round2(a(k - 2) + 2 * a(k - 1) + a(k), 2) as u8;
            }
            pred[px(2, 0)] = round2(a(-1) + 2 * l(0) + l(1), 2) as u8;
            for i in 3..size {
                pred[px(i, 0)] = round2(l(i - 3) + 2 * l(i - 2) + l(i - 1), 2) as u8;
            }
            for i in 2..size {
                for j in 1..size {
                    pred[px(i, j)] = pred[px(i - 2, j - 1)];
                }
            }
        }
        D135_PRED => {
            pred[px(0, 0)] = round2(l(0) + 2 * a(-1) + a(0), 2) as u8;
            for j in 1..size {
                let k = j as isize;
                pred[px(0, j)] = round2(a(k - 2) + 2 * a(k - 1) + a(k), 2) as u8;
            }
            pred[px(1, 0)] = round2(a(-1) + 2 * l(0) + l(1), 2) as u8;
            for i in 2..size {
                pred[px(i, 0)] = round2(l(i - 2) + 2 * l(i - 1) + l(i), 2) as u8;
            }
            for i in 1..size {
                for j in 1..size {
                    pred[px(i, j)] = pred[px(i - 1, j - 1)];
                }
            }
        }
        D153_PRED => {
            pred[px(0, 0)] = round2(l(0) + a(-1), 1) as u8;
            for i in 1..size {
                pred[px(i, 0)] = round2(l(i - 1) + l(i), 1) as u8;
            }
            pred[px(0, 1)] = round2(l(0) + 2 * a(-1) + a(0), 2) as u8;
            pred[px(1, 1)] = round2(a(-1) + 2 * l(0) + l(1), 2) as u8;
            for i in 2..size {
                pred[px(i, 1)] = round2(l(i - 2) + 2 * l(i - 1) + l(i), 2) as u8;
            }
            for j in 2..size {
                let k = j as isize;
                pred[px(0, j)] = round2(a(k - 3) + 2 * a(k - 2) + a(k - 1), 2) as u8;
            }
            for i in 1..size {
                for j in 2..size {
                    pred[px(i, j)] = pred[px(i - 1, j - 2)];
                }
            }
        }
        TM_PRED => {
            for i in 0..size {
                for j in 0..size {
                    pred[px(i, j)] = (a(j as isize) + l(i) - a(-1)).clamp(0, 255) as u8;
                }
            }
        }
        _ => {
            // DC_PRED
            let sum_left: i32 = left[..size].iter().map(|&v| i32::from(v)).sum();
            let sum_above: i32 = above[1..1 + size].iter().map(|&v| i32::from(v)).sum();
            let dc = match (have_left, have_above) {
                (true, true) => (sum_left + sum_above + size as i32) >> (log2 + 1),
                (true, false) => (sum_left + (1 << (log2 - 1))) >> log2,
                (false, true) => (sum_above + (1 << (log2 - 1))) >> log2,
                (false, false) => 128,
            };
            pred[..size * size].fill(dc as u8);
        }
    }
    for i in 0..size {
        let at = (y + i) * stride + x;
        plane.data[at..at + size].copy_from_slice(&pred[px(i, 0)..px(i, size)]);
    }
}

/// Most rows the first filtering pass makes: a 64-row block at the
/// largest step (80 sixteenths), plus the filter's eight taps.
const INTERMEDIATE_ROWS: usize = ((63 * 80 + 15) >> 4) + 8;

/// Section 8.5.2.4: a `w` x `h` block predicted from `reference`,
/// starting at (`x`, `y`) in sixteenths of a sample and stepping by
/// `x_step`, `y_step` sixteenths per sample, written to `out` (`w` per
/// row).
#[allow(clippy::too_many_arguments)]
pub fn predict_inter(
    reference: &Plane,
    x: i32,
    y: i32,
    x_step: i32,
    y_step: i32,
    w: usize,
    h: usize,
    filter: u8,
    out: &mut [u8],
) {
    let last_x = reference.width as i32 - 1;
    let last_y = reference.height as i32 - 1;
    let taps = &SUBPEL_FILTERS[usize::from(filter)];
    let rows = ((((h as i32 - 1) * y_step + 15) >> 4) + 8) as usize;
    let mut intermediate = [0u8; INTERMEDIATE_ROWS * 64];
    for r in 0..rows {
        let ry = ((y >> 4) + r as i32 - 3).clamp(0, last_y) as usize;
        let line = &reference.data[ry * reference.stride..];
        for c in 0..w {
            let p = x + x_step * c as i32;
            let f = &taps[(p & 15) as usize];
            let base = (p >> 4) - 3;
            let mut s = 0i32;
            for (t, &k) in f.iter().enumerate() {
                let rx = (base + t as i32).clamp(0, last_x) as usize;
                s += i32::from(k) * i32::from(line[rx]);
            }
            intermediate[r * 64 + c] = round2(s, 7).clamp(0, 255) as u8;
        }
    }
    for r in 0..h {
        let p = (y & 15) + y_step * r as i32;
        let f = &taps[(p & 15) as usize];
        let base = (p >> 4) as usize;
        for c in 0..w {
            let mut s = 0i32;
            for (t, &k) in f.iter().enumerate() {
                s += i32::from(k) * i32::from(intermediate[(base + t) * 64 + c]);
            }
            out[r * w + c] = round2(s, 7).clamp(0, 255) as u8;
        }
    }
}
