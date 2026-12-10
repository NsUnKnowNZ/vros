//! The command grammar (DESIGN.md §5, §6.3; M7, docs/plans/M7.md step 3).
//! Every action in the shell's UI has a command line, and the `vros` CLI
//! accepts the same lines: this crate parses them into [`Command`] and
//! prints a [`Command`] back in its one canonical form (parsing what it
//! prints gives the same command).
//!
//! ```text
//! vros task new
//! vros task switch N
//! vros task stop N
//! vros task limit N --cpu P% | --memory NM | --handles N | --threads N
//!     | --processes N   (`none` in place of a value takes the limit away)
//! vros run APP [--task N] [-- ARGS...]
//! vros proc stop|pause|resume|why|log TARGET
//! vros proc limit TARGET (the same limits)
//! vros proc pin TARGET --cpus LIST
//! vros proc class TARGET fair|background
//! vros ps
//! vros svc list
//! vros svc on|off|log NAME
//! vros net
//! vros audio
//! vros audio volume master|CLIENT/STREAM P%
//! vros copy FROM TO
//! vros theme list|check DIR|install DIR|use NAME
//! vros settings
//! vros close [TARGET]
//! vros install NAME[@VERSION]... [--from SOURCE] [--unsigned]
//! vros remove NAME...
//! vros apply [--from SOURCE] [--unsigned]
//! vros upgrade [--from SOURCE]
//! vros approve
//! vros generations
//! vros rollback [N]
//! vros gc
//! vros exec APP [ARGS...]
//! ```
//!
//! The package commands (M14, docs/plans/M14.md) go to the `store`
//! service. SOURCE is a folder (`/media/stick/repo`) or
//! `http://host:port/path`.
//!
//! Tasks are numbered from 1 as the rail shows them. A TARGET names an app
//! a task started, `task2/hog` (`task2/hog#2` for its second `hog`), so a
//! recorded line means the same thing on the next boot; `pid:413` names
//! any process by pid. P% may have one decimal (`12.5%`); a CPU LIST is
//! like `0-1,3`.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

#[cfg(test)]
mod tests;

/// What a command acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An app task `task` (from 1) started: its `nth` (from 1) instance
    /// named `name`.
    App { task: u32, name: String, nth: u32 },
    /// Any process, by pid.
    Pid(u64),
}

/// A process verb without arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Stop,
    Pause,
    Resume,
    Why,
    Log,
}

impl Verb {
    const ALL: [(Verb, &'static str); 5] = [
        (Verb::Stop, "stop"),
        (Verb::Pause, "pause"),
        (Verb::Resume, "resume"),
        (Verb::Why, "why"),
        (Verb::Log, "log"),
    ];

    pub fn word(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(v, _)| *v == self)
            .map_or("", |(_, w)| w)
    }
}

/// A service verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SvcVerb {
    On,
    Off,
    Log,
}

/// A limit of an app's or a task's account, as `vros ... limit` sets it.
/// Zero takes the limit away (`none`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// CPU, in thousandths of one CPU (100 = 10%).
    Cpu(u32),
    /// Memory it may commit, in MiB.
    Memory(u64),
    /// Handles its processes may hold.
    Handles(u64),
    /// Live threads.
    Threads(u64),
    /// Processes that have not exited.
    Processes(u64),
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, n) = match *self {
            Limit::Cpu(0) => return write!(f, "--cpu none"),
            Limit::Cpu(p) => return write!(f, "--cpu {}", percent(p)),
            Limit::Memory(0) => return write!(f, "--memory none"),
            Limit::Memory(m) => return write!(f, "--memory {m}M"),
            Limit::Handles(n) => ("--handles", n),
            Limit::Threads(n) => ("--threads", n),
            Limit::Processes(n) => ("--processes", n),
        };
        if n == 0 {
            write!(f, "{name} none")
        } else {
            write!(f, "{name} {n}")
        }
    }
}

