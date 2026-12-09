//! Theme packages (DESIGN.md §9, §10): a folder with a `theme.toml` and
//! its assets.
//!
//! - [`check`] applies every rule of §9.4 and §10 (`vros theme check`):
//!   the tokens' (keys, contrast, sizes, durations), then the assets'
//!   (wallpaper size and format, glyph subset, grid and stroke, cursor
//!   hotspots, licences). Every problem is reported, not only the first,
//!   so a generator learns exactly which rule it broke.
//! - [`install`] makes the installed form of a package that passes: the
//!   wallpaper decoded once and stored as QOI (which the shell streams),
//!   and `theme.toml` pointing at it. Everything else is copied as it is.
//!
//! Packages are maps of relative path to bytes, so the same code runs in
//! the host tools (`cargo xtask theme-check`, the image build) and in
//! `vros theme` on VROS.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use vros_tokens::Tokens;

#[cfg(test)]
mod tests;

/// The system glyph names a theme may provide (DESIGN.md §10.2): any
/// other `icons/*.svg` is refused.
pub const ICONS: [&str; 46] = [
    "account",
    "app",
    "audio",
    "audio-muted",
    "chevron-down",
    "chevron-right",
    "close",
    "copy",
    "cpu",
    "deps",
    "display",
    "driver",
    "error",
    "file",
    "folder",
    "info",
    "inspect",
    "journal",
    "keyboard",
    "limit",
    "lock",
    "log",
    "measured",
    "memory",
    "move",
    "network",
    "network-off",
    "ok",
    "open",
    "pause",
    "pin",
    "process",
    "reported",
    "resume",
    "search",
    "service",
    "setting",
    "stop",
    "storage",
    "task",
    "terminal",
    "urgent",
    "usb",
    "wake",
    "warn",
    "why",
];

/// The pointer shapes a theme may provide (DESIGN.md §10.4).
pub const CURSORS: [&str; 9] = [
    "default",
    "text",
    "pointer",
    "move",
    "resize-ew",
    "resize-ns",
    "resize-nesw",
    "resize-nwse",
    "not-allowed",
];

/// The cursor grid (DESIGN.md §10.4).
pub const CURSOR_GRID: f32 = 24.0;
/// Wallpaper limits (DESIGN.md §10.1).
pub const WALLPAPER_MIN: (u32, u32) = (3840, 2160);
pub const WALLPAPER_BYTES_MAX: usize = 32 << 20;

/// A theme package: relative path (with `/`) to contents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Package {
    pub files: BTreeMap<String, Vec<u8>>,
}

impl Package {
    /// Reads every file under `dir`.
    pub fn read_dir(dir: &Path) -> std::io::Result<Self> {
        fn walk(
            dir: &Path,
            prefix: &str,
            out: &mut BTreeMap<String, Vec<u8>>,
        ) -> std::io::Result<()> {
            for entry in std::fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = format!("{prefix}{name}");
                if entry.file_type()?.is_dir() {
                    walk(&entry.path(), &format!("{path}/"), out)?;
                } else {
                    out.insert(path, std::fs::read(entry.path())?);
                }
            }
            Ok(())
        }
        let mut files = BTreeMap::new();
        walk(dir, "", &mut files)?;
        Ok(Package { files })
    }

    /// Writes every file under `dir`, making folders as needed.
    pub fn write_dir(&self, dir: &Path) -> std::io::Result<()> {
        for (path, data) in &self.files {
            let to = dir.join(path);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(to, data)?;
        }
        Ok(())
    }

    fn text(&self, path: &str) -> Option<&str> {
        std::str::from_utf8(self.files.get(path)?).ok()
    }
}

/// One broken rule: the file (or `theme.toml` key) and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub at: String,
    pub problem: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.problem)
    }
}

fn problem(at: impl Into<String>, problem: impl Into<String>) -> Problem {
    Problem {
        at: at.into(),
        problem: problem.into(),
    }
}

/// What [`check`] found.
#[derive(Debug, Clone)]
pub struct Checked {
    /// The resolved tokens, if `theme.toml` resolves.
    pub tokens: Option<Tokens>,
    pub problems: Vec<Problem>,
    /// What the package holds, one line each (for `vros theme check`).
    pub found: Vec<String>,
}

impl Checked {
    pub fn passes(&self) -> bool {
        self.problems.is_empty()
    }
}

