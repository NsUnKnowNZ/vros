use super::model::*;

fn spans(m: &Model, t: usize) -> alloc::vec::Vec<(u32, u32, u32)> {
    m.tasks[t]
        .windows
        .iter()
        .map(|w| (w.id.0, w.col, w.span))
        .collect()
}

#[test]
fn new_windows_take_free_columns_then_halve_the_focused() {
    let mut m = Model::new(12);
    let a = m.open(0, "a");
    assert_eq!(spans(&m, 0), [(1, 0, 12)]);
    let b = m.open(0, "b");
    assert_eq!(spans(&m, 0), [(1, 0, 6), (2, 6, 6)]);
    assert_eq!(m.focused(), Some(b));
    let _c = m.open(0, "c");
    assert_eq!(spans(&m, 0), [(1, 0, 6), (2, 6, 3), (3, 9, 3)]);
    m.focus(a);
    assert!(m.resize(-1));
    assert_eq!(spans(&m, 0), [(1, 0, 5), (2, 6, 3), (3, 9, 3)]);
    // The free column goes to the next new window.
    let d = m.open(0, "d");
    assert_eq!(m.window(d).map(|w| (w.col, w.span)), Some((5, 1)));
}

#[test]
fn widening_takes_free_then_neighbour_columns() {
    let mut m = Model::new(12);
    m.open(0, "a");
    let b = m.open(0, "b");
    m.focus(b);
    assert!(m.resize(-1)); // b: 6..11, column 11 free
    assert!(m.resize(1)); // back
    assert_eq!(spans(&m, 0), [(1, 0, 6), (2, 6, 6)]);
    assert!(m.move_focus(Dir::Left));
    assert!(m.resize(1)); // a takes one from b
    assert_eq!(spans(&m, 0), [(1, 0, 7), (2, 7, 5)]);
}

#[test]
fn focus_and_window_moves() {
    let mut m = Model::new(12);
    let a = m.open(0, "a");
    let b = m.open(0, "b");
    assert!(!m.move_focus(Dir::Right));
    assert!(m.move_focus(Dir::Left));
    assert_eq!(m.focused(), Some(a));
    assert!(m.resize(1));
    // a (0, 7), b (7, 5): swapping keeps the union, widths travel.
    assert!(m.move_window(Dir::Right));
    assert_eq!(spans(&m, 0), [(2, 0, 5), (1, 5, 7)]);
    assert_eq!(m.focused(), Some(a));
    assert_eq!(m.mru.first(), Some(&a));
    assert!(m.close(a));
    assert_eq!(m.focused(), Some(b));
}

#[test]
fn tasks_and_moving_windows_between_them() {
    let mut m = Model::new(12);
    let a = m.open(0, "term");
    assert_eq!(m.new_task(), 1);
    assert_eq!(m.tasks[1].name, "task 2");
    assert_eq!(m.tasks[1].hue, 1);
    assert!(m.switch(0));
    assert_eq!(m.move_to_task(1), Some(a));
    assert!(m.tasks[0].windows.is_empty());
    assert_eq!(m.tasks[0].focus, None);
    assert_eq!(spans(&m, 1), [(1, 0, 12)]);
    assert_eq!(m.tasks[1].focus, Some(a));
    assert_eq!(m.current, 0);
    assert!(!m.switch(5));
    m.focus(a);
    assert_eq!(m.current, 1);
}
