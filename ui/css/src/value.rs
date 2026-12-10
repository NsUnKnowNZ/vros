//! Values: colours and lengths, from tokens.

use crate::token::{Token, skip_block, split_commas, trim};
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const WHITE: Color = Color::rgb(255, 255, 255);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    const fn hex(v: u32) -> Color {
        Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

/// The named colours (CSS Color Level 4), sorted by name.
const NAMED: &[(&str, u32)] = &[
    ("aliceblue", 0xF0F8FF),
    ("antiquewhite", 0xFAEBD7),
    ("aqua", 0x00FFFF),
    ("aquamarine", 0x7FFFD4),
    ("azure", 0xF0FFFF),
    ("beige", 0xF5F5DC),
    ("bisque", 0xFFE4C4),
    ("black", 0x000000),
    ("blanchedalmond", 0xFFEBCD),
    ("blue", 0x0000FF),
    ("blueviolet", 0x8A2BE2),
    ("brown", 0xA52A2A),
    ("burlywood", 0xDEB887),
    ("cadetblue", 0x5F9EA0),
    ("chartreuse", 0x7FFF00),
    ("chocolate", 0xD2691E),
    ("coral", 0xFF7F50),
    ("cornflowerblue", 0x6495ED),
    ("cornsilk", 0xFFF8DC),
    ("crimson", 0xDC143C),
    ("cyan", 0x00FFFF),
    ("darkblue", 0x00008B),
    ("darkcyan", 0x008B8B),
    ("darkgoldenrod", 0xB8860B),
    ("darkgray", 0xA9A9A9),
    ("darkgreen", 0x006400),
    ("darkgrey", 0xA9A9A9),
    ("darkkhaki", 0xBDB76B),
    ("darkmagenta", 0x8B008B),
    ("darkolivegreen", 0x556B2F),
    ("darkorange", 0xFF8C00),
    ("darkorchid", 0x9932CC),
    ("darkred", 0x8B0000),
    ("darksalmon", 0xE9967A),
    ("darkseagreen", 0x8FBC8F),
    ("darkslateblue", 0x483D8B),
    ("darkslategray", 0x2F4F4F),
    ("darkslategrey", 0x2F4F4F),
    ("darkturquoise", 0x00CED1),
    ("darkviolet", 0x9400D3),
    ("deeppink", 0xFF1493),
    ("deepskyblue", 0x00BFFF),
    ("dimgray", 0x696969),
    ("dimgrey", 0x696969),
    ("dodgerblue", 0x1E90FF),
    ("firebrick", 0xB22222),
    ("floralwhite", 0xFFFAF0),
    ("forestgreen", 0x228B22),
    ("fuchsia", 0xFF00FF),
    ("gainsboro", 0xDCDCDC),
    ("ghostwhite", 0xF8F8FF),
    ("gold", 0xFFD700),
    ("goldenrod", 0xDAA520),
    ("gray", 0x808080),
    ("green", 0x008000),
    ("greenyellow", 0xADFF2F),
    ("grey", 0x808080),
    ("honeydew", 0xF0FFF0),
    ("hotpink", 0xFF69B4),
    ("indianred", 0xCD5C5C),
    ("indigo", 0x4B0082),
    ("ivory", 0xFFFFF0),
    ("khaki", 0xF0E68C),
    ("lavender", 0xE6E6FA),
    ("lavenderblush", 0xFFF0F5),
    ("lawngreen", 0x7CFC00),
    ("lemonchiffon", 0xFFFACD),
    ("lightblue", 0xADD8E6),
    ("lightcoral", 0xF08080),
    ("lightcyan", 0xE0FFFF),
    ("lightgoldenrodyellow", 0xFAFAD2),
    ("lightgray", 0xD3D3D3),
    ("lightgreen", 0x90EE90),
    ("lightgrey", 0xD3D3D3),
    ("lightpink", 0xFFB6C1),
    ("lightsalmon", 0xFFA07A),
    ("lightseagreen", 0x20B2AA),
    ("lightskyblue", 0x87CEFA),
    ("lightslategray", 0x778899),
    ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xB0C4DE),
    ("lightyellow", 0xFFFFE0),
    ("lime", 0x00FF00),
    ("limegreen", 0x32CD32),
    ("linen", 0xFAF0E6),
    ("magenta", 0xFF00FF),
    ("maroon", 0x800000),
    ("mediumaquamarine", 0x66CDAA),
    ("mediumblue", 0x0000CD),
    ("mediumorchid", 0xBA55D3),
    ("mediumpurple", 0x9370DB),
    ("mediumseagreen", 0x3CB371),
    ("mediumslateblue", 0x7B68EE),
    ("mediumspringgreen", 0x00FA9A),
    ("mediumturquoise", 0x48D1CC),
    ("mediumvioletred", 0xC71585),
    ("midnightblue", 0x191970),
    ("mintcream", 0xF5FFFA),
    ("mistyrose", 0xFFE4E1),
    ("moccasin", 0xFFE4B5),
    ("navajowhite", 0xFFDEAD),
    ("navy", 0x000080),
    ("oldlace", 0xFDF5E6),
    ("olive", 0x808000),
    ("olivedrab", 0x6B8E23),
    ("orange", 0xFFA500),
    ("orangered", 0xFF4500),
    ("orchid", 0xDA70D6),
    ("palegoldenrod", 0xEEE8AA),
    ("palegreen", 0x98FB98),
    ("paleturquoise", 0xAFEEEE),
    ("palevioletred", 0xDB7093),
    ("papayawhip", 0xFFEFD5),
    ("peachpuff", 0xFFDAB9),
    ("peru", 0xCD853F),
    ("pink", 0xFFC0CB),
    ("plum", 0xDDA0DD),
    ("powderblue", 0xB0E0E6),
    ("purple", 0x800080),
    ("rebeccapurple", 0x663399),
    ("red", 0xFF0000),
    ("rosybrown", 0xBC8F8F),
    ("royalblue", 0x4169E1),
    ("saddlebrown", 0x8B4513),
    ("salmon", 0xFA8072),
    ("sandybrown", 0xF4A460),
    ("seagreen", 0x2E8B57),
    ("seashell", 0xFFF5EE),
    ("sienna", 0xA0522D),
    ("silver", 0xC0C0C0),
    ("skyblue", 0x87CEEB),
    ("slateblue", 0x6A5ACD),
    ("slategray", 0x708090),
    ("slategrey", 0x708090),
    ("snow", 0xFFFAFA),
    ("springgreen", 0x00FF7F),
    ("steelblue", 0x4682B4),
    ("tan", 0xD2B48C),
    ("teal", 0x008080),
    ("thistle", 0xD8BFD8),
    ("tomato", 0xFF6347),
    ("turquoise", 0x40E0D0),
    ("violet", 0xEE82EE),
    ("wheat", 0xF5DEB3),
    ("white", 0xFFFFFF),
    ("whitesmoke", 0xF5F5F5),
    ("yellow", 0xFFFF00),
    ("yellowgreen", 0x9ACD32),
];

