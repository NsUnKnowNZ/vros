//! The Command surface's content (DESIGN.md §6.3; M6 step 7, M7 step 7):
//! the apps it offers (`system/apps.toml`, in the boot archive as
//! `etc/apps.toml`) and the results for what was typed, grouped APP then
//! TASK; a typed `vros ...` line (run as it is), `why <name>` (processes
//! by name; Enter shows how one came to run), `:services` (the
//! supervisor's services; Enter turns one off or on), `:` settings
//! (Enter puts the command that sets one in the input, to edit and run;
//! M13) and `/` paths (files:
//! the directory named so far, filtered by the part after the last `/`;
//! Enter opens a directory; M11).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde::Deserialize;

/// An app the Command surface can start.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub name: String,
    /// One line on what it is.
    #[serde(default)]
    pub description: String,
    /// Its program in the boot archive.
    pub image: String,
    /// The capabilities the shell gives it (only ones the shell knows).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// An installed package's app with a window (M16): its program comes
    /// from the store, not the boot archive (`image` is unused).
    #[serde(skip)]
    pub store: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    app: Vec<App>,
}

/// The apps in an apps file, or what is wrong with it.
pub fn parse_apps(text: &str) -> Result<Vec<App>, String> {
    toml::from_str::<File>(text)
        .map(|f| f.app)
        .map_err(|e| e.to_string())
}

/// A result's group (shown as a small heading).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    App,
    Task,
    Command,
    Process,
    Service,
    File,
    Panel,
    Setting,
    Action,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::App => "APP",
            Group::Task => "TASK",
            Group::Command => "COMMAND",
            Group::Process => "PROCESS",
            Group::Service => "SERVICE",
            Group::File => "FILE",
            Group::Panel => "PANEL",
            Group::Setting => "SETTING",
            Group::Action => "ACTION",
        }
    }
}

/// One result: an app (index in the apps list), a task (its number), the
/// typed `vros` line, a window's app (for `why`), or a service (index in
/// the list the host gave).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    App(usize),
    Task(usize),
    Line,
    Why(crate::model::WinId),
    Service(usize),
    /// An entry of the directory listed (index in it).
    File(usize),
    /// A setting (index in the list the shell made when `:` was typed).
    Setting(usize),
    /// A panel (index in [`PANELS`]).
    Panel(usize),
    /// An action (index in [`ACTIONS`]).
    Action(usize),
    /// A file or folder of the home folder, found by name (index in the
    /// listing the shell holds).
    Home(usize),
    /// A setting found by name (index in [`SETTINGS`]); Enter shows it in
    /// the settings scope with its value.
    Named(usize),
    /// A size or a mode of the output a typed `vros display N mode` line
    /// names (index in [`mode_choices`]).
    DisplayMode(usize),
}

impl Item {
    pub fn group(self) -> Group {
        match self {
            Item::App(_) => Group::App,
            Item::Task(_) => Group::Task,
            Item::Line => Group::Command,
            Item::Why(_) => Group::Process,
            Item::Service(_) => Group::Service,
            Item::File(_) => Group::File,
            Item::Setting(_) => Group::Setting,
            Item::Panel(_) => Group::Panel,
            Item::Action(_) => Group::Action,
            Item::Home(_) => Group::File,
            Item::Named(_) | Item::DisplayMode(_) => Group::Setting,
        }
    }
}

/// A service as the manifest view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    /// `running`, `waiting`, `stopped` or `off`.
    pub state: String,
    /// Pid, restarts and dependencies, as one line.
    pub detail: String,
}

/// A directory entry as the files scope shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    /// Bytes (files).
    pub size: u64,
}

/// A `/` query's directory (up to and with the last `/`) and the part
/// after it, which filters the directory's entries.
pub fn split_path(query: &str) -> (&str, &str) {
    let q = query.trim();
    match q.rfind('/') {
        Some(i) => (&q[..=i], &q[i + 1..]),
        None => ("/", q),
    }
}

/// Entries of a listing whose name starts with `part` (ignoring ASCII
/// case), directories first.
pub fn file_results(entries: &[Entry], part: &str) -> Vec<Item> {
    let part = part.to_ascii_lowercase();
    let mut out: Vec<usize> = (0..entries.len())
        .filter(|&i| entries[i].name.to_ascii_lowercase().starts_with(&part))
        .collect();
    out.sort_by_key(|&i| (!entries[i].dir, entries[i].name.to_ascii_lowercase()));
    out.into_iter().map(Item::File).collect()
}

/// A size in bytes as people read it.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return alloc::format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    let tenths = (v * 10.0 + 0.5) as u64;
    alloc::format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[u])
}

