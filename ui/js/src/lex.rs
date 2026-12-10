//! The lexer: source text to tokens (ECMA-262 §12).
//!
//! JavaScript cannot be cut into tokens without its parser: a `/` starts
//! a regular expression or is a division, and a `}` ends a block or
//! continues a template. So [`Lexer::token`] reads a `/` as a division
//! sign and a `}` as a brace, and the parser, which knows where it is,
//! asks for [`Lexer::regex`] or [`Lexer::template_rest`] to read that
//! token again the other way.

use alloc::string::String;
use alloc::vec::Vec;

/// A reserved or contextual word. The parser decides where each may also
/// be a plain name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kw {
    // Reserved everywhere.
    Break,
    Case,
    Catch,
    Class,
    Const,
    Continue,
    Debugger,
    Default,
    Delete,
    Do,
    Else,
    Enum,
    Export,
    Extends,
    False,
    Finally,
    For,
    Function,
    If,
    Import,
    In,
    Instanceof,
    New,
    Null,
    Return,
    Super,
    Switch,
    This,
    Throw,
    True,
    Try,
    Typeof,
    Var,
    Void,
    While,
    With,
    // Reserved in strict code.
    Implements,
    Interface,
    Let,
    Package,
    Private,
    Protected,
    Public,
    Static,
    Yield,
    // Words with a meaning in some places.
    As,
    Async,
    Await,
    From,
    Get,
    Of,
    Set,
    Target,
    Meta,
    Accessor,
}

const WORDS: [(&str, Kw); 55] = [
    ("accessor", Kw::Accessor),
    ("as", Kw::As),
    ("async", Kw::Async),
    ("await", Kw::Await),
    ("break", Kw::Break),
    ("case", Kw::Case),
    ("catch", Kw::Catch),
    ("class", Kw::Class),
    ("const", Kw::Const),
    ("continue", Kw::Continue),
    ("debugger", Kw::Debugger),
    ("default", Kw::Default),
    ("delete", Kw::Delete),
    ("do", Kw::Do),
    ("else", Kw::Else),
    ("enum", Kw::Enum),
    ("export", Kw::Export),
    ("extends", Kw::Extends),
    ("false", Kw::False),
    ("finally", Kw::Finally),
    ("for", Kw::For),
    ("from", Kw::From),
    ("function", Kw::Function),
    ("get", Kw::Get),
    ("if", Kw::If),
    ("implements", Kw::Implements),
    ("import", Kw::Import),
    ("in", Kw::In),
    ("instanceof", Kw::Instanceof),
    ("interface", Kw::Interface),
    ("let", Kw::Let),
    ("meta", Kw::Meta),
    ("new", Kw::New),
    ("null", Kw::Null),
    ("of", Kw::Of),
    ("package", Kw::Package),
    ("private", Kw::Private),
    ("protected", Kw::Protected),
    ("public", Kw::Public),
    ("return", Kw::Return),
    ("set", Kw::Set),
    ("static", Kw::Static),
    ("super", Kw::Super),
    ("switch", Kw::Switch),
    ("target", Kw::Target),
    ("this", Kw::This),
    ("throw", Kw::Throw),
    ("true", Kw::True),
    ("try", Kw::Try),
    ("typeof", Kw::Typeof),
    ("var", Kw::Var),
    ("void", Kw::Void),
    ("while", Kw::While),
    ("with", Kw::With),
    ("yield", Kw::Yield),
];

impl Kw {
    /// The word for `name`, if it is one.
    pub fn of(name: &str) -> Option<Kw> {
        WORDS
            .binary_search_by(|(w, _)| (*w).cmp(name))
            .ok()
            .map(|i| WORDS[i].1)
    }

    /// The word as written.
    pub fn text(self) -> &'static str {
        WORDS.iter().find(|(_, k)| *k == self).map_or("", |w| w.0)
    }

    /// Reserved in every kind of code: never a name.
    pub fn reserved(self) -> bool {
        (self as u8) <= (Kw::With as u8)
    }

    /// Reserved in strict code only.
    pub fn strict_reserved(self) -> bool {
        (self as u8) > (Kw::With as u8) && (self as u8) <= (Kw::Yield as u8)
    }
}

