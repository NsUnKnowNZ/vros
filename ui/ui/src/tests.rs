use super::*;
use crate::canvas::{mul, over, scale};
use crate::compose::{Damage, Layer, compose};
use alloc::vec;
use alloc::vec::Vec;

const SANS: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");

fn canvas(px: &mut [u32], w: u32, h: u32) -> Canvas<'_> {
    Canvas::new(px, w, h, w as usize).unwrap()
}

#[test]
fn rect_maths() {
    let a = Rect::new(0, 0, 10, 10);
    let b = Rect::new(5, 5, 10, 10);
    assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
    assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
    assert!(a.intersect(&Rect::new(10, 0, 5, 5)).is_empty());
    assert!(a.touches(&Rect::new(10, 0, 5, 5)));
    assert!(!a.touches(&Rect::new(11, 0, 5, 5)));
    assert!(a.covers(&Rect::new(2, 2, 8, 8)));
    assert!(!a.covers(&b));
}

#[test]
fn scale_rounds_edges_so_neighbours_meet() {
    let s = Scale(1.5);
    assert_eq!(s.px(4.0), 6);
    let left = s.rect(0.0, 0.0, 3.0, 3.0);
    let right = s.rect(3.0, 0.0, 3.0, 3.0);
    assert_eq!(left.right(), right.x);
    assert_eq!(left.w + right.w, s.px(6.0));
}

#[test]
fn blending_arithmetic() {
    assert_eq!(mul(255, 255), 255);
    assert_eq!(mul(255, 128), 128);
    assert_eq!(mul(0, 200), 0);
    assert_eq!(scale(0xFF80_4020, 255), 0xFF80_4020);
    assert_eq!(scale(0xFF80_4020, 0), 0);
    assert_eq!(scale(0xFFFF_FFFF, 128), 0x8080_8080);
    // Half-transparent white over black is mid grey, opaque.
    let half_white = Paint::rgba(255, 255, 255, 128).0;
    assert_eq!(half_white, 0x8080_8080);
    assert_eq!(over(half_white, 0xFF00_0000), 0xFF80_8080);
    assert_eq!(over(0xFF12_3456, 0xFF00_0000), 0xFF12_3456);
}

#[test]
fn fill_clips_and_blends() {
    let mut px = vec![0xFF00_0000u32; 16];
    let mut c = canvas(&mut px, 4, 4);
    c.fill(Rect::new(-2, -2, 4, 4), Paint(0xFFFF_0000));
    assert_eq!(c.pixel(0, 0), Some(0xFFFF_0000));
    assert_eq!(c.pixel(1, 1), Some(0xFFFF_0000));
    assert_eq!(c.pixel(2, 2), Some(0xFF00_0000));
    c.set_clip(Rect::new(3, 3, 1, 1));
    c.fill(Rect::new(0, 0, 4, 4), Paint::rgba(255, 255, 255, 128));
    assert_eq!(c.pixel(2, 2), Some(0xFF00_0000));
    assert_eq!(c.pixel(3, 3), Some(0xFF80_8080));
}

#[test]
fn rounded_corners_are_antialiased_and_symmetric() {
    let mut px = vec![0xFF00_0000u32; 20 * 20];
    let mut c = canvas(&mut px, 20, 20);
    c.fill_rounded(Rect::new(0, 0, 20, 20), 6, Paint(0xFFFF_FFFF));
    // The corner pixel is outside the arc; the centre and edge middles are
    // solid; the arc has partial coverage.
    assert_eq!(c.pixel(0, 0), Some(0xFF00_0000));
    assert_eq!(c.pixel(10, 10), Some(0xFFFF_FFFF));
    assert_eq!(c.pixel(0, 10), Some(0xFFFF_FFFF));
    assert_eq!(c.pixel(10, 0), Some(0xFFFF_FFFF));
    let edge = c.pixel(1, 2).unwrap() & 0xFF;
    assert!(edge > 0 && edge < 255, "{edge}");
    for (x, y) in [(1, 2), (2, 1), (3, 0)] {
        let p = c.pixel(x, y);
        assert_eq!(p, c.pixel(19 - x, y));
        assert_eq!(p, c.pixel(x, 19 - y));
        assert_eq!(p, c.pixel(19 - x, 19 - y));
    }
}

