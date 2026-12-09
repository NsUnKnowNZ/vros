//! Design tokens (DESIGN.md §9): every component reads its colours, sizes and
//! durations from one resolved token set, never its own constants.
//!
//! A theme is a `theme.toml` (schema in DESIGN.md §9.3). Themes are partial:
//! `inherits = "base"` takes every key the theme leaves out from the base
//! theme, which is compiled in ([`BASE`]). [`Tokens::from_toml`] merges and
//! resolves a theme; [`check`] applies the validation rules of §9.4 (keys,
//! contrast, type sizes, motion durations).
//!
//! Colours are written in OKLCH and converted here to sRGB (8-bit, for
//! drawing) and linear sRGB (for blending and contrast). Lengths are logical
//! pixels; [`px`] scales them to whole physical pixels (§9.2).
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use toml::{Table, Value};

#[cfg(test)]
mod tests;

/// The base theme: a value for every token.
pub const BASE: &str = include_str!("../themes/base.toml");

/// The token schema version this crate reads.
pub const SCHEMA: i64 = 1;

/// Why a theme was refused: where, and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// Dotted key path, e.g. `color.text.primary`.
    pub key: String,
    /// What is wrong with it.
    pub problem: String,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.key, self.problem)
    }
}

fn error(key: &str, problem: impl Into<String>) -> Error {
    Error {
        key: key.to_string(),
        problem: problem.into(),
    }
}

/// A colour in OKLCH with alpha (DESIGN.md §9.1: perceptual colour).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    /// Perceived lightness, 0..1.
    pub l: f32,
    /// Chroma, 0..about 0.4.
    pub c: f32,
    /// Hue in degrees.
    pub h: f32,
    /// Opacity, 0..1.
    pub alpha: f32,
}

impl Color {
    /// An opaque OKLCH colour.
    pub const fn oklch(l: f32, c: f32, h: f32) -> Self {
        Color {
            l,
            c,
            h,
            alpha: 1.0,
        }
    }

    /// Parses `oklch(L C H)` or `oklch(L C H / A)`.
    pub fn parse(text: &str) -> Option<Self> {
        let inner = text.trim().strip_prefix("oklch(")?.strip_suffix(')')?;
        let (lch, alpha) = match inner.split_once('/') {
            Some((lch, a)) => (lch, a.trim().parse::<f32>().ok()?),
            None => (inner, 1.0),
        };
        let mut parts = lch.split_whitespace().map(|p| p.parse::<f32>().ok());
        let (l, c, h) = (parts.next()??, parts.next()??, parts.next()??);
        if parts.next().is_some()
            || !(0.0..=1.0).contains(&l)
            || !(0.0..=0.5).contains(&c)
            || !(0.0..=1.0).contains(&alpha)
            || !h.is_finite()
        {
            return None;
        }
        Some(Color { l, c, h, alpha })
    }

    /// Linear sRGB (each 0..1, clipped to the gamut) and alpha.
    pub fn linear(&self) -> [f32; 4] {
        let (sin, cos) = libm::sincosf(self.h.to_radians());
        let (a, b) = (self.c * cos, self.c * sin);
        let l_ = self.l + 0.396_337_78 * a + 0.215_803_76 * b;
        let m_ = self.l - 0.105_561_346 * a - 0.063_854_17 * b;
        let s_ = self.l - 0.089_484_18 * a - 1.291_485_5 * b;
        let (l, m, s) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
        let r = 4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s;
        let g = -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s;
        let b = -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s;
        [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            self.alpha,
        ]
    }

    /// 8-bit sRGB and alpha (not premultiplied).
    pub fn srgb8(&self) -> [u8; 4] {
        let [r, g, b, a] = self.linear();
        [encode(r), encode(g), encode(b), (a * 255.0 + 0.5) as u8]
    }

    /// This colour with its lightness moved by `delta` (hover, pressed).
    pub fn lighten(&self, delta: f32) -> Self {
        Color {
            l: (self.l + delta).clamp(0.0, 1.0),
            ..*self
        }
    }

    /// This colour with its opacity multiplied by `factor` (disabled).
    pub fn fade(&self, factor: f32) -> Self {
        Color {
            alpha: self.alpha * factor,
            ..*self
        }
    }

