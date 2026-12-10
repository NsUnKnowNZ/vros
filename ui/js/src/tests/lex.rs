use crate::lex::{Kw, Lexer, P, Tok};
use std::string::String;
use std::vec::Vec;

fn toks(src: &str) -> Vec<Tok> {
    let mut l = Lexer::new(src);
    let mut out = Vec::new();
    loop {
        let t = l
            .token()
            .unwrap_or_else(|e| panic!("{src:?}: {} at {}", e.what, e.at));
        if t.tok == Tok::Eof {
            return out;
        }
        out.push(t.tok);
    }
}

fn fails(src: &str) -> &'static str {
    let mut l = Lexer::new(src);
    loop {
        match l.token() {
            Err(e) => return e.what,
            Ok(t) if t.tok == Tok::Eof => panic!("{src:?} was read"),
            Ok(_) => {}
        }
    }
}

fn id(name: &str) -> Tok {
    Tok::Ident {
        name: String::from(name),
        escaped: false,
    }
}

fn s(text: &str) -> Tok {
    Tok::Str {
        value: text.encode_utf16().collect(),
        legacy: false,
    }
}

#[test]
fn words_names_and_signs() {
    assert_eq!(
        toks("let x = y?.z ?? a ** b >>>= c;"),
        [
            Tok::Word(Kw::Let),
            id("x"),
            Tok::Punct(P::Assign),
            id("y"),
            Tok::Punct(P::OptionalDot),
            id("z"),
            Tok::Punct(P::Nullish),
            id("a"),
            Tok::Punct(P::StarStar),
            id("b"),
            Tok::Punct(P::UShrAssign),
            id("c"),
            Tok::Punct(P::Semi),
        ]
    );
    // `?.` before a digit is a question mark and a number.
    assert_eq!(
        toks("a?.5:b"),
        [
            id("a"),
            Tok::Punct(P::Question),
            Tok::Number(0.5),
            Tok::Punct(P::Colon),
            id("b")
        ]
    );
    assert_eq!(
        toks("a=>b...c"),
        [
            id("a"),
            Tok::Punct(P::Arrow),
            id("b"),
            Tok::Punct(P::Ellipsis),
            id("c")
        ]
    );
    assert_eq!(
        toks("#priv $ _a1 café"),
        [
            Tok::Private(String::from("priv")),
            id("$"),
            id("_a1"),
            id("café"),
        ]
    );
    // A word written with an escape is a name, marked.
    assert_eq!(
        toks("l\\u0065t \\u{61}b"),
        [
            Tok::Ident {
                name: String::from("let"),
                escaped: true
            },
            Tok::Ident {
                name: String::from("ab"),
                escaped: true
            }
        ]
    );
    for k in [Kw::Accessor, Kw::Yield, Kw::With, Kw::Instanceof, Kw::As] {
        assert_eq!(Kw::of(k.text()), Some(k));
    }
    assert!(Kw::With.reserved() && !Kw::Let.reserved());
    assert!(Kw::Let.strict_reserved() && Kw::Yield.strict_reserved());
    assert!(!Kw::Async.strict_reserved() && !Kw::Async.reserved());
    assert_eq!(fails("a \\x41"), "an escape in a name that is not \\u");
    assert_eq!(fails("@"), "a character that starts nothing");
}

#[test]
fn numbers() {
    let n = |src: &str| match toks(src).as_slice() {
        [Tok::Number(v)] => *v,
        other => panic!("{src}: {other:?}"),
    };
    assert_eq!(n("0"), 0.0);
    assert_eq!(n("42"), 42.0);
    assert_eq!(n("1_000_000"), 1e6);
    assert_eq!(n("3.25"), 3.25);
    assert_eq!(n(".5"), 0.5);
    assert_eq!(n("5."), 5.0);
    assert_eq!(n("1e3"), 1000.0);
    assert_eq!(n("1.5E-2"), 0.015);
    assert_eq!(n("2.e+1"), 20.0);
    assert_eq!(n("0x1F"), 31.0);
    assert_eq!(n("0b1010"), 10.0);
    assert_eq!(n("0o17"), 15.0);
    assert_eq!(n("017"), 15.0);
    assert_eq!(n("019"), 19.0);
    assert_eq!(n("08.5"), 8.5);
    assert_eq!(n("0xFFFFFFFFFFFFFFFFF"), 295147905179352830000.0);
    assert_eq!(n("9007199254740993"), 9007199254740992.0);
    assert_eq!(n("1e400"), f64::INFINITY);
    assert_eq!(
        toks("123n 0xffn"),
        [
            Tok::BigInt {
                digits: String::from("123"),
                radix: 10
            },
            Tok::BigInt {
                digits: String::from("ff"),
                radix: 16
            }
        ]
    );
    let mut l = Lexer::new("017 17");
    assert!(l.token().unwrap().legacy);
    assert!(!l.token().unwrap().legacy);
    assert_eq!(
        fails("1__0"),
        "a _ in a number that is not between two digits"
    );
    assert_eq!(
        fails("1_"),
        "a _ in a number that is not between two digits"
    );
    assert_eq!(fails("0x"), "a number with no digits");
    assert_eq!(fails("3in x"), "a name or digit right after a number");
    assert_eq!(fails("1e"), "a number whose exponent has no digits");
    assert_eq!(fails("0_1"), "a number with a zero in front");
    assert_eq!(fails("01n"), "a name or digit right after a number");
}

