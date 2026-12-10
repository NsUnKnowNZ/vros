//! The inner loops of drawing: one row of pixels blended into another,
//! eight pixels at a time (docs/plans/graphics.md, stage G1).
//!
//! Each loop gives exactly the pixels of [`over`](crate::canvas::over) and
//! [`scale`](crate::canvas::scale) applied one pixel at a time; the tests hold them to that, so a golden screen
//! cannot tell the two apart. The vector types are Rust's portable ones:
//! the compiler turns them into whatever the target CPU level has (two
//! SSE2 operations of four pixels today, one AVX2 operation once user
//! programs are built for it), and there is no unsafe code.
//!
//! How a pixel is scaled without leaving 16-bit lanes: `scale` multiplies
//! two channels at a time (`0x00FF00FF` apart) inside a 32-bit word, and
//! neither product can carry into the other's half (255 × 255 + 128 fits in
//! 16 bits). So the same arithmetic is a 16-bit multiply per channel, which
//! every vector instruction set has.

use core::simd::prelude::*;
use core::simd::{ToBytes, u16x16, u32x8};

/// Pixels per step.
const LANES: usize = 8;
const RB: u32 = 0x00FF_00FF;
const AG: u32 = 0xFF00_FF00;

/// `scale` for eight pixels, each by its own `k` (0-255 in every lane).
#[inline(always)]
fn scale8(p: u32x8, k: u32x8) -> u32x8 {
    let rb = u32x8::splat(RB);
    // `k` beside each of the two channels of a half.
    let k = u16x16::from_ne_bytes((k | (k << 16)).to_ne_bytes());
    // `t + (t >> 8)` for `t = c × k + 128`, per channel: the caller takes
    // the high byte, which is `c × k / 255` rounded.
    let mul = |c: u32x8| -> u32x8 {
        let t = u16x16::from_ne_bytes(c.to_ne_bytes()) * k + u16x16::splat(128);
        u32x8::from_ne_bytes((t + (t >> 8)).to_ne_bytes())
    };
    ((mul(p & rb) >> 8) & rb) | (mul((p >> 8) & rb) & u32x8::splat(AG))
}

/// `over` for eight pixels.
#[inline(always)]
fn over8(src: u32x8, dst: u32x8) -> u32x8 {
    let a = src >> 24;
    // Alpha 255 scales `dst` by 0, which leaves `src`; alpha 0 must leave
    // `dst` whatever the colour bits of `src` say, as `over` does.
    let blended = src + scale8(dst, u32x8::splat(255) - a);
    a.simd_eq(u32x8::splat(0)).select(dst, blended)
}

/// The two rows cut to a common length and taken eight pixels at a time;
/// what is left at the end goes through the same step, padded with zeros
/// (so rows shorter than eight, as a glyph's often are, take one step).
#[inline(always)]
fn steps<S: Copy + Default>(
    dst: &mut [u32],
    src: &[S],
    step: impl Fn(&[S; LANES], &[u32; LANES]) -> u32x8,
) {
    let n = dst.len().min(src.len());
    let (dst, dst_end) = dst[..n].as_chunks_mut::<LANES>();
    let (src, src_end) = src[..n].as_chunks::<LANES>();
    for (d, s) in dst.iter_mut().zip(src) {
        *d = step(s, d).to_array();
    }
    if !dst_end.is_empty() {
        let (mut d, mut s) = ([0u32; LANES], [S::default(); LANES]);
        d[..dst_end.len()].copy_from_slice(dst_end);
        s[..src_end.len()].copy_from_slice(src_end);
        dst_end.copy_from_slice(&step(&s, &d).to_array()[..dst_end.len()]);
    }
}

/// `dst = src over dst`, pixel by pixel (premultiplied).
pub fn blend(dst: &mut [u32], src: &[u32]) {
    steps(dst, src, |s, d| {
        over8(u32x8::from_array(*s), u32x8::from_array(*d))
    });
}

/// `dst = (src × opacity) over dst`.
pub fn blend_faded(dst: &mut [u32], src: &[u32], opacity: u8) {
    let k = u32x8::splat(u32::from(opacity));
    steps(dst, src, |s, d| {
        over8(scale8(u32x8::from_array(*s), k), u32x8::from_array(*d))
    });
}

/// `dst = paint over dst` for one colour.
pub fn tint(dst: &mut [u32], paint: u32) {
    let a = paint >> 24;
    if a == 0 {
        return;
    }
    let (p, k) = (u32x8::splat(paint), u32x8::splat(255 - a));
    let step = |d: &[u32; LANES]| (p + scale8(u32x8::from_array(*d), k)).to_array();
    let (dst, end) = dst.as_chunks_mut::<LANES>();
    for d in dst {
        *d = step(d);
    }
    if !end.is_empty() {
        let mut d = [0u32; LANES];
        d[..end.len()].copy_from_slice(end);
        end.copy_from_slice(&step(&d)[..end.len()]);
    }
}