    /// WCAG 2.x relative luminance of this colour drawn over `under`.
    pub fn luminance_over(&self, under: &Color) -> f32 {
        let top = self.linear();
        let bottom = under.linear();
        let mix = |i: usize| top[i] * top[3] + bottom[i] * (1.0 - top[3]);
        0.2126 * mix(0) + 0.7152 * mix(1) + 0.0722 * mix(2)
    }
}

/// Linear to sRGB-encoded 8-bit.
pub fn encode(linear: f32) -> u8 {
    let v = if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * libm::powf(linear, 1.0 / 2.4) - 0.055
    };
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// sRGB-encoded 8-bit to linear.
pub fn decode(srgb: u8) -> f32 {
    let v = f32::from(srgb) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        libm::powf((v + 0.055) / 1.055, 2.4)
    }
}

/// WCAG 2.x contrast ratio of `fg` drawn on the opaque `bg`.
pub fn contrast(fg: &Color, bg: &Color) -> f32 {
    let a = fg.luminance_over(bg);
    let b = bg.luminance_over(bg);
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

/// A logical length in whole physical pixels at `scale` (DESIGN.md §9.2).
pub fn px(logical: f32, scale: f32) -> i32 {
    libm::roundf(logical * scale) as i32
}

/// Light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    /// Light text on dark surfaces.
    Dark,
    /// Dark text on light surfaces.
    Light,
}

/// Surfaces, back to front.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub sunken: Color,
    pub base: Color,
    pub raised: Color,
    pub overlay: Color,
    /// Dims what is behind spine, lens and command.
    pub backdrop: Color,
}

/// Text colours.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub primary: Color,
    pub secondary: Color,
    pub muted: Color,
    pub inverse: Color,
}

/// Lines.
#[derive(Debug, Clone, PartialEq)]
pub struct Lines {
    pub hairline: Color,
    pub strong: Color,
}

/// The task accent wheel: hues sharing one lightness and chroma.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskHues {
    pub lightness: f32,
    pub chroma: f32,
    pub hues: Vec<f32>,
}

impl TaskHues {
    /// The colour of task `n` (wrapping around the wheel).
    pub fn color(&self, n: usize) -> Color {
        let h = self.hues.get(n % self.hues.len().max(1)).copied();
        Color::oklch(self.lightness, self.chroma, h.unwrap_or(0.0))
    }
}

/// Status colours.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub ok: Color,
    pub warn: Color,
    pub error: Color,
    pub info: Color,
}

/// The focus ring's colour.
#[derive(Debug, Clone, PartialEq)]
pub enum Ring {
    /// The current task's hue.
    Task,
    /// A fixed colour.
    Color(Color),
}

/// Focus and selection.
#[derive(Debug, Clone, PartialEq)]
pub struct Focus {
    pub ring: Ring,
    pub selection: Color,
}

/// One hue family per metric.
#[derive(Debug, Clone, PartialEq)]
pub struct Data {
    pub cpu: Color,
    pub memory: Color,
    pub disk: Color,
    pub network: Color,
}

/// How interaction states derive from a role colour.
#[derive(Debug, Clone, PartialEq)]
pub struct Derive {
    pub hover_lightness: f32,
    pub pressed_lightness: f32,
    pub disabled_alpha: f32,
}

/// Font family preference lists.
#[derive(Debug, Clone, PartialEq)]
pub struct Family {
    pub ui: Vec<String>,
    pub mono: Vec<String>,
}

/// One step of the type scale, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeStyle {
    pub size: f32,
    pub line_height: f32,
    pub weight: f32,
}

/// The type scale.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeScale {
    pub caption: TypeStyle,
    pub small: TypeStyle,
    pub body: TypeStyle,
    pub strong: TypeStyle,
    pub title: TypeStyle,
    pub heading: TypeStyle,
    pub display: TypeStyle,
    pub mono: TypeStyle,
}

