//! A style sheet: rules with their selectors and declarations, and the
//! conditions (`@media`, `@supports`) they stand under.

use crate::select::{self, Selector};
use crate::token::{Token, skip_block, split_commas, tokens, trim};
use alloc::string::String;
use alloc::vec::Vec;

/// One `name: value` of a rule.
#[derive(Debug, Clone, PartialEq)]
pub struct Decl {
    /// Lower case; custom properties (`--x`) as written.
    pub name: String,
    pub value: Vec<Token>,
    pub important: bool,
}

/// What the page is shown on, for `@media`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Media {
    /// The window, in CSS pixels.
    pub width: f32,
    pub height: f32,
    /// The system theme is dark.
    pub dark: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Feature {
    MinWidth(f32),
    MaxWidth(f32),
    MinHeight(f32),
    MaxHeight(f32),
    Dark(bool),
    Landscape(bool),
    /// Known, and true or false whatever the window.
    Fixed(bool),
}

/// One query of a media list: `not? type and (feature) and ...`.
#[derive(Debug, Clone, PartialEq)]
struct Query {
    not: bool,
    /// The media type matches a screen.
    screen: bool,
    features: Vec<Feature>,
}

/// A media query list (any query may hold). Empty: always.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaList {
    queries: Vec<Query>,
}

fn px(t: &[Token]) -> Option<f32> {
    match trim(t) {
        [Token::Dimension(v, u)] => Some(match u.as_str() {
            "px" => *v,
            "em" | "rem" => *v * 16.0,
            "pt" => *v * 96.0 / 72.0,
            "cm" => *v * 96.0 / 2.54,
            "in" => *v * 96.0,
            _ => return None,
        }),
        [Token::Number(v)] if *v == 0.0 => Some(0.0),
        _ => None,
    }
}

fn feature(inner: &[Token]) -> Option<Feature> {
    let t = trim(inner);
    // `(name: value)` or `(name)`.
    if let Some(colon) = t.iter().position(|x| *x == Token::Colon) {
        let name = t[..colon]
            .iter()
            .find_map(Token::ident)?
            .to_ascii_lowercase();
        let value = trim(&t[colon + 1..]);
        let word = value
            .first()
            .and_then(Token::ident)
            .map(str::to_ascii_lowercase);
        return Some(match name.as_str() {
            "min-width" | "min-device-width" => Feature::MinWidth(px(value)?),
            "max-width" | "max-device-width" => Feature::MaxWidth(px(value)?),
            "min-height" | "min-device-height" => Feature::MinHeight(px(value)?),
            "max-height" | "max-device-height" => Feature::MaxHeight(px(value)?),
            "prefers-color-scheme" => Feature::Dark(word.as_deref() == Some("dark")),
            "orientation" => Feature::Landscape(word.as_deref() == Some("landscape")),
            "prefers-reduced-motion" => Feature::Fixed(word.as_deref() == Some("reduce")),
            "prefers-contrast" => Feature::Fixed(word.as_deref() == Some("no-preference")),
            "hover" | "any-hover" => Feature::Fixed(word.as_deref() == Some("hover")),
            "pointer" | "any-pointer" => Feature::Fixed(word.as_deref() == Some("fine")),
            "scripting" => Feature::Fixed(word.as_deref() == Some("none")),
            "display-mode" => Feature::Fixed(word.as_deref() == Some("browser")),
            _ => Feature::Fixed(false),
        });
    }
    // `(width >= 600px)`, `(600px <= width)`.
    let cmp = t.iter().position(|x| matches!(x, Token::Delim('<' | '>')));
    if let Some(at) = cmp {
        let less = t[at] == Token::Delim('<');
        let mut rest = at + 1;
        if t.get(rest) == Some(&Token::Delim('=')) {
            rest += 1;
        }
        let (left, right) = (trim(&t[..at]), trim(&t[rest..]));
        let (name, value, name_first) = match (
            left.first().and_then(Token::ident),
            right.first().and_then(Token::ident),
        ) {
            (Some(n), _) => (n.to_ascii_lowercase(), px(right)?, true),
            (_, Some(n)) => (n.to_ascii_lowercase(), px(left)?, false),
            _ => return None,
        };
        // `name < v` and `v > name` bound it from above.
        let upper = less == name_first;
        return Some(match (name.as_str(), upper) {
            ("width", true) => Feature::MaxWidth(value),
            ("width", false) => Feature::MinWidth(value),
            ("height", true) => Feature::MaxHeight(value),
            ("height", false) => Feature::MinHeight(value),
            _ => Feature::Fixed(false),
        });
    }
    let name = t.first().and_then(Token::ident)?.to_ascii_lowercase();
    Some(Feature::Fixed(matches!(
        name.as_str(),
        "color" | "hover" | "pointer" | "any-hover" | "any-pointer" | "width" | "height"
    )))
}

impl MediaList {
    /// From the text of a `media` attribute.
    pub fn from_text(text: &str) -> MediaList {
        MediaList::parse(&tokens(text))
    }

