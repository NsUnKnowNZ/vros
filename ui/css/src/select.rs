//! Selectors (Selectors Level 4, the part pages use): parsing,
//! specificity, and matching against the tree.

use crate::token::{Token, skip_block, split_commas, trim};
use alloc::string::String;
use alloc::vec::Vec;
use vros_html::dom::{Dom, NodeId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    /// A space: somewhere inside.
    Descendant,
    /// `>`.
    Child,
    /// `+`: the element just before.
    Next,
    /// `~`: an element before, same parent.
    Later,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrOp {
    Exists,
    Equals,
    /// `~=`: one of the words.
    Word,
    /// `|=`: the value or its start before a `-`.
    Dash,
    Prefix,
    Suffix,
    Contains,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attr {
    pub name: String,
    pub op: AttrOp,
    pub value: String,
    pub any_case: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pseudo {
    /// An unvisited link (every link: nothing is remembered).
    Link,
    Hover,
    Focus,
    Root,
    Empty,
    Checked,
    Disabled,
    Enabled,
    /// `:nth-child(an+b)` and its kin: a, b, counted among elements of
    /// the same name, counted from the end.
    Nth(i32, i32, bool, bool),
    OnlyChild(bool),
    Not(Vec<Selector>),
    /// `:is()` and `:where()`.
    Is(Vec<Selector>),
    /// Matches nothing here (`:visited`, `:active`, `:target`, ...).
    Never,
}

/// What is said of one element: `a.b#c[d]:e`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<Attr>,
    pub pseudos: Vec<Pseudo>,
}

/// `::before` and `::after`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Before,
    After,
    /// Any other part: nothing this browser draws separately.
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Selector {
    /// The element selected.
    pub subject: Compound,
    /// What has to hold of the elements around it, nearest first.
    pub around: Vec<(Combinator, Compound)>,
    pub part: Option<Part>,
    /// Ids, then classes (attributes, pseudo-classes), then names, each
    /// in ten bits.
    pub specificity: u32,
}

fn ident(t: &Token) -> Option<String> {
    match t {
        Token::Ident(s) => Some(s.clone()),
        _ => None,
    }
}

/// `an+b` from the tokens inside `:nth-child()`.
fn an_plus_b(tokens: &[Token]) -> Option<(i32, i32)> {
    let mut text = String::new();
    for t in trim(tokens) {
        match t {
            Token::Ident(s) => text.push_str(&s.to_ascii_lowercase()),
            Token::Number(v) => {
                if *v >= 0.0 && !text.is_empty() && !text.ends_with(['+', '-']) {
                    text.push('+');
                }
                text.push_str(&alloc::format!("{}", *v as i32));
            }
            Token::Dimension(v, u) => {
                text.push_str(&alloc::format!("{}", *v as i32));
                text.push_str(u);
            }
            Token::Delim(c @ ('+' | '-')) => text.push(*c),
            Token::Space => {}
            _ => return None,
        }
    }
    match text.as_str() {
        "even" => return Some((2, 0)),
        "odd" => return Some((2, 1)),
        _ => {}
    }
    match text.split_once('n') {
        None => text.parse().ok().map(|b| (0, b)),
        Some((a, b)) => {
            let a = match a {
                "" | "+" => 1,
                "-" => -1,
                a => a.parse().ok()?,
            };
            let b = if b.is_empty() { 0 } else { b.parse().ok()? };
            Some((a, b))
        }
    }
}

fn pseudo_class(name: &str, args: Option<&[Token]>) -> Option<Pseudo> {
    Some(match (name, args) {
        ("link" | "any-link", None) => Pseudo::Link,
        ("hover", None) => Pseudo::Hover,
        ("focus" | "focus-visible" | "focus-within", None) => Pseudo::Focus,
        ("root", None) => Pseudo::Root,
        ("empty", None) => Pseudo::Empty,
        ("checked", None) => Pseudo::Checked,
        ("disabled", None) => Pseudo::Disabled,
        ("enabled", None) => Pseudo::Enabled,
        ("first-child", None) => Pseudo::Nth(0, 1, false, false),
        ("last-child", None) => Pseudo::Nth(0, 1, false, true),
        ("first-of-type", None) => Pseudo::Nth(0, 1, true, false),
        ("last-of-type", None) => Pseudo::Nth(0, 1, true, true),
        ("only-child", None) => Pseudo::OnlyChild(false),
        ("only-of-type", None) => Pseudo::OnlyChild(true),
        ("nth-child", Some(a)) => {
            let (x, y) = an_plus_b(a)?;
            Pseudo::Nth(x, y, false, false)
        }
        ("nth-last-child", Some(a)) => {
            let (x, y) = an_plus_b(a)?;
            Pseudo::Nth(x, y, false, true)
        }
        ("nth-of-type", Some(a)) => {
            let (x, y) = an_plus_b(a)?;
            Pseudo::Nth(x, y, true, false)
        }
        ("nth-last-of-type", Some(a)) => {
            let (x, y) = an_plus_b(a)?;
            Pseudo::Nth(x, y, true, true)
        }
        ("not", Some(a)) => Pseudo::Not(parse_list(a)?),
        ("is" | "where" | "matches" | "-webkit-any" | "-moz-any", Some(a)) => {
            // Forgiving: what cannot be read is left out.
            Pseudo::Is(split_commas(a).into_iter().filter_map(parse).collect())
        }
        (
            "visited" | "active" | "target" | "target-within" | "indeterminate" | "default"
            | "required" | "optional" | "valid" | "invalid" | "read-only" | "read-write"
            | "placeholder-shown" | "in-range" | "out-of-range" | "fullscreen" | "modal"
            | "autofill" | "defined" | "open" | "popover-open" | "user-invalid" | "user-valid",
            None,
        ) => Pseudo::Never,
        ("has" | "lang" | "dir" | "host" | "host-context" | "state", Some(_)) => Pseudo::Never,
        _ => return None,
    })
}

fn attr_selector(tokens: &[Token]) -> Option<Attr> {
    let t = trim(tokens);
    let mut i = 0;
    let mut name = ident(t.first()?)?.to_ascii_lowercase();
    i += 1;
    // A namespace prefix (`*|` or `x|`) is read past.
    if let (Some(Token::Delim('|')), Some(Token::Ident(n))) = (t.get(i), t.get(i + 1)) {
        name = n.to_ascii_lowercase();
        i += 2;
    }
    while matches!(t.get(i), Some(Token::Space)) {
        i += 1;
    }
    if i >= t.len() {
        return Some(Attr {
            name,
            op: AttrOp::Exists,
            value: String::new(),
            any_case: false,
        });
    }
    let op = match (t.get(i)?, t.get(i + 1)) {
        (Token::Delim('='), _) => {
            i += 1;
            AttrOp::Equals
        }
        (Token::Delim(c), Some(Token::Delim('='))) => {
            i += 2;
            match c {
                '~' => AttrOp::Word,
                '|' => AttrOp::Dash,
                '^' => AttrOp::Prefix,
                '$' => AttrOp::Suffix,
                '*' => AttrOp::Contains,
                _ => return None,
            }
        }
        _ => return None,
    };
    while matches!(t.get(i), Some(Token::Space)) {
        i += 1;
    }
    let value = match t.get(i)? {
        Token::Ident(s) | Token::Str(s) => s.clone(),
        Token::Number(v) => alloc::format!("{v}"),
        Token::Dimension(v, u) => alloc::format!("{v}{u}"),
        _ => return None,
    };
    i += 1;
    while matches!(t.get(i), Some(Token::Space)) {
        i += 1;
    }
    let any_case = match t.get(i) {
        None => false,
        Some(Token::Ident(f)) if f.eq_ignore_ascii_case("i") => true,
        Some(Token::Ident(f)) if f.eq_ignore_ascii_case("s") => false,
        _ => return None,
    };
    Some(Attr {
        name,
        op,
        value,
        any_case,
    })
}

/// One selector (no commas). `None`: not one this browser can read, so
/// its rule does not apply.
pub fn parse(tokens: &[Token]) -> Option<Selector> {
    let t = trim(tokens);
    if t.is_empty() {
        return None;
    }
    // Compounds in the order written, each with the combinator before
    // it.
    let mut chain: Vec<(Combinator, Compound)> = Vec::new();
    let mut part = None;
    let mut cur = Compound::default();
    let mut any = false;
    let mut comb = Combinator::Descendant;
    let mut pending: Option<Combinator> = None;
    let mut spec = [0u32; 3];
    let mut i = 0;
    while i < t.len() {
        let tok = &t[i];
        let combinator = match tok {
            Token::Space => Some(Combinator::Descendant),
            Token::Delim('>') => Some(Combinator::Child),
            Token::Delim('+') => Some(Combinator::Next),
            Token::Delim('~') => Some(Combinator::Later),
            _ => None,
        };
        if let Some(c) = combinator {
            if part.is_some() {
                return None;
            }
            if any {
                chain.push((comb, core::mem::take(&mut cur)));
                any = false;
                pending = Some(c);
            } else if c != Combinator::Descendant {
                // `a > b`: the space before `>` already ended `a`.
                if chain.is_empty() {
                    return None;
                }
                pending = Some(c);
            }
            i += 1;
            continue;
        }
        if !any {
            comb = pending.take().unwrap_or(Combinator::Descendant);
        }
        if part.is_some() {
            // Nothing follows a part but pseudo-classes on it, which
            // nothing here honours.
            return None;
        }
        match tok {
            Token::Ident(name) if !any => {
                cur.tag = Some(name.to_ascii_lowercase());
                spec[2] += 1;
            }
            Token::Delim('*') if !any => {}
            Token::Hash(id) => {
                if cur.id.as_ref().is_some_and(|x| x != id) {
                    cur.pseudos.push(Pseudo::Never);
                }
                cur.id = Some(id.clone());
                spec[0] += 1;
            }
            Token::Delim('.') => {
                i += 1;
                cur.classes.push(ident(t.get(i)?)?);
                spec[1] += 1;
            }
            Token::Open('[') => {
                let end = skip_block(t, i);
                cur.attrs.push(attr_selector(&t[i + 1..end - 1])?);
                spec[1] += 1;
                i = end;
                any = true;
                continue;
            }
            Token::Colon => {
                i += 1;
                let double = matches!(t.get(i), Some(Token::Colon));
                if double {
                    i += 1;
                }
                match t.get(i)? {
                    Token::Ident(name) => {
                        let name = name.to_ascii_lowercase();
                        let legacy_part = matches!(
                            name.as_str(),
                            "before" | "after" | "first-line" | "first-letter"
                        );
                        if double || legacy_part {
                            part = Some(match name.as_str() {
                                "before" => Part::Before,
                                "after" => Part::After,
                                _ => Part::Other,
                            });
                            spec[2] += 1;
                        } else {
                            cur.pseudos.push(pseudo_class(&name, None)?);
                            spec[1] += 1;
                        }
                    }
                    Token::Function(name) => {
                        let end = skip_block(t, i);
                        let args = &t[i + 1..end.saturating_sub(1).max(i + 1)];
                        if double {
                            part = Some(Part::Other);
                            spec[2] += 1;
                        } else {
                            let p = pseudo_class(name, Some(args))?;
                            match &p {
                                Pseudo::Not(list) | Pseudo::Is(list) => {
                                    // As specific as its most specific.
                                    if name != "where" {
                                        let m =
                                            list.iter().map(|s| s.specificity).max().unwrap_or(0);
                                        spec[0] += m >> 20;
                                        spec[1] += (m >> 10) & 1023;
                                        spec[2] += m & 1023;
                                    }
                                }
                                _ => spec[1] += 1,
                            }
                            cur.pseudos.push(p);
                        }
                        i = end;
                        any = true;
                        continue;
                    }
                    _ => return None,
                }
            }
            // `&` (nesting) and anything else: not read.
            _ => return None,
        }
        any = true;
        i += 1;
    }
    if !any {
        return None;
    }
    chain.push((comb, cur));
    // Turn it round: the subject, then what is around it with the
    // combinator that leads there.
    let mut around = Vec::new();
    let (mut link, subject) = chain.pop()?;
    while let Some((c, compound)) = chain.pop() {
        around.push((link, compound));
        link = c;
    }
    Some(Selector {
        subject,
        around,
        part,
        specificity: (spec[0].min(1023) << 20) | (spec[1].min(1023) << 10) | spec[2].min(1023),
    })
}

/// A list of selectors; `None` if any of them cannot be read (the rule
/// is then dropped, as the standard says).
pub fn parse_list(tokens: &[Token]) -> Option<Vec<Selector>> {
    split_commas(tokens).into_iter().map(parse).collect()
}

/// What matching needs to know beyond the tree.
pub struct Scene<'a> {
    pub dom: &'a Dom,
    /// The element the pointer is over, and those around it.
    pub hover: Option<NodeId>,
    pub focus: Option<NodeId>,
    /// Whether a control is ticked now.
    pub checked: &'a dyn Fn(NodeId) -> bool,
}

fn element_children(dom: &Dom, parent: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    dom.children(parent)
        .iter()
        .copied()
        .filter(move |&c| dom.element(c).is_some())
}

fn prev_element(dom: &Dom, node: NodeId) -> Option<NodeId> {
    let parent = dom.parent(node)?;
    let mut prev = None;
    for c in element_children(dom, parent) {
        if c == node {
            return prev;
        }
        prev = Some(c);
    }
    None
}

fn eq(a: &str, b: &str, any_case: bool) -> bool {
    if any_case {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

impl Compound {
    pub fn matches(&self, s: &Scene<'_>, node: NodeId) -> bool {
        let Some(e) = s.dom.element(node) else {
            return false;
        };
        if self.tag.as_ref().is_some_and(|t| *t != e.name) {
            return false;
        }
        if self
            .id
            .as_ref()
            .is_some_and(|id| e.id() != Some(id.as_str()))
        {
            return false;
        }
        if !self.classes.iter().all(|c| e.classes().any(|x| x == c)) {
            return false;
        }
        for a in &self.attrs {
            let Some(v) = e.attr(&a.name) else {
                return false;
            };
            // Values of a few attributes compare without case in HTML.
            let ci = a.any_case
                || matches!(
                    a.name.as_str(),
                    "type" | "method" | "align" | "dir" | "lang" | "rel" | "media"
                );
            let ok = match a.op {
                AttrOp::Exists => true,
                AttrOp::Equals => eq(v, &a.value, ci),
                AttrOp::Word => {
                    !a.value.is_empty() && v.split_ascii_whitespace().any(|w| eq(w, &a.value, ci))
                }
                AttrOp::Dash => {
                    eq(v, &a.value, ci)
                        || (v.len() > a.value.len()
                            && v.is_char_boundary(a.value.len())
                            && eq(&v[..a.value.len()], &a.value, ci)
                            && v.as_bytes()[a.value.len()] == b'-')
                }
                AttrOp::Prefix => {
                    !a.value.is_empty()
                        && v.len() >= a.value.len()
                        && v.is_char_boundary(a.value.len())
                        && eq(&v[..a.value.len()], &a.value, ci)
                }
                AttrOp::Suffix => {
                    !a.value.is_empty()
                        && v.len() >= a.value.len()
                        && v.is_char_boundary(v.len() - a.value.len())
                        && eq(&v[v.len() - a.value.len()..], &a.value, ci)
                }
                AttrOp::Contains => {
                    !a.value.is_empty()
                        && if ci {
                            v.to_ascii_lowercase()
                                .contains(&a.value.to_ascii_lowercase())
                        } else {
                            v.contains(a.value.as_str())
                        }
                }
            };
            if !ok {
                return false;
            }
        }
        self.pseudos.iter().all(|p| pseudo_matches(p, s, node))
    }
}

fn pseudo_matches(p: &Pseudo, s: &Scene<'_>, node: NodeId) -> bool {
    let dom = s.dom;
    let Some(e) = dom.element(node) else {
        return false;
    };
    match p {
        Pseudo::Link => matches!(e.name.as_str(), "a" | "area") && e.has("href"),
        Pseudo::Hover => {
            let mut at = s.hover;
            while let Some(n) = at {
                if n == node {
                    return true;
                }
                at = dom.parent(n);
            }
            false
        }
        Pseudo::Focus => s.focus == Some(node),
        Pseudo::Root => dom.parent(node).is_some_and(|p| dom.element(p).is_none()),
        Pseudo::Empty => dom
            .children(node)
            .iter()
            .all(|&c| dom.text(c).is_some_and(str::is_empty)),
        Pseudo::Checked => {
            (matches!(e.name.as_str(), "input") && (s.checked)(node))
                || (e.name == "option" && e.has("selected"))
        }
        Pseudo::Disabled => e.has("disabled"),
        Pseudo::Enabled => {
            matches!(
                e.name.as_str(),
                "input" | "button" | "select" | "textarea" | "option" | "fieldset"
            ) && !e.has("disabled")
        }
        Pseudo::Nth(a, b, of_type, from_end) => {
            let Some(parent) = dom.parent(node) else {
                return false;
            };
            let same = |c: &NodeId| !*of_type || dom.name(*c) == e.name;
            let list: Vec<NodeId> = element_children(dom, parent).filter(same).collect();
            let Some(pos) = list.iter().position(|&c| c == node) else {
                return false;
            };
            let index = if *from_end { list.len() - pos } else { pos + 1 } as i32;
            // index = a*n + b for some n >= 0.
            if *a == 0 {
                index == *b
            } else {
                let d = index - *b;
                d % *a == 0 && d / *a >= 0
            }
        }
        Pseudo::OnlyChild(of_type) => {
            let Some(parent) = dom.parent(node) else {
                return false;
            };
            element_children(dom, parent)
                .filter(|c| !*of_type || dom.name(*c) == e.name)
                .count()
                == 1
        }
        Pseudo::Not(list) => !list.iter().any(|sel| sel.matches(s, node)),
        Pseudo::Is(list) => list.iter().any(|sel| sel.matches(s, node)),
        Pseudo::Never => false,
    }
}

/// How matching what is around the subject went.
#[derive(PartialEq)]
enum Around {
    Yes,
    /// Not from here; another element in this place may do.
    No,
    /// An ancestor that is needed is not there at all: starting
    /// higher up or further left cannot help either. (Without this a
    /// selector like `a b c` takes time cubed in the depth of the
    /// page.)
    Never,
}

impl Selector {
    /// Whether `node` is selected (the part, if any, is not looked at).
    pub fn matches(&self, s: &Scene<'_>, node: NodeId) -> bool {
        self.subject.matches(s, node) && self.around_matches(s, node, 0) == Around::Yes
    }

    fn around_matches(&self, s: &Scene<'_>, node: NodeId, at: usize) -> Around {
        let Some((comb, compound)) = self.around.get(at) else {
            return Around::Yes;
        };
        let dom = s.dom;
        let one = |p: Option<NodeId>| match p {
            Some(p) if compound.matches(s, p) => self.around_matches(s, p, at + 1),
            _ => Around::No,
        };
        match comb {
            Combinator::Child => one(dom.parent_element(node)),
            Combinator::Next => one(prev_element(dom, node)),
            Combinator::Descendant => {
                let mut up = dom.parent_element(node);
                while let Some(p) = up {
                    match one(Some(p)) {
                        Around::No => {}
                        other => return other,
                    }
                    up = dom.parent_element(p);
                }
                Around::Never
            }
            Combinator::Later => {
                let mut before = prev_element(dom, node);
                while let Some(p) = before {
                    match one(Some(p)) {
                        Around::No => {}
                        other => return other,
                    }
                    before = prev_element(dom, p);
                }
                Around::No
            }
        }
    }
}
