//! The restricted SVG subset of theme glyphs and cursors (DESIGN.md §10.2,
//! §10.4): paths, basic shapes, strokes, fills, groups and transforms, and
//! nothing else (no text, filters, images, scripts, CSS or references).
//! [`parse`] reads a file and says which rule it breaks; [`Svg::mask`]
//! renders a single-colour glyph as coverage, [`Svg::pixels`] a cursor in
//! its colours. Paths are rasterised by `zeno` (already used for fonts).
//!
//! A `<metadata>` element is skipped with its content (tools stamp
//! provenance there), as are `<title>` and `<desc>`.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use zeno::{Cap, Fill, Join, Mask, Stroke, Transform};

#[cfg(test)]
mod tests;

/// A colour a shape is painted with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    /// `currentColor`: the colour the theme draws the glyph in.
    Current,
    /// `#rrggbb` (cursors only: their two colours).
    Rgb(u32),
}

/// One shape: its path data, transform and paint.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    /// SVG path data (shapes are turned into paths).
    pub path: String,
    /// `[xx, xy, yx, yy, x, y]` from the user space of the shape to the
    /// view box.
    pub transform: [f32; 6],
    pub fill: Option<Color>,
    pub stroke: Option<Color>,
    pub stroke_width: f32,
    pub cap: Cap,
    pub join: Join,
    /// `fill-rule="evenodd"`.
    pub even_odd: bool,
    /// `paint-order="stroke"`: the stroke under the fill (cursor
    /// outlines).
    pub stroke_first: bool,
}

/// A parsed file.
#[derive(Debug, Clone, PartialEq)]
pub struct Svg {
    /// `viewBox`: min x, min y, width, height.
    pub view_box: [f32; 4],
    pub shapes: Vec<Shape>,
}

/// Why a file is not in the subset: the element (or `xml`) and the rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub element: String,
    pub message: String,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "<{}>: {}", self.element, self.message)
    }
}

fn error(element: &str, message: impl Into<String>) -> Error {
    Error {
        element: element.to_string(),
        message: message.into(),
    }
}

/// Elements drawn.
const SHAPES: [&str; 7] = [
    "path", "rect", "circle", "ellipse", "line", "polyline", "polygon",
];

/// Attributes allowed (presentation attributes and geometry).
const ATTRIBUTES: [&str; 34] = [
    "xmlns",
    "xmlns:xlink",
    "version",
    "width",
    "height",
    "viewBox",
    "id",
    "d",
    "x",
    "y",
    "rx",
    "ry",
    "cx",
    "cy",
    "r",
    "x1",
    "y1",
    "x2",
    "y2",
    "points",
    "fill",
    "fill-rule",
    "clip-rule",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "transform",
    "opacity",
    "fill-opacity",
    "stroke-opacity",
    "aria-hidden",
    "paint-order",
];

/// Paint and stroke inherited from enclosing elements.
#[derive(Clone)]
struct Inherited {
    transform: Transform,
    fill: Option<Color>,
    stroke: Option<Color>,
    stroke_width: f32,
    cap: Cap,
    join: Join,
    even_odd: bool,
    stroke_first: bool,
}

/// One XML start tag (or empty-element tag) with its attributes.
struct Tag<'a> {
    name: &'a str,
    attributes: Vec<(&'a str, String)>,
    empty: bool,
}

