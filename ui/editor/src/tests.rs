use super::*;
use syntax::{Kind, Language, spans};

fn typed(e: &mut Editor, keys: &str) {
    for c in keys.chars() {
        let k = match c {
            '\u{1b}' => Key::Escape,
            '\n' => Key::Enter,
            '\u{8}' => Key::Backspace,
            c => Key::Char(c),
        };
        e.key(k);
    }
}

fn file(text: &str) -> Editor {
    let mut e = Editor::new();
    e.load("a.txt", text);
    e
}

#[test]
fn insert_and_escape() {
    let mut e = Editor::new();
    typed(&mut e, "ihello\nworld\u{1b}");
    typed(&mut e, "u");
    assert_eq!(e.lines, [""]);
    e.key(Key::Ctrl('r'));
    assert_eq!(e.lines, ["hello", "world"]);
    assert_eq!((e.row, e.col), (1, 4));
    assert!(e.modified);
    assert_eq!(e.mode, Mode::Normal);
}

#[test]
fn enter_keeps_indent_and_backspace_joins() {
    let mut e = file("    fn a() {");
    typed(&mut e, "A\nx\u{1b}");
    assert_eq!(e.lines, ["    fn a() {", "    x"]);
    typed(&mut e, "I\u{8}\u{8}\u{8}\u{8}\u{8}\u{1b}");
    assert_eq!(e.lines, ["    fn a() {x"]);
}

#[test]
fn delete_yank_put_and_undo() {
    let mut e = file("one\ntwo\nthree\nfour");
    typed(&mut e, "j2dd");
    assert_eq!(e.lines, ["one", "four"]);
    typed(&mut e, "P");
    assert_eq!(e.lines, ["one", "two", "three", "four"]);
    typed(&mut e, "uu");
    assert_eq!(e.lines, ["one", "two", "three", "four"]);
    e.key(Key::Ctrl('r'));
    assert_eq!(e.lines, ["one", "four"]);
    typed(&mut e, "ggyyGp");
    assert_eq!(e.lines, ["one", "four", "one"]);
    typed(&mut e, "ggx");
    assert_eq!(e.lines[0], "ne");
    typed(&mut e, "$p");
    assert_eq!(e.lines[0], "neo");
}

#[test]
fn words_and_dw() {
    let mut e = file("let total = a + b;\nnext");
    typed(&mut e, "w");
    assert_eq!(e.col, 4);
    typed(&mut e, "dw");
    assert_eq!(e.lines[0], "let = a + b;");
    typed(&mut e, "e");
    assert_eq!(e.col, 6);
    typed(&mut e, "$b");
    assert_eq!(e.col, 10);
    typed(&mut e, "w");
    assert_eq!(e.col, 11);
    typed(&mut e, "w");
    assert_eq!((e.row, e.col), (1, 0));
    typed(&mut e, "b");
    assert_eq!((e.row, e.col), (0, 11));
}

#[test]
fn search_wraps_and_goes_back() {
    let mut e = file("alpha\nbeta\nalphabet\ngamma");
    typed(&mut e, "/alpha\n");
    assert_eq!((e.row, e.col), (2, 0));
    typed(&mut e, "n");
    assert_eq!((e.row, e.col), (0, 0));
    assert_eq!(e.message, "search wrapped around");
    typed(&mut e, "N");
    assert_eq!(e.row, 2);
    typed(&mut e, "/zeta\n");
    assert_eq!(e.message, "not found: zeta");
}

#[test]
fn commands() {
    let mut e = Editor::new();
    typed(&mut e, "ix\u{1b}");
    let run = |e: &mut Editor, s: &str| {
        typed(e, ":");
        let mut last = Action::None;
        for c in s.chars() {
            last = e.key(Key::Char(c));
        }
        let _ = last;
        e.key(Key::Enter)
    };
    assert_eq!(run(&mut e, "w"), Action::None);
    assert_eq!(e.message, "no file name: :w NAME");
    assert_eq!(run(&mut e, "q"), Action::None);
    assert!(e.message.starts_with("unsaved changes"));
    assert_eq!(
        run(&mut e, "w notes.txt"),
        Action::Write("notes.txt".into())
    );
    e.written("notes.txt", 2);
    assert!(!e.modified);
    assert_eq!(e.file.as_deref(), Some("notes.txt"));
    assert_eq!(run(&mut e, "q"), Action::Quit);
    assert_eq!(run(&mut e, "e other.md"), Action::Open("other.md".into()));
    assert_eq!(run(&mut e, "wq"), Action::WriteQuit("notes.txt".into()));
    assert_eq!(e.text(), "x\n");
}