#[test]
fn hairline_is_one_pixel() {
    let mut px = vec![0u32; 6 * 6];
    let mut c = canvas(&mut px, 6, 6);
    c.hairline(Rect::new(1, 1, 4, 4), Paint(0xFFFF_FFFF));
    let lit: Vec<(i32, i32)> = (0..36)
        .map(|i| (i % 6, i / 6))
        .filter(|&(x, y)| c.pixel(x, y) == Some(0xFFFF_FFFF))
        .collect();
    assert_eq!(lit.len(), 12);
    assert_eq!(c.pixel(2, 2), Some(0));
}

#[test]
fn text_draws_ink_where_the_glyphs_are() {
    let font = text::Font::new(SANS).unwrap();
    let style = text::Style {
        size: 13.0,
        weight: 400.0,
        tabular: false,
    };
    let line = text::shape(&font, "Hi", style);
    let mut raster = text::Rasterizer::new();
    let mut px = vec![0xFF00_0000u32; 40 * 20];
    let mut c = canvas(&mut px, 40, 20);
    c.text(
        &mut raster,
        0,
        &font,
        style,
        &line,
        2.0,
        14,
        Paint(0xFFFF_FFFF),
    );
    let ink = |x0: i32, x1: i32, y0: i32, y1: i32| {
        (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| c.pixel(x, y).unwrap() & 0xFF > 0)
            .count()
    };
    // Ink between baseline - cap height and the baseline, none below or
    // to the right of the text.
    assert!(ink(0, 40, 4, 14) > 20);
    assert_eq!(ink(0, 40, 15, 20), 0);
    assert_eq!(ink(2 + line.width as i32 + 2, 40, 0, 20), 0);
}

#[test]
fn damage_merges_and_is_bounded() {
    let mut d = Damage::new();
    d.add(Rect::new(0, 0, 10, 10));
    d.add(Rect::new(5, 5, 10, 10));
    assert_eq!(d.rects(), &[Rect::new(0, 0, 15, 15)]);
    d.add(Rect::new(100, 100, 5, 5));
    assert_eq!(d.rects().len(), 2);
    for i in 0..20 {
        d.add(Rect::new(200 + i * 20, 0, 5, 5));
    }
    assert!(d.rects().len() <= 8);
    d.add(Rect::new(0, 0, 0, 5));
    assert!(!d.is_empty());
    d.clear();
    assert!(d.is_empty());
}

#[test]
fn compose_layers_in_order_inside_damage_only() {
    let red = vec![0xFFFF_0000u32; 4 * 4];
    let half_green = vec![Paint::rgba(0, 255, 0, 128).0; 4 * 4];
    let layers = [
        Layer {
            pixels: &red,
            width: 4,
            height: 4,
            stride: 4,
            x: 0,
            y: 0,
            opacity: 255,
            opaque: true,
        },
        Layer {
            pixels: &half_green,
            width: 4,
            height: 4,
            stride: 4,
            x: 2,
            y: 2,
            opacity: 255,
            opaque: false,
        },
    ];
    let mut px = vec![0x1234_5678u32; 8 * 8];
    let mut c = canvas(&mut px, 8, 8);
    let mut d = Damage::new();
    d.add(Rect::new(0, 0, 7, 7));
    compose(&mut c, Paint(0xFF00_0000), &layers, &d);
    assert_eq!(c.pixel(0, 0), Some(0xFFFF_0000));
    assert_eq!(c.pixel(3, 3), Some(0xFF7F_8000));
    assert_eq!(c.pixel(5, 5), Some(0xFF00_8000));
    assert_eq!(c.pixel(6, 0), Some(0xFF00_0000));
    // Outside the damage nothing changed.
    assert_eq!(c.pixel(7, 7), Some(0x1234_5678));
    // Faded layer.
    let faded = [Layer {
        opacity: 0,
        ..layers[0]
    }];
    compose(&mut c, Paint(0xFF00_0000), &faded, &d);
    assert_eq!(c.pixel(0, 0), Some(0xFF00_0000));
}

