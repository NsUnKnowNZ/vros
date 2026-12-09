use super::*;

const GLYPH: &str = r#"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="3.75" y="3.75" width="12.5" height="12.5" rx="3"/><circle cx="10" cy="10" r="2.5"/><metadata><c2pa:manifest>AAAA</c2pa:manifest></metadata></svg>"#;

#[test]
fn parses_a_glyph() {
    let svg = parse(GLYPH).unwrap();
    assert_eq!(svg.view_box, [0.0, 0.0, 20.0, 20.0]);
    assert_eq!(svg.shapes.len(), 2);
    assert!(svg.colors().is_empty());
    assert_eq!(svg.stroke_widths(), vec![1.5]);
    assert!(svg.shapes.iter().all(|s| s.fill.is_none() && s.stroke == Some(Color::Current)));
}

#[test]
fn renders_strokes_not_fills() {
    let svg = parse(GLYPH).unwrap();
    let m = svg.mask(40);
    // The square's stroke at its left edge (x 3.75 -> 7.5 px), not the
    // empty middle between the square and the circle.
    let at = |x: usize, y: usize| m[y * 40 + x];
    assert!(at(7, 20) > 128, "stroke {}", at(7, 20));
    assert_eq!(at(20, 20), 0, "the circle's middle is empty");
    assert_eq!(at(11, 20), 0, "between the square and the circle");
    assert!(at(14, 20) > 128, "the circle's stroke {}", at(14, 20));
    assert_eq!(at(0, 0), 0);
}

#[test]
fn refuses_what_is_not_in_the_subset() {
    for (text, element) in [
        (r#"<svg viewBox="0 0 20 20"><text>hi</text></svg>"#, "text"),
        (r#"<svg viewBox="0 0 20 20"><image href="a.png"/></svg>"#, "image"),
        (r#"<svg viewBox="0 0 20 20"><path d="M0 0" style="fill:red"/></svg>"#, "path"),
        (r#"<svg viewBox="0 0 20 20"><path d="M0 0" filter="url(#f)"/></svg>"#, "path"),
        (r#"<svg viewBox="0 0 20 20"><path d="M0 0" stroke="red"/></svg>"#, "path"),
        (r#"<svg width="20"><path d="M0 0"/></svg>"#, "svg"),
        (r#"<svg viewBox="0 0 20 20"><g><path d="M0 0"/></svg>"#, "svg"),
    ] {
        let e = parse(text).unwrap_err();
        assert_eq!(e.element, element, "{text}: {e}");
    }
}

#[test]
fn black_strokes_are_a_colour_not_current_color() {
    let svg = parse(r##"<svg viewBox="0 0 20 20"><path d="M2 2L18 18" stroke="#000000"/></svg>"##)
        .unwrap();
    assert_eq!(svg.colors(), vec![0]);
}

#[test]
fn transforms_and_groups_apply() {
    let svg = parse(
        r#"<svg viewBox="0 0 20 20" fill="currentColor"><g transform="translate(10 0)"><rect width="10" height="10"/></g></svg>"#,
    )
    .unwrap();
    let m = svg.mask(20);
    assert!(m[5 * 20 + 15] > 250, "moved right");
    assert_eq!(m[5 * 20 + 5], 0, "not left");
}