/// One command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    TaskNew,
    TaskSwitch(u32),
    TaskStop(u32),
    TaskLimit {
        task: u32,
        limit: Limit,
    },
    Run {
        app: String,
        task: Option<u32>,
        /// Arguments for the app (after `--`), such as a file to open.
        args: Vec<String>,
    },
    Proc(Verb, Target),
    Limit {
        target: Target,
        limit: Limit,
    },
    Pin {
        target: Target,
        cpus: u64,
    },
    Class {
        target: Target,
        background: bool,
    },
    Ps,
    SvcList,
    Svc(SvcVerb, String),
    /// The network panel: link, address, and each program's sockets.
    Net,
    /// The audio panel: device, under-runs, volumes, each stream.
    Audio,
    /// Sets the volume (percent, 0-100) of `master` or a stream
    /// (`client/name`).
    AudioVolume {
        target: String,
        percent: u32,
    },
    /// Copies file `from` to `to` (paths from the root, `/media/stick/a`;
    /// no spaces).
    Copy {
        from: String,
        to: String,
    },
    /// The display panel: each output's mode, refresh, scale and frame
    /// times.
    Display,
    /// Sets output `output`'s scale (thousandths, 1000-3000 in steps of 50).
    DisplayScale {
        output: u32,
        scale_milli: u32,
    },
    /// The themes there are (in the boot archive and installed), the one
    /// in use marked.
    ThemeList,
    /// Checks the theme package in a directory (DESIGN.md §9.4, §10).
    ThemeCheck(String),
    /// Checks, then installs the package in a directory to
    /// `/volume/themes/<name>/`.
    ThemeInstall(String),
    /// Switches to a theme by name: everything is drawn again with it.
    ThemeUse(String),
    /// Every setting: its value, the command that sets it and the file it
    /// is kept in.
    Settings,
    /// Closes a window (`Super+W`): its app is asked to end. `None` is the
    /// focused window.
    Close(Option<Target>),
    /// A package change (M14): planned by the store, made at once or
    /// after `vros approve`.
    Pkg(PkgChange),
    /// Approves the waiting package change (needs the key press that
    /// typed it).
    Approve,
    /// The generations, the current and the good one marked.
    Generations,
    /// Makes generation N (default: the one before) current.
    Rollback(Option<u32>),
    /// Deletes old generations and unused store entries.
    Gc,
    /// Runs an installed package's app with arguments; answers with what
    /// it printed.
    Exec {
        app: String,
        args: Vec<String>,
    },
    /// What the clipboard holds: its size and first line (M17).
    Clip,
    /// Empties the clipboard.
    ClipClear,
    /// The first things to know, as shown at the first start (M18).
    Welcome,
    /// The local time and date (M17).
    Clock,
    /// Sets local time's offset from UTC, in minutes east (`+02:00` is
    /// 120).
    ClockOffset(i32),
    /// Shows a notification: one line of text, at most [`NOTIFY_MAX`]
    /// bytes.
    Notify(String),
    /// The notifications kept, the newest first.
    Notifications,
    /// Locks the screen (`Super+Escape`); needs a password to be set.
    Lock,
    /// Locks after this many minutes without a key (0: never).
    LockAfter(u32),
    /// Asks for a new password in the Command surface (`off`: removes
    /// it).
    Password {
        off: bool,
    },
    /// Sets output `output`'s mode (refresh in millihertz; `None` keeps
    /// the rate).
    DisplayMode {
        output: u32,
        width: u32,
        height: u32,
        refresh_mhz: Option<u32>,
    },
}

/// What a package command changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PkgVerb {
    /// Add packages (`NAME` or `NAME@1.2`).
    Install(Vec<String>),
    /// Remove packages.
    Remove(Vec<String>),
    /// Make `system.toml` so.
    Apply,
    /// Move every package to the newest version allowed.
    Upgrade,
}

/// A package command: what, from where, whether unsigned packages may be
/// taken (D5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgChange {
    pub verb: PkgVerb,
    pub from: Option<String>,
    pub unsigned: bool,
}

impl PkgChange {
    /// The store's request words (`storeproto::PLAN`).
    pub fn request(&self) -> String {
        let mut out = String::new();
        let names = match &self.verb {
            PkgVerb::Install(n) => {
                out.push_str("install");
                n.as_slice()
            }
            PkgVerb::Remove(n) => {
                out.push_str("remove");
                n.as_slice()
            }
            PkgVerb::Apply => {
                out.push_str("apply");
                &[]
            }
            PkgVerb::Upgrade => {
                out.push_str("upgrade");
                &[]
            }
        };
        for n in names {
            out.push(' ');
            out.push_str(n);
        }
        if let Some(f) = &self.from {
            out.push_str(" --from ");
            out.push_str(f);
        }
        if self.unsigned {
            out.push_str(" --unsigned");
        }
        out
    }
}