#[test]
fn canvas_rejects_short_buffers() {
    let mut px = vec![0u32; 10];
    assert!(Canvas::new(&mut px, 4, 4, 4).is_none());
    assert!(Canvas::new(&mut px, 4, 2, 3).is_none());
    assert!(Canvas::new(&mut px, 4, 2, 6).is_some());
}

#[test]
fn easing_curves() {
    use crate::motion::ease;
    let linear = [0.0, 0.0, 1.0, 1.0];
    let standard = [0.2, 0.0, 0.0, 1.0];
    for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
        assert!((ease(linear, t) - t).abs() < 1e-4);
    }
    assert!(ease(standard, 0.0).abs() < 1e-4);
    assert!((ease(standard, 1.0) - 1.0).abs() < 1e-4);
    // Decelerating: ahead of linear in the middle, and monotonic.
    assert!(ease(standard, 0.5) > 0.7);
    let mut last = 0.0;
    for i in 0..=100 {
        let v = ease(standard, i as f32 / 100.0);
        assert!(v + 1e-5 >= last);
        last = v;
    }
}

#[test]
fn icons_come_from_a_theme_package_colour_or_one_colour() {
    // A 4 x 4 colour icon: left half opaque coral, right half clear.
    let mut px = Vec::new();
    for _ in 0..4 {
        for x in 0..4 {
            px.extend_from_slice(&if x < 2 {
                [224, 122, 95, 255]
            } else {
                [0, 0, 0, 0]
            });
        }
    }
    let qoi = vros_qoi::encode(4, 4, 4, &px).unwrap();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><rect x="0" y="0" width="20" height="20" fill="currentColor"/></svg>"#;
    let files: [(&str, u16, &[u8]); 3] = [
        ("apps/term.svg", 0, &svg[..]),
        ("icons/ok.qoi", 0, &qoi),
        ("theme.toml", 0, b"[meta]"),
    ];
    let mut package = vec![0; vros_archive::built_len(&files)];
    let n = vros_archive::write(&files, &mut package).unwrap();
    package.truncate(n);
    assert_eq!(icons::package_toml(&package), Some(&b"[meta]"[..]));
    let mut icons = icons::Icons::new(&package);
    assert!(icons.has("ok") && icons.has("term") && !icons.has("lock"));
    let ok = icons.get("ok", 2, Paint(0)).unwrap().to_vec();
    assert_eq!(ok, [0xFFE07A5F, 0, 0xFFE07A5F, 0]);
    let term = icons.get("term", 2, Paint::rgba(0, 0, 255, 255)).unwrap();
    assert!(term.iter().all(|&p| p == 0xFF0000FF), "{term:x?}");
    let mut out = vec![0u32; 4];
    let mut c = canvas(&mut out, 2, 2);
    assert!(icons.draw(&mut c, "ok", 0, 0, 2, Paint(0)));
    assert!(!icons.draw(&mut c, "lock", 0, 0, 2, Paint(0)));
    assert_eq!(out, [0xFFE07A5F, 0, 0xFFE07A5F, 0]);
    assert!(!icons::Icons::new(b"not an archive").has("ok"));
}

/// A small generator, so the row tests see the same pixels every run.
fn noise(state: &mut u64) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 16) as u32
}

