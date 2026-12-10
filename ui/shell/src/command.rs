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

/// The results for `query` (none while it is empty): apps whose name or
/// description match, then tasks whose name matches; names that start
/// with the query come first in each group.
pub fn results(query: &str, apps: &[App], tasks: &[&str]) -> Vec<Item> {
    let q = query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    let lower = q.to_ascii_lowercase();
    let starts = |n: &str| !n.to_ascii_lowercase().starts_with(&lower);
    let mut a: Vec<usize> = (0..apps.len())
        .filter(|&i| matches(&apps[i].name, q) || matches(&apps[i].description, q))
        .collect();
    a.sort_by_key(|&i| starts(&apps[i].name));
    let mut t: Vec<usize> = (0..tasks.len()).filter(|&i| matches(tasks[i], q)).collect();
    t.sort_by_key(|&i| starts(tasks[i]));
    a.into_iter()
        .map(Item::App)
        .chain(t.into_iter().map(Item::Task))
        .collect()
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