    pub fn parse(t: &[Token]) -> MediaList {
        let t = trim(t);
        if t.is_empty() {
            return MediaList::default();
        }
        let mut queries = Vec::new();
        for part in split_commas(t) {
            let part = trim(part);
            let mut q = Query {
                not: false,
                screen: true,
                features: Vec::new(),
            };
            let mut ok = true;
            let mut i = 0;
            let mut first_word = true;
            while i < part.len() {
                match &part[i] {
                    Token::Ident(w) => {
                        let w = w.to_ascii_lowercase();
                        match w.as_str() {
                            "not" if first_word => q.not = true,
                            "only" if first_word => {}
                            "and" => {}
                            "or" => ok = false,
                            "all" | "screen" => {}
                            _ => q.screen = false,
                        }
                        first_word = false;
                    }
                    Token::Open('(') => {
                        let end = skip_block(part, i);
                        match feature(&part[i + 1..end.saturating_sub(1).max(i + 1)]) {
                            Some(f) => q.features.push(f),
                            None => ok = false,
                        }
                        first_word = false;
                        i = end;
                        continue;
                    }
                    Token::Space => {}
                    _ => ok = false,
                }
                i += 1;
            }
            // Nothing may end with `and`.
            if matches!(part.last(), Some(Token::Ident(w)) if w.eq_ignore_ascii_case("and")) {
                ok = false;
            }
            if !ok {
                // A query that cannot be read never holds.
                q = Query {
                    not: false,
                    screen: false,
                    features: Vec::new(),
                };
            }
            queries.push(q);
        }
        MediaList { queries }
    }