/// A punctuator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum P {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Ellipsis,
    Semi,
    Comma,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    Inc,
    Dec,
    Shl,
    Shr,
    UShr,
    And,
    Or,
    Xor,
    Not,
    Tilde,
    AndAnd,
    OrOr,
    Nullish,
    Question,
    OptionalDot,
    Colon,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    StarStarAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    AndAssign,
    OrAssign,
    XorAssign,
    AndAndAssign,
    OrOrAssign,
    NullishAssign,
    Arrow,
}

/// What a token is.
#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Eof,
    /// A name that is no word of the language, or a word written with an
    /// escape (`escaped`), which may then only stand where a name may.
    Ident {
        name: String,
        escaped: bool,
    },
    /// A word of the language, written plainly.
    Word(Kw),
    /// `#name`.
    Private(String),
    Punct(P),
    Number(f64),
    /// A BigInt literal: its digits, and the base they are in.
    BigInt {
        digits: String,
        radix: u32,
    },
    /// A string literal's value in UTF-16 code units. `legacy` is set
    /// when it used an octal escape or `\8`, `\9`, which strict code
    /// forbids.
    Str {
        value: Vec<u16>,
        legacy: bool,
    },
    /// A piece of a template: from the back-tick or a `}` up to `${`
    /// (`tail` false) or to the closing back-tick (`tail` true).
    /// `cooked` is `None` when an escape in it is not valid, which only
    /// a tagged template forgives.
    Template {
        cooked: Option<Vec<u16>>,
        raw: Vec<u16>,
        tail: bool,
    },
    Regex {
        body: String,
        flags: String,
    },
}

/// A token and where it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    /// Byte offsets into the source.
    pub start: usize,
    pub end: usize,
    /// A line end lies between the token before and this one.
    pub newline: bool,
    /// For a number: written as a legacy octal (`017`) or with a leading
    /// zero (`08`), which strict code forbids.
    pub legacy: bool,
}

/// A mistake in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LexError {
    pub at: usize,
    pub what: &'static str,
}

pub fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\u{b}' | '\u{c}' | ' ' | '\u{a0}' | '\u{feff}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// May start a name. (The Unicode property is ID_Start; `char`'s
/// `is_alphabetic` is that but for a few dozen characters, which is
/// refined when the conformance suite is run.)
pub fn is_id_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '$' || c == '_' || (!c.is_ascii() && c.is_alphabetic())
}

/// May go on a name.
pub fn is_id_part(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '$'
        || c == '_'
        || (!c.is_ascii()
            && (c.is_alphanumeric() || matches!(c, '\u{200c}' | '\u{200d}') || is_mark(c)))
}

/// Combining marks and connector punctuation that ID_Continue adds: the
/// ranges that matter in practice.
fn is_mark(c: char) -> bool {
    matches!(c,
        '\u{300}'..='\u{36f}' | '\u{483}'..='\u{487}' | '\u{591}'..='\u{5bd}' | '\u{610}'..='\u{61a}'
        | '\u{64b}'..='\u{669}' | '\u{6d6}'..='\u{6dc}' | '\u{900}'..='\u{903}' | '\u{93a}'..='\u{94f}'
        | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{203f}'..='\u{2040}' | '\u{2054}'
        | '\u{20d0}'..='\u{20f0}' | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}' | '\u{fe33}'..='\u{fe34}'
        | '\u{fe4d}'..='\u{fe4f}' | '\u{ff3f}' | '\u{e0100}'..='\u{e01ef}')
}

#[derive(Clone)]
pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    /// Scripts (not modules) read `<!--` and `-->` as comments.
    pub html_comments: bool,
}

