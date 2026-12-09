use super::*;

const US: &str = include_str!("../../../system/keymaps/us.toml");

#[test]
fn us_keymap() {
    let k = Keymap::parse(US).unwrap();
    assert_eq!(k.name, "us");
    assert_eq!(k.char_of(0x04, 0), Some('a'));
    assert_eq!(k.char_of(0x04, modifier::SHIFT), Some('A'));
    assert_eq!(k.char_of(0x1D, 0), Some('z'));
    assert_eq!(k.char_of(0x1E, modifier::SHIFT), Some('!'));
    assert_eq!(k.char_of(0x27, 0), Some('0'));
    assert_eq!(k.char_of(0x2C, 0), Some(' '));
    assert_eq!(k.char_of(0x38, modifier::SHIFT), Some('?'));
    assert_eq!(k.char_of(0x34, 0), Some('\''));
    assert_eq!(k.char_of(0x34, modifier::SHIFT), Some('"'));
    assert_eq!(k.char_of(0x04, modifier::SUPER), None);
    assert_eq!(k.char_of(0x04, modifier::CTRL | modifier::SHIFT), None);
    assert_eq!(k.char_of(0x28, 0), None); // Enter types no character
}

#[test]
fn bad_keymaps() {
    assert!(
        Keymap::parse("name = \"x\"\n[[run]]\nfrom = 4\nplain = \"ab\"\nshift = \"A\"\n").is_err()
    );
    assert!(
        Keymap::parse(
            "name = \"x\"\n[[run]]\nfrom = 4\nplain = \"a\"\nshift = \"A\"\n[[run]]\nfrom = 4\nplain = \"b\"\nshift = \"B\"\n"
        )
        .is_err()
    );
    assert!(
        Keymap::parse("name = \"x\"\n[[run]]\nfrom = 4\nplain = \"a\"\nshift = \"A\"\nextra = 1\n")
            .is_err()
    );
}

#[test]
fn modifiers_left_and_right() {
    let mut m = Modifiers::default();
    assert!(!m.update(0x04, true));
    assert!(m.update(0xE1, true)); // left Shift
    assert!(m.update(0xE5, true)); // right Shift
    assert!(m.update(0xE1, false));
    assert_eq!(m.bits(), modifier::SHIFT);
    m.update(0xE5, false);
    m.update(0xE7, true); // right Super
    m.update(0xE0, true); // left Ctrl
    assert_eq!(m.bits(), modifier::SUPER | modifier::CTRL);
}

#[test]
fn repeat_timing() {
    let mut r = Repeat::default();
    r.press(0xE1, 0);
    assert_eq!(r.deadline(), None); // modifiers do not repeat
    r.press(0x04, 1_000);
    assert_eq!(r.due(1_000 + REPEAT_DELAY_NS - 1), None);
    assert_eq!(r.due(1_000 + REPEAT_DELAY_NS), Some(0x04));
    assert_eq!(
        r.deadline(),
        Some(1_000 + REPEAT_DELAY_NS + REPEAT_INTERVAL_NS)
    );
    // Late by much: the next is due one interval from now at the latest.
    let now = 10_000_000_000;
    assert_eq!(r.due(now), Some(0x04));
    assert!(r.deadline().unwrap() >= now - REPEAT_INTERVAL_NS);
    r.release(0x05); // another key: no change
    assert!(r.deadline().is_some());
    r.release(0x04);
    assert_eq!(r.deadline(), None);
    assert_eq!(r.due(u64::MAX), None);
}