/// Whether `w` is a package name, maybe with `@` and a version
/// requirement (`notes`, `notes@0.3`).
fn package_word(w: &str, versioned: bool) -> bool {
    let (name, req) = match w.split_once('@') {
        Some((n, r)) if versioned => (n, Some(r)),
        Some(_) => return false,
        None => (w, None),
    };
    let name_ok = (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let req_ok = req.is_none_or(|r| {
        let parts: Vec<&str> = r.split('.').collect();
        (1..=3).contains(&parts.len())
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    });
    name_ok && req_ok
}

/// `1.25` as thousandths, if it is a scale from 1 to 3 in steps of 0.05.
pub fn parse_scale(s: &str) -> Option<u32> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole: u32 = whole.parse().ok()?;
    let mut milli = 0;
    for (i, b) in frac
        .bytes()
        .chain(core::iter::repeat(b'0'))
        .take(3)
        .enumerate()
    {
        milli += u32::from(b - b'0') * [100, 10, 1][i];
    }
    let v = whole.checked_mul(1000)? + milli;
    ((1000..=3000).contains(&v) && v % 50 == 0).then_some(v)
}

/// `59.951` as thousandths (any positive number with up to 3 decimals).
fn parse_scale_free(s: &str) -> Option<u32> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut milli = 0;
    for (i, b) in frac
        .bytes()
        .chain(core::iter::repeat(b'0'))
        .take(3)
        .enumerate()
    {
        milli += u32::from(b - b'0') * [100, 10, 1][i];
    }
    let v = whole.parse::<u32>().ok()?.checked_mul(1000)? + milli;
    (v > 0).then_some(v)
}

/// Thousandths as a scale: `1.25`, `1.5`, `2`.
pub fn print_scale(milli: u32) -> String {
    let mut s = alloc::format!("{}.{:03}", milli / 1000, milli % 1000);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    s
}

/// Why a line is not a command: what was expected, at which word (from 0,
/// counting `vros`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub word: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "word {}: {}", self.word + 1, self.message)
    }
}

struct Words<'a> {
    words: Vec<&'a str>,
    at: usize,
}

impl<'a> Words<'a> {
    fn err<T>(&self, message: &str) -> Result<T, ParseError> {
        Err(ParseError {
            word: self.at,
            message: message.into(),
        })
    }

    fn next(&mut self, what: &str) -> Result<&'a str, ParseError> {
        match self.words.get(self.at) {
            Some(w) => {
                self.at += 1;
                Ok(w)
            }
            None => self.err(&alloc::format!("expected {what}")),
        }
    }

    fn end(&self) -> Result<(), ParseError> {
        match self.words.get(self.at) {
            None => Ok(()),
            Some(w) => self.err(&alloc::format!("unexpected {w:?}")),
        }
    }

    fn number(&mut self, what: &str) -> Result<u32, ParseError> {
        let w = self.next(what)?;
        match w.parse::<u32>() {
            Ok(n) if n > 0 => Ok(n),
            _ => {
                self.at -= 1;
                self.err(&alloc::format!("expected {what}, not {w:?}"))
            }
        }
    }

    fn option(&mut self, name: &str) -> Result<&'a str, ParseError> {
        let w = self.next(name)?;
        if w != name {
            self.at -= 1;
            return self.err(&alloc::format!("expected {name}"));
        }
        self.next(&alloc::format!("a value after {name}"))
    }

    /// `--cpu P%`, `--memory NM`, `--handles N`, `--threads N` or
    /// `--processes N`; `none` in place of the value takes the limit away.
    fn limit(&mut self) -> Result<Limit, ParseError> {
        const WHICH: &str = "--cpu, --memory, --handles, --threads or --processes";
        let name = self.next(WHICH)?;
        if !matches!(
            name,
            "--cpu" | "--memory" | "--handles" | "--threads" | "--processes"
        ) {
            self.at -= 1;
            return self.err(&alloc::format!("expected {WHICH}"));
        }
        let w = self.next(&alloc::format!("a value after {name}"))?;
        let bad = |s: &mut Self, what: &str| {
            s.at -= 1;
            s.err(what)
        };
        match name {
            "--cpu" => parse_percent(w)
                .map(Limit::Cpu)
                .ok_or(())
                .or_else(|()| bad(self, "expected a percentage such as 10% or 12.5%, or none")),
            "--memory" => parse_mib(w)
                .map(Limit::Memory)
                .ok_or(())
                .or_else(|()| bad(self, "expected a size such as 256M or 2G, or none")),
            _ => {
                let n = match w {
                    "none" => Some(0),
                    _ => w.parse::<u64>().ok().filter(|n| (1..=1 << 20).contains(n)),
                };
                match (name, n) {
                    ("--handles", Some(n)) => Ok(Limit::Handles(n)),
                    ("--threads", Some(n)) => Ok(Limit::Threads(n)),
                    (_, Some(n)) => Ok(Limit::Processes(n)),
                    (_, None) => bad(self, "expected a number, or none"),
                }
            }
        }
    }

    fn target(&mut self) -> Result<Target, ParseError> {
        let w = self.next("a target such as task2/hog or pid:413")?;
        parse_target(w).or_else(|m| {
            self.at -= 1;
            self.err(m)
        })
    }
}