enum Token<'a> {
    Open(Tag<'a>),
    Close(&'a str),
    Text(&'a str),
}

/// A tokenizer for the XML the subset needs: tags, attributes in quotes,
/// text, comments, the XML declaration and a doctype (skipped).
struct Lexer<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Lexer<'a> {
    fn next(&mut self) -> Result<Option<Token<'a>>, Error> {
        let rest = &self.text[self.at..];
        if rest.is_empty() {
            return Ok(None);
        }
        if !rest.starts_with('<') {
            let end = rest.find('<').unwrap_or(rest.len());
            self.at += end;
            return Ok(Some(Token::Text(&rest[..end])));
        }
        for (open, close) in [("<?", "?>"), ("<!--", "-->"), ("<!", ">")] {
            if rest.starts_with(open) {
                let end = rest
                    .find(close)
                    .ok_or_else(|| error("xml", format!("{open} not closed")))?;
                self.at += end + close.len();
                return self.next();
            }
        }
        let end = rest
            .find('>')
            .ok_or_else(|| error("xml", "a tag is not closed"))?;
        self.at += end + 1;
        let inner = &rest[1..end];
        if let Some(name) = inner.strip_prefix('/') {
            return Ok(Some(Token::Close(name.trim())));
        }
        let (inner, empty) = match inner.strip_suffix('/') {
            Some(i) => (i, true),
            None => (inner, false),
        };
        let name_end = inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inner.len());
        let name = &inner[..name_end];
        let mut attributes = Vec::new();
        let mut a = inner[name_end..].trim_start();
        while !a.is_empty() {
            let eq = a
                .find('=')
                .ok_or_else(|| error(name, format!("attribute without a value: {a:?}")))?;
            let key = a[..eq].trim();
            let value = a[eq + 1..].trim_start();
            let quote = value
                .chars()
                .next()
                .filter(|c| *c == '"' || *c == '\'')
                .ok_or_else(|| error(name, format!("{key}: value not in quotes")))?;
            let close = value[1..]
                .find(quote)
                .ok_or_else(|| error(name, format!("{key}: value not closed")))?;
            attributes.push((key, unescape(&value[1..1 + close])));
            a = value[close + 2..].trim_start();
        }
        Ok(Some(Token::Open(Tag {
            name,
            attributes,
            empty,
        })))
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Numbers in a list (`points`, `viewBox`, transform arguments).
fn numbers(s: &str) -> Option<Vec<f32>> {
    s.split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|w| !w.is_empty())
        .map(|w| w.parse().ok())
        .collect()
}

/// A length: a number, optionally with `px`.
fn length(s: &str) -> Option<f32> {
    s.trim().trim_end_matches("px").parse().ok()
}

fn color(element: &str, key: &str, value: &str) -> Result<Option<Color>, Error> {
    let v = value.trim();
    if v == "none" {
        return Ok(None);
    }
    if v == "currentColor" {
        return Ok(Some(Color::Current));
    }
    if let Some(hex) = v.strip_prefix('#') {
        let full = match hex.len() {
            3 => hex.chars().flat_map(|c| [c, c]).collect(),
            6 => hex.to_string(),
            _ => String::new(),
        };
        if let Ok(rgb) = u32::from_str_radix(&full, 16)
            && full.len() == 6
        {
            return Ok(Some(Color::Rgb(rgb)));
        }
    }
    Err(error(
        element,
        format!("{key}=\"{v}\": only currentColor, none or #rrggbb"),
    ))
}

fn transform(element: &str, value: &str) -> Result<Transform, Error> {
    let mut t = Transform::IDENTITY;
    let mut rest = value.trim();
    while !rest.is_empty() {
        let open = rest
            .find('(')
            .ok_or_else(|| error(element, format!("transform {value:?}")))?;
        let close = rest
            .find(')')
            .ok_or_else(|| error(element, format!("transform {value:?}")))?;
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let args = numbers(&rest[open + 1..close])
            .ok_or_else(|| error(element, format!("transform {value:?}")))?;
        let next = match (name, args.as_slice()) {
            ("matrix", [a, b, c, d, e, f]) => Transform::new(*a, *b, *c, *d, *e, *f),
            ("translate", [x]) => Transform::translation(*x, 0.0),
            ("translate", [x, y]) => Transform::translation(*x, *y),
            ("scale", [s]) => Transform::scale(*s, *s),
            ("scale", [x, y]) => Transform::scale(*x, *y),
            ("rotate", [a]) => Transform::rotation(zeno::Angle::from_degrees(*a)),
            ("rotate", [a, x, y]) => {
                Transform::rotation_about((*x, *y), zeno::Angle::from_degrees(*a))
            }
            _ => {
                return Err(error(
                    element,
                    format!("transform {name}({args:?}) is not supported"),
                ));
            }
        };
        // Later transforms in the list apply first (SVG order).
        t = next.then(&t);
        rest = rest[close + 1..].trim_start();
    }
    Ok(t)
}

/// `f32` written so `zeno`'s path parser reads it back.
fn n(v: f32) -> String {
    format!("{v}")
}