#[test]
fn strings() {
    assert_eq!(toks("'a' \"b\""), [s("a"), s("b")]);
    assert_eq!(
        toks(
            r#"'\n\t\\\'\x41B\u{1F600}\0\
z'"#
        ),
        [s("\n\t\\'AB\u{1F600}\0z")]
    );
    // A lone surrogate stays one code unit.
    assert_eq!(
        toks(r"'\uD83D'"),
        [Tok::Str {
            value: std::vec![0xD83D],
            legacy: false
        }]
    );
    assert_eq!(
        toks(r"'\101\08'"),
        [Tok::Str {
            value: std::vec![0x41, 0, 0x38],
            legacy: true
        }]
    );
    // U+2028 may stand in a string.
    assert_eq!(toks("'\u{2028}'"), [s("\u{2028}")]);
    assert_eq!(fails("'abc"), "a string that does not end");
    assert_eq!(fails("'a\nb'"), "a string that does not end");
    assert_eq!(fails(r"'\u12'"), "an escape that is not valid");
    assert_eq!(fails(r"'\u{110000}'"), "an escape that is not valid");
    assert_eq!(fails(r"'\xZ'"), "an escape that is not valid");
}

#[test]
fn comments_and_line_ends() {
    let mut l = Lexer::new("#! first line\na /* x\n y */ b // c\n<!-- d\n--> e\nf");
    let a = l.token().unwrap();
    assert!(a.tok == id("a") && a.newline);
    let b = l.token().unwrap();
    assert!(b.tok == id("b") && b.newline);
    let f = l.token().unwrap();
    assert!(f.tok == id("f") && f.newline);
    assert_eq!(l.token().unwrap().tok, Tok::Eof);
    let mut l = Lexer::new("a /* x */ b");
    l.token().unwrap();
    assert!(!l.token().unwrap().newline);
    assert_eq!(fails("a /* b"), "a comment that does not end");
    // In a module `<!--` is not a comment.
    let mut l = Lexer::new("a <!-- b");
    l.html_comments = false;
    let got: Vec<Tok> = core::iter::from_fn(|| match l.token().unwrap().tok {
        Tok::Eof => None,
        t => Some(t),
    })
    .collect();
    assert_eq!(got.len(), 5);
}

#[test]
fn regular_expressions_and_templates() {
    let mut l = Lexer::new("/a[/]\\/b/gi.test");
    let slash = l.token().unwrap();
    assert_eq!(slash.tok, Tok::Punct(P::Slash));
    let re = l.regex(&slash).unwrap();
    assert_eq!(
        re.tok,
        Tok::Regex {
            body: String::from("a[/]\\/b"),
            flags: String::from("gi")
        }
    );
    assert_eq!(l.token().unwrap().tok, Tok::Punct(P::Dot));
    let mut l = Lexer::new("/=x/");
    let slash = l.token().unwrap();
    assert_eq!(slash.tok, Tok::Punct(P::SlashAssign));
    assert_eq!(
        l.regex(&slash).unwrap().tok,
        Tok::Regex {
            body: String::from("=x"),
            flags: String::new()
        }
    );
    let mut l = Lexer::new("/ab\n/");
    let slash = l.token().unwrap();
    assert!(l.regex(&slash).is_err());

    let u = |t: &str| -> Vec<u16> { t.encode_utf16().collect() };
    assert_eq!(
        toks("`plain`"),
        [Tok::Template {
            cooked: Some(u("plain")),
            raw: u("plain"),
            tail: true
        }]
    );
    let mut l = Lexer::new("`a${ x }b\\n${y}\\u{z}`");
    assert_eq!(
        l.token().unwrap().tok,
        Tok::Template {
            cooked: Some(u("a")),
            raw: u("a"),
            tail: false
        }
    );
    assert_eq!(l.token().unwrap().tok, id("x"));
    let brace = l.token().unwrap();
    assert_eq!(brace.tok, Tok::Punct(P::RBrace));
    assert_eq!(
        l.template_rest(&brace).unwrap().tok,
        Tok::Template {
            cooked: Some(u("b\n")),
            raw: u("b\\n"),
            tail: false
        }
    );
    assert_eq!(l.token().unwrap().tok, id("y"));
    let brace = l.token().unwrap();
    // A bad escape leaves no cooked value; only a tag may then take it.
    assert_eq!(
        l.template_rest(&brace).unwrap().tok,
        Tok::Template {
            cooked: None,
            raw: u("\\u{z}"),
            tail: true
        }
    );
    // A line end in a template's raw text is always a line feed.
    assert_eq!(
        toks("`a\r\nb`"),
        [Tok::Template {
            cooked: Some(u("a\nb")),
            raw: u("a\nb"),
            tail: true
        }]
    );
    assert_eq!(fails("`abc"), "a template that does not end");
}