impl TypeScale {
    fn all(&self) -> [(&'static str, TypeStyle); 8] {
        [
            ("caption", self.caption),
            ("small", self.small),
            ("body", self.body),
            ("strong", self.strong),
            ("title", self.title),
            ("heading", self.heading),
            ("display", self.display),
            ("mono", self.mono),
        ]
    }
}

/// Corner radii.
#[derive(Debug, Clone, PartialEq)]
pub struct Radius {
    pub none: f32,
    pub small: f32,
    pub medium: f32,
    pub large: f32,
    pub full: f32,
}

/// Layout sizes.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub window_gap: f32,
    pub title_strip: f32,
    pub rail_width: f32,
    pub spine_width: f32,
    pub command_width: f32,
    /// Fraction of the output's height.
    pub log_drawer: f32,
    pub grid_columns: u32,
}

/// Durations (ms) and easing curves (cubic Bézier `[x1, y1, x2, y2]`).
#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    pub reduce: bool,
    pub quick: f32,
    pub standard: f32,
    pub slow: f32,
    pub ease_enter: [f32; 4],
    pub ease_exit: [f32; 4],
    pub ease_move: [f32; 4],
}

impl Motion {
    /// A duration in ms as components must use it: 0 with reduced motion.
    pub fn duration(&self, ms: f32) -> f32 {
        if self.reduce { 0.0 } else { ms }
    }
}

/// System icon grid.
#[derive(Debug, Clone, PartialEq)]
pub struct Icon {
    pub grid: f32,
    pub stroke: f32,
    pub cap: String,
    pub join: String,
    pub corner: f32,
    pub app_tile: f32,
    pub app_glyph: f32,
}

/// The wallpaper (DESIGN.md §9.3, §10.1), a file in the theme package.
#[derive(Debug, Clone, PartialEq)]
pub struct Wallpaper {
    /// Path inside the theme package.
    pub file: String,
    /// The point kept visible when cropping, as fractions of the image.
    pub focus: [f32; 2],
    /// Extra darkening, 0-1.
    pub dim: f32,
}

/// The pointer's look (DESIGN.md §10.4).
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    /// Folder in the theme package.
    pub theme: String,
    /// Logical px.
    pub size: f32,
}

/// The resolved token set.
#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub name: String,
    pub version: String,
    pub appearance: Appearance,
    pub surface: Surface,
    pub text: Text,
    pub line: Lines,
    pub task: TaskHues,
    pub state: State,
    pub focus: Focus,
    pub data: Data,
    pub derive: Derive,
    pub family: Family,
    pub scale: TypeScale,
    /// OpenType features for numbers that update live (e.g. `tnum`).
    pub number_features: Vec<String>,
    /// The spacing scale, steps 0 to 8.
    pub space: [f32; 9],
    pub radius: Radius,
    /// Focus mark and ring width (logical px); hairlines are always one
    /// physical pixel.
    pub stroke_focus: f32,
    pub layout: Layout,
    pub motion: Motion,
    pub icon: Icon,
    /// None: the plain `surface.sunken` colour.
    pub wallpaper: Option<Wallpaper>,
    /// None: the system's drawn pointer.
    pub cursor: Option<Cursor>,
}

/// Merges `over` into `under`: tables key by key, anything else replaced.
fn merge(under: &mut Table, over: Table) {
    for (key, value) in over {
        match (under.get_mut(&key), value) {
            (Some(Value::Table(u)), Value::Table(o)) => merge(u, o),
            (_, value) => {
                under.insert(key, value);
            }
        }
    }
}

/// Reads keys of one table, recording the path for errors.
struct Reader<'a> {
    table: &'a Table,
    path: String,
}

