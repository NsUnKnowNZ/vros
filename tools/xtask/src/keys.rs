//! The apps' keys agree (docs/plans/M18.md step 7), checked by `cargo
//! xtask lint`: every everyday app lists its keys in a `HELP` table (the
//! card `F1` shows), and this reads the tables from the sources.
//!
//! - Every app has `F1` (the card) and `Ctrl+Q` (closing it).
//! - A chord means the same in every app that lists it: `Ctrl+C` copies
//!   everywhere, `Ctrl+F` finds, and so on ([`MEANINGS`]).
//! - No app takes a `Super` key: those are the system's
//!   (`ui/shell/src/keys.rs`).
//! - Keys are spelled one way (`Esc`, not `Escape`).

use crate::{Result, root};

/// The apps whose tables are read.
const APPS: [&str; 4] = ["edit", "files", "view", "web"];
/// Chords every app has.
const EVERYWHERE: [&str; 2] = ["F1", "Ctrl+Q"];
/// What a chord means wherever it is listed: one of these words is in
/// the row's text.
const MEANINGS: [(&str, &[&str]); 10] = [
    ("F1", &["card"]),
    ("Ctrl+Q", &["close"]),
    ("Ctrl+C", &["copy"]),
    ("Ctrl+X", &["cut"]),
    ("Ctrl+V", &["paste"]),
    ("Ctrl+F", &["find"]),
    ("Ctrl+S", &["save"]),
    ("Ctrl+O", &["open"]),
    ("Ctrl+Z", &["undo"]),
    ("F5", &["again"]),
];
/// Spellings not used, and the one that is.
const SPELLED: [(&str, &str); 6] = [
    ("Escape", "Esc"),
    ("Return", "Enter"),
    ("PgUp", "Page Up"),
    ("PgDn", "Page Down"),
    ("Ctrl-", "Ctrl+"),
    ("Control+", "Ctrl+"),
];

/// The rows of the `HELP` table in `source`: keys and what they do.
pub fn help_rows(source: &str) -> Option<Vec<(String, String)>> {
    let start = source.find("const HELP: &[(&str, &str)] = &[")?;
    let body = &source[start..];
    let body = &body[..body.find("\n];")?];
    // The string literals in order, two to a row.
    let mut strings = Vec::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut s = String::new();
        loop {
            match chars.next()? {
                '\\' => s.push(chars.next()?),
                '"' => break,
                c => s.push(c),
            }
        }
        strings.push(s);
    }
    if strings.len() % 2 != 0 {
        return None;
    }
    let mut rows = Vec::new();
    let mut it = strings.into_iter();
    while let (Some(keys), Some(what)) = (it.next(), it.next()) {
        rows.push((keys, what));
    }
    Some(rows)
}

/// Whether `keys` (a row's first column: alternatives two spaces apart)
/// lists `chord`.
fn lists(keys: &str, chord: &str) -> bool {
    keys.split("  ").any(|k| k.trim() == chord)
}

/// What is wrong with the tables (`app`, its rows), one line each.
pub fn problems(tables: &[(&str, Vec<(String, String)>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (app, rows) in tables {
        for chord in EVERYWHERE {
            if !rows.iter().any(|(k, _)| lists(k, chord)) {
                out.push(format!("{app}: no row for {chord}"));
            }
        }
        for (keys, what) in rows {
            for (chord, words) in MEANINGS {
                let text = what.to_ascii_lowercase();
                if lists(keys, chord) && !words.iter().any(|w| text.contains(w)) {
                    out.push(format!(
                        "{app}: {chord} is \"{what}\"; everywhere else it is: {}",
                        words.join(" or ")
                    ));
                }
            }
            if keys.contains("Super") {
                out.push(format!(
                    "{app}: \"{keys}\" takes a Super key (the system's)"
                ));
            }
            for (not, but) in SPELLED {
                if keys.contains(not) {
                    out.push(format!("{app}: \"{keys}\": write {but}, not {not}"));
                }
            }
        }
    }
    out
}

/// Reads the apps' tables and checks them.
pub fn check() -> Result<()> {
    let mut tables = Vec::new();
    for app in APPS {
        let path = root()
            .join("packages")
            .join(app)
            .join("src")
            .join("main.rs");
        let source = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let rows = help_rows(&source)
            .ok_or_else(|| format!("{}: no HELP table that can be read", path.display()))?;
        tables.push((app, rows));
    }
    let found = problems(&tables);
    if found.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the apps' keys disagree:\n  {}",
            found.join("\n  ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, w)| (k.to_string(), w.to_string()))
            .collect()
    }

    #[test]
    fn a_table_is_read_from_source_and_disagreements_are_named() {
        let source = "x\nconst HELP: &[(&str, &str)] = &[\n    (\"F1  ?\", \"this card\"),\n    (\n        \"q  Ctrl+Q\",\n        \"close \\\"it\\\"\",\n    ),\n];\nrest";
        let read = help_rows(source).unwrap();
        assert_eq!(
            read,
            rows(&[("F1  ?", "this card"), ("q  Ctrl+Q", "close \"it\"")])
        );
        assert!(problems(&[("a", read)]).is_empty());
        let bad = rows(&[
            ("F1", "this card"),
            ("Ctrl+C", "close"),
            ("Escape", "back"),
            ("Super+K", "kill"),
        ]);
        assert_eq!(
            problems(&[("b", bad)]),
            [
                "b: no row for Ctrl+Q",
                "b: Ctrl+C is \"close\"; everywhere else it is: copy",
                "b: \"Escape\": write Esc, not Escape",
                "b: \"Super+K\" takes a Super key (the system's)",
            ]
        );
    }
}
