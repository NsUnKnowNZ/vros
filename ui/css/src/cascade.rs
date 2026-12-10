//! The cascade: which declarations reach each element, in which order,
//! and the computed style they come to.

use crate::select::{Part, Scene, Selector};
use crate::sheet::{Decl, Media, Sheet, declarations};
use crate::style::{Cx, Style, Vars, apply};
use crate::token::{Token, skip_block, split_commas, tokens, trim};
use crate::value::{Color, Units, legacy_color};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use vros_html::dom::{Dom, NodeId, ROOT};

/// What the page is shown in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Env {
    pub media: Media,
    /// The colour of text no rule colours.
    pub text: Color,
    /// The colour of links no rule colours.
    pub link: Color,
}

/// Where a declaration comes from, weakest first.
const UA: u8 = 0;
const HINT: u8 = 1;
const AUTHOR: u8 = 2;
const INLINE: u8 = 3;

struct Entry<'a> {
    selector: &'a Selector,
    decls: &'a [Decl],
    origin: u8,
    order: u32,
}

/// Rules by what their subject must be, so an element is only tried
/// against rules that can match it.
#[derive(Default)]
struct Index<'a> {
    by_id: BTreeMap<&'a str, Vec<Entry<'a>>>,
    by_class: BTreeMap<&'a str, Vec<Entry<'a>>>,
    by_tag: BTreeMap<&'a str, Vec<Entry<'a>>>,
    rest: Vec<Entry<'a>>,
}

impl<'a> Index<'a> {
    fn add(&mut self, sheet: &'a Sheet, origin: u8, media: &Media, order: &mut u32) {
        let holds: Vec<bool> = sheet.conditions.iter().map(|c| c.holds(media)).collect();
        for rule in &sheet.rules {
            *order += 1;
            if !rule
                .conditions
                .iter()
                .all(|&c| holds.get(c).copied().unwrap_or(false))
            {
                continue;
            }
            for selector in &rule.selectors {
                let e = Entry {
                    selector,
                    decls: &rule.decls,
                    origin,
                    order: *order,
                };
                let s = &selector.subject;
                if let Some(id) = &s.id {
                    self.by_id.entry(id.as_str()).or_default().push(e);
                } else if let Some(c) = s.classes.first() {
                    self.by_class.entry(c.as_str()).or_default().push(e);
                } else if let Some(t) = &s.tag {
                    self.by_tag.entry(t.as_str()).or_default().push(e);
                } else {
                    self.rest.push(e);
                }
            }
        }
    }
}

/// A declaration that reached an element, with what orders it.
struct Hit<'a> {
    important: bool,
    origin: u8,
    specificity: u32,
    order: u32,
    decl: &'a Decl,
}

/// The computed styles of a page.
#[derive(Debug, Clone, Default)]
pub struct Styles {
    /// One per node; `None` for text and for elements under a
    /// `display: none`.
    pub of: Vec<Option<Rc<Style>>>,
    /// `::before` and `::after` of the elements that have one.
    pub before: BTreeMap<NodeId, Rc<Style>>,
    pub after: BTreeMap<NodeId, Rc<Style>>,
}

impl Styles {
    pub fn get(&self, node: NodeId) -> Option<&Rc<Style>> {
        self.of.get(node).and_then(Option::as_ref)
    }
}

/// `value` with every `var()` replaced. `None`: a variable is missing
/// and has no fallback, so the declaration counts for nothing.
fn substitute(value: &[Token], vars: &Vars, depth: usize) -> Option<Vec<Token>> {
    if depth > 12 {
        return None;
    }
    let mut out = Vec::with_capacity(value.len());
    let mut i = 0;
    while i < value.len() {
        match &value[i] {
            Token::Function(f) if f == "var" || f == "env" => {
                let end = skip_block(value, i);
                let inner = &value[i + 1..end.saturating_sub(1).max(i + 1)];
                let parts = split_commas(inner);
                let name = trim(parts.first().copied().unwrap_or(&[]));
                let found = match (f.as_str(), name) {
                    ("var", [Token::Ident(n)]) => vars.get(n.as_str()),
                    _ => None,
                };
                match found {
                    Some(v) => out.extend(substitute(v, vars, depth + 1)?),
                    None => {
                        // Everything after the first comma is the
                        // fallback.
                        let comma = inner.iter().position(|t| *t == Token::Comma)?;
                        out.extend(substitute(&inner[comma + 1..], vars, depth + 1)?);
                    }
                }
                i = end;
            }
            t => {
                out.push(t.clone());
                i += 1;
            }
        }
    }
    Some(out)
}

fn has_var(value: &[Token]) -> bool {
    value
        .iter()
        .any(|t| matches!(t, Token::Function(f) if f == "var" || f == "env"))
}

/// A length attribute: `120` or `50%`.
fn attr_len(v: &str) -> Option<String> {
    let v = v.trim();
    if let Some(p) = v.strip_suffix('%') {
        let n: f32 = p.trim().parse().ok()?;
        return Some(alloc::format!("{n}%"));
    }
    let digits: String = v
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let n: f32 = digits.parse().ok()?;
    Some(alloc::format!("{n}px"))
}