/// A wallpaper's size and colour facts, from its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageFacts {
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    /// Tagged with an ICC profile that is not sRGB.
    pub foreign_profile: bool,
}

/// An ICC profile whose description names sRGB (the usual "sRGB IEC61966"
/// profiles) is sRGB; any other profile would need converting, which
/// this system does not do.
fn is_srgb_profile(icc: &[u8]) -> bool {
    icc.windows(4).any(|w| w == b"sRGB") || icc.windows(8).any(|w| w == b"s\0R\0G\0B\0")
}

/// Reads a wallpaper's header: PNG, JPEG or QOI.
pub fn image_facts(data: &[u8]) -> Result<ImageFacts, String> {
    if data.starts_with(b"\x89PNG") {
        let d = png::Decoder::new(std::io::Cursor::new(data));
        let r = d
            .read_info()
            .map_err(|e| format!("not a readable PNG: {e}"))?;
        let info = r.info();
        let foreign = info.srgb.is_none()
            && info
                .icc_profile
                .as_ref()
                .is_some_and(|icc| !is_srgb_profile(icc));
        Ok(ImageFacts {
            width: info.width,
            height: info.height,
            format: "PNG",
            foreign_profile: foreign,
        })
    } else if data.starts_with(&[0xff, 0xd8]) {
        let mut d =
            zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(data));
        d.decode_headers()
            .map_err(|e| format!("not a readable JPEG: {e:?}"))?;
        let (w, h) = d.dimensions().ok_or("not a readable JPEG: no size")?;
        Ok(ImageFacts {
            width: w as u32,
            height: h as u32,
            format: "JPEG",
            foreign_profile: d.icc_profile().is_some_and(|icc| !is_srgb_profile(&icc)),
        })
    } else if let Some(h) = vros_qoi::Header::read(data) {
        Ok(ImageFacts {
            width: h.width,
            height: h.height,
            format: "QOI",
            foreign_profile: h.colorspace != 0,
        })
    } else {
        Err("not a PNG, JPEG or QOI image".into())
    }
}

/// Decodes a wallpaper to 8-bit RGB rows.
pub fn decode_rgb(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let facts = image_facts(data)?;
    match facts.format {
        "PNG" => {
            let mut d = png::Decoder::new(std::io::Cursor::new(data));
            d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut r = d.read_info().map_err(|e| e.to_string())?;
            let mut buf = vec![0; r.output_buffer_size().ok_or("PNG too large")?];
            let frame = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
            let buf = &buf[..frame.buffer_size()];
            let rgb = match frame.color_type {
                png::ColorType::Rgb => buf.to_vec(),
                png::ColorType::Rgba => buf
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect(),
                png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g]).collect(),
                png::ColorType::GrayscaleAlpha => buf
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[0], p[0]])
                    .collect(),
                png::ColorType::Indexed => return Err("indexed PNG not expanded".into()),
            };
            Ok((frame.width, frame.height, rgb))
        }
        "JPEG" => {
            let options = zune_jpeg::zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB)
                .set_max_width(1 << 14)
                .set_max_height(1 << 14);
            let mut d = zune_jpeg::JpegDecoder::new_with_options(
                zune_jpeg::zune_core::bytestream::ZCursor::new(data),
                options,
            );
            let rgb = d.decode().map_err(|e| format!("{e:?}"))?;
            Ok((facts.width, facts.height, rgb))
        }
        _ => {
            let mut d = vros_qoi::Decoder::new(data).ok_or("bad QOI")?;
            let n = facts.width as usize * facts.height as usize;
            Ok((
                facts.width,
                facts.height,
                (0..n)
                    .flat_map(|_| {
                        let [r, g, b, _] = d.next_rgba();
                        [r, g, b]
                    })
                    .collect(),
            ))
        }
    }
}