impl<'a> Reader<'a> {
    fn key(&self, name: &str) -> String {
        if self.path.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", self.path)
        }
    }

    fn get(&self, name: &str) -> Result<&'a Value, Error> {
        self.table
            .get(name)
            .ok_or_else(|| error(&self.key(name), "missing"))
    }

    fn table(&self, name: &str) -> Result<Reader<'a>, Error> {
        match self.get(name)? {
            Value::Table(t) => Ok(Reader {
                table: t,
                path: self.key(name),
            }),
            _ => Err(error(&self.key(name), "expected a table")),
        }
    }

    fn number(&self, name: &str) -> Result<f32, Error> {
        number(self.get(name)?).ok_or_else(|| error(&self.key(name), "expected a number"))
    }

    fn string(&self, name: &str) -> Result<&'a str, Error> {
        self.get(name)?
            .as_str()
            .ok_or_else(|| error(&self.key(name), "expected a string"))
    }

    fn color(&self, name: &str) -> Result<Color, Error> {
        Color::parse(self.string(name)?)
            .ok_or_else(|| error(&self.key(name), "expected oklch(L C H) or oklch(L C H / A)"))
    }

    fn numbers(&self, name: &str) -> Result<Vec<f32>, Error> {
        let bad = || error(&self.key(name), "expected a list of numbers");
        self.get(name)?
            .as_array()
            .ok_or_else(bad)?
            .iter()
            .map(|v| number(v).ok_or_else(bad))
            .collect()
    }

    fn strings(&self, name: &str) -> Result<Vec<String>, Error> {
        let bad = || error(&self.key(name), "expected a list of strings");
        self.get(name)?
            .as_array()
            .ok_or_else(bad)?
            .iter()
            .map(|v| v.as_str().map(ToString::to_string).ok_or_else(bad))
            .collect()
    }

    fn curve(&self, name: &str) -> Result<[f32; 4], Error> {
        let v = self.numbers(name)?;
        <[f32; 4]>::try_from(v.as_slice())
            .map_err(|_| error(&self.key(name), "expected [x1, y1, x2, y2]"))
    }

    fn style(&self, name: &str) -> Result<TypeStyle, Error> {
        match self.numbers(name)?.as_slice() {
            &[size, line_height, weight] => Ok(TypeStyle {
                size,
                line_height,
                weight,
            }),
            _ => Err(error(
                &self.key(name),
                "expected [size, line_height, weight]",
            )),
        }
    }
}

/// A relative path inside the theme package: no `..`, no leading `/`.
fn package_path(r: &Reader<'_>, name: &str) -> Result<String, Error> {
    let p = r.string(name)?;
    if p.is_empty() || p.starts_with('/') || p.split('/').any(|c| c.is_empty() || c == "..") {
        return Err(error(
            &r.key(name),
            "expected a relative path inside the theme",
        ));
    }
    Ok(p.to_string())
}

fn number(v: &Value) -> Option<f32> {
    match v {
        Value::Integer(i) => Some(*i as f32),
        Value::Float(f) => Some(*f as f32),
        _ => None,
    }
}

impl Tokens {
    /// The base theme, resolved.
    pub fn base() -> Self {
        // The base theme is part of this crate and its tests resolve it.
        Self::from_toml(BASE).unwrap_or_else(|e| panic!("the base theme is invalid: {e}"))
    }

    /// Parses a `theme.toml`, merges it over what it inherits and resolves
    /// every token. Only `inherits = "base"` (or none, for a complete
    /// theme) is known so far.
    pub fn from_toml(text: &str) -> Result<Self, Error> {
        let theme: Table = text
            .parse()
            .map_err(|e: toml::de::Error| error("", format!("not valid TOML: {e}")))?;
        let inherits = theme
            .get("meta")
            .and_then(|m| m.get("inherits"))
            .and_then(Value::as_str);
        let table = match inherits {
            None => theme,
            Some("base") => {
                let mut base: Table = BASE
                    .parse()
                    .map_err(|_| error("meta.inherits", "the base theme does not parse"))?;
                merge(&mut base, theme);
                base
            }
            Some(other) => {
                return Err(error("meta.inherits", format!("unknown theme {other:?}")));
            }
        };
        Self::resolve(&table)
    }