    pub fn holds(&self, m: &Media) -> bool {
        if self.queries.is_empty() {
            return true;
        }
        self.queries.iter().any(|q| {
            let inner = q.screen
                && q.features.iter().all(|f| match f {
                    Feature::MinWidth(v) => m.width >= *v,
                    Feature::MaxWidth(v) => m.width <= *v,
                    Feature::MinHeight(v) => m.height >= *v,
                    Feature::MaxHeight(v) => m.height <= *v,
                    Feature::Dark(d) => m.dark == *d,
                    Feature::Landscape(l) => (m.width >= m.height) == *l,
                    Feature::Fixed(b) => *b,
                });
            inner != q.not
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub decls: Vec<Decl>,
    /// Indexes into [`Sheet::conditions`]: all must hold.
    pub conditions: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sheet {
    pub rules: Vec<Rule>,
    pub conditions: Vec<MediaList>,
    /// `@import` addresses as written, with their media.
    pub imports: Vec<(String, MediaList)>,
}

/// The declarations between a rule's braces (or of a `style`
/// attribute).
pub fn declarations(t: &[Token]) -> Vec<Decl> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < t.len() {
        // One declaration: up to the next `;` outside blocks.
        let start = i;
        while i < t.len() && t[i] != Token::Semicolon {
            if matches!(t[i], Token::Open(_) | Token::Function(_)) {
                i = skip_block(t, i);
            } else {
                i += 1;
            }
        }
        let d = trim(&t[start..i.min(t.len())]);
        i += 1;
        let Some(Token::Ident(name)) = d.first() else {
            continue;
        };
        let mut k = 1;
        while matches!(d.get(k), Some(Token::Space)) {
            k += 1;
        }
        if d.get(k) != Some(&Token::Colon) {
            continue;
        }
        // A nested rule (`a:hover { }`) is not a declaration.
        if d.contains(&Token::Open('{')) && !name.starts_with("--") {
            continue;
        }
        let mut value = trim(&d[k + 1..]);
        let mut important = false;
        if let [rest @ .., Token::Delim('!'), Token::Ident(w)] = value
            && w.eq_ignore_ascii_case("important")
        {
            important = true;
            value = trim(rest);
        } else if let [rest @ .., Token::Delim('!'), Token::Space, Token::Ident(w)] = value
            && w.eq_ignore_ascii_case("important")
        {
            important = true;
            value = trim(rest);
        }
        let custom = name.starts_with("--");
        if value.is_empty() && !custom {
            continue;
        }
        out.push(Decl {
            name: if custom {
                name.clone()
            } else {
                name.to_ascii_lowercase()
            },
            value: value.to_vec(),
            important,
        });
    }
    out
}

/// `@supports` conditions: true when every property named is one this
/// browser reads.
fn supports(t: &[Token], known: &dyn Fn(&str) -> bool) -> bool {
    let t = trim(t);
    let mut result: Option<bool> = None;
    let mut or = false;
    let mut not = false;
    let mut i = 0;
    while i < t.len() {
        match &t[i] {
            Token::Ident(w) if w.eq_ignore_ascii_case("not") => not = true,
            Token::Ident(w) if w.eq_ignore_ascii_case("and") => or = false,
            Token::Ident(w) if w.eq_ignore_ascii_case("or") => or = true,
            Token::Open('(') => {
                let end = skip_block(t, i);
                let inner = trim(&t[i + 1..end.saturating_sub(1).max(i + 1)]);
                let mut v = match inner.iter().position(|x| *x == Token::Colon) {
                    Some(c) if !inner.iter().any(|x| matches!(x, Token::Open('('))) => inner[..c]
                        .iter()
                        .find_map(Token::ident)
                        .is_some_and(|n| known(&n.to_ascii_lowercase())),
                    _ => supports(inner, known),
                };
                if not {
                    v = !v;
                    not = false;
                }
                result = Some(match result {
                    None => v,
                    Some(r) if or => r || v,
                    Some(r) => r && v,
                });
                i = end;
                continue;
            }
            Token::Function(_) => {
                // `selector(...)` and the like: not known.
                let v = not;
                not = false;
                result = Some(match result {
                    None => v,
                    Some(r) if or => r || v,
                    Some(r) => r && v,
                });
                i = skip_block(t, i);
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    result.unwrap_or(false)
}

struct Parser<'a> {
    sheet: Sheet,
    known: &'a dyn Fn(&str) -> bool,
}

impl Parser<'_> {
    fn condition(&mut self, list: MediaList) -> usize {
        self.sheet.conditions.push(list);
        self.sheet.conditions.len() - 1
    }

    /// The rules in `t` (a whole sheet, or the inside of `@media`).
    fn rules(&mut self, t: &[Token], under: &[usize], depth: usize) {
        let mut i = 0;
        while i < t.len() {
            match &t[i] {
                Token::Space | Token::Semicolon => {
                    i += 1;
                }
                Token::At(name) => {
                    // The prelude runs to `;` or `{`.
                    let mut j = i + 1;
                    while j < t.len() && t[j] != Token::Semicolon && t[j] != Token::Open('{') {
                        if matches!(t[j], Token::Open(_) | Token::Function(_)) {
                            j = skip_block(t, j);
                        } else {
                            j += 1;
                        }
                    }
                    let prelude = &t[i + 1..j.min(t.len())];
                    if j >= t.len() || t[j] == Token::Semicolon {
                        if name == "import" {
                            self.import(prelude);
                        }
                        i = j + 1;
                        continue;
                    }
                    let end = skip_block(t, j);
                    let body = &t[j + 1..end.saturating_sub(1).max(j + 1)];
                    if depth < 8 {
                        match name.as_str() {
                            "media" => {
                                let c = self.condition(MediaList::parse(prelude));
                                let mut all = under.to_vec();
                                all.push(c);
                                self.rules(body, &all, depth + 1);
                            }
                            "supports" => {
                                if supports(prelude, self.known) {
                                    self.rules(body, under, depth + 1);
                                }
                            }
                            "layer" => {
                                self.rules(body, under, depth + 1);
                            }
                            // `@font-face`, `@keyframes`, `@page`,
                            // `@container` and the rest: not read.
                            _ => {}
                        }
                    }
                    i = end;
                }
                _ => {
                    // A style rule: selectors up to `{`.
                    let mut j = i;
                    while j < t.len() && t[j] != Token::Open('{') {
                        if matches!(t[j], Token::Open(_) | Token::Function(_)) {
                            j = skip_block(t, j);
                        } else {
                            j += 1;
                        }
                    }
                    if j >= t.len() {
                        return;
                    }
                    let end = skip_block(t, j);
                    let body = &t[j + 1..end.saturating_sub(1).max(j + 1)];
                    if let Some(selectors) = select::parse_list(&t[i..j]) {
                        let decls = declarations(body);
                        if !decls.is_empty() {
                            self.sheet.rules.push(Rule {
                                selectors,
                                decls,
                                conditions: under.to_vec(),
                            });
                        }
                    }
                    i = end;
                }
            }
        }
    }

    fn import(&mut self, prelude: &[Token]) {
        let p = trim(prelude);
        let (url, rest) = match p {
            [Token::Str(u), rest @ ..] | [Token::Url(u), rest @ ..] => (u.clone(), rest),
            [Token::Function(f), ..] if f == "url" => {
                let end = skip_block(p, 0);
                match trim(&p[1..end.saturating_sub(1).max(1)]) {
                    [Token::Str(u)] => (u.clone(), &p[end..]),
                    _ => return,
                }
            }
            _ => return,
        };
        // `layer`, `layer(...)` and `supports(...)` before the media
        // are read past.
        let mut rest = trim(rest);
        loop {
            match rest {
                [Token::Function(f), ..] if f == "layer" || f == "supports" => {
                    rest = trim(&rest[skip_block(rest, 0)..]);
                }
                [Token::Ident(w), more @ ..] if w.eq_ignore_ascii_case("layer") => {
                    rest = trim(more);
                }
                _ => break,
            }
        }
        if !url.is_empty() {
            self.sheet.imports.push((url, MediaList::parse(rest)));
        }
    }
}

/// Reads a style sheet. `known` says which property names this browser
/// reads (for `@supports`).
pub fn parse(css: &str, known: &dyn Fn(&str) -> bool) -> Sheet {
    let t = tokens(css);
    let mut p = Parser {
        sheet: Sheet::default(),
        known,
    };
    p.rules(&t, &[], 0);
    p.sheet
}
