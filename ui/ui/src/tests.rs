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
