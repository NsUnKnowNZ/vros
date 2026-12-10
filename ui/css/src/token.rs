//! CSS text to tokens (CSS Syntax Level 3, section 4). Comments are
//! dropped; a run of white space is one token; bad strings and bad
//! addresses become nothing rather than an error.

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Ident(String),
    /// A name followed by `(`.
    Function(String),
    /// `@name`.
    At(String),
    /// `#name` (without the `#`).
    Hash(String),
    Str(String),
    /// `url(...)` with an address written without quotes.
    Url(String),
    Number(f32),
    Percentage(f32),
    /// A number and its unit (lower case).
    Dimension(f32, String),
    Space,
    Colon,
    Semicolon,
    Comma,
    /// `(`, `[` or `{`.
    Open(char),
    /// `)`, `]` or `}`.
    Close(char),
    Delim(char),
}

impl Token {
    /// The identifier's text, lower case.
    pub fn ident(&self) -> Option<&str> {
        match self {
            Token::Ident(s) => Some(s),
            _ => None,
        }
    }

    pub fn is_ident(&self, name: &str) -> bool {
        matches!(self, Token::Ident(s) if s.eq_ignore_ascii_case(name))
    }
}

fn name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn name_char(c: char) -> bool {
    name_start(c) || c.is_ascii_digit() || c == '-'
}

struct Lexer<'a> {
    s: &'a [char],
    i: usize,
}

impl Lexer<'_> {
    fn peek(&self, n: usize) -> char {
        self.s.get(self.i + n).copied().unwrap_or('\0')
    }

    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    /// An escape is next (`\` then not a line break).
    fn escape_at(&self, n: usize) -> bool {
        self.peek(n) == '\\' && self.peek(n + 1) != '\n' && self.i + n + 1 < self.s.len()
    }

    /// The character an escape stands for; the cursor is after the `\`.
    fn escape(&mut self) -> char {
        let mut v: u32 = 0;
        let mut n = 0;
        while n < 6 && self.peek(0).is_ascii_hexdigit() {
            v = v * 16 + self.peek(0).to_digit(16).unwrap_or(0);
            self.i += 1;
            n += 1;
        }
        if n == 0 {
            let c = self.peek(0);
            self.i += 1;
            return c;
        }
        if self.peek(0).is_ascii_whitespace() {
            self.i += 1;
        }
        char::from_u32(v)
            .filter(|c| *c != '\0')
            .unwrap_or('\u{FFFD}')
    }

    /// Whether an identifier starts at the cursor (plus `n`).
    fn ident_at(&self, n: usize) -> bool {
        let c = self.peek(n);
        if c == '-' {
            let d = self.peek(n + 1);
            name_start(d) || d == '-' || self.escape_at(n + 1)
        } else {
            name_start(c) || self.escape_at(n)
        }
    }

    fn name(&mut self) -> String {
        let mut out = String::new();
        loop {
            let c = self.peek(0);
            if !self.done() && name_char(c) {
                out.push(c);
                self.i += 1;
            } else if self.escape_at(0) {
                self.i += 1;
                out.push(self.escape());
            } else {
                return out;
            }
        }
    }

    fn number_at(&self, n: usize) -> bool {
        let c = self.peek(n);
        if c.is_ascii_digit() {
            return true;
        }
        if c == '.' {
            return self.peek(n + 1).is_ascii_digit();
        }
        if c == '+' || c == '-' {
            let d = self.peek(n + 1);
            return d.is_ascii_digit() || (d == '.' && self.peek(n + 2).is_ascii_digit());
        }
        false
    }

    fn number(&mut self) -> f32 {
        let mut text = String::new();
        if matches!(self.peek(0), '+' | '-') {
            text.push(self.peek(0));
            self.i += 1;
        }
        while self.peek(0).is_ascii_digit() {
            text.push(self.peek(0));
            self.i += 1;
        }
        if self.peek(0) == '.' && self.peek(1).is_ascii_digit() {
            text.push('.');
            self.i += 1;
            while self.peek(0).is_ascii_digit() {
                text.push(self.peek(0));
                self.i += 1;
            }
        }
        let e = self.peek(0);
        if (e == 'e' || e == 'E')
            && (self.peek(1).is_ascii_digit()
                || (matches!(self.peek(1), '+' | '-') && self.peek(2).is_ascii_digit()))
        {
            text.push('e');
            self.i += 1;
            if matches!(self.peek(0), '+' | '-') {
                text.push(self.peek(0));
                self.i += 1;
            }
            while self.peek(0).is_ascii_digit() {
                text.push(self.peek(0));
                self.i += 1;
            }
        }
        text.parse::<f32>().unwrap_or(0.0)
    }

    fn string(&mut self, quote: char) -> Option<String> {
        let mut out = String::new();
        loop {
            if self.done() {
                return Some(out);
            }
            let c = self.peek(0);
            self.i += 1;
            match c {
                c if c == quote => return Some(out),
                '\n' => {
                    // A string cut by a line break is no string.
                    self.i -= 1;
                    return None;
                }
                '\\' => {
                    if self.done() {
                        return Some(out);
                    }
                    if self.peek(0) == '\n' {
                        self.i += 1;
                    } else {
                        out.push(self.escape());
                    }
                }
                c => out.push(c),
            }
        }
    }

    fn space(&mut self) {
        while !self.done() && self.peek(0).is_ascii_whitespace() {
            self.i += 1;
        }
    }

    /// After `url(`: an address without quotes, up to `)`.
    fn url(&mut self) -> Option<Token> {
        self.space();
        let mut out = String::new();
        loop {
            if self.done() {
                return Some(Token::Url(out));
            }
            let c = self.peek(0);
            self.i += 1;
            match c {
                ')' => return Some(Token::Url(out)),
                c if c.is_ascii_whitespace() => {
                    self.space();
                    if self.done() || self.peek(0) == ')' {
                        self.i += 1;
                        return Some(Token::Url(out));
                    }
                    break;
                }
                '"' | '\'' | '(' => break,
                '\\' => out.push(self.escape()),
                c => out.push(c),
            }
        }
        // A bad address: skip to its end.
        while !self.done() {
            let c = self.peek(0);
            self.i += 1;
            if c == ')' {
                break;
            }
            if c == '\\' && !self.done() {
                self.i += 1;
            }
        }
        None
    }
}