/// What the typed query is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode<'a> {
    /// Apps and tasks.
    Search(&'a str),
    /// A `vros` command line.
    Line(&'a str),
    /// `why` and the name to look for.
    Why(&'a str),
    /// `:services` (typed as far as `:ser`).
    Services,
    /// `:` and what follows: settings matching it (M13).
    Settings(&'a str),
    /// A path: files.
    Files(&'a str),
}

/// How the Command surface reads `query`.
pub fn mode(query: &str) -> Mode<'_> {
    let q = query.trim_start();
    if q == "vros" || q.starts_with("vros ") {
        Mode::Line(q.trim_end())
    } else if let Some(rest) = q.strip_prefix("why ") {
        Mode::Why(rest.trim())
    } else if q.starts_with('/') {
        Mode::Files(q.trim_end())
    } else if q.len() >= 4 && ":services".starts_with(q.trim_end()) {
        Mode::Services
    } else if let Some(rest) = q.strip_prefix(':') {
        Mode::Settings(rest.trim())
    } else {
        Mode::Search(query)
    }
}

/// Whether `name` matches `query`: every query word is in it, ignoring
/// ASCII case.
pub fn matches(name: &str, query: &str) -> bool {
    let name = name.to_ascii_lowercase();
    query
        .split_whitespace()
        .all(|w| name.contains(&w.to_ascii_lowercase()))
}

/// Whether every query word starts a word of `text`, ignoring ASCII case
/// (`lo` finds "lock" and "set lock"; `ter` does not find "after").
pub fn starts_word(text: &str, query: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let words = text.split(|c: char| !c.is_alphanumeric());
    query.split_whitespace().all(|w| {
        let w = w.to_ascii_lowercase();
        words.clone().any(|t| t.starts_with(&w))
    })
}

/// The results for `query` with no home folder known
/// (see [`find`]).
pub fn results(query: &str, apps: &[App], tasks: &[&str]) -> Vec<Item> {
    find(query, apps, tasks, &[])
}

/// The panels `:` offers (DESIGN.md §6.5): name, what it shows, and the
/// command line that shows it (`:services` lists the services instead).
pub const PANELS: [(&str, &str, &str); 4] = [
    (
        "network",
        "link, address and each program's sockets",
        "vros net",
    ),
    ("audio", "device, volumes and each stream", "vros audio"),
    (
        "display",
        "each output's mode, refresh, scale and frame times",
        "vros display",
    ),
    (
        "services",
        "what runs on this machine; Enter turns one off or on",
        ":services",
    ),
];

/// The panels whose name starts with what was typed after `:`.
pub fn panel_results(query: &str) -> Vec<Item> {
    let q = query.trim().to_ascii_lowercase();
    (0..PANELS.len())
        .filter(|&i| PANELS[i].0.starts_with(&q))
        .map(Item::Panel)
        .collect()
}

/// Something the system does, findable by name in Command (M18): what to
/// type to find it, what it does, the line that does it, and the key that
/// does the same (shown beside it, from the key table).
pub struct Act {
    pub name: &'static str,
    pub what: &'static str,
    /// A `vros` command line; `:` opens the settings; `keys` lists the
    /// keys.
    pub line: &'static str,
    pub key: Option<crate::keys::Action>,
}

/// The actions Command finds by name.
pub const ACTIONS: &[Act] = &[
    Act {
        name: "lock",
        what: "Lock the screen",
        line: "vros lock",
        key: Some(crate::keys::Action::Lock),
    },
    Act {
        name: "close window",
        what: "Close the focused window",
        line: "vros close",
        key: Some(crate::keys::Action::Close),
    },
    Act {
        name: "new task",
        what: "A new, empty task",
        line: "vros task new",
        key: Some(crate::keys::Action::NewTask),
    },
    Act {
        name: "keys",
        what: "Every key the system takes (or hold Super)",
        line: "keys",
        key: None,
    },
    Act {
        name: "settings",
        what: "Every setting; Enter on one edits it",
        line: ":",
        key: None,
    },
    Act {
        name: "notifications",
        what: "What apps and the system last told you",
        line: "vros notifications",
        key: None,
    },
    Act {
        name: "clock",
        what: "The time and the date",
        line: "vros clock",
        key: None,
    },
    Act {
        name: "password",
        what: "Set or change the password that locks the screen",
        line: "vros password",
        key: None,
    },
    Act {
        name: "generations",
        what: "What is installed, and what was before",
        line: "vros generations",
        key: None,
    },
    Act {
        name: "welcome",
        what: "The first things to know",
        line: "vros welcome",
        key: None,
    },
];

/// The settings plain text finds by name: the name (what `:` and this
/// name then list, with values) and what it is. Their values are asked
/// only in the settings scope, so typing in Command asks no service.
pub const SETTINGS: &[(&str, &str)] = &[
    ("theme", "Colours, wallpaper and icons"),
    ("display mode", "A display's resolution and refresh rate"),
    ("resolution", "A display's size in pixels"),
    ("refresh rate", "How often a display is redrawn"),
    ("display scale", "The size of everything on a display"),
    ("volume", "How loud"),
    ("clock offset", "Local time's distance from UTC"),
    (
        "lock after",
        "Minutes without a key before the screen locks",
    ),
    ("service", "What runs on this machine, on or off"),
];

/// What the settings scope is narrowed to for a setting found by name:
/// the name, or the setting's own for a name people say instead.
pub fn scope_of(name: &str) -> &str {
    match name {
        "resolution" | "refresh rate" => "display mode",
        n => n,
    }
}

/// A typed `vros display N mode [PART]` line: the output and what is
/// typed of the mode so far.
pub fn mode_line(query: &str) -> Option<(u32, &str)> {
    let mut words = query.split_whitespace();
    if words.next() != Some("vros") || words.next() != Some("display") {
        return None;
    }
    let output = words.next()?.parse().ok()?;
    if words.next() != Some("mode") {
        return None;
    }
    let part = words.next().unwrap_or("");
    words.next().is_none().then_some((output, part))
}

/// What a `vros display N mode` line offers to pick from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// A size; Enter goes on to its refresh rates.
    Size(u32, u32),
    /// A size at a rate; Enter sets it.
    Rate(vros_ui::platform::Mode),
}

/// The choices for what is typed of a mode (`modes` largest first): the
/// sizes that start with it, or, once `@` is typed, that size's rates.
pub fn mode_choices(modes: &[vros_ui::platform::Mode], part: &str) -> Vec<Choice> {
    let size = |m: &vros_ui::platform::Mode| alloc::format!("{}x{}", m.width, m.height);
    match part.split_once('@') {
        Some((wanted, rate)) => modes
            .iter()
            .filter(|m| {
                size(m) == wanted && vros_command::print_scale(m.refresh_mhz).starts_with(rate)
            })
            .map(|&m| Choice::Rate(m))
            .collect(),
        None => {
            let mut out: Vec<Choice> = Vec::new();
            for m in modes.iter().filter(|m| size(m).starts_with(part)) {
                let c = Choice::Size(m.width, m.height);
                if !out.contains(&c) {
                    out.push(c);
                }
            }
            out
        }
    }
}

/// Actions by what they do, panels, settings and the home folder's files
/// are found once this many characters are typed.
pub const FIND_MIN: usize = 2;

/// Everything Command finds for plain text (M18, DESIGN.md §6.3): apps,
/// then actions, panels, settings by name, tasks, and the home folder's
/// files by name; in each group the names that start with the query
/// first.
pub fn find(query: &str, apps: &[App], tasks: &[&str], home: &[Entry]) -> Vec<Item> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let lower = q.to_ascii_lowercase();
    let late = |n: &str| !n.to_ascii_lowercase().starts_with(&lower);
    // Apps, tasks and files match anywhere in the name; actions, panels
    // and settings where a word starts (their words are ours, and "ter"
    // should not find "after").
    let ranked = |names: &[&str], hit: &dyn Fn(usize) -> bool| -> Vec<usize> {
        let mut v: Vec<usize> = (0..names.len()).filter(|&i| hit(i)).collect();
        v.sort_by_key(|&i| late(names[i]));
        v
    };
    let app_names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
    let action_names: Vec<&str> = ACTIONS.iter().map(|a| a.name).collect();
    let panel_names: Vec<&str> = PANELS.iter().map(|p| p.0).collect();
    let setting_names: Vec<&str> = SETTINGS.iter().map(|s| s.0).collect();
    let home_names: Vec<&str> = home.iter().map(|e| e.name.as_str()).collect();
    let long = q.chars().count() >= FIND_MIN;
    let mut out: Vec<Item> = Vec::new();
    out.extend(
        ranked(&app_names, &|i| {
            matches(&apps[i].name, q) || matches(&apps[i].description, q)
        })
        .into_iter()
        .map(Item::App),
    );
    if long {
        out.extend(
            ranked(&action_names, &|i| {
                starts_word(ACTIONS[i].name, q) || starts_word(ACTIONS[i].what, q)
            })
            .into_iter()
            .map(Item::Action),
        );
        out.extend(
            ranked(&panel_names, &|i| starts_word(PANELS[i].0, q))
                .into_iter()
                .map(Item::Panel),
        );
        out.extend(
            ranked(&setting_names, &|i| starts_word(SETTINGS[i].0, q))
                .into_iter()
                .map(Item::Named),
        );
    }
    out.extend(
        ranked(tasks, &|i| matches(tasks[i], q))
            .into_iter()
            .map(Item::Task),
    );
    if long {
        out.extend(
            ranked(&home_names, &|i| matches(home_names[i], q))
                .into_iter()
                .map(Item::Home),
        );
    }
    out
}

/// The app that opens a file of the home folder, by its name's ending:
/// pictures in `view`, everything else in `edit`.
pub fn opener(name: &str) -> &'static str {
    let ending = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ending.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "qoi" => "view",
        _ => "edit",
    }
}
