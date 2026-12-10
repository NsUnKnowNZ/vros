//! The system's keys (DESIGN.md §6.2; docs/plans/M18.md §4): one table
//! that both decides what a `Super` combination does and is what holding
//! `Super` shows, so the list on screen cannot name a key that does
//! nothing or miss one that does something.

use crate::model::Dir;
use crate::usage;

/// What a `Super` combination does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Opens or closes the Command surface.
    Command,
    /// A terminal in the current task.
    Terminal,
    Switcher,
    Close,
    Focus(Dir),
    Move(Dir),
    Narrow,
    Widen,
    /// Switches to task `n` (from 0).
    Task(usize),
    /// Moves the focused window to task `n` (from 0).
    ToTask(usize),
    NewTask,
    NextOutput,
    /// Latches the Lens.
    Inspect,
    /// The focused window's log.
    Log,
    Lock,
}

/// Which heading a key is listed under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Start,
    Windows,
    Tasks,
    System,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::Start => "START",
            Group::Windows => "WINDOWS",
            Group::Tasks => "TASKS",
            Group::System => "SYSTEM",
        }
    }
}

/// One line of the table.
pub struct Binding {
    /// The keys as shown.
    pub keys: &'static str,
    /// What they do, in a few words.
    pub what: &'static str,
    pub group: Group,
    /// The keys pressed with `Super` (none: holding `Super` itself).
    usages: &'static [u16],
    /// With `Shift` or without.
    shift: bool,
    make: fn(u16) -> Action,
}

const DIGITS: &[u16] = &[
    usage::ONE,
    usage::ONE + 1,
    usage::ONE + 2,
    usage::ONE + 3,
    usage::ONE + 4,
    usage::ONE + 5,
    usage::ONE + 6,
    usage::ONE + 7,
    usage::NINE,
];

macro_rules! key {
    ($keys:literal, $what:literal, $group:ident, [$($u:expr),*], $shift:literal, $make:expr) => {
        Binding {
            keys: $keys,
            what: $what,
            group: Group::$group,
            usages: &[$($u),*],
            shift: $shift,
            make: $make,
        }
    };
}

/// Every key the system takes, in the order shown.
pub const BINDINGS: &[Binding] = &[
    key!(
        "Super+Space",
        "Command: start, find, run",
        Start,
        [usage::SPACE],
        false,
        |_| Action::Command
    ),
    key!(
        "Super+Enter",
        "Terminal",
        Start,
        [usage::ENTER],
        false,
        |_| Action::Terminal
    ),
    key!(
        "Super+Tab",
        "Switch window",
        Windows,
        [usage::TAB],
        false,
        |_| Action::Switcher
    ),
    key!(
        "Super+W",
        "Close window",
        Windows,
        [usage::W],
        false,
        |_| Action::Close
    ),
    key!(
        "Super+H or Left",
        "Focus the window to the left",
        Windows,
        [usage::H, usage::LEFT],
        false,
        |_| { Action::Focus(Dir::Left) }
    ),
    key!(
        "Super+L or Right",
        "Focus the window to the right",
        Windows,
        [usage::L, usage::RIGHT],
        false,
        |_| { Action::Focus(Dir::Right) }
    ),
    key!(
        "Super+Shift+H or Left",
        "Move the window left",
        Windows,
        [usage::H, usage::LEFT],
        true,
        |_| { Action::Move(Dir::Left) }
    ),
    key!(
        "Super+Shift+L or Right",
        "Move the window right",
        Windows,
        [usage::L, usage::RIGHT],
        true,
        |_| { Action::Move(Dir::Right) }
    ),
    key!(
        "Super+[",
        "Narrow the window",
        Windows,
        [usage::LEFT_BRACKET],
        false,
        |_| Action::Narrow
    ),
    key!(
        "Super+]",
        "Widen the window",
        Windows,
        [usage::RIGHT_BRACKET],
        false,
        |_| Action::Widen
    ),
    Binding {
        keys: "Super+1 to 9",
        what: "Go to a task",
        group: Group::Tasks,
        usages: DIGITS,
        shift: false,
        make: |u| Action::Task(usize::from(u - usage::ONE)),
    },
    Binding {
        keys: "Super+Shift+1 to 9",
        what: "Move the window to a task",
        group: Group::Tasks,
        usages: DIGITS,
        shift: true,
        make: |u| Action::ToTask(usize::from(u - usage::ONE)),
    },
    key!("Super+N", "New task", Tasks, [usage::N], false, |_| {
        Action::NewTask
    }),
    key!("Super+O", "Next display", Tasks, [usage::O], false, |_| {
        Action::NextOutput
    }),
    key!(
        "Super (hold)",
        "What runs, and these keys",
        System,
        [],
        false,
        |_| Action::Inspect
    ),
    key!(
        "Super+I",
        "Inspect: stop, pause or limit what runs",
        System,
        [usage::I],
        false,
        |_| Action::Inspect
    ),
    key!(
        "Super+`",
        "Log of the focused window",
        System,
        [usage::GRAVE],
        false,
        |_| Action::Log
    ),
    key!(
        "Super+Escape",
        "Lock",
        System,
        [usage::ESCAPE],
        false,
        |_| Action::Lock
    ),
];

