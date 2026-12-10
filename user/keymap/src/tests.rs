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

const RO: &str = include_str!("../../../system/keymaps/ro.toml");
const RU: &str = include_str!("../../../system/keymaps/ru.toml");

/// Types `keys` (usage, modifiers) and collects the characters.
fn typed(k: &Keymap, keys: &[(u16, u8)]) -> String {
    keys.iter().filter_map(|&(u, m)| k.char_of(u, m)).collect()
}

#[test]
fn ro_keymap_types_romanian_and_altgr_brackets() {
    let k = Keymap::parse(RO).unwrap();
    assert!(k.has_altgr());
    const S: u8 = modifier::SHIFT;
    const G: u8 = modifier::ALTGR;
    // "școală" = s ; c o a l [ ... with ș on ; and ă on [.
    let word = [
        (0x33, 0),
        (0x06, 0),
        (0x12, 0),
        (0x04, 0),
        (0x0F, 0),
        (0x2F, 0),
    ];
    assert_eq!(typed(&k, &word), "școală");
    assert_eq!(k.char_of(0x34, S), Some('Ț'));
    assert_eq!(k.char_of(0x30, 0), Some('î'));
    assert_eq!(k.char_of(0x31, S), Some('Â'));
    assert_eq!(k.char_of(0x35, 0), Some('„'));
    assert_eq!(k.char_of(0x35, S), Some('”'));
    assert_eq!(k.char_of(0x2F, G), Some('['));
    assert_eq!(k.char_of(0x30, G | S), Some('}'));
    assert_eq!(k.char_of(0x08, G), Some('€'));
    assert_eq!(k.char_of(0x36, G | S), Some('«'));
    assert_eq!(k.char_of(0x04, G), None, "AltGr+a types nothing");
    assert_eq!(
        k.char_of(0x2F, modifier::ALT),
        None,
        "Left Alt is a command"
    );
}

#[test]
fn ru_keymap_types_cyrillic() {
    let k = Keymap::parse(RU).unwrap();
    assert!(!k.has_altgr());
    // "Привет": Shift+g, h, b, d, t, n on a Latin-labelled keyboard.
    let word = [
        (0x0A, modifier::SHIFT),
        (0x0B, 0),
        (0x05, 0),
        (0x07, 0),
        (0x17, 0),
        (0x11, 0),
    ];
    assert_eq!(typed(&k, &word), "Привет");
    assert_eq!(k.char_of(0x35, 0), Some('ё'));
    assert_eq!(k.char_of(0x20, modifier::SHIFT), Some('№'));
    assert_eq!(k.char_of(0x38, modifier::SHIFT), Some(','));
}

#[test]
fn right_alt_is_altgr_only_on_altgr_keymaps() {
    let ro = Keymap::parse(RO).unwrap();
    let us = Keymap::parse(US).unwrap();
    let mut m = Modifiers::default();
    m.update(0xE6, true); // Right Alt
    assert_eq!(ro.modifiers(&m), modifier::ALTGR);
    assert_eq!(us.modifiers(&m), modifier::ALT);
    m.update(0xE2, true); // and Left Alt: Alt
    assert_eq!(ro.modifiers(&m), modifier::ALT);
}

#[test]
fn levels_may_come_from_several_runs_but_once_each() {
    let two = "name = \"x\"\n[[run]]\nfrom = 4\nplain = \"a\"\n[[run]]\nfrom = 4\naltgr = \"b\"\n";
    let k = Keymap::parse(two).unwrap();
    assert_eq!(k.char_of(4, 0), Some('a'));
    assert_eq!(k.char_of(4, modifier::SHIFT), None);
    assert_eq!(k.char_of(4, modifier::ALTGR), Some('b'));
    assert!(Keymap::parse("name = \"x\"\n[[run]]\nfrom = 4\n").is_err());
}