fn hex(c: Color) -> String {
    alloc::format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

/// The declarations an element's old-style attributes stand for
/// (`bgcolor`, `width`, `align`, ...), as CSS text.
fn hints(dom: &Dom, node: NodeId) -> String {
    let Some(e) = dom.element(node) else {
        return String::new();
    };
    let mut css = String::new();
    let mut add = |name: &str, value: &str| {
        css.push_str(name);
        css.push(':');
        css.push_str(value);
        css.push(';');
    };
    let name = e.name.as_str();
    let cell = matches!(name, "td" | "th");
    let tabular = cell
        || matches!(
            name,
            "table" | "tr" | "thead" | "tbody" | "tfoot" | "col" | "colgroup"
        );
    for (k, v) in &e.attrs {
        match k.as_str() {
            "bgcolor" if tabular || name == "body" => {
                if let Some(c) = legacy_color(v) {
                    add("background-color", &hex(c));
                }
            }
            "text" if name == "body" => {
                if let Some(c) = legacy_color(v) {
                    add("color", &hex(c));
                }
            }
            "color" if name == "font" => {
                if let Some(c) = legacy_color(v) {
                    add("color", &hex(c));
                }
            }
            "face" if name == "font" => {
                add("font-family", &alloc::format!("\"{}\"", v.replace('"', "")))
            }
            "size" if name == "font" => {
                let t = v.trim();
                let n: i32 = t.trim_start_matches(['+', '-']).parse().unwrap_or(3);
                let n = if t.starts_with('+') {
                    3 + n
                } else if t.starts_with('-') {
                    3 - n
                } else {
                    n
                };
                add(
                    "font-size",
                    [
                        "x-small",
                        "small",
                        "medium",
                        "large",
                        "x-large",
                        "xx-large",
                        "xxx-large",
                    ][(n.clamp(1, 7) - 1) as usize],
                );
            }
            "width"
                if tabular
                    || matches!(
                        name,
                        "img" | "hr" | "iframe" | "canvas" | "video" | "embed" | "object"
                    ) =>
            {
                if let Some(l) = attr_len(v) {
                    add("width", &l);
                }
            }
            "height"
                if cell
                    || matches!(
                        name,
                        "table" | "tr" | "img" | "iframe" | "canvas" | "video" | "embed" | "object"
                    ) =>
            {
                if let Some(l) = attr_len(v) {
                    add("height", &l);
                }
            }
            "align" => {
                let v = v.to_ascii_lowercase();
                match (name, v.as_str()) {
                    ("table" | "hr", "center") => {
                        add("margin-left", "auto");
                        add("margin-right", "auto");
                    }
                    ("table" | "img" | "hr", _) => {}
                    // Blocks and tables inside are centred as well.
                    ("div" | "td" | "th" | "tr" | "thead" | "tbody" | "tfoot", "center") => {
                        add("text-align", "-vros-center");
                    }
                    (_, "left" | "right" | "center" | "justify") => add("text-align", &v),
                    _ => {}
                }
            }
            "valign" if tabular => {
                let v = v.to_ascii_lowercase();
                if matches!(v.as_str(), "top" | "middle" | "bottom" | "baseline") {
                    add("vertical-align", &v);
                }
            }
            "nowrap" if cell => add("white-space", "nowrap"),
            "border" if name == "table" => {
                if let Ok(n) = v.trim().parse::<f32>()
                    && n > 0.0
                {
                    add("border-width", &alloc::format!("{n}px"));
                }
            }
            "cellspacing" if name == "table" => {
                if let Some(l) = attr_len(v) {
                    add("border-spacing", &l);
                }
            }
            "type" if matches!(name, "ol" | "ul" | "li") => {
                let t = match v.as_str() {
                    "1" => "decimal",
                    "a" => "lower-alpha",
                    "A" => "upper-alpha",
                    "i" => "lower-roman",
                    "I" => "upper-roman",
                    "disc" | "circle" | "square" | "none" => v.as_str(),
                    _ => continue,
                };
                add("list-style-type", t);
            }
            _ => {}
        }
    }
    if cell
        && let Some(table) = dom.closest(node, "table")
        && let Some(l) = dom
            .element(table)
            .and_then(|t| t.attr("cellpadding"))
            .and_then(attr_len)
    {
        add("padding", &l);
    }
    css
}

/// Sorts `hits` into the order they apply (weakest first) and computes
/// the style they come to.
fn compute(parent: &Style, hits: &mut [Hit<'_>], env: &Env, rem: Option<f32>) -> Style {
    hits.sort_by_key(|h| (h.important, h.origin, h.specificity, h.order));
    let mut s = parent.child();
    if hits.iter().any(|h| h.decl.name.starts_with("--")) {
        let mut vars: Vars = (*s.vars).clone();
        for h in hits.iter().filter(|h| h.decl.name.starts_with("--")) {
            vars.insert(h.decl.name.clone(), h.decl.value.clone());
        }
        s.vars = Rc::new(vars);
    }
    let vars = s.vars.clone();
    let mut cx = Cx {
        units: Units {
            em: parent.font_size,
            rem: rem.unwrap_or(parent.font_size),
            vw: env.media.width,
            vh: env.media.height,
        },
        parent_font: parent.font_size,
        link: env.link,
    };
    let run = |s: &mut Style, cx: &Cx, only_font: bool| {
        for h in hits.iter() {
            let name = h.decl.name.as_str();
            if name.starts_with("--") || (only_font && !matches!(name, "font-size" | "font")) {
                continue;
            }
            if has_var(&h.decl.value) {
                if let Some(v) = substitute(&h.decl.value, &vars, 0) {
                    apply(s, parent, name, &v, cx);
                }
            } else {
                apply(s, parent, name, &h.decl.value, cx);
            }
        }
    };
    // The font size first: other lengths are measured in it.
    run(&mut s, &cx, true);
    cx.units.em = s.font_size;
    if rem.is_none() {
        cx.units.rem = s.font_size;
    }
    run(&mut s, &cx, false);
    s
}

/// Adds to `found` the declarations of the rules in `list` that select
/// `node`: for the element, its `::before`, its `::after`.
fn try_list<'a>(
    list: &[Entry<'a>],
    scene: &Scene<'_>,
    node: NodeId,
    found: &mut [Vec<Hit<'a>>; 3],
) {
    for entry in list {
        if !entry.selector.matches(scene, node) {
            continue;
        }
        let target = match entry.selector.part {
            None => &mut found[0],
            Some(Part::Before) => &mut found[1],
            Some(Part::After) => &mut found[2],
            Some(Part::Other) => continue,
        };
        for decl in entry.decls {
            target.push(Hit {
                important: decl.important,
                origin: entry.origin,
                specificity: entry.selector.specificity,
                order: entry.order,
                decl,
            });
        }
    }
}

/// Computes the style of every element of `dom`. `sheets` are the
/// page's own, in order; `user_agent` is the default sheet
/// ([`crate::default_sheet`]).
pub fn cascade(
    dom: &Dom,
    user_agent: &Sheet,
    sheets: &[&Sheet],
    env: &Env,
    scene: &Scene<'_>,
) -> Styles {
    let mut index = Index::default();
    let mut order = 0;
    index.add(user_agent, UA, &env.media, &mut order);
    for s in sheets {
        index.add(s, AUTHOR, &env.media, &mut order);
    }
    let mut out = Styles {
        of: alloc::vec![None; dom.nodes.len()],
        ..Styles::default()
    };
    let base = Style::initial(env.text);
    let mut rem: Option<f32> = None;
    // Parents before children.
    let mut stack: Vec<NodeId> = dom.children(ROOT).iter().rev().copied().collect();
    // Declarations that live only as long as this call: hints and
    // `style` attributes.
    while let Some(node) = stack.pop() {
        let Some(e) = dom.element(node) else {
            continue;
        };
        let parent: Rc<Style> = match dom.parent_element(node) {
            Some(p) => match out.get(p) {
                Some(s) => s.clone(),
                None => continue,
            },
            None => Rc::new(base.clone()),
        };
        let hint_decls = declarations(&tokens(&hints(dom, node)));
        let inline_decls = e
            .attr("style")
            .map(|t| declarations(&tokens(t)))
            .unwrap_or_default();
        // What reaches the element itself, its `::before` and its
        // `::after`.
        let mut found: [Vec<Hit<'_>>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        if let Some(list) = e.id().and_then(|id| index.by_id.get(id)) {
            try_list(list, scene, node, &mut found);
        }
        for c in e.classes() {
            if let Some(list) = index.by_class.get(c) {
                try_list(list, scene, node, &mut found);
            }
        }
        if let Some(list) = index.by_tag.get(e.name.as_str()) {
            try_list(list, scene, node, &mut found);
        }
        try_list(&index.rest, scene, node, &mut found);
        let [mut hits, mut before, mut after] = found;
        for decl in &hint_decls {
            hits.push(Hit {
                important: false,
                origin: HINT,
                specificity: 0,
                order: 0,
                decl,
            });
        }
        for (i, decl) in inline_decls.iter().enumerate() {
            hits.push(Hit {
                important: decl.important,
                origin: INLINE,
                specificity: 0,
                order: i as u32,
                decl,
            });
        }
        let mut style = compute(&parent, &mut hits, env, rem);
        if dom.parent_element(node).is_none() {
            rem = Some(style.font_size);
            // The root is always a block.
            if style.display != crate::style::Display::None {
                style.display = crate::style::Display::Block;
            }
        }
        let shown = style.display != crate::style::Display::None;
        let style = Rc::new(style);
        if shown {
            for (hits, map) in [(&mut before, &mut out.before), (&mut after, &mut out.after)] {
                if hits.is_empty() {
                    continue;
                }
                let s = compute(&style, hits, env, rem);
                if s.content.as_ref().is_some_and(|c| !c.is_empty())
                    && s.display != crate::style::Display::None
                {
                    map.insert(node, Rc::new(s));
                }
            }
        }
        out.of[node] = Some(style);
        if shown {
            stack.extend(dom.children(node).iter().rev());
        }
    }
    out
}