/// Checks one glyph or cursor file against the subset and its grid.
fn check_svg(
    path: &str,
    data: &[u8],
    grid: f32,
    stroke: Option<f32>,
    colours_max: usize,
    problems: &mut Vec<Problem>,
) {
    let Ok(text) = std::str::from_utf8(data) else {
        problems.push(problem(path, "not UTF-8 text"));
        return;
    };
    let svg = match vros_svg::parse(text) {
        Ok(s) => s,
        Err(e) => {
            problems.push(problem(path, format!("not in the SVG subset: {e}")));
            return;
        }
    };
    let [x, y, w, h] = svg.view_box;
    if (x, y, w, h) != (0.0, 0.0, grid, grid) {
        problems.push(problem(
            path,
            format!("viewBox is {x} {y} {w} {h}, needs 0 0 {grid} {grid}"),
        ));
    }
    let colours = svg.colors();
    if colours_max == 0 && !colours.is_empty() {
        let list: Vec<String> = colours.iter().map(|c| format!("#{c:06X}")).collect();
        problems.push(problem(
            path,
            format!(
                "paints with {}, needs currentColor only (the theme colours glyphs)",
                list.join(", ")
            ),
        ));
    } else if colours.len() > colours_max {
        problems.push(problem(
            path,
            format!("{} colours, at most {colours_max} allowed", colours.len()),
        ));
    }
    if let Some(want) = stroke {
        for s in svg.stroke_widths() {
            if (s - want).abs() > 0.01 {
                problems.push(problem(
                    path,
                    format!("stroke width {s}, the theme's icon.stroke is {want}"),
                ));
            }
        }
    }
    if svg.shapes.is_empty() {
        problems.push(problem(path, "draws nothing"));
    }
}

/// Applies the rules of DESIGN.md §9.4 and §10 to a package.
pub fn check(p: &Package) -> Checked {
    let mut problems = Vec::new();
    let mut found = Vec::new();
    let Some(text) = p.text("theme.toml") else {
        problems.push(problem("theme.toml", "missing (or not UTF-8)"));
        return Checked {
            tokens: None,
            problems,
            found,
        };
    };
    let tokens = match Tokens::from_toml(text) {
        Ok(t) => t,
        Err(e) => {
            problems.push(problem(format!("theme.toml {}", e.key), e.problem));
            return Checked {
                tokens: None,
                problems,
                found,
            };
        }
    };
    found.push(format!(
        "theme {} {} ({:?})",
        tokens.name, tokens.version, tokens.appearance
    ));
    for e in vros_tokens::check(&tokens) {
        problems.push(problem(format!("theme.toml {}", e.key), e.problem));
    }
    let mut assets = false;
    if let Some(w) = &tokens.wallpaper {
        assets = true;
        match p.files.get(&w.file) {
            None => problems.push(problem(&w.file, "missing (wallpaper.file names it)")),
            Some(data) => {
                if data.len() > WALLPAPER_BYTES_MAX {
                    problems.push(problem(
                        &w.file,
                        format!("{} MiB, at most 32 MiB", data.len() >> 20),
                    ));
                }
                match image_facts(data) {
                    Err(e) => problems.push(problem(&w.file, e)),
                    Ok(f) => {
                        found.push(format!(
                            "wallpaper {} {}x{} {}",
                            w.file, f.width, f.height, f.format
                        ));
                        let (mw, mh) = WALLPAPER_MIN;
                        // Either orientation (a portrait output's wallpaper).
                        let (long, short) = (f.width.max(f.height), f.width.min(f.height));
                        if long < mw || short < mh {
                            problems.push(problem(
                                &w.file,
                                format!("{}x{}, at least {mw}x{mh}", f.width, f.height),
                            ));
                        }
                        if f.foreign_profile {
                            problems.push(problem(
                                &w.file,
                                "tagged with a colour profile other than sRGB (convert it to sRGB)",
                            ));
                        }
                    }
                }
            }
        }
    }
    let mut icons = 0;
    let mut apps = 0;
    for (path, data) in &p.files {
        if let Some(name) = path.strip_prefix("icons/") {
            assets = true;
            icons += 1;
            match name.strip_suffix(".svg") {
                Some(n) if ICONS.contains(&n) => {}
                Some(_) => {
                    problems.push(problem(path, "not a system glyph name (DESIGN.md §10.2)"))
                }
                None => problems.push(problem(path, "icons are .svg files")),
            }
            check_svg(
                path,
                data,
                tokens.icon.grid,
                Some(tokens.icon.stroke),
                0,
                &mut problems,
            );
        } else if let Some(name) = path.strip_prefix("apps/") {
            assets = true;
            apps += 1;
            if !name.ends_with(".svg") {
                problems.push(problem(path, "app glyphs are .svg files"));
            }
            check_svg(path, data, tokens.icon.app_glyph, None, 0, &mut problems);
        }
    }
    if icons > 0 {
        found.push(format!("{icons} system glyph(s)"));
    }
    if apps > 0 {
        found.push(format!("{apps} app glyph(s)"));
    }
    if let Some(c) = &tokens.cursor {
        assets = true;
        check_cursors(p, &c.theme, &mut problems, &mut found);
    }
    let fonts: Vec<&String> = p.files.keys().filter(|f| f.starts_with("fonts/")).collect();
    if !fonts.is_empty() {
        assets = true;
        let licence = fonts.iter().any(|f| {
            let n = f.to_ascii_lowercase();
            n.contains("ofl") || n.contains("licen")
        });
        if !licence {
            problems.push(problem(
                "fonts/",
                "no licence file next to the fonts (DESIGN.md §10.3)",
            ));
        }
        found.push(format!("{} font file(s)", fonts.len()));
    }
    if assets && !p.files.keys().any(|f| f.starts_with("LICENSE")) {
        problems.push(problem(
            "LICENSE",
            "missing: a package with assets needs the licences for them (DESIGN.md §10.6)",
        ));
    }
    Checked {
        tokens: Some(tokens),
        problems,
        found,
    }
}