#[test]
fn counts_and_goto() {
    let mut e = file("1\n2\n3\n4\n5\n6");
    typed(&mut e, "3j");
    assert_eq!(e.row, 3);
    typed(&mut e, "2G");
    assert_eq!(e.row, 1);
    typed(&mut e, "G");
    assert_eq!(e.row, 5);
    typed(&mut e, ":3\n");
    assert_eq!(e.row, 2);
    typed(&mut e, "J");
    assert_eq!(e.lines[2], "3 4");
}

#[test]
fn utf8_is_counted_in_characters() {
    let mut e = file("héllo wörld");
    typed(&mut e, "wx");
    assert_eq!(e.lines[0], "héllo örld");
    typed(&mut e, "0lx");
    assert_eq!(e.lines[0], "hllo örld");
}

#[test]
fn rust_colours() {
    let line = r#"    let n = foo("a\"b", 42); // done"#;
    let s = spans(Language::Rust, line);
    let kind_of = |text: &str| {
        let at = line.find(text).unwrap();
        s.iter().find(|(a, b, _)| *a <= at && at < *b).unwrap().2
    };
    assert_eq!(kind_of("let"), Kind::Keyword);
    assert_eq!(kind_of("foo"), Kind::Plain);
    assert_eq!(kind_of("\"a"), Kind::String);
    assert_eq!(kind_of("42"), Kind::Number);
    assert_eq!(kind_of("// done"), Kind::Comment);
    // The pieces cover the line in order.
    let mut at = 0;
    for (a, b, _) in &s {
        assert_eq!(*a, at);
        at = *b;
    }
    assert_eq!(at, line.len());
}

#[test]
fn toml_and_markdown_colours() {
    let s = spans(Language::Toml, "name = \"vros\" # the name");
    assert_eq!(s[0], (0, 5, Kind::Type));
    assert!(s.iter().any(|x| x.2 == Kind::String));
    assert_eq!(s.last().unwrap().2, Kind::Comment);
    assert_eq!(spans(Language::Toml, "[package]")[0].2, Kind::Type);
    assert_eq!(spans(Language::Markdown, "## Title")[0].2, Kind::Heading);
    let m = spans(Language::Markdown, "run `cargo` now");
    assert_eq!(m[1], (4, 11, Kind::String));
    assert_eq!(Language::of("a/b/main.rs"), Language::Rust);
}

#[test]
fn yanks_are_text_for_a_clipboard_and_clipboard_text_is_put() {
    let mut e = file("one two\nthree");
    assert_eq!(e.copied(), None);
    typed(&mut e, "yy");
    assert_eq!(e.copied().as_deref(), Some("one two\n"));
    assert_eq!(e.copied(), None, "once per yank");
    typed(&mut e, "dw");
    assert_eq!(e.copied().as_deref(), Some("one "));
    // With a clipboard, p asks first; the app gives the text and puts.
    e.clipboard = true;
    assert_eq!(e.key(Key::Char('p')), Action::Paste(true));
    assert_eq!(e.lines, ["two", "three"], "nothing put yet");
    e.take_text("https://example.com/");
    e.put(false);
    assert_eq!(e.lines, ["https://example.com/two", "three"]);
    assert_eq!(e.copied(), None, "taking text is not a yank");
    // Text with line breaks is put as whole lines.
    assert_eq!(e.key(Key::Char('P')), Action::Paste(false));
    e.take_text("a\nb\n");
    e.put(true);
    assert_eq!(e.lines, ["https://example.com/two", "a", "b", "three"]);
    // Nothing in the clipboard: the editor's own register is put.
    typed(&mut e, "Gyy");
    assert_eq!(e.key(Key::Char('p')), Action::Paste(true));
    e.take_text("");
    e.put(true);
    assert_eq!(e.lines.last().unwrap(), "three");
    assert_eq!(e.lines.len(), 5);
}

