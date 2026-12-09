use super::*;

const META: &str = "[meta]\nname = \"t\"\nversion = \"1.0.0\"\nschema = 1\ninherits = \"base\"\nappearance = \"dark\"\n";

const GLYPH: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5"><rect x="3.75" y="3.75" width="12.5" height="12.5" rx="3"/></svg>"#;

const CURSOR: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M5 3v16l4-4 3 6 2-1-3-6h5Z" fill="#F0EEEB" stroke="#110F0D" stroke-width="1.5" paint-order="stroke fill"/></svg>"##;

fn package(files: &[(&str, &[u8])]) -> Package {
    Package {
        files: files
            .iter()
            .map(|(p, d)| (p.to_string(), d.to_vec()))
            .collect(),
    }
}

fn problems(p: &Package) -> Vec<String> {
    check(p).problems.iter().map(ToString::to_string).collect()
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, width, height);
    e.set_color(png::ColorType::Rgb);
    e.set_compression(png::Compression::Fastest);
    let mut w = e.write_header().unwrap();
    let mut data = vec![0u8; (width * height * 3) as usize];
    for (i, p) in data.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        p.copy_from_slice(&[(i % 7) as u8 * 30, 20, 40]);
    }
    w.write_image_data(&data).unwrap();
    w.finish().unwrap();
    out
}

#[test]
fn a_partial_theme_passes() {
    let p = package(&[("theme.toml", META.as_bytes())]);
    let c = check(&p);
    assert!(c.passes(), "{:?}", c.problems);
    assert_eq!(c.found, ["theme t 1.0.0 (Dark)"]);
}

#[test]
fn token_and_toml_problems_name_the_key() {
    let bad = format!("{META}[color.text]\nprimary = \"oklch(0.25 0.006 80)\"\n");
    let p = package(&[("theme.toml", bad.as_bytes())]);
    assert!(
        problems(&p)
            .iter()
            .any(|e| e.starts_with("theme.toml color.text.primary on surface.base: contrast"))
    );
    let p = package(&[("theme.toml", b"[meta]\nname = 1")]);
    assert_eq!(problems(&p).len(), 1);
    assert!(problems(&package(&[]))[0].starts_with("theme.toml: missing"));
}

#[test]
fn glyphs_must_be_current_color_on_the_grid() {
    let black = GLYPH.replace("currentColor", "#000000");
    let wide = GLYPH.replace("1.5", "2");
    let p = package(&[
        ("theme.toml", META.as_bytes()),
        ("LICENSE", b"MIT"),
        ("icons/process.svg", GLYPH.as_bytes()),
        ("icons/stop.svg", black.as_bytes()),
        ("icons/pause.svg", wide.as_bytes()),
        ("icons/rocket.svg", GLYPH.as_bytes()),
        (
            "icons/task.svg",
            GLYPH.replace("0 0 20 20", "0 0 24 24").as_bytes(),
        ),
        (
            "icons/log.svg",
            br#"<svg viewBox="0 0 20 20"><text>x</text></svg>"#,
        ),
    ]);
    let got = problems(&p);
    assert_eq!(
        got,
        [
            "icons/log.svg: not in the SVG subset: <text>: element is not in the subset",
            "icons/pause.svg: stroke width 2, the theme's icon.stroke is 1.5",
            "icons/rocket.svg: not a system glyph name (DESIGN.md §10.2)",
            "icons/stop.svg: paints with #000000, needs currentColor only (the theme colours glyphs)",
            "icons/task.svg: viewBox is 0 0 24 24, needs 0 0 20 20",
        ],
    );
}

#[test]
fn assets_need_a_licence() {
    let p = package(&[
        ("theme.toml", META.as_bytes()),
        ("icons/process.svg", GLYPH.as_bytes()),
    ]);
    assert_eq!(
        problems(&p),
        ["LICENSE: missing: a package with assets needs the licences for them (DESIGN.md §10.6)"]
    );
}

#[test]
fn cursors_need_hotspots_and_at_most_two_colours() {
    let theme = format!("{META}[cursor]\ntheme = \"cursors\"\nsize = 24\n");
    let three = CURSOR.replace(
        "/></svg>",
        r##"/><circle cx="2" cy="2" r="1" fill="#FF0000"/></svg>"##,
    );
    let p = package(&[
        ("theme.toml", theme.as_bytes()),
        ("LICENSE", b"MIT"),
        ("cursors/cursors.toml", b"[default]\nhotspot = [5, 3]\n[text]\nhotspot = [30, 1]\n[pointer]\nhotspot = [10.5, 3]\n"),
        ("cursors/default.svg", CURSOR.as_bytes()),
        ("cursors/text.svg", CURSOR.as_bytes()),
        ("cursors/pointer.svg", three.as_bytes()),
    ]);
    assert_eq!(
        problems(&p),
        [
            "cursors/cursors.toml [text]: needs hotspot = [x, y] inside the 24 x 24 grid",
            "cursors/pointer.svg: 3 colours, at most 2 allowed",
        ]
    );
}