/// Parses a target word.
pub fn parse_target(w: &str) -> Result<Target, &'static str> {
    if let Some(pid) = w.strip_prefix("pid:") {
        return pid
            .parse()
            .map(Target::Pid)
            .map_err(|_| "expected a pid after pid:");
    }
    let bad = "expected a target such as task2/hog or pid:413";
    let rest = w.strip_prefix("task").ok_or(bad)?;
    let (task, app) = rest.split_once('/').ok_or(bad)?;
    let task: u32 = task.parse().ok().filter(|&t| t > 0).ok_or(bad)?;
    let (name, nth) = match app.split_once('#') {
        Some((n, k)) => (n, k.parse().ok().filter(|&k| k > 0).ok_or(bad)?),
        None => (app, 1),
    };
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        return Err(bad);
    }
    Ok(Target::App {
        task,
        name: name.into(),
        nth,
    })
}

/// Most bytes of a notification's text.
pub const NOTIFY_MAX: usize = 200;

/// Parses an offset from UTC such as `+02:00` or `-03:30` into minutes
/// east (from -12:00 to +14:00).
pub fn parse_offset(w: &str) -> Option<i32> {
    let (sign, rest) = match w.as_bytes().first()? {
        b'+' => (1, &w[1..]),
        b'-' => (-1, &w[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m) = (h.parse::<i32>().ok()?, m.parse::<i32>().ok()?);
    let minutes = sign * (h * 60 + m);
    (m < 60 && (-720..=840).contains(&minutes)).then_some(minutes)
}

/// Minutes east of UTC as `+02:00`.
pub fn print_offset(minutes: i32) -> String {
    let a = minutes.unsigned_abs();
    alloc::format!(
        "{}{:02}:{:02}",
        if minutes < 0 { '-' } else { '+' },
        a / 60,
        a % 60
    )
}

/// Parses a CPU list such as `0-1,3` into a mask.
pub fn parse_cpus(w: &str) -> Option<u64> {
    let mut mask = 0u64;
    for part in w.split(',') {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<u32>().ok()?, b.parse::<u32>().ok()?),
            None => {
                let a = part.parse::<u32>().ok()?;
                (a, a)
            }
        };
        if a > b || b > 63 {
            return None;
        }
        for i in a..=b {
            mask |= 1 << i;
        }
    }
    (mask != 0).then_some(mask)
}

/// A mask as a CPU list (`0-1,3`).
pub fn print_cpus(mask: u64) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < 64 {
        if mask & (1 << i) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < 64 && mask & (1 << (i + 1)) != 0 {
            i += 1;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&start.to_string());
        if i > start {
            out.push('-');
            out.push_str(&i.to_string());
        }
        i += 1;
    }
    out
}

