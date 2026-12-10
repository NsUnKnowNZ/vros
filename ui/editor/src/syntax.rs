//! Syntax colours for one line at a time (Rust, TOML, Markdown; others
//! plain). Small on purpose: keywords, strings, comments, numbers, and
//! Markdown headings and code. A block comment or string that spans
//! lines is coloured on its first line only.

use alloc::vec::Vec;

/// What a piece of a line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Plain,
    Keyword,
    /// A type name or TOML table/key.
    Type,
    String,
    Comment,
    Number,
    Heading,
}

/// The language of a file, from its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Plain,
    Rust,
    Toml,
    Markdown,
}

impl Language {
    pub fn of(file: &str) -> Language {
        match file.rsplit_once('.').map(|(_, e)| e) {
            Some("rs") => Language::Rust,
            Some("toml") => Language::Toml,
            Some("md") => Language::Markdown,
            _ => Language::Plain,
        }
    }
}

const RUST: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while",
];

/// Pieces of `line`: (start byte, end byte, kind), in order, covering it.
pub fn spans(lang: Language, line: &str) -> Vec<(usize, usize, Kind)> {
    let mut out = Vec::new();
    match lang {
        Language::Plain => out.push((0, line.len(), Kind::Plain)),
        Language::Markdown => {
            let t = line.trim_start();
            if t.starts_with('#') {
                out.push((0, line.len(), Kind::Heading));
            } else if t.starts_with("```") || line.starts_with("    ") {
                out.push((0, line.len(), Kind::String));
            } else {
                // `code` spans.
                let mut at = 0;
                let mut inside = false;
                for (i, c) in line.char_indices() {
                    if c == '`' {
                        if inside {
                            out.push((at, i + 1, Kind::String));
                            at = i + 1;
                        } else {
                            out.push((at, i, Kind::Plain));
                            at = i;
                        }
                        inside = !inside;
                    }
                }
                out.push((
                    at,
                    line.len(),
                    if inside { Kind::String } else { Kind::Plain },
                ));
            }
        }
        Language::Rust | Language::Toml => code(lang, line, &mut out),
    }
    out.retain(|(a, b, _)| a < b);
    out
}

fn code(lang: Language, line: &str, out: &mut Vec<(usize, usize, Kind)>) {
    let b = line.as_bytes();
    let comment = if lang == Language::Rust { "//" } else { "#" };
    if lang == Language::Toml && line.trim_start().starts_with('[') {
        out.push((0, line.len(), Kind::Type));
        return;
    }
    let mut i = 0;
    let mut plain = 0;
    let push =
        |out: &mut Vec<(usize, usize, Kind)>, plain: &mut usize, a: usize, e: usize, k: Kind| {
            out.push((*plain, a, Kind::Plain));
            out.push((a, e, k));
            *plain = e;
        };
    // TOML: the key before `=`.
    if lang == Language::Toml
        && let Some(eq) = line.find('=')
        && !line[..eq].contains('"')
    {
        push(out, &mut plain, 0, eq, Kind::Type);
        i = eq;
    }
    while i < b.len() {
        let c = b[i];
        if line[i..].starts_with(comment) || (lang == Language::Rust && line[i..].starts_with("/*"))
        {
            push(out, &mut plain, i, b.len(), Kind::Comment);
            return;
        }
        if c == b'"' || (c == b'\'' && lang == Language::Toml) {
            let mut j = i + 1;
            while j < b.len() && b[j] != c {
                if b[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            let e = (j + 1).min(b.len());
            push(out, &mut plain, i, e, Kind::String);
            i = e;
            continue;
        }
        if c.is_ascii_digit() && (i == 0 || !is_ident(b[i - 1])) {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'.') {
                j += 1;
            }
            push(out, &mut plain, i, j, Kind::Number);
            i = j;
            continue;
        }
        if is_ident(c) && (i == 0 || !is_ident(b[i - 1])) {
            let mut j = i;
            while j < b.len() && is_ident(b[j]) {
                j += 1;
            }
            let word = &line[i..j];
            let kind = if (lang == Language::Rust && RUST.contains(&word))
                || (lang == Language::Toml && (word == "true" || word == "false"))
            {
                Some(Kind::Keyword)
            } else if lang == Language::Rust && word.as_bytes()[0].is_ascii_uppercase() {
                Some(Kind::Type)
            } else {
                None
            };
            if let Some(k) = kind {
                push(out, &mut plain, i, j, k);
            }
            i = j;
            continue;
        }
        i += 1;
        // Skip the rest of a multi-byte character.
        while i < b.len() && !line.is_char_boundary(i) {
            i += 1;
        }
    }
    out.push((plain, b.len(), Kind::Plain));
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}