fn check_cursors(p: &Package, folder: &str, problems: &mut Vec<Problem>, found: &mut Vec<String>) {
    let toml_path = format!("{folder}/cursors.toml");
    let Some(text) = p.text(&toml_path) else {
        problems.push(problem(
            &toml_path,
            "missing (cursor.theme names the folder)",
        ));
        return;
    };
    let table: toml_edit::DocumentMut = match text.parse() {
        Ok(t) => t,
        Err(e) => {
            problems.push(problem(&toml_path, format!("not valid TOML: {e}")));
            return;
        }
    };
    let mut count = 0;
    for (name, item) in table.iter() {
        let at = format!("{toml_path} [{name}]");
        if !CURSORS.contains(&name) {
            problems.push(problem(&at, "not a cursor name (DESIGN.md §10.4)"));
        }
        let hotspot: Option<Vec<f64>> = item.get("hotspot").and_then(|h| h.as_array()).map(|a| {
            a.iter()
                .filter_map(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
                .collect()
        });
        match hotspot.as_deref() {
            Some(&[x, y]) if (0.0..=24.0).contains(&x) && (0.0..=24.0).contains(&y) => {}
            _ => problems.push(problem(
                &at,
                "needs hotspot = [x, y] inside the 24 x 24 grid",
            )),
        }
        let svg = format!("{folder}/{name}.svg");
        match p.files.get(&svg) {
            None => problems.push(problem(&svg, "missing (cursors.toml names it)")),
            Some(data) => check_svg(&svg, data, CURSOR_GRID, None, 2, problems),
        }
        count += 1;
    }
    if !table.contains_key("default") {
        problems.push(problem(&toml_path, "no [default] cursor"));
    }
    found.push(format!("{count} cursor(s)"));
}

/// The installed form of a package that passes [`check`]: the wallpaper
/// as QOI (`<name>.qoi` next to it, the original left out) and
/// `theme.toml` naming it. Returns the problems instead if it does not
/// pass.
pub fn install(p: &Package) -> Result<Package, Vec<Problem>> {
    let checked = check(p);
    if !checked.passes() {
        return Err(checked.problems);
    }
    let mut out = p.clone();
    if let Some(w) = checked.tokens.as_ref().and_then(|t| t.wallpaper.as_ref())
        && !w.file.ends_with(".qoi")
    {
        let data = &p.files[&w.file];
        let (width, height, rgb) = decode_rgb(data).map_err(|e| vec![problem(&w.file, e)])?;
        let qoi = vros_qoi::encode(width, height, 3, &rgb)
            .ok_or_else(|| vec![problem(&w.file, "cannot store as QOI")])?;
        let stem = w.file.rsplit_once('.').map_or(w.file.as_str(), |(s, _)| s);
        let to = format!("{stem}.qoi");
        out.files.remove(&w.file);
        out.files.insert(to.clone(), qoi);
        let mut doc: toml_edit::DocumentMut = p
            .text("theme.toml")
            .unwrap_or_default()
            .parse()
            .map_err(|e| vec![problem("theme.toml", format!("{e}"))])?;
        doc["wallpaper"]["file"] = toml_edit::value(to);
        out.files
            .insert("theme.toml".into(), doc.to_string().into_bytes());
    }
    Ok(out)
}
