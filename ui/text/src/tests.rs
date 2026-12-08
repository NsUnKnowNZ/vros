use super::*;

const SANS: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");
const MONO: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf");

fn body() -> Style {
    Style {
        size: 13.0,
        weight: 400.0,
        tabular: false,
    }
}

#[test]
fn fonts_load() {
    let sans = Font::new(SANS).unwrap();
    let mono = Font::new(MONO).unwrap();
    assert!(sans.has_weight_axis());
    assert!(!mono.has_weight_axis());
    let m = sans.metrics(13.0);
    assert!(m.ascent > 10.0 && m.ascent < 16.0, "{m:?}");
    assert!(m.descent > 2.0 && m.descent < 5.0, "{m:?}");
    assert!(m.cap_height > 8.0 && m.cap_height < 10.5, "{m:?}");
}

#[test]
fn shaping_gives_one_glyph_per_letter_and_a_plausible_width() {
    let sans = Font::new(SANS).unwrap();
    let line = shape(&sans, "Search apps", body());
    assert_eq!(line.glyphs.len(), 11);
    assert!(line.width > 55.0 && line.width < 90.0, "{}", line.width);
    // Origins increase left to right.
    assert!(line.glyphs.windows(2).all(|w| w[0].x <= w[1].x));
    assert_eq!(line.glyphs[7].cluster, 7);
}

#[test]
fn mono_advances_are_equal() {
    let mono = Font::new(MONO).unwrap();
    let line = shape(&mono, "il0W", body());
    let x: Vec<f32> = line.glyphs.iter().map(|g| g.x).collect();
    let step = x[1] - x[0];
    assert!((x[2] - x[1] - step).abs() < 1e-3 && (x[3] - x[2] - step).abs() < 1e-3);
    assert!((line.width - 4.0 * step).abs() < 1e-3);
}

#[test]
fn tabular_figures_line_up() {
    let sans = Font::new(SANS).unwrap();
    let tab = Style {
        tabular: true,
        ..body()
    };
    let ones = shape(&sans, "111", tab).width;
    let eights = shape(&sans, "888", tab).width;
    assert!((ones - eights).abs() < 1e-3, "{ones} vs {eights}");
    // (Plex's default figures are tabular already; `tnum` keeps them so
    // whatever a theme's font does by default.)
}

#[test]
fn weight_changes_the_variable_font() {
    let sans = Font::new(SANS).unwrap();
    let regular = shape(&sans, "Command", body()).width;
    let bold = shape(
        &sans,
        "Command",
        Style {
            weight: 700.0,
            ..body()
        },
    )
    .width;
    assert!(bold > regular, "{bold} <= {regular}");
}

#[test]
fn glyph_masks_have_ink_and_are_cached() {
    let sans = Font::new(SANS).unwrap();
    let line = shape(&sans, "H", body());
    let mut r = Rasterizer::new();
    let mask = r.mask(0, &sans, body(), line.glyphs[0].id, 0).clone();
    // An H at 13 px: about 9 px tall (cap height), a few px wide.
    assert!((8..=11).contains(&mask.height), "{mask:?}");
    assert!((6..=11).contains(&mask.width), "{mask:?}");
    assert_eq!(mask.data.len(), (mask.width * mask.height) as usize);
    // The stems are solid somewhere.
    assert!(
        mask.data.iter().any(|&c| c >= 200),
        "{:?}",
        mask.data.iter().max()
    );
    assert_eq!(r.cached().0, 1);
    let again = r.mask(0, &sans, body(), line.glyphs[0].id, 0).clone();
    assert_eq!(again, mask);
    assert_eq!(r.cached().0, 1);
    // A quarter-pixel shift is a different mask.
    assert_ne!(
        r.mask(0, &sans, body(), line.glyphs[0].id, 2).data,
        mask.data
    );
    assert_eq!(r.cached().0, 2);
}

#[test]
fn positions_split_into_pixels_and_quarters() {
    assert_eq!(split_x(0.0), (0, 0));
    assert_eq!(split_x(1.25), (1, 1));
    assert_eq!(split_x(2.6), (2, 2));
    assert_eq!(split_x(2.9), (3, 0));
    assert_eq!(split_x(-0.25), (-1, 3));
}