/// Pixels of every kind a row can hold: opaque, clear, premultiplied, and
/// (from a faulty client) not premultiplied.
fn noisy_pixel(state: &mut u64) -> u32 {
    let p = noise(state);
    match noise(state) % 6 {
        0 => p | 0xFF00_0000,
        1 => 0,
        2 => p,
        3 => p & 0x00FF_FFFF,
        _ => {
            let a = (p >> 24) as u8;
            let c = |shift: u32| u32::from(mul((p >> shift) as u8, a)) << shift;
            p & 0xFF00_0000 | c(16) | c(8) | c(0)
        }
    }
}

#[test]
fn rows_give_the_pixels_of_one_at_a_time() {
    use crate::rows;
    let mut state = 0x5eed_1234_abcd_ef01u64;
    for round in 0..2000 {
        // Every length around the step of eight, and some long ones.
        let len = if round < 40 {
            round
        } else {
            (noise(&mut state) % 200) as usize
        };
        let src: Vec<u32> = (0..len).map(|_| noisy_pixel(&mut state)).collect();
        let dst: Vec<u32> = (0..len).map(|_| noisy_pixel(&mut state)).collect();
        let opacity = match round % 5 {
            0 => 255,
            1 => 0,
            _ => noise(&mut state) as u8,
        };
        let paint = noisy_pixel(&mut state);

        let mut got = dst.clone();
        rows::blend(&mut got, &src);
        let want: Vec<u32> = src.iter().zip(&dst).map(|(&s, &d)| over(s, d)).collect();
        assert_eq!(got, want, "blend, {len} pixels");

        let mut got = dst.clone();
        rows::blend_faded(&mut got, &src, opacity);
        let want: Vec<u32> = src
            .iter()
            .zip(&dst)
            .map(|(&s, &d)| over(scale(s, opacity), d))
            .collect();
        assert_eq!(got, want, "blend at opacity {opacity}, {len} pixels");

        let mut got = dst.clone();
        rows::tint(&mut got, paint);
        let want: Vec<u32> = dst.iter().map(|&d| over(paint, d)).collect();
        assert_eq!(got, want, "tint {paint:#010x}, {len} pixels");
    }
}

#[test]
fn rows_stop_at_the_shorter_row() {
    use crate::rows;
    let mut dst = [0xFF00_0000u32; 20];
    rows::blend(&mut dst, &[0xFFFF_FFFF; 11]);
    assert!(dst[..11].iter().all(|&p| p == 0xFFFF_FFFF));
    assert!(dst[11..].iter().all(|&p| p == 0xFF00_0000));
}

/// A frame of noise with the given size, planes padded as decoders pad.
fn noisy_frame(w: u32, h: u32, state: &mut u64) -> (Vec<u8>, Vec<u8>, Vec<u8>, usize, usize) {
    let (ys, cs) = (
        w.next_multiple_of(64) as usize,
        w.div_ceil(2).next_multiple_of(32) as usize,
    );
    let mut plane = |n: usize| (0..n).map(|_| noise(state) as u8).collect::<Vec<u8>>();
    let ch = h.div_ceil(2) as usize;
    (
        plane(ys * h as usize),
        plane(cs * ch),
        plane(cs * ch),
        ys,
        cs,
    )
}

