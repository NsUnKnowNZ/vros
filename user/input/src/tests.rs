use super::*;

#[test]
fn letters_and_digits() {
    // Linux KEY_A = 30, KEY_Z = 44, KEY_1 = 2, KEY_0 = 11.
    assert_eq!(usage_from_linux(30), Some(0x04));
    assert_eq!(usage_from_linux(44), Some(0x1D));
    assert_eq!(usage_from_linux(2), Some(0x1E));
    assert_eq!(usage_from_linux(11), Some(0x27));
    assert_eq!(usage_from_linux(16), Some(0x14)); // Q
    assert_eq!(usage_from_linux(28), Some(0x28)); // Enter
    assert_eq!(usage_from_linux(240), None);
}

#[test]
fn set1_make_break_and_extended() {
    let mut d = Set1::default();
    assert_eq!(d.feed(0x1E), Some(Event::key(0x04, true))); // A down
    assert_eq!(d.feed(0x9E), Some(Event::key(0x04, false))); // A up
    assert_eq!(d.feed(0xE0), None);
    assert_eq!(d.feed(0x48), Some(Event::key(0x52, true))); // Up arrow
    assert_eq!(d.feed(0xE0), None);
    assert_eq!(d.feed(0xC8), Some(Event::key(0x52, false)));
    assert_eq!(d.feed(0x2D), Some(Event::key(0x1B, true))); // X
}

#[test]
fn event_round_trips() {
    for e in [
        Event::key(0x04, true),
        Event::pointer(123, POINTER_MAX),
        Event::button(2, true, 7, 9).at(123_456_789_012),
    ] {
        let mut b = [0u8; Event::SIZE];
        e.encode(&mut b);
        assert_eq!(Event::decode(&b), e);
    }
    assert!(Event::button(1, true, 0, 0).is_press());
    assert!(!Event::pointer(1, 1).is_press());
    assert!(!Event::key(4, false).is_press());
}

#[test]
fn axes_and_buttons() {
    assert_eq!(scale_axis(0, 0, 32767), 0);
    assert_eq!(scale_axis(32767, 0, 32767), POINTER_MAX);
    assert_eq!(scale_axis(50, 0, 100), POINTER_MAX / 2);
    assert_eq!(scale_axis(-5, 0, 100), 0);
    assert_eq!(scale_axis(500, 0, 100), POINTER_MAX);
    assert_eq!(scale_axis(3, 5, 5), 0);
    assert_eq!(button_from_linux(0x110), Some(1));
    assert_eq!(button_from_linux(0x112), Some(3));
    assert_eq!(button_from_linux(0x113), None);
}