impl Command {
    /// Parses a command line (it must start with `vros`).
    pub fn parse(line: &str) -> Result<Command, ParseError> {
        let mut w = Words {
            words: line.split_whitespace().collect(),
            at: 0,
        };
        if w.next("vros")? != "vros" {
            w.at = 0;
            return w.err("a command starts with vros");
        }
        let noun = w.next("task, run, proc, ps, svc or net")?;
        let c = match noun {
            "task" => match w.next("new, switch, stop or limit")? {
                "new" => Command::TaskNew,
                "switch" => Command::TaskSwitch(w.number("a task number")?),
                "stop" => Command::TaskStop(w.number("a task number")?),
                "limit" => {
                    let task = w.number("a task number")?;
                    Command::TaskLimit {
                        task,
                        limit: w.limit()?,
                    }
                }
                _ => {
                    w.at -= 1;
                    return w.err("expected new, switch, stop or limit");
                }
            },
            "run" => {
                let app = w.next("an app name")?.to_string();
                let mut task = None;
                let mut args = Vec::new();
                while let Some(&word) = w.words.get(w.at) {
                    if word == "--" {
                        args = w.words[w.at + 1..].iter().map(|a| a.to_string()).collect();
                        w.at = w.words.len();
                        break;
                    }
                    if task.is_some() {
                        return w.err("expected -- before the app's arguments");
                    }
                    let n = w.option("--task")?;
                    match n.parse::<u32>() {
                        Ok(t) if t > 0 => task = Some(t),
                        _ => {
                            w.at -= 1;
                            return w.err("expected a task number");
                        }
                    }
                }
                Command::Run { app, task, args }
            }
            "proc" => {
                let verb = w.next("a verb")?;
                if let Some(&(v, _)) = Verb::ALL.iter().find(|(_, s)| *s == verb) {
                    Command::Proc(v, w.target()?)
                } else {
                    match verb {
                        "limit" => {
                            let target = w.target()?;
                            Command::Limit {
                                target,
                                limit: w.limit()?,
                            }
                        }
                        "pin" => {
                            let target = w.target()?;
                            let list = w.option("--cpus")?;
                            match parse_cpus(list) {
                                Some(cpus) => Command::Pin { target, cpus },
                                None => {
                                    w.at -= 1;
                                    return w.err("expected a CPU list such as 0-1,3");
                                }
                            }
                        }
                        "class" => {
                            let target = w.target()?;
                            let background = match w.next("fair or background")? {
                                "fair" => false,
                                "background" => true,
                                _ => {
                                    w.at -= 1;
                                    return w.err("expected fair or background");
                                }
                            };
                            Command::Class { target, background }
                        }
                        _ => {
                            w.at -= 1;
                            return w.err(
                                "expected stop, pause, resume, why, log, limit, pin or class",
                            );
                        }
                    }
                }
            }
            "ps" => Command::Ps,
            "settings" => Command::Settings,
            "close" => match w.words.get(w.at) {
                None => Command::Close(None),
                Some(_) => Command::Close(Some(w.target()?)),
            },
            "copy" => {
                let from = w.next("the file to copy, such as /media/stick/notes.txt")?;
                if !from.starts_with('/') {
                    w.at -= 1;
                    return w.err("expected a path starting with /");
                }
                let to = w.next("where to copy it, such as /volume/home/notes.txt")?;
                if !to.starts_with('/') {
                    w.at -= 1;
                    return w.err("expected a path starting with /");
                }
                Command::Copy {
                    from: from.to_string(),
                    to: to.to_string(),
                }
            }
            "net" => Command::Net,
            verb @ ("install" | "remove" | "apply" | "upgrade") => {
                let mut names = Vec::new();
                let mut from = None;
                let mut unsigned = false;
                while let Some(&word) = w.words.get(w.at) {
                    match word {
                        "--from" if verb != "remove" && from.is_none() => {
                            w.at += 1;
                            let f = w.next(
                                "a folder such as /media/stick/repo or http://host:port/path",
                            )?;
                            if !(f.starts_with('/') || f.starts_with("http://")) {
                                w.at -= 1;
                                return w.err("expected a folder (/...) or http://host:port/path");
                            }
                            from = Some(f.to_string());
                        }
                        "--unsigned" if verb == "install" || verb == "apply" => {
                            w.at += 1;
                            unsigned = true;
                        }
                        name if (verb == "install" || verb == "remove")
                            && from.is_none()
                            && !unsigned
                            && package_word(name, verb == "install") =>
                        {
                            w.at += 1;
                            names.push(name.to_string());
                        }
                        _ => return w.err(&alloc::format!("unexpected {word:?}")),
                    }
                }
                let verb = match verb {
                    "install" | "remove" if names.is_empty() => {
                        return w.err("expected a package name such as notes");
                    }
                    "install" => PkgVerb::Install(names),
                    "remove" => PkgVerb::Remove(names),
                    "apply" => PkgVerb::Apply,
                    _ => PkgVerb::Upgrade,
                };
                Command::Pkg(PkgChange {
                    verb,
                    from,
                    unsigned,
                })
            }
            "approve" => Command::Approve,
            "generations" => Command::Generations,
            "rollback" => match w.words.get(w.at) {
                None => Command::Rollback(None),
                Some(_) => Command::Rollback(Some(w.number("a generation number")?)),
            },
            "gc" => Command::Gc,
            "exec" => {
                let app = w.next("an installed app such as notes")?;
                if !package_word(app, false) {
                    w.at -= 1;
                    return w.err("expected an app name");
                }
                let args = w.words[w.at..].iter().map(|a| a.to_string()).collect();
                w.at = w.words.len();
                Command::Exec {
                    app: app.to_string(),
                    args,
                }
            }
            "theme" => match w.next("list, check, install or use")? {
                "list" => Command::ThemeList,
                verb @ ("check" | "install") => {
                    let dir = w.next("a theme folder, such as /media/stick/paper")?;
                    if !dir.starts_with('/') {
                        w.at -= 1;
                        return w.err("expected a path starting with /");
                    }
                    if verb == "check" {
                        Command::ThemeCheck(dir.to_string())
                    } else {
                        Command::ThemeInstall(dir.to_string())
                    }
                }
                "use" => {
                    let name = w.next("a theme name, such as graphite")?;
                    if name.is_empty()
                        || !name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    {
                        w.at -= 1;
                        return w.err("expected a theme name (letters, digits, - and _)");
                    }
                    Command::ThemeUse(name.to_string())
                }
                _ => {
                    w.at -= 1;
                    return w.err("expected list, check, install or use");
                }
            },
            "clock" => match w.words.get(w.at).copied() {
                None => Command::Clock,
                Some("offset") => {
                    w.at += 1;
                    match parse_offset(w.next("an offset from UTC such as +02:00")?) {
                        Some(minutes) => Command::ClockOffset(minutes),
                        None => {
                            w.at -= 1;
                            return w.err("expected an offset from -12:00 to +14:00");
                        }
                    }
                }
                Some(_) => return w.err("expected offset, or nothing"),
            },
            "notify" => {
                let text = w.words[w.at..].join(" ");
                w.at = w.words.len();
                if text.is_empty() {
                    return w.err("expected the text to show");
                }
                if text.len() > NOTIFY_MAX {
                    w.at -= 1;
                    return w.err("a notification is at most 200 bytes");
                }
                Command::Notify(text)
            }
            "notifications" => Command::Notifications,
            "lock" => match w.words.get(w.at).copied() {
                None => Command::Lock,
                Some("after") => {
                    w.at += 1;
                    match w.next("minutes, such as 10 (0: never)")?.parse::<u32>() {
                        Ok(n) if n <= 1440 => Command::LockAfter(n),
                        _ => {
                            w.at -= 1;
                            return w.err("expected minutes from 0 (never) to 1440");
                        }
                    }
                }
                Some(_) => return w.err("expected after, or nothing"),
            },
            "password" => match w.words.get(w.at).copied() {
                None => Command::Password { off: false },
                Some("--off") => {
                    w.at += 1;
                    Command::Password { off: true }
                }
                Some(_) => return w.err("expected --off, or nothing"),
            },
            "welcome" => Command::Welcome,
            "clip" => match w.words.get(w.at).copied() {
                None => Command::Clip,
                Some("clear") => {
                    w.at += 1;
                    Command::ClipClear
                }
                Some(_) => return w.err("expected clear, or nothing"),
            },
            "display" => match w.words.get(w.at) {
                None => Command::Display,
                Some(_) => {
                    let output = match w.next("an output number such as 1")?.parse::<u32>() {
                        Ok(n) => n,
                        Err(_) => {
                            w.at -= 1;
                            return w.err("expected an output number such as 1");
                        }
                    };
                    match w.next("scale or mode")? {
                        "scale" => match parse_scale(w.next("a scale such as 1.25")?) {
                            Some(scale_milli) => Command::DisplayScale {
                                output,
                                scale_milli,
                            },
                            None => {
                                w.at -= 1;
                                return w.err("expected a scale from 1 to 3 in steps of 0.05");
                            }
                        },
                        "mode" => {
                            let mode = w.next("a mode such as 1920x1080@60")?;
                            let (size, hz) = match mode.split_once('@') {
                                Some((size, hz)) => (size, Some(hz)),
                                None => (mode, None),
                            };
                            let size = size.split_once('x').and_then(|(a, b)| {
                                Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?))
                            });
                            let hz = match hz {
                                None => Some(None),
                                Some(h) => parse_scale_free(h).map(Some),
                            };
                            match (size, hz) {
                                (Some((width, height)), Some(refresh_mhz))
                                    if width > 0 && height > 0 =>
                                {
                                    Command::DisplayMode {
                                        output,
                                        width,
                                        height,
                                        refresh_mhz,
                                    }
                                }
                                _ => {
                                    w.at -= 1;
                                    return w.err("expected a mode such as 1920x1080@60");
                                }
                            }
                        }
                        _ => {
                            w.at -= 1;
                            return w.err("expected scale or mode");
                        }
                    }
                }
            },
            "audio" => match w.words.get(w.at) {
                None => Command::Audio,
                Some(_) => {
                    let verb = w.next("volume")?;
                    if verb != "volume" {
                        w.at -= 1;
                        return w.err("expected volume");
                    }
                    let target = w
                        .next("master or a stream such as player/music")?
                        .to_string();
                    let value = w.next("a volume such as 50%")?;
                    match value.strip_suffix('%').and_then(|v| v.parse::<u32>().ok()) {
                        Some(percent) if percent <= 100 => Command::AudioVolume { target, percent },
                        _ => {
                            w.at -= 1;
                            return w.err("expected a volume from 0% to 100%");
                        }
                    }
                }
            },
            "svc" => match w.next("list, on, off or log")? {
                "list" => Command::SvcList,
                v @ ("on" | "off" | "log") => {
                    let name = w.next("a service name")?.to_string();
                    let verb = match v {
                        "on" => SvcVerb::On,
                        "off" => SvcVerb::Off,
                        _ => SvcVerb::Log,
                    };
                    Command::Svc(verb, name)
                }
                _ => {
                    w.at -= 1;
                    return w.err("expected list, on, off or log");
                }
            },
            _ => {
                w.at -= 1;
                return w.err("expected task, run, proc, ps, svc, net, audio, display, theme, settings, copy, install, remove, apply, upgrade, approve, generations, rollback, gc or exec");
            }
        };
        w.end()?;
        Ok(c)
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Target::Pid(p) => write!(f, "pid:{p}"),
            Target::App { task, name, nth: 1 } => write!(f, "task{task}/{name}"),
            Target::App { task, name, nth } => write!(f, "task{task}/{name}#{nth}"),
        }
    }
}

