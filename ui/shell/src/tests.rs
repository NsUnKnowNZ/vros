use super::*;
use alloc::vec;

const SANS_TTF: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");
const MONO_TTF: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf");

fn output(scale: f32) -> Output {
    Output {
        width: 1920,
        height: 1080,
        scale,
        refresh_mhz: 60_000,
    }
}

#[test]
fn layout_scales_from_tokens() {
    let t = Tokens::base();
    let one = Layout::new(&t, &output(1.0));
    assert_eq!(one.rail, Rect::new(0, 0, 4, 1080));
    assert_eq!(one.command, Rect::new(640, 216, 640, 52));
    let big = Layout::new(&t, &output(1.5));
    assert_eq!(big.rail, Rect::new(0, 0, 6, 1080));
    assert_eq!(big.command, Rect::new(480, 216, 960, 78));
}

#[test]
fn rail_lights_the_current_task() {
    let t = Tokens::base();
    let mut px = vec![0u32; 4 * 200];
    let mut c = Canvas::new(&mut px, 4, 200, 4).unwrap();
    draw_rail(&mut c, &t, 1.0, 2, 1, false);
    let at = |y: i32| c.pixel(0, y).unwrap();
    assert_eq!(at(0), Paint::from(&t.surface.sunken).0);
    assert_eq!(
        at(20),
        Paint::from(&t.line.strong).0,
        "first segment, not current"
    );
    assert_eq!(
        at(16 + 40 + 4 + 1),
        Paint::from(&t.task.color(1)).0,
        "second, current"
    );
    assert_eq!(at(16 + 40 + 1), Paint::from(&t.surface.sunken).0, "gap");
}

#[test]
fn command_surface_has_edge_caret_and_placeholder() {
    let t = Tokens::base();
    let fonts = Fonts {
        sans: Font::new(SANS_TTF).unwrap(),
        mono: Font::new(MONO_TTF).unwrap(),
    };
    let mut raster = Rasterizer::new();
    let (w, h) = (640, 52);
    let mut px = vec![0u32; w * h];
    let mut c = Canvas::new(&mut px, w as u32, h as u32, w).unwrap();
    draw_command(&mut c, &t, 1.0, &fonts, &mut raster, 0);
    let overlay = Paint::from(&t.surface.overlay).0;
    assert_eq!(c.pixel(0, 0), Some(0), "the rounded corner is transparent");
    assert_eq!(c.pixel(320, 0), Some(Paint::from(&t.line.hairline).0));
    assert_eq!(c.pixel(320, 51), Some(Paint::from(&t.line.hairline).0));
    assert_eq!(c.pixel(600, 26), Some(overlay));
    // Some caret pixel in the task colour, and placeholder text pixels
    // that are neither background nor caret.
    let caret = Paint::from(&t.task.color(0)).0;
    let row: alloc::vec::Vec<u32> = (0..w as i32).map(|x| c.pixel(x, 26).unwrap()).collect();
    assert!(row.contains(&caret));
    let text = row
        .iter()
        .filter(|&&p| p != overlay && p != caret && p != Paint::from(&t.line.hairline).0)
        .count();
    assert!(text > 20, "placeholder glyphs on the middle row: {text}");
}