/// A basic shape as path data.
fn shape_path(tag: &Tag<'_>) -> Result<String, Error> {
    let get = |k: &str| {
        tag.attributes
            .iter()
            .find(|(key, _)| *key == k)
            .map(|(_, v)| v.as_str())
    };
    let num = |k: &str| -> Result<f32, Error> {
        match get(k) {
            None => Ok(0.0),
            Some(v) => length(v).ok_or_else(|| error(tag.name, format!("{k}={v:?}"))),
        }
    };
    Ok(match tag.name {
        "path" => get("d").ok_or_else(|| error("path", "no d"))?.to_string(),
        "rect" => {
            let (x, y, w, h) = (num("x")?, num("y")?, num("width")?, num("height")?);
            let (mut rx, mut ry) = (num("rx")?, num("ry")?);
            if get("rx").is_none() {
                rx = ry;
            }
            if get("ry").is_none() {
                ry = rx;
            }
            let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));
            if rx <= 0.0 || ry <= 0.0 {
                format!("M{} {}h{}v{}h{}z", n(x), n(y), n(w), n(h), n(-w))
            } else {
                format!(
                    "M{} {}h{}a{} {} 0 0 1 {} {}v{}a{} {} 0 0 1 {} {}h{}a{} {} 0 0 1 {} {}v{}a{} {} 0 0 1 {} {}z",
                    n(x + rx),
                    n(y),
                    n(w - 2.0 * rx),
                    n(rx),
                    n(ry),
                    n(rx),
                    n(ry),
                    n(h - 2.0 * ry),
                    n(rx),
                    n(ry),
                    n(-rx),
                    n(ry),
                    n(-(w - 2.0 * rx)),
                    n(rx),
                    n(ry),
                    n(-rx),
                    n(-ry),
                    n(-(h - 2.0 * ry)),
                    n(rx),
                    n(ry),
                    n(rx),
                    n(-ry),
                )
            }
        }
        "circle" | "ellipse" => {
            let (cx, cy) = (num("cx")?, num("cy")?);
            let (rx, ry) = if tag.name == "circle" {
                (num("r")?, num("r")?)
            } else {
                (num("rx")?, num("ry")?)
            };
            format!(
                "M{} {}a{} {} 0 1 0 {} 0a{} {} 0 1 0 {} 0z",
                n(cx - rx),
                n(cy),
                n(rx),
                n(ry),
                n(2.0 * rx),
                n(rx),
                n(ry),
                n(-2.0 * rx)
            )
        }
        "line" => format!(
            "M{} {}L{} {}",
            n(num("x1")?),
            n(num("y1")?),
            n(num("x2")?),
            n(num("y2")?)
        ),
        "polyline" | "polygon" => {
            let p = get("points")
                .and_then(numbers)
                .filter(|p| p.len() >= 4 && p.len() % 2 == 0)
                .ok_or_else(|| error(tag.name, "points"))?;
            let mut d = String::new();
            for (i, xy) in p.chunks(2).enumerate() {
                d.push_str(&format!(
                    "{}{} {}",
                    if i == 0 { 'M' } else { 'L' },
                    n(xy[0]),
                    n(xy[1])
                ));
            }
            if tag.name == "polygon" {
                d.push('z');
            }
            d
        }
        other => return Err(error(other, "not a shape")),
    })
}

/// Applies `tag`'s presentation attributes to what it inherits.
fn apply(tag: &Tag<'_>, up: &Inherited) -> Result<Inherited, Error> {
    let mut s = up.clone();
    for (key, value) in &tag.attributes {
        let key = *key;
        // Namespace declarations (editors and provenance tools add them)
        // change nothing drawn.
        if key.starts_with("xmlns:") {
            continue;
        }
        if !ATTRIBUTES.contains(&key) {
            return Err(error(
                tag.name,
                format!("attribute {key} is not in the subset"),
            ));
        }
        match key {
            "fill" => s.fill = color(tag.name, key, value)?,
            "stroke" => s.stroke = color(tag.name, key, value)?,
            "stroke-width" => {
                s.stroke_width = length(value)
                    .ok_or_else(|| error(tag.name, format!("stroke-width={value:?}")))?;
            }
            "stroke-linecap" => {
                s.cap = match value.as_str() {
                    "butt" => Cap::Butt,
                    "round" => Cap::Round,
                    "square" => Cap::Square,
                    v => return Err(error(tag.name, format!("stroke-linecap={v:?}"))),
                }
            }
            "paint-order" => {
                s.stroke_first = match value.split_whitespace().next() {
                    Some("normal" | "fill") | None => false,
                    Some("stroke") => true,
                    Some(_) => {
                        return Err(error(tag.name, format!("paint-order={value:?}")));
                    }
                };
            }
            "stroke-linejoin" => {
                s.join = match value.as_str() {
                    "miter" => Join::Miter,
                    "round" => Join::Round,
                    "bevel" => Join::Bevel,
                    v => return Err(error(tag.name, format!("stroke-linejoin={v:?}"))),
                }
            }
            "fill-rule" => s.even_odd = value == "evenodd",
            "opacity" | "fill-opacity" | "stroke-opacity"
                if length(value).is_none_or(|o| o < 1.0) =>
            {
                return Err(error(
                    tag.name,
                    format!("{key}={value:?}: glyphs are opaque, one colour"),
                ));
            }
            "transform" => s.transform = transform(tag.name, value)?.then(&up.transform),
            _ => {}
        }
    }
    Ok(s)
}