#[test]
fn the_ordinary_keys_work_in_every_mode() {
    // Ctrl+S with a name writes; without one it asks for it.
    let mut e = file("one");
    typed(&mut e, "ix");
    assert_eq!(e.key(Key::Ctrl('s')), Action::Write("a.txt".into()));
    assert_eq!(e.mode, Mode::Insert, "typing goes on after a save");
    let mut e = Editor::new();
    typed(&mut e, "ihello");
    assert_eq!(e.key(Key::Ctrl('s')), Action::None);
    assert_eq!(e.mode, Mode::Command("w ".into()));
    typed(&mut e, "notes.txt");
    assert_eq!(e.key(Key::Enter), Action::Write("notes.txt".into()));
    // Ctrl+Q: asks once when there are unsaved changes.
    assert_eq!(e.key(Key::Ctrl('q')), Action::None);
    assert!(e.message.contains("unsaved"), "{}", e.message);
    assert_eq!(e.key(Key::Ctrl('q')), Action::Quit);
    e.key(Key::Ctrl('q'));
    typed(&mut e, "j");
    assert_eq!(
        e.key(Key::Ctrl('q')),
        Action::None,
        "another key in between asks again"
    );
    e.written("notes.txt", 6);
    assert_eq!(e.key(Key::Ctrl('q')), Action::Quit);
    // Ctrl+Z goes back a line at a time while typing; u the whole stay.
    let mut e = Editor::new();
    typed(&mut e, "ione\ntwo\nthree");
    e.key(Key::Ctrl('z'));
    assert_eq!(e.lines, ["one", "two"]);
    assert_eq!(e.mode, Mode::Insert);
    typed(&mut e, "!");
    assert_eq!(e.lines, ["one", "two!"]);
    e.key(Key::Ctrl('z'));
    assert_eq!(e.lines, ["one", "two"]);
    e.key(Key::Ctrl('y'));
    assert_eq!(e.lines, ["one", "two!"]);
    typed(&mut e, "\u{1b}u");
    assert_eq!(e.lines, ["one", "two"]);
    typed(&mut e, "u");
    assert_eq!(e.lines, [""], "u undoes the whole stay in insert mode");
    // Ctrl+F searches, Ctrl+C / Ctrl+X take the line, Ctrl+V asks for
    // the clipboard; without one the line comes back.
    let mut e = file("alpha\nbeta\ngamma");
    e.key(Key::Ctrl('f'));
    typed(&mut e, "gam\n");
    assert_eq!((e.row, e.col), (2, 0));
    e.key(Key::Ctrl('x'));
    assert_eq!(e.lines, ["alpha", "beta"]);
    assert_eq!(e.copied().as_deref(), Some("gamma\n"));
    assert_eq!(e.key(Key::Ctrl('v')), Action::PasteHere);
    e.insert_register();
    assert_eq!(e.lines, ["alpha", "gamma", "beta"]);
    // Clipboard text goes in at the cursor, lines and all.
    let mut e = file("ab");
    typed(&mut e, "a");
    e.insert_text("1\r\n2");
    assert_eq!(e.lines, ["a1", "2b"]);
    assert_eq!((e.row, e.col), (1, 1));
    typed(&mut e, "\u{1b}u");
    assert_eq!(e.lines, ["ab"]);
}

#[test]
fn the_mouse_places_the_cursor_and_the_wheel_moves_the_view() {
    let text: Vec<String> = (1..=100).map(|n| format!("line {n}")).collect();
    let mut e = file(&text.join("\n"));
    e.click(4, 2);
    assert_eq!((e.row, e.col), (4, 2));
    e.click(4, 99);
    assert_eq!((e.row, e.col), (4, 5), "past the end: the last character");
    e.click(500, 0);
    assert_eq!(e.row, 99);
    e.click(0, 0);
    e.scroll(20);
    e.wheel(30, 20);
    assert_eq!(e.top, 30);
    assert_eq!(e.row, 30, "the cursor came along");
    e.wheel(-500, 20);
    assert_eq!((e.top, e.row), (0, 19));
    e.wheel(500, 20);
    assert_eq!(e.top, 99);
    // A click while a : line is typed drops the line.
    typed(&mut e, ":w");
    e.click(3, 0);
    assert_eq!(e.mode, Mode::Normal);
}
