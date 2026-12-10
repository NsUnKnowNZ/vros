use super::*;

#[test]
fn editing_and_entering() {
    let mut t = Term::new();
    assert_eq!(t.key(0x04, Some('p')), Edit::Line);
    assert_eq!(t.key(0x05, Some('s')), Edit::Line);
    assert_eq!(t.key(0x05, Some('x')), Edit::Line);
    assert_eq!(t.key(BACKSPACE, None), Edit::Line);
    assert_eq!(t.prompt_line(), "$ ps");
    assert_eq!(t.key(0x29, None), Edit::None); // Escape
    assert_eq!(t.key(ENTER, None), Edit::Entered("ps".into()));
    assert_eq!(t.prompt_line(), "$ ");
    assert_eq!(t.key(BACKSPACE, None), Edit::None);
    t.write("a\nb");
    let (rows, cursor) = t.rows(80, 10);
    assert_eq!(rows, ["$ ps", "a", "b", "$ "]);
    assert_eq!(cursor, (2, 3));
}

#[test]
fn wrapping_and_scrolling() {
    let mut t = Term::new();
    t.write("0123456789");
    for c in "abcdefg".chars() {
        t.key(4, Some(c));
    }
    // 4 columns: the output wraps to 3 rows, the prompt "$ abcdefg" to 3.
    let (rows, cursor) = t.rows(4, 4);
    assert_eq!(rows, ["89", "$ ab", "cdef", "g"]);
    assert_eq!(cursor, (1, 3));
    t.clear();
    let (rows, _) = t.rows(4, 4);
    assert_eq!(rows, ["$ ab", "cdef", "g"]);
}

#[test]
fn keeps_a_bounded_history() {
    let mut t = Term::new();
    for i in 0..(KEEP + 10) {
        t.write(&alloc::format!("{i}"));
    }
    assert_eq!(t.lines.len(), KEEP);
    assert_eq!(t.lines[0], "10");
}

#[test]
fn paste_adds_the_first_line_to_the_input() {
    let mut t = Term::new();
    t.key(0x04, Some('a'));
    t.paste("b c\td\nnext line");
    assert_eq!(t.input(), "ab cd");
    assert_eq!(t.prompt_line(), alloc::format!("{PROMPT}ab cd"));
}