    fn resolve(table: &Table) -> Result<Self, Error> {
        let root = Reader {
            table,
            path: String::new(),
        };
        let meta = root.table("meta")?;
        let schema = meta.number("schema")?;
        if schema as i64 != SCHEMA {
            return Err(error(
                "meta.schema",
                format!("this system reads schema {SCHEMA}"),
            ));
        }
        let appearance = match meta.string("appearance")? {
            "dark" => Appearance::Dark,
            "light" => Appearance::Light,
            _ => return Err(error("meta.appearance", "expected \"dark\" or \"light\"")),
        };
        let color = root.table("color")?;
        let surface = color.table("surface")?;
        let text = color.table("text")?;
        let line = color.table("line")?;
        let task = color.table("task")?;
        let state = color.table("state")?;
        let focus = color.table("focus")?;
        let data = color.table("data")?;
        let derive = color.table("derive")?;
        let ty = root.table("type")?;
        let family = ty.table("family")?;
        let scale = ty.table("scale")?;
        let features = ty.table("features")?;
        let space = root.table("space")?;
        let radius = root.table("radius")?;
        let stroke = root.table("stroke")?;
        let layout = root.table("layout")?;
        let motion = root.table("motion")?;
        let icon = root.table("icon")?;
        if stroke.string("hairline")? != "1phys" {
            return Err(error(
                "stroke.hairline",
                "must be \"1phys\" (one physical pixel)",
            ));
        }
        let ring = match focus.string("ring")? {
            "task" => Ring::Task,
            other => Ring::Color(Color::parse(other).ok_or_else(|| {
                error("color.focus.ring", "expected \"task\" or an oklch() colour")
            })?),
        };
        let mut steps = [0.0; 9];
        for (i, step) in steps.iter_mut().enumerate() {
            *step = space.number(&format!("{i}"))?;
        }
        let hues = task.numbers("hues")?;
        if hues.is_empty() {
            return Err(error("color.task.hues", "needs at least one hue"));
        }
        let grid_columns = layout.number("grid_columns")?;
        Ok(Tokens {
            name: meta.string("name")?.to_string(),
            version: meta.string("version")?.to_string(),
            appearance,
            surface: Surface {
                sunken: surface.color("sunken")?,
                base: surface.color("base")?,
                raised: surface.color("raised")?,
                overlay: surface.color("overlay")?,
                backdrop: surface.color("backdrop")?,
            },
            text: Text {
                primary: text.color("primary")?,
                secondary: text.color("secondary")?,
                muted: text.color("muted")?,
                inverse: text.color("inverse")?,
            },
            line: Lines {
                hairline: line.color("hairline")?,
                strong: line.color("strong")?,
            },
            task: TaskHues {
                lightness: task.number("lightness")?,
                chroma: task.number("chroma")?,
                hues,
            },
            state: State {
                ok: state.color("ok")?,
                warn: state.color("warn")?,
                error: state.color("error")?,
                info: state.color("info")?,
            },
            focus: Focus {
                ring,
                selection: focus.color("selection")?,
            },
            data: Data {
                cpu: data.color("cpu")?,
                memory: data.color("memory")?,
                disk: data.color("disk")?,
                network: data.color("network")?,
            },
            derive: Derive {
                hover_lightness: derive.number("hover_lightness")?,
                pressed_lightness: derive.number("pressed_lightness")?,
                disabled_alpha: derive.number("disabled_alpha")?,
            },
            family: Family {
                ui: family.strings("ui")?,
                mono: family.strings("mono")?,
            },
            scale: TypeScale {
                caption: scale.style("caption")?,
                small: scale.style("small")?,
                body: scale.style("body")?,
                strong: scale.style("strong")?,
                title: scale.style("title")?,
                heading: scale.style("heading")?,
                display: scale.style("display")?,
                mono: scale.style("mono")?,
            },
            number_features: features.strings("numbers")?,
            space: steps,
            radius: Radius {
                none: radius.number("none")?,
                small: radius.number("small")?,
                medium: radius.number("medium")?,
                large: radius.number("large")?,
                full: radius.number("full")?,
            },
            stroke_focus: stroke.number("focus")?,
            layout: Layout {
                window_gap: layout.number("window_gap")?,
                title_strip: layout.number("title_strip")?,
                rail_width: layout.number("rail_width")?,
                spine_width: layout.number("spine_width")?,
                command_width: layout.number("command_width")?,
                log_drawer: layout.number("log_drawer")?,
                grid_columns: if grid_columns >= 1.0 {
                    grid_columns as u32
                } else {
                    return Err(error("layout.grid_columns", "must be at least 1"));
                },
            },
            motion: Motion {
                reduce: motion
                    .get("reduce")?
                    .as_bool()
                    .ok_or_else(|| error("motion.reduce", "expected true or false"))?,
                quick: motion.number("quick")?,
                standard: motion.number("standard")?,
                slow: motion.number("slow")?,
                ease_enter: motion.curve("ease_enter")?,
                ease_exit: motion.curve("ease_exit")?,
                ease_move: motion.curve("ease_move")?,
            },
            icon: Icon {
                grid: icon.number("grid")?,
                stroke: icon.number("stroke")?,
                cap: icon.string("cap")?.to_string(),
                join: icon.string("join")?.to_string(),
                corner: icon.number("corner")?,
                app_tile: icon.number("app_tile")?,
                app_glyph: icon.number("app_glyph")?,
            },
            wallpaper: match root.get("wallpaper") {
                Err(_) => None,
                Ok(_) => {
                    let w = root.table("wallpaper")?;
                    let focus = match w.get("focus") {
                        Err(_) => [0.5, 0.5],
                        Ok(_) => match w.numbers("focus")?.as_slice() {
                            &[x, y] if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) => {
                                [x, y]
                            }
                            _ => return Err(error("wallpaper.focus", "expected [x, y] in 0-1")),
                        },
                    };
                    let dim = match w.get("dim") {
                        Err(_) => 0.0,
                        Ok(_) => w.number("dim")?,
                    };
                    if !(0.0..=1.0).contains(&dim) {
                        return Err(error("wallpaper.dim", "expected 0-1"));
                    }
                    Some(Wallpaper {
                        file: package_path(&w, "file")?,
                        focus,
                        dim,
                    })
                }
            },
            cursor: match root.get("cursor") {
                Err(_) => None,
                Ok(_) => {
                    let c = root.table("cursor")?;
                    Some(Cursor {
                        theme: package_path(&c, "theme")?,
                        size: c.number("size")?,
                    })
                }
            },
        })
    }

    /// The focus ring's colour for task `n`.
    pub fn ring(&self, task: usize) -> Color {
        match self.focus.ring {
            Ring::Task => self.task.color(task),
            Ring::Color(c) => c,
        }
    }
}

