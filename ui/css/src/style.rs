//! Computed styles: what every property comes to for one element, and
//! how a declaration's value sets it.

use crate::token::{Token, skip_block, trim};
use crate::value::{self, Color, Len, Paint, Units, words};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    None,
    Block,
    Inline,
    InlineBlock,
    ListItem,
    Table,
    InlineTable,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    TableCaption,
    TableColumn,
    TableColumnGroup,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    /// The element makes no box; its children stand in its place.
    Contents,
}

impl Display {
    /// Whether a box of this kind stands in a line of text.
    pub fn inline_level(self) -> bool {
        matches!(
            self,
            Display::Inline
                | Display::InlineBlock
                | Display::InlineTable
                | Display::InlineFlex
                | Display::InlineGrid
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// The start of the line (left here).
    Start,
    Left,
    Right,
    Center,
    /// Lines centred, and blocks inside too (`<center>`,
    /// `align=center`).
    CenterAll,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Nowrap,
    Pre,
    PreWrap,
    PreLine,
}

impl WhiteSpace {
    /// Runs of white space become one space.
    pub fn collapses(self) -> bool {
        matches!(
            self,
            WhiteSpace::Normal | WhiteSpace::Nowrap | WhiteSpace::PreLine
        )
    }

    /// Lines break where they are too long.
    pub fn wraps(self) -> bool {
        matches!(
            self,
            WhiteSpace::Normal | WhiteSpace::PreWrap | WhiteSpace::PreLine
        )
    }

    /// A line break in the text breaks the line.
    pub fn keeps_breaks(self) -> bool {
        matches!(
            self,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VAlign {
    Baseline,
    Sub,
    Super,
    Top,
    Middle,
    Bottom,
    TextTop,
    TextBottom,
    /// Raised by so many pixels.
    Px(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    None,
    Upper,
    Lower,
    Capitalize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeight {
    Normal,
    /// Times the font size.
    Number(f32),
    Px(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    /// As set; [`Border::px`] is what is drawn.
    pub width: f32,
    pub style: BorderStyle,
    /// `None`: the text colour.
    pub color: Option<Color>,
}

impl Border {
    /// The width drawn: none without a style.
    pub fn px(&self) -> f32 {
        if self.style == BorderStyle::None {
            0.0
        } else {
            self.width
        }
    }
}

/// Custom properties (`--name`), by name.
pub type Vars = BTreeMap<String, Vec<Token>>;

/// Sides, in the order CSS lists them.
pub const TOP: usize = 0;
pub const RIGHT: usize = 1;
pub const BOTTOM: usize = 2;
pub const LEFT: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    // Inherited.
    pub color: Color,
    /// Pixels.
    pub font_size: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub mono: bool,
    pub line_height: LineHeight,
    pub text_align: Align,
    pub white_space: WhiteSpace,
    pub text_transform: Transform,
    pub text_indent: Len,
    pub list_style: ListStyle,
    pub visible: bool,
    pub border_collapse: bool,
    pub border_spacing: f32,
    pub underline: bool,
    pub strike: bool,
    pub vars: Rc<Vars>,
    // Not inherited.
    pub display: Display,
    pub position: Position,
    pub float: Float,
    pub clear: Clear,
    pub background: Color,
    /// `None`: `auto`.
    pub margin: [Option<Len>; 4],
    pub padding: [Len; 4],
    pub border: [Border; 4],
    pub width: Option<Len>,
    pub height: Option<Len>,
    pub min_width: Len,
    pub max_width: Option<Len>,
    pub min_height: Len,
    pub max_height: Option<Len>,
    /// `box-sizing: border-box`.
    pub border_box: bool,
    pub vertical_align: VAlign,
    pub overflow: Overflow,
    pub radius: f32,
    pub opacity: f32,
    /// `top`, `right`, `bottom`, `left`.
    pub inset: [Option<Len>; 4],
    /// `::before` and `::after` text.
    pub content: Option<String>,
    /// `flex-direction: column`: a flex box's children stand under one
    /// another.
    pub flex_column: bool,
}

impl Style {
    /// Every property at its initial value, with `text` as the colour.
    pub fn initial(text: Color) -> Style {
        let border = Border {
            width: 3.0,
            style: BorderStyle::None,
            color: None,
        };
        Style {
            color: text,
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            mono: false,
            line_height: LineHeight::Normal,
            text_align: Align::Start,
            white_space: WhiteSpace::Normal,
            text_transform: Transform::None,
            text_indent: Len::ZERO,
            list_style: ListStyle::Disc,
            visible: true,
            border_collapse: false,
            border_spacing: 0.0,
            underline: false,
            strike: false,
            vars: Rc::new(Vars::new()),
            display: Display::Inline,
            position: Position::Static,
            float: Float::None,
            clear: Clear::None,
            background: Color::TRANSPARENT,
            margin: [Some(Len::ZERO); 4],
            padding: [Len::ZERO; 4],
            border: [border; 4],
            width: None,
            height: None,
            min_width: Len::ZERO,
            max_width: None,
            min_height: Len::ZERO,
            max_height: None,
            border_box: false,
            vertical_align: VAlign::Baseline,
            overflow: Overflow::Visible,
            radius: 0.0,
            opacity: 1.0,
            inset: [None; 4],
            content: None,
            flex_column: false,
        }
    }

    /// What a child starts from: the inherited properties of `self`,
    /// the rest initial.
    pub fn child(&self) -> Style {
        let mut s = Style::initial(self.color);
        s.font_size = self.font_size;
        s.font_weight = self.font_weight;
        s.italic = self.italic;
        s.mono = self.mono;
        s.line_height = self.line_height;
        s.text_align = self.text_align;
        s.white_space = self.white_space;
        s.text_transform = self.text_transform;
        s.text_indent = self.text_indent;
        s.list_style = self.list_style;
        s.visible = self.visible;
        s.border_collapse = self.border_collapse;
        s.border_spacing = self.border_spacing;
        s.underline = self.underline;
        s.strike = self.strike;
        s.vars = self.vars.clone();
        s
    }

    /// The height of a line of this text, in pixels. `natural` is the
    /// font's own (for `normal`).
    pub fn line_px(&self, natural: f32) -> f32 {
        match self.line_height {
            LineHeight::Normal => natural,
            LineHeight::Number(n) => n * self.font_size,
            LineHeight::Px(p) => p,
        }
    }

    pub fn border_color(&self, side: usize) -> Color {
        self.border[side].color.unwrap_or(self.color)
    }
}

/// The longhand properties (and the shorthands) this browser reads.
pub const KNOWN: &[&str] = &[
    "background",
    "background-color",
    "block-size",
    "border",
    "border-block",
    "border-block-end",
    "border-block-start",
    "border-bottom",
    "border-bottom-color",
    "border-bottom-style",
    "border-bottom-width",
    "border-collapse",
    "border-color",
    "border-inline",
    "border-inline-end",
    "border-inline-start",
    "border-left",
    "border-left-color",
    "border-left-style",
    "border-left-width",
    "border-radius",
    "border-right",
    "border-right-color",
    "border-right-style",
    "border-right-width",
    "border-spacing",
    "border-style",
    "border-top",
    "border-top-color",
    "border-top-style",
    "border-top-width",
    "border-width",
    "bottom",
    "box-sizing",
    "clear",
    "color",
    "content",
    "display",
    "flex-direction",
    "flex-flow",
    "float",
    "font",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "height",
    "inline-size",
    "inset",
    "left",
    "line-height",
    "list-style",
    "list-style-type",
    "margin",
    "margin-block",
    "margin-block-end",
    "margin-block-start",
    "margin-bottom",
    "margin-inline",
    "margin-inline-end",
    "margin-inline-start",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-block-size",
    "max-height",
    "max-inline-size",
    "max-width",
    "min-block-size",
    "min-height",
    "min-inline-size",
    "min-width",
    "opacity",
    "overflow",
    "overflow-x",
    "overflow-y",
    "padding",
    "padding-block",
    "padding-block-end",
    "padding-block-start",
    "padding-bottom",
    "padding-inline",
    "padding-inline-end",
    "padding-inline-start",
    "padding-left",
    "padding-right",
    "padding-top",
    "position",
    "right",
    "text-align",
    "text-decoration",
    "text-decoration-line",
    "text-indent",
    "text-transform",
    "top",
    "vertical-align",
    "visibility",
    "white-space",
    "width",
];

pub fn known(name: &str) -> bool {
    KNOWN.binary_search(&name).is_ok()
}

/// What applying a value needs to know.
pub struct Cx {
    pub units: Units,
    /// The parent's font size (for `font-size` in `em` and `%`).
    pub parent_font: f32,
    pub link: Color,
}

fn keyword(t: &[Token]) -> Option<String> {
    match trim(t) {
        [Token::Ident(s)] => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

fn side_names(prefix: &str, suffix: &str) -> [String; 4] {
    ["top", "right", "bottom", "left"].map(|s| alloc::format!("{prefix}-{s}{suffix}"))
}

/// The properties a shorthand stands for (itself, when it is none).
fn longhands(name: &str) -> Vec<String> {
    let s = |n: &str| String::from(n);
    match name {
        "margin" => side_names("margin", "").to_vec(),
        "padding" => side_names("padding", "").to_vec(),
        "border-width" => side_names("border", "-width").to_vec(),
        "border-style" => side_names("border", "-style").to_vec(),
        "border-color" => side_names("border", "-color").to_vec(),
        "border" => {
            let mut v = side_names("border", "-width").to_vec();
            v.extend(side_names("border", "-style"));
            v.extend(side_names("border", "-color"));
            v
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            ["-width", "-style", "-color"]
                .map(|x| alloc::format!("{name}{x}"))
                .to_vec()
        }
        "background" => alloc::vec![s("background-color")],
        "font" => alloc::vec![
            s("font-style"),
            s("font-weight"),
            s("font-size"),
            s("line-height"),
            s("font-family")
        ],
        "list-style" => alloc::vec![s("list-style-type")],
        "text-decoration" => alloc::vec![s("text-decoration-line")],
        "overflow-x" | "overflow-y" => alloc::vec![s("overflow")],
        "inset" => alloc::vec![s("top"), s("right"), s("bottom"), s("left")],
        _ => alloc::vec![s(name)],
    }
}

fn side(name: &str) -> Option<usize> {
    ["top", "right", "bottom", "left"]
        .iter()
        .position(|s| name.contains(s))
}

/// Copies longhand `name` from `from`.
fn copy(s: &mut Style, from: &Style, name: &str) {
    match name {
        "color" => s.color = from.color,
        "font-size" => s.font_size = from.font_size,
        "font-weight" => s.font_weight = from.font_weight,
        "font-style" => s.italic = from.italic,
        "font-family" => s.mono = from.mono,
        "line-height" => s.line_height = from.line_height,
        "text-align" => s.text_align = from.text_align,
        "white-space" => s.white_space = from.white_space,
        "text-transform" => s.text_transform = from.text_transform,
        "text-indent" => s.text_indent = from.text_indent,
        "list-style-type" => s.list_style = from.list_style,
        "visibility" => s.visible = from.visible,
        "border-collapse" => s.border_collapse = from.border_collapse,
        "border-spacing" => s.border_spacing = from.border_spacing,
        "text-decoration-line" => {
            s.underline = from.underline;
            s.strike = from.strike;
        }
        "display" => s.display = from.display,
        "position" => s.position = from.position,
        "float" => s.float = from.float,
        "flex-direction" | "flex-flow" => s.flex_column = from.flex_column,
        "clear" => s.clear = from.clear,
        "background-color" => s.background = from.background,
        "width" => s.width = from.width,
        "height" => s.height = from.height,
        "min-width" => s.min_width = from.min_width,
        "max-width" => s.max_width = from.max_width,
        "min-height" => s.min_height = from.min_height,
        "max-height" => s.max_height = from.max_height,
        "box-sizing" => s.border_box = from.border_box,
        "vertical-align" => s.vertical_align = from.vertical_align,
        "overflow" => s.overflow = from.overflow,
        "border-radius" => s.radius = from.radius,
        "opacity" => s.opacity = from.opacity,
        "content" => s.content = from.content.clone(),
        "top" | "right" | "bottom" | "left" => {
            if let Some(i) = side(name) {
                s.inset[i] = from.inset[i];
            }
        }
        _ => {
            let Some(i) = side(name) else { return };
            if name.starts_with("margin-") {
                s.margin[i] = from.margin[i];
            } else if name.starts_with("padding-") {
                s.padding[i] = from.padding[i];
            } else if name.ends_with("-width") {
                s.border[i].width = from.border[i].width;
            } else if name.ends_with("-style") {
                s.border[i].style = from.border[i].style;
            } else if name.ends_with("-color") {
                s.border[i].color = from.border[i].color;
            }
        }
    }
}

fn inherited(name: &str) -> bool {
    matches!(
        name,
        "color"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-family"
            | "line-height"
            | "text-align"
            | "white-space"
            | "text-transform"
            | "text-indent"
            | "list-style-type"
            | "visibility"
            | "border-collapse"
            | "border-spacing"
    )
}

/// One to four values for the four sides.
fn four<T: Copy>(parts: &[&[Token]], f: &dyn Fn(&[Token]) -> Option<T>) -> Option<[T; 4]> {
    let v: Option<Vec<T>> = parts.iter().map(|p| f(p)).collect();
    let v = v?;
    Some(match v.as_slice() {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    })
}

fn border_width(t: &[Token], u: &Units) -> Option<f32> {
    match keyword(t).as_deref() {
        Some("thin") => Some(1.0),
        Some("medium") => Some(3.0),
        Some("thick") => Some(5.0),
        _ => value::length(t, u)
            .filter(|l| !l.relative())
            .map(|l| l.resolve(0.0).max(0.0)),
    }
}

fn border_style(t: &[Token]) -> Option<BorderStyle> {
    Some(match keyword(t)?.as_str() {
        "none" | "hidden" => BorderStyle::None,
        "solid" | "groove" | "ridge" | "inset" | "outset" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        _ => return None,
    })
}

fn paint(t: &[Token], cx: &Cx) -> Option<Option<Color>> {
    match value::color(t, cx.link)? {
        Paint::Color(c) => Some(Some(c)),
        Paint::Current => Some(None),
    }
}

/// `auto`, or a length.
fn auto_len(t: &[Token], u: &Units) -> Option<Option<Len>> {
    match keyword(t).as_deref() {
        Some("auto") => Some(None),
        // Sizes by content: nothing narrower than `auto` here.
        Some(
            "fit-content"
            | "max-content"
            | "min-content"
            | "stretch"
            | "-webkit-fill-available"
            | "-moz-available",
        ) => Some(None),
        _ => value::length(t, u).map(Some),
    }
}

/// The first colour stop of a gradient: what a flat fill can show of
/// it.
fn gradient_color(t: &[Token], cx: &Cx) -> Option<Color> {
    let [Token::Function(f), ..] = t else {
        return None;
    };
    if !f.ends_with("gradient") {
        return None;
    }
    let inner = &t[1..skip_block(t, 0).saturating_sub(1).max(1)];
    for part in crate::token::split_commas(inner) {
        for w in words(part) {
            if let Some(Paint::Color(c)) = value::color(w, cx.link) {
                return Some(c);
            }
        }
    }
    None
}

fn mono_family(t: &[Token]) -> bool {
    // The first family named decides.
    let first = crate::token::split_commas(t)
        .into_iter()
        .next()
        .unwrap_or(&[]);
    let mut name = String::new();
    for tok in first {
        match tok {
            Token::Ident(s) | Token::Str(s) => {
                name.push_str(&s.to_ascii_lowercase());
                name.push(' ');
            }
            _ => {}
        }
    }
    [
        "mono", "courier", "consolas", "menlo", "fixed", "terminal", "code",
    ]
    .iter()
    .any(|k| name.contains(k))
}

fn font_size(t: &[Token], cx: &Cx) -> Option<f32> {
    let parent = cx.parent_font;
    if let Some(k) = keyword(t) {
        return Some(match k.as_str() {
            "xx-small" => 9.0,
            "x-small" => 10.0,
            "small" => 13.0,
            "medium" => 16.0,
            "large" => 18.0,
            "x-large" => 24.0,
            "xx-large" => 32.0,
            "xxx-large" => 48.0,
            "larger" => parent * 1.2,
            "smaller" => parent / 1.2,
            _ => return None,
        });
    }
    let u = Units {
        em: parent,
        ..cx.units
    };
    value::length(t, &u).map(|l| l.resolve(parent).max(0.0))
}

fn font_weight(t: &[Token], parent: u16) -> Option<u16> {
    match trim(t) {
        [Token::Number(v)] if (1.0..=1000.0).contains(v) => Some(*v as u16),
        [Token::Ident(k)] => Some(match k.to_ascii_lowercase().as_str() {
            "normal" => 400,
            "bold" => 700,
            "bolder" => {
                if parent < 400 {
                    400
                } else if parent < 600 {
                    700
                } else {
                    900
                }
            }
            "lighter" => {
                if parent < 600 {
                    100
                } else if parent < 800 {
                    400
                } else {
                    700
                }
            }
            _ => return None,
        }),
        _ => None,
    }
}

fn line_height(t: &[Token], s: &Style, u: &Units) -> Option<LineHeight> {
    if keyword(t).as_deref() == Some("normal") {
        return Some(LineHeight::Normal);
    }
    if let Some(n) = value::number(t, u) {
        return (n >= 0.0).then_some(LineHeight::Number(n));
    }
    value::length(t, u).map(|l| LineHeight::Px(l.resolve(s.font_size).max(0.0)))
}

fn display(k: &str) -> Option<Display> {
    Some(match k {
        "none" => Display::None,
        "block" | "flow-root" | "flow" => Display::Block,
        "inline" | "ruby" => Display::Inline,
        "inline-block" => Display::InlineBlock,
        "list-item" => Display::ListItem,
        "table" => Display::Table,
        "inline-table" => Display::InlineTable,
        "table-row-group" => Display::TableRowGroup,
        "table-header-group" => Display::TableHeaderGroup,
        "table-footer-group" => Display::TableFooterGroup,
        "table-row" => Display::TableRow,
        "table-cell" => Display::TableCell,
        "table-caption" => Display::TableCaption,
        "table-column" => Display::TableColumn,
        "table-column-group" => Display::TableColumnGroup,
        "flex" | "-webkit-box" | "-webkit-flex" => Display::Flex,
        "inline-flex" => Display::InlineFlex,
        "grid" => Display::Grid,
        "inline-grid" => Display::InlineGrid,
        "contents" => Display::Contents,
        _ => return None,
    })
}

/// Sets the properties `name` stands for from `value`. A value that
/// cannot be read changes nothing.
pub fn apply(s: &mut Style, parent: &Style, name: &str, value: &[Token], cx: &Cx) {
    let value = trim(value);
    // The logical names, for text that runs left to right, top down.
    let name = match name {
        "margin-inline-start" => "margin-left",
        "margin-inline-end" => "margin-right",
        "margin-block-start" => "margin-top",
        "margin-block-end" => "margin-bottom",
        "padding-inline-start" => "padding-left",
        "padding-inline-end" => "padding-right",
        "padding-block-start" => "padding-top",
        "padding-block-end" => "padding-bottom",
        "border-inline-start" => "border-left",
        "border-inline-end" => "border-right",
        "border-block-start" => "border-top",
        "border-block-end" => "border-bottom",
        "inline-size" => "width",
        "block-size" => "height",
        "min-inline-size" => "min-width",
        "max-inline-size" => "max-width",
        "min-block-size" => "min-height",
        "max-block-size" => "max-height",
        n => n,
    };
    if let Some(k) = keyword(value)
        && matches!(
            k.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer"
        )
    {
        let initial = Style::initial(Color::BLACK);
        for l in longhands(name) {
            let from_parent = k == "inherit" || (k != "initial" && inherited(&l));
            if from_parent {
                copy(s, parent, &l);
            } else if l == "color" {
                // The initial colour is the page's, which the root
                // carries; nothing better is known here.
            } else {
                copy(s, &initial, &l);
            }
        }
        return;
    }
    let u = &cx.units;
    let kw = keyword(value);
    let k = kw.as_deref();
    match name {
        "color" => {
            if let Some(c) = paint(value, cx) {
                s.color = c.unwrap_or(parent.color);
            }
        }
        "background-color" => {
            if let Some(c) = paint(value, cx) {
                s.background = c.unwrap_or(s.color);
            }
        }
        "background" => {
            // The colour of the last layer; a gradient shows as its
            // first colour; pictures are not drawn yet.
            let mut found = None;
            let mut none = false;
            for w in words(value) {
                if let Some(c) = paint(w, cx) {
                    found = Some(c.unwrap_or(s.color));
                } else if let Some(c) = gradient_color(w, cx) {
                    found = found.or(Some(c));
                } else if keyword(w).as_deref() == Some("none") {
                    none = true;
                }
            }
            match found {
                Some(c) => s.background = c,
                None if none || !value.is_empty() => s.background = Color::TRANSPARENT,
                None => {}
            }
        }
        "font-size" => {
            if let Some(v) = font_size(value, cx) {
                s.font_size = v;
            }
        }
        "font-weight" => {
            if let Some(v) = font_weight(value, parent.font_weight) {
                s.font_weight = v;
            }
        }
        "font-style" => match k {
            Some("italic" | "oblique") => s.italic = true,
            Some("normal") => s.italic = false,
            _ => {}
        },
        "font-family" => s.mono = mono_family(value),
        "font" => {
            // [style] [weight] size[/line-height] family.
            let w = words(value);
            let Some(at) = w.iter().position(|p| {
                let p: &[Token] = match p.iter().position(|x| *x == Token::Delim('/')) {
                    Some(i) => &p[..i],
                    None => p,
                };
                font_size(p, cx).is_some()
            }) else {
                return;
            };
            s.italic = false;
            s.font_weight = 400;
            for p in &w[..at] {
                match keyword(p).as_deref() {
                    Some("italic" | "oblique") => s.italic = true,
                    _ => {
                        if let Some(v) = font_weight(p, parent.font_weight) {
                            s.font_weight = v;
                        }
                    }
                }
            }
            let size = w[at];
            let (size, lh) = match size.iter().position(|x| *x == Token::Delim('/')) {
                Some(i) => (&size[..i], Some(&size[i + 1..])),
                None => (size, None),
            };
            if let Some(v) = font_size(size, cx) {
                s.font_size = v;
            }
            s.line_height = LineHeight::Normal;
            if let Some(lh) = lh
                && let Some(v) = line_height(
                    lh,
                    s,
                    &Units {
                        em: s.font_size,
                        ..*u
                    },
                )
            {
                s.line_height = v;
            }
            // The family is everything after the size.
            let mut rest: Vec<Token> = Vec::new();
            for p in &w[at + 1..] {
                rest.extend_from_slice(p);
                rest.push(Token::Space);
            }
            s.mono = mono_family(&rest);
        }
        "line-height" => {
            if let Some(v) = line_height(value, s, u) {
                s.line_height = v;
            }
        }
        "text-align" => {
            s.text_align = match k {
                Some("left" | "-webkit-left" | "-moz-left") => Align::Left,
                Some("right" | "end" | "-webkit-right" | "-moz-right") => Align::Right,
                Some("center") => Align::Center,
                Some("-vros-center" | "-webkit-center" | "-moz-center") => Align::CenterAll,
                Some("justify") => Align::Justify,
                Some("start") => Align::Start,
                _ => return,
            }
        }
        "white-space" => {
            s.white_space = match k {
                Some("normal") => WhiteSpace::Normal,
                Some("nowrap") => WhiteSpace::Nowrap,
                Some("pre") => WhiteSpace::Pre,
                Some("pre-wrap" | "break-spaces") => WhiteSpace::PreWrap,
                Some("pre-line") => WhiteSpace::PreLine,
                _ => return,
            }
        }
        "text-transform" => {
            s.text_transform = match k {
                Some("none") => Transform::None,
                Some("uppercase") => Transform::Upper,
                Some("lowercase") => Transform::Lower,
                Some("capitalize") => Transform::Capitalize,
                _ => return,
            }
        }
        "text-indent" => {
            if let Some(v) = value::length(value, u) {
                s.text_indent = v;
            }
        }
        "text-decoration" | "text-decoration-line" => {
            let mut any = false;
            let (mut under, mut strike) = (false, false);
            for w in words(value) {
                match keyword(w).as_deref() {
                    Some("none") => any = true,
                    Some("underline") => {
                        under = true;
                        any = true;
                    }
                    Some("line-through") => {
                        strike = true;
                        any = true;
                    }
                    Some("overline" | "blink") => any = true,
                    _ => {}
                }
            }
            if any {
                s.underline = under;
                s.strike = strike;
            }
        }
        "list-style" | "list-style-type" => {
            for w in words(value) {
                let v = match keyword(w).as_deref() {
                    Some("none") => ListStyle::None,
                    Some("disc") => ListStyle::Disc,
                    Some("circle") => ListStyle::Circle,
                    Some("square") => ListStyle::Square,
                    Some("decimal" | "decimal-leading-zero") => ListStyle::Decimal,
                    Some("lower-alpha" | "lower-latin") => ListStyle::LowerAlpha,
                    Some("upper-alpha" | "upper-latin") => ListStyle::UpperAlpha,
                    Some("lower-roman") => ListStyle::LowerRoman,
                    Some("upper-roman") => ListStyle::UpperRoman,
                    _ => continue,
                };
                s.list_style = v;
            }
        }
        "visibility" => match k {
            Some("visible") => s.visible = true,
            Some("hidden" | "collapse") => s.visible = false,
            _ => {}
        },
        "border-collapse" => match k {
            Some("collapse") => s.border_collapse = true,
            Some("separate") => s.border_collapse = false,
            _ => {}
        },
        "border-spacing" => {
            if let Some(first) = words(value).first()
                && let Some(v) = value::length(first, u)
            {
                s.border_spacing = v.resolve(0.0).max(0.0);
            }
        }
        "display" => {
            // `inline flex` and the like: the inner word decides,
            // unless the outer says `inline`.
            let w = words(value);
            let ks: Vec<String> = w.iter().filter_map(|p| keyword(p)).collect();
            let v = match ks.as_slice() {
                [one] => display(one),
                [outer, inner] if outer == "list-item" || inner == "list-item" => {
                    Some(Display::ListItem)
                }
                [outer, inner] if outer == "inline" => match inner.as_str() {
                    "flex" => Some(Display::InlineFlex),
                    "grid" => Some(Display::InlineGrid),
                    "flow-root" => Some(Display::InlineBlock),
                    "table" => Some(Display::InlineTable),
                    "flow" => Some(Display::Inline),
                    _ => None,
                },
                [outer, inner] if outer == "block" => display(inner),
                _ => None,
            };
            if let Some(v) = v {
                s.display = v;
            }
        }
        "position" => {
            s.position = match k {
                Some("static") => Position::Static,
                Some("relative") => Position::Relative,
                Some("absolute") => Position::Absolute,
                Some("fixed") => Position::Fixed,
                Some("sticky" | "-webkit-sticky") => Position::Sticky,
                _ => return,
            }
        }
        "flex-direction" | "flex-flow" => {
            for w in words(value) {
                match keyword(w).as_deref() {
                    Some("column" | "column-reverse") => s.flex_column = true,
                    Some("row" | "row-reverse") => s.flex_column = false,
                    _ => {}
                }
            }
        }
        "float" => {
            s.float = match k {
                Some("none") => Float::None,
                Some("left" | "inline-start") => Float::Left,
                Some("right" | "inline-end") => Float::Right,
                _ => return,
            }
        }
        "clear" => {
            s.clear = match k {
                Some("none") => Clear::None,
                Some("left" | "inline-start") => Clear::Left,
                Some("right" | "inline-end") => Clear::Right,
                Some("both") => Clear::Both,
                _ => return,
            }
        }
        "width" => {
            if let Some(v) = auto_len(value, u) {
                s.width = v;
            }
        }
        "height" => {
            if let Some(v) = auto_len(value, u) {
                s.height = v;
            }
        }
        "min-width" | "min-height" => {
            let v = match k {
                Some("auto" | "min-content" | "max-content" | "fit-content") => Some(Len::ZERO),
                _ => value::length(value, u),
            };
            if let Some(v) = v {
                if name == "min-width" {
                    s.min_width = v;
                } else {
                    s.min_height = v;
                }
            }
        }
        "max-width" | "max-height" => {
            let v = match k {
                Some("none" | "min-content" | "max-content" | "fit-content") => Some(None),
                _ => value::length(value, u).map(Some),
            };
            if let Some(v) = v {
                if name == "max-width" {
                    s.max_width = v;
                } else {
                    s.max_height = v;
                }
            }
        }
        "box-sizing" => match k {
            Some("border-box") => s.border_box = true,
            Some("content-box") => s.border_box = false,
            _ => {}
        },
        "vertical-align" => {
            s.vertical_align = match k {
                Some("baseline") => VAlign::Baseline,
                Some("sub") => VAlign::Sub,
                Some("super") => VAlign::Super,
                Some("top") => VAlign::Top,
                Some("middle") => VAlign::Middle,
                Some("bottom") => VAlign::Bottom,
                Some("text-top") => VAlign::TextTop,
                Some("text-bottom") => VAlign::TextBottom,
                _ => match value::length(value, u) {
                    Some(l) => VAlign::Px(l.resolve(s.font_size)),
                    None => return,
                },
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let w = words(value);
            let Some(first) = w.first() else { return };
            s.overflow = match keyword(first).as_deref() {
                Some("visible") => Overflow::Visible,
                Some("hidden" | "clip") => Overflow::Hidden,
                Some("scroll") => Overflow::Scroll,
                Some("auto" | "overlay") => Overflow::Auto,
                _ => return,
            }
        }
        "border-radius" => {
            if let Some(first) = words(value).first()
                && let Some(v) = value::length(first, u)
            {
                // A share of the box is not known here: a round pill.
                s.radius = if v.relative() {
                    9999.0
                } else {
                    v.resolve(0.0).max(0.0)
                };
            }
        }
        "opacity" => {
            let v = match value {
                [Token::Percentage(p)] => Some(*p / 100.0),
                _ => value::number(value, u),
            };
            if let Some(v) = v {
                s.opacity = v.clamp(0.0, 1.0);
            }
        }
        "content" => {
            s.content = match value {
                [Token::Str(t)] => Some(t.clone()),
                [Token::Ident(w)]
                    if w.eq_ignore_ascii_case("none") || w.eq_ignore_ascii_case("normal") =>
                {
                    None
                }
                _ => {
                    // Strings side by side join; anything else (counters,
                    // pictures) is left out.
                    let mut text = String::new();
                    let mut ok = true;
                    for t in value {
                        match t {
                            Token::Str(x) => text.push_str(x),
                            Token::Space => {}
                            _ => ok = false,
                        }
                    }
                    ok.then_some(text)
                }
            }
        }
        "margin" => {
            if let Some(v) = four(&words(value), &|t| auto_len(t, u)) {
                s.margin = v;
            }
        }
        "padding" => {
            if let Some(v) = four(&words(value), &|t| value::length(t, u)) {
                s.padding = v;
            }
        }
        "margin-inline" | "margin-block" | "padding-inline" | "padding-block" => {
            let w = words(value);
            let (a, b) = match w.as_slice() {
                [a] => (*a, *a),
                [a, b] => (*a, *b),
                _ => return,
            };
            let (first, second) = if name.ends_with("inline") {
                (LEFT, RIGHT)
            } else {
                (TOP, BOTTOM)
            };
            if name.starts_with("margin") {
                if let (Some(x), Some(y)) = (auto_len(a, u), auto_len(b, u)) {
                    s.margin[first] = x;
                    s.margin[second] = y;
                }
            } else if let (Some(x), Some(y)) = (value::length(a, u), value::length(b, u)) {
                s.padding[first] = x;
                s.padding[second] = y;
            }
        }
        "inset" => {
            if let Some(v) = four(&words(value), &|t| auto_len(t, u)) {
                s.inset = v;
            }
        }
        "top" | "right" | "bottom" | "left" => {
            if let (Some(i), Some(v)) = (side(name), auto_len(value, u)) {
                s.inset[i] = v;
            }
        }
        "border-width" => {
            if let Some(v) = four(&words(value), &|t| border_width(t, u)) {
                for (i, w) in v.into_iter().enumerate() {
                    s.border[i].width = w;
                }
            }
        }
        "border-style" => {
            if let Some(v) = four(&words(value), &border_style) {
                for (i, st) in v.into_iter().enumerate() {
                    s.border[i].style = st;
                }
            }
        }
        "border-color" => {
            if let Some(v) = four(&words(value), &|t| paint(t, cx)) {
                for (i, c) in v.into_iter().enumerate() {
                    s.border[i].color = c;
                }
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left"
        | "border-inline" | "border-block" => {
            // Width, style and colour in any order; what is left out is
            // initial.
            let mut b = Border {
                width: 3.0,
                style: BorderStyle::None,
                color: None,
            };
            for w in words(value) {
                if let Some(st) = border_style(w) {
                    b.style = st;
                } else if let Some(x) = border_width(w, u) {
                    b.width = x;
                } else if let Some(c) = paint(w, cx) {
                    b.color = c;
                } else {
                    return;
                }
            }
            let sides: &[usize] = match name {
                "border" => &[TOP, RIGHT, BOTTOM, LEFT],
                "border-inline" => &[LEFT, RIGHT],
                "border-block" => &[TOP, BOTTOM],
                _ => match side(name) {
                    Some(TOP) => &[TOP],
                    Some(RIGHT) => &[RIGHT],
                    Some(BOTTOM) => &[BOTTOM],
                    _ => &[LEFT],
                },
            };
            for &i in sides {
                s.border[i] = b;
            }
        }
        _ => {
            let Some(i) = side(name) else { return };
            if name.starts_with("margin-") {
                if let Some(v) = auto_len(value, u) {
                    s.margin[i] = v;
                }
            } else if name.starts_with("padding-") {
                if let Some(v) = value::length(value, u) {
                    s.padding[i] = v;
                }
            } else if name.starts_with("border-") && name.ends_with("-width") {
                if let Some(v) = border_width(value, u) {
                    s.border[i].width = v;
                }
            } else if name.starts_with("border-") && name.ends_with("-style") {
                if let Some(v) = border_style(value) {
                    s.border[i].style = v;
                }
            } else if name.starts_with("border-")
                && name.ends_with("-color")
                && let Some(v) = paint(value, cx)
            {
                s.border[i].color = v;
            }
        }
    }
}