/// Parses `text`; the first rule broken is the error.
pub fn parse(text: &str) -> Result<Svg, Error> {
    let mut lexer = Lexer { text, at: 0 };
    let mut stack: Vec<(String, Inherited)> = Vec::new();
    let mut view_box = None;
    let mut shapes = Vec::new();
    // Depth inside an element skipped with its content.
    let mut skipping: Option<(String, usize)> = None;
    let root = Inherited {
        transform: Transform::IDENTITY,
        fill: Some(Color::Rgb(0)),
        stroke: None,
        stroke_width: 1.0,
        cap: Cap::Butt,
        join: Join::Miter,
        even_odd: false,
        stroke_first: false,
    };
    while let Some(token) = lexer.next()? {
        if let Some((name, depth)) = &mut skipping {
            match token {
                Token::Open(t) if !t.empty && t.name == name => *depth += 1,
                Token::Close(c) if c == name => {
                    *depth -= 1;
                    if *depth == 0 {
                        skipping = None;
                    }
                }
                _ => {}
            }
            continue;
        }
        match token {
            Token::Text(t) => {
                if !t.trim().is_empty() {
                    return Err(error(
                        stack.last().map_or("xml", |(n, _)| n.as_str()),
                        "text is not in the subset",
                    ));
                }
            }
            Token::Close(name) => match stack.pop() {
                Some((open, _)) if open == name => {}
                _ => return Err(error(name, "closes an element that is not open")),
            },
            Token::Open(tag) => {
                let name = tag.name;
                if ["metadata", "title", "desc"].contains(&name) {
                    if !tag.empty {
                        skipping = Some((name.to_string(), 1));
                    }
                    continue;
                }
                let up = match stack.last() {
                    None if name == "svg" => &root,
                    None => return Err(error(name, "the root element must be svg")),
                    Some(_) if name == "svg" => {
                        return Err(error(name, "nested svg is not in the subset"));
                    }
                    Some((_, up)) => up,
                };
                if name != "svg" && name != "g" && !SHAPES.contains(&name) {
                    return Err(error(name, "element is not in the subset"));
                }
                let style = apply(&tag, up)?;
                if name == "svg" {
                    let vb = tag
                        .attributes
                        .iter()
                        .find(|(k, _)| *k == "viewBox")
                        .and_then(|(_, v)| numbers(v))
                        .filter(|v| v.len() == 4 && v[2] > 0.0 && v[3] > 0.0)
                        .ok_or_else(|| error("svg", "no viewBox (four numbers)"))?;
                    view_box = Some([vb[0], vb[1], vb[2], vb[3]]);
                }
                if SHAPES.contains(&name) {
                    let t = style.transform;
                    shapes.push(Shape {
                        path: shape_path(&tag)?,
                        transform: [t.xx, t.xy, t.yx, t.yy, t.x, t.y],
                        fill: if name == "line" || name == "polyline" && style.fill.is_none() {
                            None
                        } else {
                            style.fill
                        },
                        stroke: style.stroke,
                        stroke_width: style.stroke_width,
                        cap: style.cap,
                        join: style.join,
                        even_odd: style.even_odd,
                        stroke_first: style.stroke_first,
                    });
                }
                if !tag.empty {
                    stack.push((name.to_string(), style));
                }
            }
        }
    }
    if let Some((open, _)) = stack.last() {
        return Err(error(open, "not closed"));
    }
    Ok(Svg {
        view_box: view_box.ok_or_else(|| error("xml", "no svg element"))?,
        shapes,
    })
}