/// A CPU share as typed (`10%`, `12.5%`; `none` is 0), in thousandths of
/// one CPU.
pub fn parse_percent(w: &str) -> Option<u32> {
    if w == "none" {
        return Some(0);
    }
    let n = w.strip_suffix('%')?;
    let (whole, tenth) = match n.split_once('.') {
        Some((a, b)) if b.len() == 1 => (a, b),
        Some(_) => return None,
        None => (n, "0"),
    };
    match (whole.parse::<u32>(), tenth.parse::<u32>()) {
        (Ok(a), Ok(b)) if a <= 6400 && (a, b) != (0, 0) => Some(a * 10 + b),
        _ => None,
    }
}

/// A memory size as typed (`256M`, `2G`; `none` is 0), in MiB, up to 1 TiB.
pub fn parse_mib(w: &str) -> Option<u64> {
    if w == "none" {
        return Some(0);
    }
    let (n, unit) = w.split_at(w.len().checked_sub(1)?);
    let per = match unit {
        "M" | "m" => 1,
        "G" | "g" => 1024,
        _ => return None,
    };
    let n = n.parse::<u64>().ok().filter(|&n| n > 0)?;
    n.checked_mul(per).filter(|&m| m <= 1 << 20)
}

fn percent(permille: u32) -> String {
    if permille % 10 == 0 {
        alloc::format!("{}%", permille / 10)
    } else {
        alloc::format!("{}.{}%", permille / 10, permille % 10)
    }
}