#[test]
fn wallpapers_are_checked_and_installed_as_qoi() {
    let theme = format!(
        "{META}# the wallpaper\n[wallpaper]\nfile = \"wallpapers/w.png\" # kept\nfocus = [0.5, 0.4]\n"
    );
    let small = package(&[
        ("theme.toml", theme.as_bytes()),
        ("LICENSE", b"x"),
        ("wallpapers/w.png", &png(64, 36)),
    ]);
    assert_eq!(
        problems(&small),
        ["wallpapers/w.png: 64x36, at least 3840x2160"]
    );
    assert!(install(&small).is_err());
    let missing = package(&[("theme.toml", theme.as_bytes()), ("LICENSE", b"x")]);
    assert_eq!(
        problems(&missing),
        ["wallpapers/w.png: missing (wallpaper.file names it)"]
    );

    let big = png(3840, 2160);
    let p = package(&[
        ("theme.toml", theme.as_bytes()),
        ("LICENSE", b"x"),
        ("wallpapers/w.png", &big),
    ]);
    let c = check(&p);
    assert!(c.passes(), "{:?}", c.problems);
    assert!(
        c.found
            .iter()
            .any(|f| f == "wallpaper wallpapers/w.png 3840x2160 PNG")
    );
    let installed = install(&p).unwrap();
    assert!(!installed.files.contains_key("wallpapers/w.png"));
    let qoi = &installed.files["wallpapers/w.qoi"];
    let mut d = vros_qoi::Decoder::new(qoi).unwrap();
    assert_eq!((d.header().width, d.header().height), (3840, 2160));
    assert_eq!(d.next_rgba(), [0, 20, 40, 255]);
    assert_eq!(d.next_rgba(), [30, 20, 40, 255]);
    let text = std::str::from_utf8(&installed.files["theme.toml"]).unwrap();
    assert!(text.contains("# the wallpaper"), "{text}");
    assert!(text.contains("file = \"wallpapers/w.qoi\""), "{text}");
    // The installed form passes too, and installs as itself.
    assert!(check(&installed).passes());
    assert_eq!(install(&installed).unwrap(), installed);
}

fn rgba_png(width: u32, height: u32, alpha: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, width, height);
    let channels = if alpha { 4 } else { 3 };
    e.set_color(if alpha {
        png::ColorType::Rgba
    } else {
        png::ColorType::Rgb
    });
    e.set_compression(png::Compression::Fastest);
    let mut w = e.write_header().unwrap();
    // Left half opaque amber, right half transparent.
    let mut data = Vec::new();
    for _ in 0..height {
        for x in 0..width {
            let a = if x < width / 2 { 255 } else { 0 };
            data.extend_from_slice(&[0xE0, 0xA4, 0x58, a][..channels]);
        }
    }
    w.write_image_data(&data).unwrap();
    w.finish().unwrap();
    out
}

#[test]
fn colour_icons_need_alpha_and_size_and_install_as_qoi() {
    let bad = package(&[
        ("theme.toml", META.as_bytes()),
        ("LICENSE", b"x"),
        ("icons/file.png", &rgba_png(256, 256, false)),
        ("icons/folder.png", &rgba_png(128, 128, true)),
        ("icons/rocket.png", &rgba_png(256, 256, true)),
        ("apps/term.gif", b"GIF89a"),
    ]);
    assert_eq!(
        problems(&bad),
        [
            "apps/term.gif: icons are .svg (one colour) or .png (full colour, with alpha)",
            "icons/file.png: no alpha channel: full-colour icons are cut out (transparent background)",
            "icons/folder.png: 128x128, needs a square of at least 256x256",
            "icons/rocket.png: not a system glyph name (DESIGN.md §10.2)",
        ]
    );

    let p = package(&[
        ("theme.toml", META.as_bytes()),
        ("LICENSE", b"x"),
        ("icons/file.png", &rgba_png(1024, 1024, true)),
        ("icons/folder.svg", GLYPH.as_bytes()),
        ("apps/term.png", &rgba_png(256, 256, true)),
    ]);
    let c = check(&p);
    assert!(c.passes(), "{:?}", c.problems);
    assert!(
        c.found.iter().any(|f| f == "2 full-colour icon(s)"),
        "{:?}",
        c.found
    );
    let installed = install(&p).unwrap();
    assert!(!installed.files.contains_key("icons/file.png"));
    assert!(installed.files.contains_key("icons/folder.svg"));
    let mut d = vros_qoi::Decoder::new(&installed.files["icons/file.qoi"]).unwrap();
    let h = d.header();
    assert_eq!((h.width, h.height, h.channels), (256, 256, 4));
    assert_eq!(d.next_rgba(), [0xE0, 0xA4, 0x58, 255]);
    let row: Vec<[u8; 4]> = (1..256).map(|_| d.next_rgba()).collect();
    assert_eq!(row[254], [0, 0, 0, 0]);
    assert!(installed.files.contains_key("apps/term.qoi"));
    assert!(check(&installed).passes());
    assert_eq!(install(&installed).unwrap(), installed);
}
