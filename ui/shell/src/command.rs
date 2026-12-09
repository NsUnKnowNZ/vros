//! The Command surface's content (DESIGN.md §6.3; M6 step 7, M7 step 7):
//! the apps it offers (`system/apps.toml`, in the boot archive as
//! `etc/apps.toml`) and the results for what was typed, grouped APP then
//! TASK; a typed `vros ...` line (run as it is), `why <name>` (processes
//! by name; Enter shows how one came to run) and `:services` (the
//! supervisor's services; Enter turns one off or on).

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
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::App => "APP",
            Group::Task => "TASK",
            Group::Command => "COMMAND",
            Group::Process => "PROCESS",
            Group::Service => "SERVICE",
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
}

impl Item {
    pub fn group(self) -> Group {
        match self {
            Item::App(_) => Group::App,
            Item::Task(_) => Group::Task,
            Item::Line => Group::Command,
            Item::Why(_) => Group::Process,
            Item::Service(_) => Group::Service,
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

/// What the typed query is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode<'a> {
    /// Apps and tasks.
    Search(&'a str),
    /// A `vros` command line.
    Line(&'a str),
    /// `why` and the name to look for.
    Why(&'a str),
    /// `:services`.
    Services,
}

/// How the Command surface reads `query`.
pub fn mode(query: &str) -> Mode<'_> {
    let q = query.trim_start();
    if q == "vros" || q.starts_with("vros ") {
        Mode::Line(q.trim_end())
    } else if let Some(rest) = q.strip_prefix("why ") {
        Mode::Why(rest.trim())
    } else if q.len() >= 2 && ":services".starts_with(q.trim_end()) {
        Mode::Services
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