/// Splits CSS into tokens.
pub fn tokens(css: &str) -> Vec<Token> {
    let chars: Vec<char> = css
        .chars()
        .filter(|c| *c != '\r')
        .map(|c| if c == '\x0C' { '\n' } else { c })
        .collect();
    let mut l = Lexer { s: &chars, i: 0 };
    let mut out = Vec::new();
    while !l.done() {
        let c = l.peek(0);
        if c == '/' && l.peek(1) == '*' {
            l.i += 2;
            while !l.done() && !(l.peek(0) == '*' && l.peek(1) == '/') {
                l.i += 1;
            }
            l.i += 2;
            continue;
        }
        if c.is_ascii_whitespace() {
            l.space();
            out.push(Token::Space);
            continue;
        }
        if c == '"' || c == '\'' {
            l.i += 1;
            if let Some(s) = l.string(c) {
                out.push(Token::Str(s));
            }
            continue;
        }
        if c == '#' {
            if name_char(l.peek(1)) || l.escape_at(1) {
                l.i += 1;
                out.push(Token::Hash(l.name()));
            } else {
                l.i += 1;
                out.push(Token::Delim('#'));
            }
            continue;
        }
        if l.number_at(0) {
            let v = l.number();
            if l.ident_at(0) {
                out.push(Token::Dimension(v, l.name().to_ascii_lowercase()));
            } else if l.peek(0) == '%' {
                l.i += 1;
                out.push(Token::Percentage(v));
            } else {
                out.push(Token::Number(v));
            }
            continue;
        }
        if c == '<' && l.peek(1) == '!' && l.peek(2) == '-' && l.peek(3) == '-' {
            l.i += 4;
            continue;
        }
        if c == '-' && l.peek(1) == '-' && l.peek(2) == '>' {
            l.i += 3;
            continue;
        }
        if c == '@' {
            l.i += 1;
            if l.ident_at(0) {
                out.push(Token::At(l.name().to_ascii_lowercase()));
            } else {
                out.push(Token::Delim('@'));
            }
            continue;
        }
        if l.ident_at(0) {
            let name = l.name();
            if l.peek(0) == '(' {
                l.i += 1;
                if name.eq_ignore_ascii_case("url") {
                    // Quoted: a function with a string inside.
                    let mut k = 0;
                    while l.peek(k).is_ascii_whitespace() {
                        k += 1;
                    }
                    if matches!(l.peek(k), '"' | '\'') {
                        out.push(Token::Function("url".into()));
                    } else if let Some(t) = l.url() {
                        out.push(t);
                    }
                } else {
                    out.push(Token::Function(name.to_ascii_lowercase()));
                }
            } else {
                out.push(Token::Ident(name));
            }
            continue;
        }
        l.i += 1;
        out.push(match c {
            ':' => Token::Colon,
            ';' => Token::Semicolon,
            ',' => Token::Comma,
            '(' | '[' | '{' => Token::Open(c),
            ')' | ']' | '}' => Token::Close(c),
            '\\' if !l.done() && l.peek(0) != '\n' => {
                // An escape that starts an identifier.
                l.i -= 1;
                Token::Ident(l.name())
            }
            c => Token::Delim(c),
        });
    }
    out
}

/// The index just past the block or function that opens at `at`
/// (`tokens[at]` is `Open` or `Function`).
pub fn skip_block(tokens: &[Token], at: usize) -> usize {
    let mut depth = 0usize;
    let mut i = at;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Open(_) | Token::Function(_) => depth += 1,
            Token::Close(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    tokens.len()
}

/// `tokens` without white space at either end.
pub fn trim(mut tokens: &[Token]) -> &[Token] {
    while let [Token::Space, rest @ ..] = tokens {
        tokens = rest;
    }
    while let [rest @ .., Token::Space] = tokens {
        tokens = rest;
    }
    tokens
}

/// Splits at commas that are not inside brackets or functions.
pub fn split_commas(tokens: &[Token]) -> Vec<&[Token]> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Open(_) | Token::Function(_) => {
                i = skip_block(tokens, i);
                continue;
            }
            Token::Comma => {
                out.push(&tokens[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&tokens[from..]);
    out
}