#[test]
fn video_colours_are_within_one_step_of_exact() {
    use crate::video::{Matrix, convert};
    // (Kr, Kb) of each standard.
    let cases = [
        (Matrix::Bt601, 0.299f64, 0.114f64),
        (Matrix::Bt709, 0.2126, 0.0722),
        (Matrix::Bt2020, 0.2627, 0.0593),
    ];
    for (matrix, kr, kb) in cases {
        for full in [false, true] {
            let kg = 1.0 - kr - kb;
            let mut worst = 0.0f64;
            for y in (0..=255u32).step_by(3) {
                for u in (0..=255u32).step_by(5) {
                    for v in (0..=255u32).step_by(5) {
                        let (yf, scale_c) = if full {
                            (f64::from(y), 1.0)
                        } else {
                            (
                                (f64::from(y) - 16.0).max(0.0) * 255.0 / 219.0,
                                255.0 / 224.0,
                            )
                        };
                        let (d, e) = (
                            (f64::from(u) - 128.0) * scale_c,
                            (f64::from(v) - 128.0) * scale_c,
                        );
                        let r = yf + 2.0 * (1.0 - kr) * e;
                        let b = yf + 2.0 * (1.0 - kb) * d;
                        let g = yf
                            - (2.0 * (1.0 - kb) * kb / kg) * d
                            - (2.0 * (1.0 - kr) * kr / kg) * e;
                        let got = convert(y as u8, u as u8, v as u8, matrix, full);
                        assert_eq!(got >> 24, 0xFF);
                        for (exact, shift) in [(r, 16), (g, 8), (b, 0)] {
                            let got = f64::from((got >> shift) & 0xFF);
                            worst = worst.max((got - exact.clamp(0.0, 255.0)).abs());
                        }
                    }
                }
            }
            assert!(worst <= 1.0, "{matrix:?} full {full}: {worst} steps off");
        }
    }
    // The fixed points everyone knows.
    assert_eq!(convert(16, 128, 128, Matrix::Bt709, false), 0xFF00_0000);
    assert_eq!(convert(235, 128, 128, Matrix::Bt709, false), 0xFFFF_FFFF);
    assert_eq!(convert(0, 128, 128, Matrix::Bt601, true), 0xFF00_0000);
    assert_eq!(convert(255, 128, 128, Matrix::Bt601, true), 0xFFFF_FFFF);
}

#[test]
fn video_at_its_own_size_is_each_sample_converted() {
    use crate::video::{Frame, Matrix, convert, draw};
    let mut state = 0xfeed_5eed_0bad_cafeu64;
    for (w, h) in [(1, 1), (2, 2), (7, 5), (64, 36), (65, 37), (130, 3)] {
        let (y, _, _, ys, cs) = noisy_frame(w, h, &mut state);
        // Flat chroma, so only the luma path decides the pixel.
        let c = vec![117u8; cs * h.div_ceil(2) as usize];
        for (matrix, full) in [(Matrix::Bt601, false), (Matrix::Bt709, true)] {
            let frame = Frame {
                y: &y,
                u: &c,
                v: &c,
                y_stride: ys,
                uv_stride: cs,
                width: w,
                height: h,
                matrix,
                full_range: full,
            };
            let stride = w as usize + 3;
            let mut px = vec![0u32; stride * h as usize];
            draw(&frame, w, h, 0..h, &mut px, stride);
            for row in 0..h as usize {
                for col in 0..w as usize {
                    let want = convert(y[row * ys + col], 117, 117, matrix, full);
                    assert_eq!(px[row * stride + col], want, "{w}x{h} at {col},{row}");
                }
                assert_eq!(
                    &px[row * stride + w as usize..(row + 1) * stride],
                    &[0; 3],
                    "past the box"
                );
            }
        }
    }
}

#[test]
fn video_of_one_colour_stays_that_colour_at_any_size() {
    use crate::video::{Frame, Matrix, convert, draw};
    for (w, h) in [(1u32, 1u32), (33, 17), (320, 180), (1920, 1080)] {
        let (ys, cs) = (
            w.next_multiple_of(64) as usize,
            w.div_ceil(2).next_multiple_of(32) as usize,
        );
        let (y, u, v) = (
            vec![93u8; ys * h as usize],
            vec![201u8; cs * h.div_ceil(2) as usize],
            vec![64u8; cs * h.div_ceil(2) as usize],
        );
        let frame = Frame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: ys,
            uv_stride: cs,
            width: w,
            height: h,
            matrix: Matrix::for_height(h),
            full_range: false,
        };
        let want = convert(93, 201, 64, Matrix::for_height(h), false);
        for (bw, bh) in [
            (1u32, 1u32),
            (w, h),
            (w * 2 + 1, h * 3),
            (w.div_ceil(3), h.div_ceil(5)),
            (640, 2),
            (3, 400),
        ] {
            let mut px = vec![0u32; (bw * bh) as usize];
            draw(&frame, bw, bh, 0..bh, &mut px, bw as usize);
            assert!(px.iter().all(|&p| p == want), "{w}x{h} in {bw}x{bh}");
        }
    }
}

