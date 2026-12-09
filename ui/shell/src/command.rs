//! The Command surface's content (DESIGN.md §6.3; M6 step 7): the apps it
//! offers (`system/apps.toml`, in the boot archive as `etc/apps.toml`) and
//! the results for what was typed, grouped APP then TASK.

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
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::App => "APP",
            Group::Task => "TASK",
        }
    }
}

/// One result: an app (index in the apps list) or a task (its number).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    App(usize),
    Task(usize),
}

impl Item {
    pub fn group(self) -> Group {
        match self {
            Item::App(_) => Group::App,
            Item::Task(_) => Group::Task,
        }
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