impl Command {
    /// Whether it only reads (`ps`, `why`, logs, the service list): such
    /// lines change nothing, so a replay can leave them out.
    pub fn is_query(&self) -> bool {
        matches!(
            self,
            Command::Ps
                | Command::Net
                | Command::Audio
                | Command::Display
                | Command::ThemeList
                | Command::Settings
                | Command::Clip
                | Command::Welcome
                | Command::Clock
                | Command::Notifications
                | Command::ThemeCheck(_)
                | Command::Generations
                | Command::SvcList
                | Command::Proc(Verb::Why | Verb::Log, _)
                | Command::Svc(SvcVerb::Log, _)
        )
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::TaskNew => write!(f, "vros task new"),
            Command::TaskSwitch(n) => write!(f, "vros task switch {n}"),
            Command::TaskStop(n) => write!(f, "vros task stop {n}"),
            Command::TaskLimit { task, limit } => write!(f, "vros task limit {task} {limit}"),
            Command::Run { app, task, args } => {
                write!(f, "vros run {app}")?;
                if let Some(t) = task {
                    write!(f, " --task {t}")?;
                }
                if !args.is_empty() {
                    write!(f, " -- {}", args.join(" "))?;
                }
                Ok(())
            }
            Command::Proc(v, t) => write!(f, "vros proc {} {t}", v.word()),
            Command::Limit { target, limit } => write!(f, "vros proc limit {target} {limit}"),
            Command::Pin { target, cpus } => {
                write!(f, "vros proc pin {target} --cpus {}", print_cpus(*cpus))
            }
            Command::Class { target, background } => write!(
                f,
                "vros proc class {target} {}",
                if *background { "background" } else { "fair" }
            ),
            Command::Ps => write!(f, "vros ps"),
            Command::SvcList => write!(f, "vros svc list"),
            Command::Net => write!(f, "vros net"),
            Command::Audio => write!(f, "vros audio"),
            Command::Copy { from, to } => write!(f, "vros copy {from} {to}"),
            Command::Display => write!(f, "vros display"),
            Command::ThemeList => write!(f, "vros theme list"),
            Command::Settings => write!(f, "vros settings"),
            Command::Clip => write!(f, "vros clip"),
            Command::Welcome => write!(f, "vros welcome"),
            Command::ClipClear => write!(f, "vros clip clear"),
            Command::Clock => write!(f, "vros clock"),
            Command::ClockOffset(m) => write!(f, "vros clock offset {}", print_offset(*m)),
            Command::Notify(text) => write!(f, "vros notify {text}"),
            Command::Notifications => write!(f, "vros notifications"),
            Command::Lock => write!(f, "vros lock"),
            Command::LockAfter(n) => write!(f, "vros lock after {n}"),
            Command::Password { off: false } => write!(f, "vros password"),
            Command::Password { off: true } => write!(f, "vros password --off"),
            Command::Close(None) => write!(f, "vros close"),
            Command::Close(Some(t)) => write!(f, "vros close {t}"),
            Command::ThemeCheck(dir) => write!(f, "vros theme check {dir}"),
            Command::ThemeInstall(dir) => write!(f, "vros theme install {dir}"),
            Command::ThemeUse(name) => write!(f, "vros theme use {name}"),
            Command::Pkg(change) => write!(f, "vros {}", change.request()),
            Command::Approve => write!(f, "vros approve"),
            Command::Generations => write!(f, "vros generations"),
            Command::Rollback(None) => write!(f, "vros rollback"),
            Command::Rollback(Some(n)) => write!(f, "vros rollback {n}"),
            Command::Gc => write!(f, "vros gc"),
            Command::Exec { app, args } => {
                write!(f, "vros exec {app}")?;
                for a in args {
                    write!(f, " {a}")?;
                }
                Ok(())
            }
            Command::DisplayScale {
                output,
                scale_milli,
            } => write!(
                f,
                "vros display {output} scale {}",
                print_scale(*scale_milli)
            ),
            Command::DisplayMode {
                output,
                width,
                height,
                refresh_mhz,
            } => {
                write!(f, "vros display {output} mode {width}x{height}")?;
                match refresh_mhz {
                    Some(r) => write!(f, "@{}", print_scale(*r)),
                    None => Ok(()),
                }
            }
            Command::AudioVolume { target, percent } => {
                write!(f, "vros audio volume {target} {percent}%")
            }
            Command::Svc(v, name) => write!(
                f,
                "vros svc {} {name}",
                match v {
                    SvcVerb::On => "on",
                    SvcVerb::Off => "off",
                    SvcVerb::Log => "log",
                }
            ),
        }
    }
}