#[test]
fn video_bands_give_the_pixels_of_the_whole() {
    use crate::video::{Frame, Matrix, draw};
    let mut state = 0x0dd_ba11_5eedu64;
    let (w, h) = (97u32, 55u32);
    let (y, u, v, ys, cs) = noisy_frame(w, h, &mut state);
    let frame = Frame {
        y: &y,
        u: &u,
        v: &v,
        y_stride: ys,
        uv_stride: cs,
        width: w,
        height: h,
        matrix: Matrix::Bt601,
        full_range: false,
    };
    // Enlarged, shrunk a little, shrunk a lot, and mixed.
    for (bw, bh) in [(w, h), (230, 131), (60, 40), (20, 11), (300, 9), (13, 200)] {
        let stride = bw as usize;
        let mut whole = vec![0u32; stride * bh as usize];
        draw(&frame, bw, bh, 0..bh, &mut whole, stride);
        assert!(whole.iter().all(|&p| p >> 24 == 0xFF), "opaque, {bw}x{bh}");
        let mut banded = vec![0u32; stride * bh as usize];
        let mut at = 0u32;
        for (i, rows) in [1u32, 7, 2, 30, 1000].iter().enumerate() {
            let end = (at + rows).min(bh);
            draw(
                &frame,
                bw,
                bh,
                at..end,
                &mut banded[at as usize * stride..end as usize * stride],
                stride,
            );
            at = end;
            if at == bh {
                break;
            }
            assert!(i < 4);
        }
        assert_eq!(whole, banded, "{bw}x{bh}");
    }
}

#[test]
fn video_reads_nothing_past_short_planes() {
    use crate::video::{Frame, Matrix, draw};
    // A caller's mistake must not stop the program: planes too short for
    // the size they claim.
    let frame = Frame {
        y: &[80; 100],
        u: &[128; 10],
        v: &[128; 10],
        y_stride: 64,
        uv_stride: 32,
        width: 64,
        height: 36,
        matrix: Matrix::Bt709,
        full_range: false,
    };
    let mut px = vec![0u32; 128 * 72];
    draw(&frame, 128, 72, 0..72, &mut px, 128);
    draw(&frame, 16, 9, 0..9, &mut px, 128);
    // A destination too short for its band, an empty box, an empty frame.
    draw(&frame, 128, 72, 0..72, &mut px[..300], 128);
    draw(&frame, 0, 72, 0..72, &mut px, 128);
    draw(&Frame { width: 0, ..frame }, 128, 72, 0..72, &mut px, 128);
}

