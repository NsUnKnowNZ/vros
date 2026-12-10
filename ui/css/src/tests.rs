use crate::cascade::{Env, Styles, cascade};
use crate::select::{self, Scene};
use crate::sheet::{Media, MediaList};
use crate::style::*;
use crate::token::{Token, tokens};
use crate::value::{self, Color, Len, Paint, Units};
use alloc::string::String;
use alloc::vec::Vec;
use vros_html::dom::{Dom, NodeId};

const U: Units = Units {
    em: 20.0,
    rem: 16.0,
    vw: 1000.0,
    vh: 500.0,
};

#[test]
fn the_tables_are_sorted() {
    assert!(KNOWN.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        value::named("RebeccaPurple"),
        Some(Color::rgb(0x66, 0x33, 0x99))
    );
    assert_eq!(
        value::named("yellowgreen"),
        Some(Color::rgb(0x9A, 0xCD, 0x32))
    );
    assert_eq!(
        value::named("aliceblue"),
        Some(Color::rgb(0xF0, 0xF8, 0xFF))
    );
    assert_eq!(value::named("nosuch"), None);
}

#[test]
fn text_becomes_tokens() {
    use Token::*;
    assert_eq!(
        tokens("a.b#c{ margin:-1.5em 50% 0 /*x*/ ; }"),
        alloc::vec![
            Ident("a".into()),
            Delim('.'),
            Ident("b".into()),
            Hash("c".into()),
            Open('{'),
            Space,
            Ident("margin".into()),
            Colon,
            Dimension(-1.5, "em".into()),
            Space,
            Percentage(50.0),
            Space,
            Number(0.0),
            Space,
            Space,
            Semicolon,
            Space,
            Close('}')
        ]
    );
    assert_eq!(
        tokens(r#"url( a/b.png ) url("c d") 'it\'s' "\41 b" @media --x -y 1e2 +.5"#),
        alloc::vec![
            Url("a/b.png".into()),
            Space,
            Function("url".into()),
            Str("c d".into()),
            Close(')'),
            Space,
            Str("it's".into()),
            Space,
            Str("Ab".into()),
            Space,
            At("media".into()),
            Space,
            Ident("--x".into()),
            Space,
            Ident("-y".into()),
            Space,
            Number(100.0),
            Space,
            Number(0.5)
        ]
    );
    // Broken input ends quietly.
    assert_eq!(tokens("\"open\nx"), alloc::vec![Space, Ident("x".into())]);
    assert_eq!(tokens("/* never closed"), alloc::vec![]);
    assert_eq!(
        tokens("<!-- a -->"),
        alloc::vec![Space, Ident("a".into()), Space]
    );
}

fn col(text: &str) -> Option<Paint> {
    value::color(&tokens(text), Color::rgb(1, 2, 3))
}

#[test]
fn colours() {
    let c = |r, g, b, a| Some(Paint::Color(Color::rgba(r, g, b, a)));
    assert_eq!(col("#f80"), c(255, 136, 0, 255));
    assert_eq!(col("#ff880080"), c(255, 136, 0, 128));
    assert_eq!(col("RED"), c(255, 0, 0, 255));
    assert_eq!(col("rgb(10, 20, 30)"), c(10, 20, 30, 255));
    assert_eq!(col("rgba(10,20,30,.5)"), c(10, 20, 30, 128));
    assert_eq!(col("rgb(100% 0% 50% / 25%)"), c(255, 0, 128, 64));
    assert_eq!(col("hsl(120, 100%, 25%)"), c(0, 128, 0, 255));
    assert_eq!(col("hsl(0deg 0% 50% / .5)"), c(128, 128, 128, 128));
    assert_eq!(col("transparent"), c(0, 0, 0, 0));
    assert_eq!(col("currentColor"), Some(Paint::Current));
    assert_eq!(col("-vros-link"), c(1, 2, 3, 255));
    assert_eq!(col("#12"), None);
    assert_eq!(col("12px"), None);
    assert_eq!(value::legacy_color("ff8800"), Some(Color::rgb(255, 136, 0)));
}

fn len(text: &str) -> Option<Len> {
    value::length(&tokens(text), &U)
}

#[test]
fn lengths_and_sums() {
    assert_eq!(len("12px"), Some(Len::px(12.0)));
    assert_eq!(len("1.5em"), Some(Len::px(30.0)));
    assert_eq!(len("2rem"), Some(Len::px(32.0)));
    assert_eq!(len("10vw"), Some(Len::px(100.0)));
    assert_eq!(len("12pt"), Some(Len::px(16.0)));
    assert_eq!(len("0"), Some(Len::ZERO));
    assert_eq!(len("5"), None);
    assert_eq!(len("50%"), Some(Len::pct(50.0)));
    let l = len("calc(100% - 2em * 2 + 10px)").unwrap();
    assert_eq!((l.px, l.pct), (-70.0, 100.0));
    assert_eq!(l.resolve(500.0), 430.0);
    assert_eq!(len("calc((1em + 4px) / 2)"), Some(Len::px(12.0)));
    assert_eq!(len("calc(1px + 2)"), None);
    assert_eq!(len("min(100%, 600px)").unwrap().resolve(1000.0), 600.0);
    assert_eq!(len("min(100%, 600px)").unwrap().resolve(400.0), 400.0);
    assert_eq!(len("max(50%, 300px)").unwrap().resolve(400.0), 300.0);
    assert_eq!(len("clamp(1rem, 2.5vw, 2rem)"), Some(Len::px(25.0)));
    assert_eq!(
        len("clamp(10px, 50%, 100px)").unwrap().resolve(1000.0),
        100.0
    );
    assert_eq!(value::number(&tokens("calc(3 / 2)"), &U), Some(1.5));
}

/// A page and the node with `id`.
fn page(html: &str) -> vros_html::Document {
    vros_html::parse(html)
}

fn id(doc: &vros_html::Document, id: &str) -> NodeId {
    doc.dom.by_id(id).unwrap()
}

fn selects(doc: &vros_html::Document, selector: &str) -> Vec<String> {
    let dom: &Dom = &doc.dom;
    let scene = Scene {
        dom,
        hover: None,
        focus: None,
        checked: &|n| dom.element(n).is_some_and(|e| e.has("checked")),
    };
    let sel =
        select::parse(&tokens(selector)).unwrap_or_else(|| panic!("{selector} does not parse"));
    (0..dom.nodes.len())
        .filter(|&n| dom.parent(n).is_some() && sel.matches(&scene, n))
        .map(|n| dom.element(n).and_then(|e| e.id()).unwrap_or("?").into())
        .collect()
}

#[test]
fn selectors_pick_elements() {
    let doc = page(
        r#"<div id=a class="x y"><p id=b>one<span id=c lang="en-GB">s</span></p>
        <p id=d class=x data-k="hello world">two</p><ul id=u><li id=l1>1<li id=l2 class=x>2<li id=l3>3<li id=l4>4</ul>
        <a id=k href="https://e.org/x.pdf">k</a><input id=i type=CHECKBOX checked><input id=j disabled></div><p id=e></p>"#,
    );
    let s = |q: &str| selects(&doc, q).join(" ");
    assert_eq!(s("p"), "b d e");
    assert_eq!(s(".x"), "a d l2");
    assert_eq!(s("div.x.y"), "a");
    assert_eq!(s("#d"), "d");
    assert_eq!(s("div p"), "b d");
    assert_eq!(s("div > span"), "");
    assert_eq!(s("div > p > span"), "c");
    assert_eq!(s("p + p"), "d");
    assert_eq!(s("p ~ ul"), "u");
    assert_eq!(s("p~a"), "k");
    assert_eq!(s("[data-k]"), "d");
    assert_eq!(s("[data-k~=world]"), "d");
    assert_eq!(s("[lang|=en]"), "c");
    assert_eq!(s("a[href^='https:'][href$=\".pdf\"][href*=e\\.org]"), "k");
    assert_eq!(s("[type=checkbox]"), "i");
    assert_eq!(s("[class='X Y' i]"), "a");
    assert_eq!(s("li:first-child"), "l1");
    assert_eq!(s("li:last-child"), "l4");
    assert_eq!(s("li:nth-child(2n+1)"), "l1 l3");
    assert_eq!(s("li:nth-child(even)"), "l2 l4");
    assert_eq!(s("li:nth-child(-n + 2)"), "l1 l2");
    assert_eq!(s("li:nth-last-child(1)"), "l4");
    assert_eq!(s("p:nth-of-type(2)"), "d");
    assert_eq!(s("li:not(.x):not(:first-child)"), "l3 l4");
    assert_eq!(s(":is(p, li).x"), "d l2");
    assert_eq!(s("p:empty"), "e");
    assert_eq!(s("a:link"), "k");
    assert_eq!(s(":checked"), "i");
    assert_eq!(s("input:disabled"), "j");
    assert_eq!(s("input:enabled"), "i");
    assert_eq!(s("a:visited"), "");
    assert_eq!(s("ul > *"), "l1 l2 l3 l4");
    assert_eq!(selects(&doc, ":root").len(), 1);
    // Not read: the whole rule falls.
    for bad in [
        "p >",
        "> p",
        "p:nosuch",
        "p::before:hover",
        "a b !",
        "p:has(a)x!",
    ] {
        assert!(select::parse(&tokens(bad)).is_none(), "{bad}");
    }
    let spec = |q: &str| select::parse(&tokens(q)).unwrap().specificity;
    assert_eq!(spec("#a .b c"), (1 << 20) | (1 << 10) | 1);
    assert_eq!(spec("a:hover::before"), (1 << 10) | 2);
    assert_eq!(spec(":is(#a, b) c"), (1 << 20) | 1);
    assert_eq!(spec(":where(#a) c"), 1);
    assert_eq!(spec("*"), 0);
}

#[test]
fn media_queries() {
    let m = Media {
        width: 800.0,
        height: 600.0,
        dark: true,
    };
    let holds = |q: &str| MediaList::from_text(q).holds(&m);
    assert!(holds(""));
    assert!(holds("screen"));
    assert!(holds("all and (min-width: 600px)"));
    assert!(!holds("print"));
    assert!(holds("print, screen"));
    assert!(holds("(max-width: 50em)"));
    assert!(!holds("(max-width: 49em)"));
    assert!(holds("(min-width: 600px) and (max-width: 900px)"));
    assert!(holds("(width >= 600px)"));
    assert!(!holds("(width < 600px)"));
    assert!(holds("(400px <= width)"));
    assert!(holds("(prefers-color-scheme: dark)"));
    assert!(!holds("(prefers-color-scheme: light)"));
    assert!(holds("not print"));
    assert!(!holds("not screen and (min-width: 1px)"));
    assert!(holds("(orientation: landscape)"));
    assert!(!holds("(nonsense: 1)"));
    assert!(!holds("screen and"));
}

#[test]
fn a_sheet_is_rules_under_conditions() {
    let sheet = crate::parse(
        r#"@charset "utf-8"; @import url("a.css") screen; @import 'b.css';
        p, h1 { color: red; margin: 0 !important; bogus }
        @media (max-width: 100px) { p { color: blue } @media print { b { top: 0 } } }
        @supports (display: grid) and (not (nosuch: 1)) { i { left: 0 } }
        @supports (nosuch: 1) { u { left: 0 } }
        @font-face { font-family: x; src: url(x.woff) }
        @keyframes k { from { top: 0 } to { top: 1px } }
        p:nosuch, b { color: green }
        @layer base { em { color: red } }
        a { color: red; b { color: blue } ; --v: { x } }
        s { }"#,
    );
    let first: Vec<&str> = sheet
        .rules
        .iter()
        .map(|r| r.selectors[0].subject.tag.as_deref().unwrap_or("*"))
        .collect();
    assert_eq!(first, ["p", "p", "b", "i", "em", "a"]);
    assert_eq!(sheet.rules[0].selectors.len(), 2);
    assert_eq!(sheet.rules[0].decls.len(), 2);
    assert!(sheet.rules[0].decls[1].important);
    assert_eq!(sheet.rules[1].conditions.len(), 1);
    assert_eq!(sheet.rules[2].conditions.len(), 2);
    assert_eq!(sheet.rules[5].decls.len(), 2);
    assert_eq!(sheet.imports.len(), 2);
    assert_eq!(sheet.imports[0].0, "a.css");
    assert_eq!(sheet.imports[1].0, "b.css");
}

fn styled(html: &str, width: f32, dark: bool) -> (vros_html::Document, Styles) {
    let doc = page(html);
    let sheets: Vec<crate::sheet::Sheet> = doc
        .sheets
        .iter()
        .filter_map(|s| match s {
            vros_html::Sheet::Text(t, _) => Some(crate::parse(t)),
            vros_html::Sheet::Link(..) => None,
        })
        .collect();
    let refs: Vec<&crate::sheet::Sheet> = sheets.iter().collect();
    let env = Env {
        media: Media {
            width,
            height: 600.0,
            dark,
        },
        text: Color::BLACK,
        link: Color::rgb(0, 0, 238),
    };
    let dom = &doc.dom;
    let scene = Scene {
        dom,
        hover: None,
        focus: None,
        checked: &|_| false,
    };
    let styles = cascade(dom, &crate::default_sheet(), &refs, &env, &scene);
    (doc, styles)
}

#[test]
fn the_default_sheet() {
    let (doc, st) = styled(
        "<h1 id=h>T</h1><p id=p>x <b id=b>b</b> <a id=a href=x>l</a> <code id=c>c</code></p>
        <ul id=u><li id=l>i</ul><table id=t><tr id=r><td id=d>c<th id=th>h</table><pre id=pre>p</pre>
        <script id=s>x</script><div hidden id=hid><i id=in>n</i></div>",
        800.0,
        false,
    );
    let s = |name: &str| st.get(id(&doc, name)).unwrap().clone();
    assert_eq!(s("h").display, Display::Block);
    assert_eq!(s("h").font_size, 32.0);
    assert_eq!(s("h").font_weight, 700);
    assert_eq!(s("h").margin[TOP], Some(Len::px(32.0 * 0.67)));
    assert_eq!(s("p").margin[TOP], Some(Len::px(16.0)));
    assert_eq!(s("b").display, Display::Inline);
    assert_eq!(s("b").font_weight, 700);
    assert_eq!(s("a").color, Color::rgb(0, 0, 238));
    assert!(s("a").underline);
    assert!(s("c").mono);
    assert_eq!(s("c").font_size, 13.0);
    assert_eq!(s("u").padding[LEFT], Len::px(40.0));
    assert_eq!(s("l").display, Display::ListItem);
    assert_eq!(s("l").list_style, ListStyle::Disc);
    assert_eq!(s("t").display, Display::Table);
    assert_eq!(s("r").display, Display::TableRow);
    assert_eq!(s("d").display, Display::TableCell);
    assert_eq!(s("th").font_weight, 700);
    assert_eq!(s("th").text_align, Align::Center);
    assert_eq!(s("pre").white_space, WhiteSpace::Pre);
    assert_eq!(s("s").display, Display::None);
    assert_eq!(s("hid").display, Display::None);
    // Nothing is computed under what is not shown.
    assert!(st.get(id(&doc, "in")).is_none());
    let body = doc.dom.find(0, "body").unwrap();
    assert_eq!(st.get(body).unwrap().margin, [Some(Len::px(8.0)); 4]);
}

#[test]
fn the_cascade() {
    let (doc, st) = styled(
        r#"<style>
        :root { --main: #102030; --gap: 4px; --twice: calc(var(--gap) * 2) }
        p { color: red; margin: 1em 2em; font-size: 20px }
        .k { color: green }
        #a { color: var(--main); padding: var(--twice) var(--none, 3px) }
        p.k { color: blue !important; width: 50%; border: 2px solid; max-width: min(100%, 300px) }
        #a { color: yellow; border-left: none; background: linear-gradient(to right, #111, #222) }
        #b { color: var(--undefined); font: italic bold 12px/2 "Fira Mono", monospace; display: none }
        div > p { text-decoration: underline; line-height: 1.5 }
        @media (max-width: 700px) { #c { display: none } }
        @media (min-width: 700px) { #c { font-weight: 900; color: inherit; margin: auto } }
        span { color: currentcolor; border-color: currentcolor; font-size: 150%; font-weight: bolder }
        #a::before { content: "> "; color: red }
        #c::after { content: "" }
        </style>
        <div style="color: #010203"><p id=a class=k style="margin-left: 5px; width: 10px">x<span id=s>y</span></p>
        <p id=b style="display: block">z</p><p id=c>w</p></div>"#,
        800.0,
        false,
    );
    let s = |name: &str| st.get(id(&doc, name)).unwrap().clone();
    let a = s("a");
    // Important beats the id; the later id rule sets the rest.
    assert_eq!(a.color, Color::rgb(0, 0, 255));
    assert_eq!(a.font_size, 20.0);
    assert_eq!(
        a.margin,
        [
            Some(Len::px(20.0)),
            Some(Len::px(40.0)),
            Some(Len::px(20.0)),
            Some(Len::px(5.0))
        ]
    );
    assert_eq!(
        a.padding,
        [Len::px(8.0), Len::px(3.0), Len::px(8.0), Len::px(3.0)]
    );
    assert_eq!(a.width, Some(Len::px(10.0)));
    assert_eq!(a.max_width.unwrap().resolve(1000.0), 300.0);
    assert_eq!(a.border[TOP].px(), 2.0);
    assert_eq!(a.border[LEFT].px(), 0.0);
    assert_eq!(a.border_color(TOP), Color::rgb(0, 0, 255));
    assert_eq!(a.background, Color::rgb(0x11, 0x11, 0x11));
    assert!(a.underline);
    assert_eq!(a.line_height, LineHeight::Number(1.5));
    // Inherited: colour, size, line height; not margins.
    let sp = s("s");
    assert_eq!(sp.color, Color::rgb(0, 0, 255));
    assert_eq!(sp.font_size, 30.0);
    assert_eq!(sp.font_weight, 700);
    assert_eq!(sp.line_height, LineHeight::Number(1.5));
    assert_eq!(sp.margin, [Some(Len::ZERO); 4]);
    assert_eq!(sp.display, Display::Inline);
    // A missing variable: the declaration counts for nothing.
    let b = s("b");
    assert_eq!(b.color, Color::rgb(255, 0, 0));
    assert!(b.italic && b.mono);
    assert_eq!((b.font_weight, b.font_size), (700, 12.0));
    assert_eq!(b.line_height, LineHeight::Number(2.0));
    assert_eq!(b.display, Display::Block);
    let c = s("c");
    assert_eq!(c.font_weight, 900);
    assert_eq!(c.color, Color::rgb(1, 2, 3));
    assert_eq!(c.margin, [None; 4]);
    assert_eq!(
        st.before.get(&id(&doc, "a")).unwrap().content.as_deref(),
        Some("> ")
    );
    assert_eq!(
        st.before.get(&id(&doc, "a")).unwrap().color,
        Color::rgb(255, 0, 0)
    );
    assert!(st.after.is_empty());
    // A narrower window: the other media rule.
    let (doc, st) = styled(
        "<style>@media (max-width: 700px) { #c { display: none } }</style><p id=c>",
        600.0,
        false,
    );
    assert_eq!(st.get(id(&doc, "c")).unwrap().display, Display::None);
}

#[test]
fn old_attributes_count_as_styles() {
    let (doc, st) = styled(
        r##"<style>#t2 { width: 10px }</style><body bgcolor="#102030" text=white>
        <table id=t width="50%" border=3 cellpadding=7 cellspacing=0 bgcolor=silver align=center>
        <tr><td id=d width=120 align=right valign=top nowrap>x</table>
        <table id=t2 width=300></table><font id=f color=red size="+2" face="Courier New">f</font>
        <p id=p align=center>c</p><ol id=o type=a></ol>"##,
        800.0,
        false,
    );
    let s = |name: &str| st.get(id(&doc, name)).unwrap().clone();
    let body = st.get(doc.dom.find(0, "body").unwrap()).unwrap().clone();
    assert_eq!(body.background, Color::rgb(0x10, 0x20, 0x30));
    assert_eq!(body.color, Color::WHITE);
    let t = s("t");
    assert_eq!(t.width, Some(Len::pct(50.0)));
    assert_eq!(t.border[TOP].px(), 3.0);
    assert_eq!(t.border_spacing, 0.0);
    assert_eq!(t.background, Color::rgb(0xC0, 0xC0, 0xC0));
    assert_eq!((t.margin[LEFT], t.margin[RIGHT]), (None, None));
    let d = s("d");
    assert_eq!(d.width, Some(Len::px(120.0)));
    assert_eq!(d.padding, [Len::px(7.0); 4]);
    assert_eq!(d.border[LEFT].px(), 1.0);
    assert_eq!(d.text_align, Align::Right);
    assert_eq!(d.vertical_align, VAlign::Top);
    assert_eq!(d.white_space, WhiteSpace::Nowrap);
    // A rule of the page beats the attribute.
    assert_eq!(s("t2").width, Some(Len::px(10.0)));
    let f = s("f");
    assert_eq!(
        (f.color, f.font_size, f.mono),
        (Color::rgb(255, 0, 0), 24.0, true)
    );
    assert_eq!(s("p").text_align, Align::Center);
    assert_eq!(s("o").list_style, ListStyle::LowerAlpha);
}

#[test]
fn a_selector_tries_higher_ancestors_and_gives_up_in_time() {
    let doc = page(
        "<section><div><p><div><b id=x>x</b></div></p></div></section>\
         <ul><li><ol><li><ul><li id=y>y</ul></ol></ul>",
    );
    let s = |q: &str| selects(&doc, q).join(" ");
    // The nearest `div` is not a child of the section; the next is.
    assert_eq!(s("section > div b"), "x");
    assert_eq!(s("div > div b"), "x");
    assert_eq!(s("body > section > div b"), "x");
    // The paragraph ended where the inner `div` began.
    assert_eq!(s("p > div b"), "");
    assert_eq!(s("div > section b"), "");
    assert_eq!(s("ul ol ul li"), "y");
    assert_eq!(s("ol ol li"), "");
    assert_eq!(s("ul li ~ li li"), "");
    // A thousand lists deep, and a selector that needs an `ol` that
    // is not there: each try ends at the first missing ancestor.
    let mut html = String::new();
    for _ in 0..1000 {
        html.push_str("<ul><li>");
    }
    let deep = page(&html);
    for q in ["ol ul ul li", "ul ol ul li", "ol li li li li"] {
        assert!(selects(&deep, q).is_empty());
    }
}