/// The validation rules of DESIGN.md §9.4 that apply to resolved tokens
/// (`vros theme check`). Every problem is returned, not only the first.
/// (Asset checks join when themes carry assets.)
pub fn check(t: &Tokens) -> Vec<Error> {
    let mut problems = Vec::new();
    let mut need = |key: String, fg: &Color, bg: &Color, min: f32| {
        let ratio = contrast(fg, bg);
        if ratio < min {
            problems.push(Error {
                key,
                problem: format!("contrast {ratio:.2}:1, needs {min}:1"),
            });
        }
    };
    let surfaces = [
        ("sunken", &t.surface.sunken),
        ("base", &t.surface.base),
        ("raised", &t.surface.raised),
        ("overlay", &t.surface.overlay),
    ];
    for (name, fg) in [
        ("primary", &t.text.primary),
        ("secondary", &t.text.secondary),
    ] {
        for (surface, bg) in surfaces {
            need(
                format!("color.text.{name} on surface.{surface}"),
                fg,
                bg,
                4.5,
            );
        }
    }
    for (surface, bg) in [("base", &t.surface.base), ("raised", &t.surface.raised)] {
        need(
            format!("color.text.muted on surface.{surface}"),
            &t.text.muted,
            bg,
            3.0,
        );
    }
    for (i, hue) in t.task.hues.iter().enumerate() {
        need(
            format!("color.task.hues[{i}] ({hue}) on surface.base"),
            &t.task.color(i),
            &t.surface.base,
            3.0,
        );
    }
    if let Ring::Color(c) = &t.focus.ring {
        need(
            "color.focus.ring on surface.base".into(),
            c,
            &t.surface.base,
            3.0,
        );
    }
    for (name, c) in [
        ("ok", &t.state.ok),
        ("warn", &t.state.warn),
        ("error", &t.state.error),
        ("info", &t.state.info),
    ] {
        need(
            format!("color.state.{name} on surface.base"),
            c,
            &t.surface.base,
            3.0,
        );
    }
    for (name, style) in t.scale.all() {
        if style.size < 11.0 {
            problems.push(error(&format!("type.scale.{name}"), "size below 11 px"));
        }
        if style.line_height < style.size * 1.2 {
            problems.push(error(
                &format!("type.scale.{name}"),
                "line height below 1.2 × size",
            ));
        }
    }
    for (name, ms) in [
        ("quick", t.motion.quick),
        ("standard", t.motion.standard),
        ("slow", t.motion.slow),
    ] {
        if !(0.0..=400.0).contains(&ms) {
            problems.push(error(
                &format!("motion.{name}"),
                "duration outside 0-400 ms",
            ));
        }
    }
    problems
}