/// The drawing benchmark (docs/plans/graphics.md §2): nanoseconds per pixel
/// for a 1920×1080 layer, the row loops beside the same work one pixel at a
/// time. Not a test of correctness; run it optimized with
/// `cargo test --release -p vros-ui -- --ignored --nocapture drawing_speed`.
#[test]
#[ignore = "a measurement, not a check"]
fn drawing_speed() {
    use crate::rows;
    use std::time::Instant;
    const N: usize = 1920 * 1080;
    let mut state = 7u64;
    let src: Vec<u32> = (0..N)
        .map(|i| {
            let a = (i * 7 % 256) as u32;
            let c = u32::from(mul(noise(&mut state) as u8, a as u8));
            a << 24 | c << 16 | c << 8 | c
        })
        .collect();
    let mut frame = vec![0xFF10_2030u32; N];
    let mut time = |name: &str, f: &mut dyn FnMut(&mut [u32])| {
        let mut best = f64::MAX;
        for _ in 0..8 {
            let start = Instant::now();
            f(&mut frame);
            best = best.min(start.elapsed().as_secs_f64());
        }
        std::println!(
            "{name:<46} {:6.2} ns a pixel  {:7.2} ms a 1080p layer",
            best * 1e9 / N as f64,
            best * 1e3
        );
    };
    time("copy (opaque layer)", &mut |f| f.copy_from_slice(&src));
    time("alpha blend, one pixel at a time", &mut |f| {
        for (d, &s) in f.iter_mut().zip(&src) {
            *d = over(s, *d);
        }
    });
    time("alpha blend, rows", &mut |f| rows::blend(f, &src));
    time("blend at 60% opacity, one pixel at a time", &mut |f| {
        for (d, &s) in f.iter_mut().zip(&src) {
            *d = over(scale(s, 153), *d);
        }
    });
    time("blend at 60% opacity, rows", &mut |f| {
        rows::blend_faded(f, &src, 153)
    });
    time("one colour at 50%, one pixel at a time", &mut |f| {
        for d in f.iter_mut() {
            *d = over(0x8010_2030, *d);
        }
    });
    time("one colour at 50%, rows", &mut |f| {
        rows::tint(f, 0x8010_2030)
    });
    // Real text, 40 lines of a sentence. `Canvas::text` still blends one
    // pixel at a time: a glyph's rows are a few pixels wide, and the row
    // loops gained nothing on them (docs/plans/graphics.md §2).
    let font = text::Font::new(SANS).unwrap();
    let mut raster = text::Rasterizer::new();
    for size in [14.0f32, 21.0] {
        let style = text::Style {
            size,
            weight: 400.0,
            tabular: false,
        };
        let line = text::shape(
            &font,
            "The quick brown fox jumps over the lazy dog, 0123456789 times; (and back) again & again.",
            style,
        );
        let step = (size * 1.4) as i32;
        let mut best = f64::MAX;
        for _ in 0..8 {
            let start = Instant::now();
            let mut c = canvas(&mut frame, 1920, 1080);
            for row in 0..40 {
                let baseline = 30 + row % 25 * step;
                c.text(
                    &mut raster,
                    0,
                    &font,
                    style,
                    &line,
                    4.0,
                    baseline,
                    Paint(0xFFEE_DDCC),
                );
            }
            best = best.min(start.elapsed().as_secs_f64());
        }
        let glyphs = 40 * line.glyphs.len();
        std::println!(
            "text at {size} px, drawing only                    {:6.0} ns a glyph   {:7.2} ms for {glyphs} glyphs",
            best * 1e9 / glyphs as f64,
            best * 1e3
        );
    }
    // A 1080p video frame to the screen (G2), on one thread.
    {
        use crate::video::{Frame, Matrix, draw};
        let (y, u, v, ys, cs) = noisy_frame(1920, 1080, &mut state);
        let frame = Frame {
            y: &y,
            u: &u,
            v: &v,
            y_stride: ys,
            uv_stride: cs,
            width: 1920,
            height: 1080,
            matrix: Matrix::Bt709,
            full_range: false,
        };
        for (w, h) in [(1920u32, 1080u32), (2560, 1440), (1280, 720), (640, 360)] {
            let mut px = vec![0u32; (w * h) as usize];
            let mut best = f64::MAX;
            for _ in 0..5 {
                let start = Instant::now();
                draw(&frame, w, h, 0..h, &mut px, w as usize);
                best = best.min(start.elapsed().as_secs_f64());
            }
            std::println!(
                "1080p video frame into {w}x{h:<24} {:6.2} ns a pixel  {:7.2} ms a frame",
                best * 1e9 / f64::from(w * h),
                best * 1e3
            );
        }
    }
}