impl Svg {
    /// The colours other than `currentColor` it paints with.
    pub fn colors(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for s in &self.shapes {
            for c in [s.fill, s.stroke].into_iter().flatten() {
                if let Color::Rgb(rgb) = c
                    && !out.contains(&rgb)
                {
                    out.push(rgb);
                }
            }
        }
        out
    }

    /// The stroke widths it uses (in view-box units, before transforms).
    pub fn stroke_widths(&self) -> Vec<f32> {
        let mut out: Vec<f32> = Vec::new();
        for s in self.shapes.iter().filter(|s| s.stroke.is_some()) {
            if !out.contains(&s.stroke_width) {
                out.push(s.stroke_width);
            }
        }
        out
    }

    /// From the view box to a `size`-pixel square (aspect kept, centred).
    fn base(&self, size: u32) -> Transform {
        let [x, y, w, h] = self.view_box;
        let k = size as f32 / w.max(h);
        Transform::translation(-x + (w.max(h) - w) / 2.0, -y + (h.max(w) - h) / 2.0)
            .then(&Transform::scale(k, k))
    }

    /// Each painted part (fill or stroke) of each shape as coverage over a
    /// `size × size` square, with its colour.
    fn layers(&self, size: u32) -> Vec<(Color, Vec<u8>)> {
        let base = self.base(size);
        let mut out = Vec::new();
        for s in &self.shapes {
            let [xx, xy, yx, yy, x, y] = s.transform;
            let t = Transform::new(xx, xy, yx, yy, x, y).then(&base);
            let fill = s.fill.map(|c| {
                let mut buf = vec![0u8; (size * size) as usize];
                let mut m = Mask::new(s.path.as_str());
                m.style(if s.even_odd {
                    Fill::EvenOdd
                } else {
                    Fill::NonZero
                })
                .transform(Some(t))
                .size(size, size);
                m.render_into(&mut buf, None);
                (c, buf)
            });
            let stroke = s.stroke.map(|c| {
                let mut buf = vec![0u8; (size * size) as usize];
                let mut stroke = Stroke::new(s.stroke_width);
                stroke.cap(s.cap).join(s.join);
                let mut m = Mask::new(s.path.as_str());
                m.style(stroke).transform(Some(t)).size(size, size);
                m.render_into(&mut buf, None);
                (c, buf)
            });
            let (first, second) = if s.stroke_first {
                (stroke, fill)
            } else {
                (fill, stroke)
            };
            out.extend(first);
            out.extend(second);
        }
        out
    }

    /// The glyph as coverage over a `size × size` square, every part in
    /// the one colour (`currentColor`).
    pub fn mask(&self, size: u32) -> Vec<u8> {
        let mut out = vec![0u8; (size * size) as usize];
        for (_, layer) in self.layers(size) {
            for (o, l) in out.iter_mut().zip(layer) {
                // Union of coverages: 1 - (1 - a)(1 - b).
                *o = (*o as u32 + l as u32 - (*o as u32 * l as u32 + 127) / 255) as u8;
            }
        }
        out
    }

    /// The image over a `size × size` square as premultiplied
    /// `0xAARRGGBB`, `currentColor` being `current` (cursors: their own
    /// colours, painted in order).
    pub fn pixels(&self, size: u32, current: u32) -> Vec<u32> {
        let mut out = vec![0u32; (size * size) as usize];
        for (c, layer) in self.layers(size) {
            let rgb = match c {
                Color::Current => current & 0xFF_FFFF,
                Color::Rgb(rgb) => rgb,
            };
            for (o, k) in out.iter_mut().zip(layer) {
                if k == 0 {
                    continue;
                }
                let k = k as u32;
                let ch = |shift: u32| ((rgb >> shift) & 0xFF) * k / 255;
                let src = (k << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0);
                *o = over(src, *o);
            }
        }
        out
    }
}

/// `src` over `dst`, both premultiplied ARGB.
fn over(src: u32, dst: u32) -> u32 {
    let inv = 255 - (src >> 24);
    let mut out = 0;
    for shift in [0, 8, 16, 24] {
        let s = (src >> shift) & 0xFF;
        let d = (dst >> shift) & 0xFF;
        out |= ((s + (d * inv + 127) / 255).min(255)) << shift;
    }
    out
}