/// What `Super` with the key `u` does. Keys listed without `Shift` also
/// work with it, unless the same key has a line with `Shift`.
pub fn action(u: u16, shift: bool) -> Option<Action> {
    let find = |shift: bool| {
        BINDINGS
            .iter()
            .find(|b| b.shift == shift && b.usages.contains(&u))
    };
    find(shift).or_else(|| find(false)).map(|b| (b.make)(u))
}

/// The keys that do `action`, as shown (the first line that names it).
pub fn keys_for(action: Action) -> Option<&'static str> {
    BINDINGS
        .iter()
        .find(|b| b.usages.first().is_some_and(|&u| (b.make)(u) == action))
        .map(|b| b.keys)
}

/// The first things to know, shown once at the first start and by
/// `vros welcome`. The keys named come from the table.
pub fn welcome() -> alloc::vec::Vec<alloc::string::String> {
    let key = |a: Action| keys_for(a).unwrap_or("");
    alloc::vec![
        alloc::string::String::from("Welcome to VROS. Five things to know:"),
        alloc::format!(
            "{}  opens this: type a name to start or find anything",
            key(Action::Command)
        ),
        alloc::string::String::from("Hold Super  shows what runs, and every key"),
        alloc::format!("{}  opens a terminal", key(Action::Terminal)),
        alloc::format!("{}  closes the window in front", key(Action::Close)),
        alloc::format!(
            "{}  locks the screen, once `vros password` has set one",
            key(Action::Lock)
        ),
    ]
}

/// The table as shown: a heading where the group changes, then the keys
/// and what they do.
pub fn lines() -> impl Iterator<Item = (Option<&'static str>, &'static str, &'static str)> {
    BINDINGS.iter().enumerate().map(|(i, b)| {
        let first = i == 0 || BINDINGS[i - 1].group != b.group;
        (first.then(|| b.group.label()), b.keys, b.what)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every line's keys lead to that line's action (none is hidden
    /// behind an earlier line), and only the hold has no key.
    #[test]
    fn every_listed_key_does_what_its_line_says() {
        for (i, b) in BINDINGS.iter().enumerate() {
            assert_eq!(b.usages.is_empty(), b.keys == "Super (hold)", "{}", b.keys);
            for &u in b.usages {
                assert_eq!(action(u, b.shift), Some((b.make)(u)), "{}", b.keys);
                let owner = BINDINGS
                    .iter()
                    .position(|o| o.shift == b.shift && o.usages.contains(&u));
                assert_eq!(owner, Some(i), "{} is also listed earlier", b.keys);
            }
            assert!(!b.what.is_empty() && b.keys.starts_with("Super"));
        }
        assert_eq!(action(usage::A, false), None);
        // Shift does not stop a key that has no line of its own with it.
        assert_eq!(action(usage::W, true), Some(Action::Close));
        assert_eq!(action(usage::ONE + 2, true), Some(Action::ToTask(2)));
        assert_eq!(lines().filter(|l| l.0.is_some()).count(), 4);
    }
}
