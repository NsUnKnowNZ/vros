use super::*;

const GRAPHITE: &str = include_str!("../../../system/themes/graphite/theme.toml");

#[test]
fn base_resolves_and_passes_its_checks() {
    let t = Tokens::base();
    assert_eq!(t.name, "base");
    assert_eq!(t.appearance, Appearance::Dark);
    assert_eq!(t.task.hues.len(), 12);
    assert_eq!(t.layout.command_width, 640.0);
    assert_eq!(t.space[8], 48.0);
    assert_eq!(check(&t), Vec::new());
}

#[test]
fn graphite_inherits_everything_but_its_name_and_wallpaper() {
    let g = Tokens::from_toml(GRAPHITE).unwrap();
    let base = Tokens::base();
    assert_eq!(g.name, "graphite");
    assert_eq!(
        g.wallpaper.as_ref().map(|w| w.file.as_str()),
        Some("wallpapers/graphite.jpg")
    );
    assert_eq!(
        Tokens {
            name: "base".into(),
            wallpaper: None,
            ..g.clone()
        },
        base
    );
    assert_eq!(check(&g), Vec::new());
}

#[test]
fn partial_theme_overrides_one_value() {
    let t = Tokens::from_toml(
        "[meta]\nname = \"x\"\nversion = \"1\"\nschema = 1\ninherits = \"base\"\nappearance = \"dark\"\n\
         [color.task]\nhues = [200]\n",
    )
    .unwrap();
    assert_eq!(t.task.hues, [200.0]);
    // The rest of [color.task] still comes from the base.
    assert_eq!(t.task.lightness, 0.74);
}

#[test]
fn missing_key_without_inheritance_is_named() {
    let without_text = BASE.replace("[color.text]", "[color.text_]");
    let e = Tokens::from_toml(&without_text).unwrap_err();
    assert_eq!(e.key, "color.text");
}

#[test]
fn bad_values_are_refused() {
    let bad = BASE.replace("\"oklch(0.95 0.005 80)\"", "\"#ffffff\"");
    assert_eq!(
        Tokens::from_toml(&bad).unwrap_err().key,
        "color.text.primary"
    );
    let bad = BASE.replace("schema      = 1", "schema      = 2");
    assert_eq!(Tokens::from_toml(&bad).unwrap_err().key, "meta.schema");
    let bad = BASE.replace("hairline    = \"1phys\"", "hairline    = 1");
    assert_eq!(Tokens::from_toml(&bad).unwrap_err().key, "stroke.hairline");
}

#[test]
fn oklch_converts_like_the_reference() {
    // Reference values from the OKLab definition (Ottosson, 2020).
    assert_eq!(Color::oklch(1.0, 0.0, 0.0).srgb8(), [255, 255, 255, 255]);
    assert_eq!(Color::oklch(0.0, 0.0, 0.0).srgb8(), [0, 0, 0, 255]);
    // sRGB red is oklch(0.62796 0.25768 29.234).
    let [r, g, b, _] = Color::oklch(0.627_96, 0.257_68, 29.234).srgb8();
    assert!(r >= 254 && g <= 1 && b <= 1, "{r} {g} {b}");
    // Mid grey: L 0.59987 is sRGB 128.
    assert_eq!(
        Color::oklch(0.599_87, 0.0, 0.0).srgb8()[..3],
        [128, 128, 128]
    );
    let c = Color::parse("oklch(0.10 0.004 70 / 0.55)").unwrap();
    assert_eq!(c.srgb8()[3], 140);
}

#[test]
fn srgb_encoding_round_trips() {
    for v in 0..=255u8 {
        assert_eq!(encode(decode(v)), v);
    }
}

#[test]
fn contrast_matches_wcag() {
    let white = Color::oklch(1.0, 0.0, 0.0);
    let black = Color::oklch(0.0, 0.0, 0.0);
    assert!((contrast(&white, &black) - 21.0).abs() < 0.01);
    assert!((contrast(&black, &black) - 1.0).abs() < 0.001);
}

#[test]
fn low_contrast_theme_fails_the_check() {
    let dim = BASE.replace("muted       = \"oklch(0.62", "muted       = \"oklch(0.30");
    let t = Tokens::from_toml(&dim).unwrap();
    let problems = check(&t);
    assert!(
        problems
            .iter()
            .any(|p| p.key == "color.text.muted on surface.base")
    );
}

#[test]
fn type_and_motion_rules() {
    let bad = BASE
        .replace("caption     = [11, 16, 450]", "caption     = [10, 11, 450]")
        .replace("slow            = 220", "slow            = 500");
    let t = Tokens::from_toml(&bad).unwrap();
    let keys: Vec<String> = check(&t).into_iter().map(|e| e.key).collect();
    assert!(keys.contains(&"type.scale.caption".to_string()));
    assert!(keys.contains(&"motion.slow".to_string()));
}

#[test]
fn lengths_round_to_physical_pixels() {
    assert_eq!(px(4.0, 1.0), 4);
    assert_eq!(px(4.0, 1.5), 6);
    assert_eq!(px(13.0, 1.5), 20); // 19.5 rounds up
    assert_eq!(px(640.0, 1.25), 800);
}

#[test]
fn reduced_motion_zeroes_durations() {
    let mut t = Tokens::base();
    assert_eq!(t.motion.duration(t.motion.standard), 140.0);
    t.motion.reduce = true;
    assert_eq!(t.motion.duration(t.motion.standard), 0.0);
}

#[test]
fn wallpaper_and_cursor_are_optional() {
    let t = Tokens::base();
    assert_eq!(t.wallpaper, None);
    assert_eq!(t.cursor, None);
    let theme = "[meta]\nname = \"w\"\nversion = \"1\"\nschema = 1\ninherits = \"base\"\nappearance = \"dark\"\n";
    let t = Tokens::from_toml(&format!(
        "{theme}[wallpaper]\nfile = \"wallpapers/w.qoi\"\nfocus = [0.5, 0.4]\n[cursor]\ntheme = \"cursors\"\nsize = 24\n"
    ))
    .unwrap();
    let w = t.wallpaper.unwrap();
    assert_eq!(
        (w.file.as_str(), w.focus, w.dim),
        ("wallpapers/w.qoi", [0.5, 0.4], 0.0)
    );
    assert_eq!(t.cursor.unwrap().size, 24.0);
    for bad in [
        "[wallpaper]\nfile = \"../etc/x\"\n",
        "[wallpaper]\nfile = \"/x.qoi\"\n",
        "[wallpaper]\nfile = \"x.qoi\"\nfocus = [2, 0]\n",
        "[wallpaper]\nfile = \"x.qoi\"\ndim = 1.5\n",
        "[wallpaper]\nfocus = [0.5, 0.5]\n",
    ] {
        let e = Tokens::from_toml(&format!("{theme}{bad}")).unwrap_err();
        assert!(e.key.starts_with("wallpaper"), "{bad}: {e}");
    }
}