/// A colour as written: one of its own, or the element's text colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    Color(Color),
    Current,
}

fn byte(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

fn hex_digits(s: &str) -> Option<Color> {
    let d: Option<Vec<u8>> = s.chars().map(|c| c.to_digit(16).map(|v| v as u8)).collect();
    let d = d?;
    Some(match d.len() {
        3 => Color::rgb(d[0] * 17, d[1] * 17, d[2] * 17),
        4 => Color::rgba(d[0] * 17, d[1] * 17, d[2] * 17, d[3] * 17),
        6 => Color::rgb(d[0] * 16 + d[1], d[2] * 16 + d[3], d[4] * 16 + d[5]),
        8 => Color::rgba(
            d[0] * 16 + d[1],
            d[2] * 16 + d[3],
            d[4] * 16 + d[5],
            d[6] * 16 + d[7],
        ),
        _ => return None,
    })
}

/// A colour by name, or `#`-less hex as old attributes write it.
pub fn named(name: &str) -> Option<Color> {
    let lower = name.to_ascii_lowercase();
    NAMED
        .binary_search_by(|(n, _)| (*n).cmp(lower.as_str()))
        .ok()
        .map(|i| Color::hex(NAMED[i].1))
}

/// An attribute's colour (`bgcolor`, `color`): a name, `#rgb`, `#rrggbb`
/// or bare hex.
pub fn legacy_color(text: &str) -> Option<Color> {
    let t = text.trim();
    named(t).or_else(|| {
        let h = t.strip_prefix('#').unwrap_or(t);
        if h.len() == 3 || h.len() == 6 {
            hex_digits(h)
        } else {
            None
        }
    })
}

/// The numbers inside `rgb(...)` and the like: values split at commas,
/// spaces and the `/` before alpha. `(value, is a percentage)`.
fn channels(args: &[Token]) -> Option<Vec<(f32, bool)>> {
    let mut out = Vec::new();
    for t in args {
        match t {
            Token::Number(v) => out.push((*v, false)),
            Token::Percentage(v) => out.push((*v, true)),
            Token::Dimension(v, u) if u == "deg" => out.push((*v, false)),
            Token::Dimension(v, u) if u == "turn" => out.push((*v * 360.0, false)),
            Token::Ident(s) if s.eq_ignore_ascii_case("none") => out.push((0.0, false)),
            Token::Space | Token::Comma | Token::Delim('/') => {}
            _ => return None,
        }
    }
    Some(out)
}

fn hue(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

fn alpha(c: Option<&(f32, bool)>) -> u8 {
    match c {
        None => 255,
        Some((v, true)) => byte(v * 2.55),
        Some((v, false)) => byte(v * 255.0),
    }
}

/// A colour value. `link` is what `-vros-link` stands for.
pub fn color(tokens: &[Token], link: Color) -> Option<Paint> {
    let tokens = trim(tokens);
    match tokens {
        [Token::Hash(h)] => hex_digits(h).map(Paint::Color),
        [Token::Ident(name)] => {
            let lower = name.to_ascii_lowercase();
            match lower.as_str() {
                "transparent" => Some(Paint::Color(Color::TRANSPARENT)),
                "currentcolor" => Some(Paint::Current),
                "-vros-link" => Some(Paint::Color(link)),
                "canvastext" | "windowtext" | "buttontext" | "fieldtext" => Some(Paint::Current),
                _ => named(&lower).map(Paint::Color),
            }
        }
        [Token::Function(f), ..] if skip_block(tokens, 0) == tokens.len() => {
            let args = &tokens[1..tokens.len() - 1];
            let c = channels(args)?;
            match f.as_str() {
                "rgb" | "rgba" if c.len() >= 3 => {
                    let ch = |(v, pct): (f32, bool)| if pct { byte(v * 2.55) } else { byte(v) };
                    Some(Paint::Color(Color::rgba(
                        ch(c[0]),
                        ch(c[1]),
                        ch(c[2]),
                        alpha(c.get(3)),
                    )))
                }
                "hsl" | "hsla" if c.len() >= 3 => {
                    let h = (c[0].0 % 360.0 + 360.0) % 360.0 / 360.0;
                    let s = (c[1].0 / 100.0).clamp(0.0, 1.0);
                    let l = (c[2].0 / 100.0).clamp(0.0, 1.0);
                    let q = if l < 0.5 {
                        l * (1.0 + s)
                    } else {
                        l + s - l * s
                    };
                    let p = 2.0 * l - q;
                    Some(Paint::Color(Color::rgba(
                        byte(hue(p, q, h + 1.0 / 3.0) * 255.0),
                        byte(hue(p, q, h) * 255.0),
                        byte(hue(p, q, h - 1.0 / 3.0) * 255.0),
                        alpha(c.get(3)),
                    )))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// A length: so many pixels plus a share of what it is measured
/// against, kept between two pixel bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Len {
    pub px: f32,
    pub pct: f32,
    pub lo: f32,
    pub hi: f32,
}

impl Default for Len {
    fn default() -> Self {
        Len::ZERO
    }
}

impl Len {
    pub const ZERO: Len = Len::px(0.0);

    pub const fn px(px: f32) -> Len {
        Len {
            px,
            pct: 0.0,
            lo: f32::NEG_INFINITY,
            hi: f32::INFINITY,
        }
    }

    pub const fn pct(pct: f32) -> Len {
        Len {
            px: 0.0,
            pct,
            lo: f32::NEG_INFINITY,
            hi: f32::INFINITY,
        }
    }

    /// In pixels, against `base`.
    pub fn resolve(&self, base: f32) -> f32 {
        let v = self.px + self.pct * base / 100.0;
        // `max` then `min`, so a crossed pair still gives a number.
        let v = if v < self.lo { self.lo } else { v };
        if v > self.hi { self.hi } else { v }
    }

    /// Whether it depends on what it is measured against.
    pub fn relative(&self) -> bool {
        self.pct != 0.0
    }

    fn fixed(&self) -> Option<f32> {
        (!self.relative()).then(|| self.resolve(0.0))
    }
}

/// What lengths are measured in, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Units {
    /// The element's own font size (for `font-size` itself: the
    /// parent's).
    pub em: f32,
    /// The root's font size.
    pub rem: f32,
    /// The window.
    pub vw: f32,
    pub vh: f32,
}

/// A dimension in pixels.
pub fn unit(v: f32, unit: &str, u: &Units) -> Option<f32> {
    Some(match unit {
        "px" => v,
        "em" => v * u.em,
        "rem" => v * u.rem,
        "ex" => v * u.em * 0.5,
        "ch" => v * u.em * 0.5,
        "pt" => v * 96.0 / 72.0,
        "pc" => v * 16.0,
        "in" => v * 96.0,
        "cm" => v * 96.0 / 2.54,
        "mm" => v * 96.0 / 25.4,
        "q" => v * 96.0 / 101.6,
        "vw" | "svw" | "lvw" | "dvw" | "vi" => v * u.vw / 100.0,
        "vh" | "svh" | "lvh" | "dvh" | "vb" => v * u.vh / 100.0,
        "vmin" => v * u.vw.min(u.vh) / 100.0,
        "vmax" => v * u.vw.max(u.vh) / 100.0,
        _ => return None,
    })
}

/// A term of a calculation: a length, or a plain number.
#[derive(Clone, Copy)]
struct Term {
    len: Len,
    number: bool,
}

struct Calc<'a> {
    t: &'a [Token],
    i: usize,
    u: &'a Units,
}

impl Calc<'_> {
    fn space(&mut self) {
        while matches!(self.t.get(self.i), Some(Token::Space)) {
            self.i += 1;
        }
    }

    fn sum(&mut self) -> Option<Term> {
        let mut a = self.product()?;
        loop {
            self.space();
            let sign = match self.t.get(self.i) {
                Some(Token::Delim('+')) => 1.0,
                Some(Token::Delim('-')) => -1.0,
                _ => return Some(a),
            };
            self.i += 1;
            let b = self.product()?;
            if a.number != b.number {
                return None;
            }
            a.len = Len {
                px: a.len.resolve_px() + sign * b.len.resolve_px(),
                pct: a.len.pct + sign * b.len.pct,
                ..Len::ZERO
            };
        }
    }

    fn product(&mut self) -> Option<Term> {
        let mut a = self.value()?;
        loop {
            self.space();
            let div = match self.t.get(self.i) {
                Some(Token::Delim('*')) => false,
                Some(Token::Delim('/')) => true,
                _ => return Some(a),
            };
            self.i += 1;
            let b = self.value()?;
            let scale = |l: Len, k: f32| Len {
                px: l.resolve_px() * k,
                pct: l.pct * k,
                ..Len::ZERO
            };
            if div {
                if !b.number || b.len.px == 0.0 {
                    return None;
                }
                a.len = scale(a.len, 1.0 / b.len.px);
            } else if b.number {
                a.len = scale(a.len, b.len.px);
            } else if a.number {
                a = Term {
                    len: scale(b.len, a.len.px),
                    number: false,
                };
            } else {
                return None;
            }
        }
    }

    fn value(&mut self) -> Option<Term> {
        self.space();
        let t = self.t.get(self.i)?;
        self.i += 1;
        match t {
            Token::Number(v) => Some(Term {
                len: Len::px(*v),
                number: true,
            }),
            Token::Percentage(v) => Some(Term {
                len: Len::pct(*v),
                number: false,
            }),
            Token::Dimension(v, name) => Some(Term {
                len: Len::px(unit(*v, name, self.u)?),
                number: false,
            }),
            Token::Open('(') => {
                let end = skip_block(self.t, self.i - 1);
                let inner = &self.t[self.i..end - 1];
                self.i = end;
                Calc {
                    t: inner,
                    i: 0,
                    u: self.u,
                }
                .whole()
            }
            Token::Function(name) => {
                let end = skip_block(self.t, self.i - 1);
                let inner = &self.t[self.i..end.saturating_sub(1).max(self.i)];
                self.i = end;
                function(name, inner, self.u)
            }
            _ => None,
        }
    }

    fn whole(&mut self) -> Option<Term> {
        let v = self.sum()?;
        self.space();
        (self.i >= self.t.len()).then_some(v)
    }
}

impl Len {
    /// The pixel part, with the bounds applied when nothing is relative.
    fn resolve_px(&self) -> f32 {
        if self.relative() {
            self.px
        } else {
            self.resolve(0.0)
        }
    }
}

fn function(name: &str, inner: &[Token], u: &Units) -> Option<Term> {
    let arg = |t: &[Token]| Calc { t, i: 0, u }.whole();
    match name {
        "calc" => arg(inner),
        "min" | "max" => {
            let parts: Option<Vec<Term>> = split_commas(inner).into_iter().map(arg).collect();
            let parts = parts?;
            let number = parts.first()?.number;
            let smallest = name == "min";
            // The relative one (if any) is kept, bounded by the fixed
            // ones.
            let mut fixed: Option<f32> = None;
            let mut relative: Option<Len> = None;
            for p in &parts {
                match p.len.fixed() {
                    Some(v) => {
                        fixed = Some(match fixed {
                            None => v,
                            Some(f) if smallest => f.min(v),
                            Some(f) => f.max(v),
                        });
                    }
                    None => relative = relative.or(Some(p.len)),
                }
            }
            let len = match (relative, fixed) {
                (None, Some(f)) => Len::px(f),
                (Some(mut r), Some(f)) => {
                    if smallest {
                        r.hi = r.hi.min(f);
                    } else {
                        r.lo = r.lo.max(f);
                    }
                    r
                }
                (Some(r), None) => r,
                (None, None) => return None,
            };
            Some(Term { len, number })
        }
        "clamp" => {
            let parts: Option<Vec<Term>> = split_commas(inner).into_iter().map(arg).collect();
            let parts = parts?;
            let [lo, mid, hi] = parts.as_slice() else {
                return None;
            };
            let mut len = mid.len;
            if let Some(v) = lo.len.fixed() {
                len.lo = len.lo.max(v);
            }
            if let Some(v) = hi.len.fixed() {
                len.hi = len.hi.min(v);
            }
            if !len.relative() {
                len = Len::px(len.resolve(0.0));
            }
            Some(Term {
                len,
                number: mid.number,
            })
        }
        _ => None,
    }
}

/// A length or percentage: `12px`, `50%`, `0`, `calc(100% - 2em)`.
pub fn length(tokens: &[Token], u: &Units) -> Option<Len> {
    let tokens = trim(tokens);
    match tokens {
        [Token::Number(v)] if *v == 0.0 => Some(Len::ZERO),
        [Token::Dimension(v, name)] => unit(*v, name, u).map(Len::px),
        [Token::Percentage(v)] => Some(Len::pct(*v)),
        [Token::Function(name), ..] if skip_block(tokens, 0) == tokens.len() => {
            let t = function(name, &tokens[1..tokens.len() - 1], u)?;
            (!t.number).then_some(t.len)
        }
        _ => None,
    }
}

/// A plain number: `1.5`, `calc(3 / 2)`.
pub fn number(tokens: &[Token], u: &Units) -> Option<f32> {
    let tokens = trim(tokens);
    match tokens {
        [Token::Number(v)] => Some(*v),
        [Token::Function(name), ..] if skip_block(tokens, 0) == tokens.len() => {
            let t = function(name, &tokens[1..tokens.len() - 1], u)?;
            t.number.then_some(t.len.px)
        }
        _ => None,
    }
}

/// Splits a value at white space that is not inside a function.
pub fn words(tokens: &[Token]) -> Vec<&[Token]> {
    let tokens = trim(tokens);
    let mut out = Vec::new();
    let mut from = 0;
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Open(_) | Token::Function(_) => {
                i = skip_block(tokens, i);
                continue;
            }
            Token::Space => {
                if from < i {
                    out.push(&tokens[from..i]);
                }
                from = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if from < tokens.len() {
        out.push(&tokens[from..]);
    }
    out
}