type Lexed<T> = Result<T, LexError>;

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Lexer<'a> {
        let mut l = Lexer {
            src,
            pos: 0,
            html_comments: true,
        };
        // A first line starting `#!` is a comment.
        if src.starts_with("#!") {
            l.line_comment();
        }
        l
    }

    pub fn source(&self) -> &'a str {
        self.src
    }

    /// Where the next token will be looked for.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Goes back (or on) to `pos`, a place a token started or ended.
    pub fn seek(&mut self, pos: usize) {
        self.pos = pos;
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, text: &str) -> bool {
        if self.rest().starts_with(text) {
            self.pos += text.len();
            true
        } else {
            false
        }
    }

    fn err<T>(&self, what: &'static str) -> Lexed<T> {
        Err(LexError { at: self.pos, what })
    }

    fn line_comment(&mut self) {
        while let Some(c) = self.peek() {
            if is_line_end(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
    }

    /// Skips spaces, line ends and comments. Says whether a line end
    /// was among them.
    fn skip(&mut self, at_start: bool) -> Lexed<bool> {
        let mut newline = at_start;
        while let Some(c) = self.peek() {
            if is_line_end(c) {
                newline = true;
                self.pos += c.len_utf8();
            } else if is_space(c) {
                self.pos += c.len_utf8();
            } else if self.rest().starts_with("//") {
                self.line_comment();
            } else if self.rest().starts_with("/*") {
                let Some(len) = self.rest()[2..].find("*/") else {
                    return self.err("a comment that does not end");
                };
                newline |= self.rest()[..len + 2].contains(is_line_end);
                self.pos += len + 4;
            } else if self.html_comments
                && (self.rest().starts_with("<!--") || (newline && self.rest().starts_with("-->")))
            {
                self.line_comment();
            } else {
                break;
            }
        }
        Ok(newline)
    }

    /// The next token, a `/` read as a division sign and a `}` as a
    /// brace.
    pub fn token(&mut self) -> Lexed<Token> {
        let newline = self.skip(self.pos == 0)?;
        let start = self.pos;
        let mut legacy = false;
        let tok = match self.peek() {
            None => Tok::Eof,
            Some(c) if is_id_start(c) || c == '\\' => {
                let (name, escaped) = self.name()?;
                match Kw::of(&name) {
                    Some(k) if !escaped => Tok::Word(k),
                    _ => Tok::Ident { name, escaped },
                }
            }
            Some('#') => {
                self.pos += 1;
                match self.peek() {
                    Some(c) if is_id_start(c) || c == '\\' => Tok::Private(self.name()?.0),
                    _ => return self.err("a # with no name after it"),
                }
            }
            Some(c) if c.is_ascii_digit() => self.number(&mut legacy)?,
            Some('.') if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) => {
                self.number(&mut legacy)?
            }
            Some('"' | '\'') => self.string()?,
            Some('`') => {
                self.pos += 1;
                self.template()?
            }
            Some(_) => Tok::Punct(self.punct()?),
        };
        Ok(Token {
            tok,
            start,
            end: self.pos,
            newline,
            legacy,
        })
    }

    /// Reads a regular expression literal that starts at `slash`, where
    /// [`Lexer::token`] found a `/` or `/=`.
    pub fn regex(&mut self, slash: &Token) -> Lexed<Token> {
        self.pos = slash.start + 1;
        let mut in_class = false;
        loop {
            match self.bump() {
                None => return self.err("a regular expression that does not end"),
                Some(c) if is_line_end(c) => {
                    return self.err("a regular expression that does not end");
                }
                Some('\\') => match self.bump() {
                    Some(c) if !is_line_end(c) => {}
                    _ => return self.err("a regular expression that does not end"),
                },
                Some('[') => in_class = true,
                Some(']') => in_class = false,
                Some('/') if !in_class => break,
                Some(_) => {}
            }
        }
        let body = String::from(&self.src[slash.start + 1..self.pos - 1]);
        let flags_at = self.pos;
        while let Some(c) = self.peek() {
            if c == '\\' {
                return self.err("an escape in a regular expression's flags");
            }
            if !is_id_part(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
        Ok(Token {
            tok: Tok::Regex {
                body,
                flags: String::from(&self.src[flags_at..self.pos]),
            },
            start: slash.start,
            end: self.pos,
            newline: slash.newline,
            legacy: false,
        })
    }

    /// Reads the next piece of a template, from the `}` at `brace` that
    /// closed a `${`.
    pub fn template_rest(&mut self, brace: &Token) -> Lexed<Token> {
        self.pos = brace.start + 1;
        let tok = self.template()?;
        Ok(Token {
            tok,
            start: brace.start,
            end: self.pos,
            newline: brace.newline,
            legacy: false,
        })
    }

    /// A name, with its escapes undone; whether it had any.
    fn name(&mut self) -> Lexed<(String, bool)> {
        let mut name = String::new();
        let mut escaped = false;
        loop {
            match self.peek() {
                Some('\\') => {
                    self.pos += 1;
                    if self.bump() != Some('u') {
                        return self.err("an escape in a name that is not \\u");
                    }
                    let c = self
                        .unicode_escape()?
                        .and_then(char::from_u32)
                        .filter(|&c| {
                            if name.is_empty() {
                                is_id_start(c)
                            } else {
                                is_id_part(c)
                            }
                        });
                    let Some(c) = c else {
                        return self.err("an escape in a name for a character names cannot have");
                    };
                    name.push(c);
                    escaped = true;
                }
                Some(c) if is_id_part(c) => {
                    name.push(c);
                    self.pos += c.len_utf8();
                }
                _ => break,
            }
        }
        Ok((name, escaped))
    }

    /// After `\u`: four hex digits, or `{` hex digits `}`. `None` when
    /// it is not well formed (an error everywhere but in a template).
    fn unicode_escape(&mut self) -> Lexed<Option<u32>> {
        if self.eat("{") {
            let mut v = 0u32;
            let mut any = false;
            while let Some(d) = self.peek().and_then(|c| c.to_digit(16)) {
                v = (v << 4 | d).min(0x11_0000);
                any = true;
                self.pos += 1;
            }
            if !any || v > 0x10_FFFF || !self.eat("}") {
                return Ok(None);
            }
            return Ok(Some(v));
        }
        let mut v = 0;
        for _ in 0..4 {
            match self.peek().and_then(|c| c.to_digit(16)) {
                Some(d) => {
                    v = v << 4 | d;
                    self.pos += 1;
                }
                None => return Ok(None),
            }
        }
        Ok(Some(v))
    }

    /// Digits of `radix`, with `_` between them allowed. The digits
    /// without the separators.
    fn digits(&mut self, radix: u32, out: &mut String) -> Lexed<()> {
        let mut last_sep = true;
        let start = out.len();
        while let Some(c) = self.peek() {
            if c == '_' {
                if last_sep {
                    return self.err("a _ in a number that is not between two digits");
                }
                last_sep = true;
            } else if c.is_digit(radix) {
                out.push(c);
                last_sep = false;
            } else {
                break;
            }
            self.pos += 1;
        }
        if last_sep && out.len() > start {
            return self.err("a _ in a number that is not between two digits");
        }
        Ok(())
    }

    fn number(&mut self, legacy: &mut bool) -> Lexed<Tok> {
        let rest = self.rest().as_bytes();
        let radix = match (rest.first(), rest.get(1)) {
            (Some(b'0'), Some(b'x' | b'X')) => 16,
            (Some(b'0'), Some(b'o' | b'O')) => 8,
            (Some(b'0'), Some(b'b' | b'B')) => 2,
            _ => 10,
        };
        let mut text = String::new();
        let tok = if radix != 10 {
            self.pos += 2;
            self.digits(radix, &mut text)?;
            if text.is_empty() {
                return self.err("a number with no digits");
            }
            if self.eat("n") {
                Tok::BigInt {
                    digits: text,
                    radix,
                }
            } else {
                Tok::Number(from_radix(&text, radix))
            }
        } else if rest.first() == Some(&b'0') && rest.get(1).is_some_and(u8::is_ascii_digit) {
            // A leading zero: octal if every digit is below 8, else the
            // decimal number it looks like. Neither may have separators
            // or be a BigInt.
            *legacy = true;
            let n = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            let digits = &self.rest()[..n];
            self.pos += n;
            if digits.bytes().all(|b| b < b'8') {
                Tok::Number(from_radix(digits, 8))
            } else {
                text.push_str(digits);
                self.fraction(&mut text)?;
                Tok::Number(text.parse().unwrap_or(f64::NAN))
            }
        } else {
            self.digits(10, &mut text)?;
            if text.len() > 1 && text.starts_with('0') {
                return self.err("a number with a zero in front");
            }
            if self.eat("n") {
                if text.is_empty() {
                    return self.err("a number with no digits");
                }
                Tok::BigInt {
                    digits: text,
                    radix: 10,
                }
            } else {
                self.fraction(&mut text)?;
                Tok::Number(text.parse().unwrap_or(f64::NAN))
            }
        };
        // What follows a number may not run into it.
        match self.peek() {
            Some(c) if is_id_start(c) || c.is_ascii_digit() || c == '\\' => {
                self.err("a name or digit right after a number")
            }
            _ => Ok(tok),
        }
    }

    /// The `.digits` and `e±digits` of a decimal number, added to
    /// `text` in the form Rust's parser reads.
    fn fraction(&mut self, text: &mut String) -> Lexed<()> {
        if self.eat(".") {
            text.push('.');
            if self.peek() == Some('_') {
                return self.err("a _ in a number that is not between two digits");
            }
            self.digits(10, text)?;
            if text.ends_with('.') {
                text.push('0');
            }
            if text.starts_with('.') {
                text.insert(0, '0');
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            text.push('e');
            if self.eat("-") {
                text.push('-');
            } else {
                self.eat("+");
            }
            let before = text.len();
            if self.peek() == Some('_') {
                return self.err("a _ in a number that is not between two digits");
            }
            self.digits(10, text)?;
            if text.len() == before {
                return self.err("a number whose exponent has no digits");
            }
        }
        Ok(())
    }

    fn string(&mut self) -> Lexed<Tok> {
        let quote = self.bump();
        let mut value = Vec::new();
        let mut legacy = false;
        loop {
            match self.bump() {
                None => return self.err("a string that does not end"),
                Some(c) if Some(c) == quote => break,
                Some('\n' | '\r') => return self.err("a string that does not end"),
                Some('\\') => match self.escape(&mut value, &mut legacy)? {
                    true => {}
                    false => return self.err("an escape that is not valid"),
                },
                Some(c) => push_char(&mut value, c),
            }
        }
        Ok(Tok::Str { value, legacy })
    }

    /// One escape, after its `\`, added to `out`. False when it is not
    /// well formed. `legacy` is set for octal escapes and `\8`, `\9`.
    fn escape(&mut self, out: &mut Vec<u16>, legacy: &mut bool) -> Lexed<bool> {
        let Some(c) = self.bump() else {
            return self.err("an escape at the end of the text");
        };
        match c {
            'n' => out.push(10),
            't' => out.push(9),
            'r' => out.push(13),
            'b' => out.push(8),
            'f' => out.push(12),
            'v' => out.push(11),
            '\r' => {
                self.eat("\n");
            }
            '\n' | '\u{2028}' | '\u{2029}' => {}
            'x' => {
                let hi = self.peek().and_then(|c| c.to_digit(16));
                let lo = self.peek_at(1).and_then(|c| c.to_digit(16));
                match (hi, lo) {
                    (Some(hi), Some(lo)) => {
                        self.pos += 2;
                        out.push((hi << 4 | lo) as u16);
                    }
                    _ => return Ok(false),
                }
            }
            'u' => match self.unicode_escape()? {
                Some(v) => match char::from_u32(v) {
                    Some(c) => push_char(out, c),
                    // A lone surrogate, which a string may hold.
                    None => out.push(v as u16),
                },
                None => return Ok(false),
            },
            '0'..='7' => {
                let next = self.peek();
                if c == '0' && !next.is_some_and(|n| n.is_ascii_digit()) {
                    out.push(0);
                } else {
                    // Legacy octal: up to three digits, at most 255.
                    *legacy = true;
                    let mut v = c as u32 - '0' as u32;
                    let most = if c <= '3' { 2 } else { 1 };
                    for _ in 0..most {
                        match self.peek().and_then(|c| c.to_digit(8)) {
                            Some(d) => {
                                v = v * 8 + d;
                                self.pos += 1;
                            }
                            None => break,
                        }
                    }
                    out.push(v as u16);
                }
            }
            '8' | '9' => {
                *legacy = true;
                out.push(c as u16);
            }
            c => push_char(out, c),
        }
        Ok(true)
    }

    /// A template's piece, after its back-tick or `}`.
    fn template(&mut self) -> Lexed<Tok> {
        let mut cooked = Some(Vec::new());
        let mut raw = Vec::new();
        let tail = loop {
            let at = self.pos;
            match self.bump() {
                None => return self.err("a template that does not end"),
                Some('`') => break true,
                Some('$') if self.eat("{") => break false,
                Some('\\') => {
                    let mut piece = Vec::new();
                    let mut legacy = false;
                    let ok = self.escape(&mut piece, &mut legacy)? && !legacy;
                    match (&mut cooked, ok) {
                        (Some(c), true) => c.extend(piece),
                        _ => cooked = None,
                    }
                    // Raw: as written, but a line end is always LF.
                    for c in self.src[at..self.pos].replace("\r\n", "\n").chars() {
                        push_char(&mut raw, if c == '\r' { '\n' } else { c });
                    }
                }
                Some('\r') => {
                    self.eat("\n");
                    raw.push(10);
                    if let Some(c) = &mut cooked {
                        c.push(10);
                    }
                }
                Some(c) => {
                    push_char(&mut raw, c);
                    if let Some(cooked) = &mut cooked {
                        push_char(cooked, c);
                    }
                }
            }
        };
        Ok(Tok::Template { cooked, raw, tail })
    }

    fn punct(&mut self) -> Lexed<P> {
        const TABLE: [(&str, P); 57] = [
            (">>>=", P::UShrAssign),
            ("...", P::Ellipsis),
            ("===", P::StrictEq),
            ("!==", P::StrictNe),
            ("**=", P::StarStarAssign),
            ("<<=", P::ShlAssign),
            (">>=", P::ShrAssign),
            (">>>", P::UShr),
            ("&&=", P::AndAndAssign),
            ("||=", P::OrOrAssign),
            ("??=", P::NullishAssign),
            ("=>", P::Arrow),
            ("==", P::Eq),
            ("!=", P::Ne),
            ("<=", P::Le),
            (">=", P::Ge),
            ("&&", P::AndAnd),
            ("||", P::OrOr),
            ("??", P::Nullish),
            ("?.", P::OptionalDot),
            ("++", P::Inc),
            ("--", P::Dec),
            ("+=", P::PlusAssign),
            ("-=", P::MinusAssign),
            ("*=", P::StarAssign),
            ("/=", P::SlashAssign),
            ("%=", P::PercentAssign),
            ("&=", P::AndAssign),
            ("|=", P::OrAssign),
            ("^=", P::XorAssign),
            ("<<", P::Shl),
            (">>", P::Shr),
            ("**", P::StarStar),
            ("{", P::LBrace),
            ("}", P::RBrace),
            ("(", P::LParen),
            (")", P::RParen),
            ("[", P::LBracket),
            ("]", P::RBracket),
            (".", P::Dot),
            (";", P::Semi),
            (",", P::Comma),
            ("<", P::Lt),
            (">", P::Gt),
            ("+", P::Plus),
            ("-", P::Minus),
            ("*", P::Star),
            ("/", P::Slash),
            ("%", P::Percent),
            ("&", P::And),
            ("|", P::Or),
            ("^", P::Xor),
            ("!", P::Not),
            ("~", P::Tilde),
            ("?", P::Question),
            (":", P::Colon),
            ("=", P::Assign),
        ];
        let rest = self.rest();
        for (text, p) in TABLE {
            if rest.starts_with(text) {
                // `?.` followed by a digit is `?` and a number (`a?.5:b`).
                if p == P::OptionalDot && rest[2..].starts_with(|c: char| c.is_ascii_digit()) {
                    continue;
                }
                self.pos += text.len();
                return Ok(p);
            }
        }
        self.err("a character that starts nothing")
    }
}

/// A character as UTF-16 code units.
pub fn push_char(out: &mut Vec<u16>, c: char) {
    let mut buf = [0u16; 2];
    out.extend_from_slice(c.encode_utf16(&mut buf));
}

/// Digits of a power-of-two base as the nearest number. Exact up to 53
/// bits; beyond that the bits below are rounded to nearest, ties to
/// even, as the language asks.
fn from_radix(digits: &str, radix: u32) -> f64 {
    let bits_per = radix.trailing_zeros();
    let (mut mantissa, mut exp) = (0u64, 0i32);
    // After 64 bits are held: whether any bit below them was set.
    let mut sticky = false;
    for d in digits.chars().filter_map(|c| c.to_digit(radix)) {
        for i in (0..bits_per).rev() {
            let bit = u64::from(d >> i & 1);
            if mantissa >> 63 == 0 {
                mantissa = mantissa << 1 | bit;
            } else {
                exp += 1;
                sticky |= bit == 1;
            }
        }
    }
    if mantissa >> 53 == 0 {
        return mantissa as f64;
    }
    // Keep 53 bits; round on the rest.
    let extra = 64 - mantissa.leading_zeros() - 53;
    let kept = mantissa >> extra;
    let rest = mantissa & ((1 << extra) - 1);
    let half = 1u64 << (extra - 1);
    let up = rest > half || (rest == half && (sticky || kept & 1 == 1));
    let kept = kept + u64::from(up);
    let scale = exp + extra as i32;
    // 2^scale, built by squaring: no library call needed.
    let mut value = kept as f64;
    let (mut left, mut base) = (scale, 2f64);
    while left > 0 {
        if left & 1 == 1 {
            value *= base;
        }
        base *= base;
        left >>= 1;
    }
    value
}
