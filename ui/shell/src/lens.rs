//! The Lens and the spine (DESIGN.md §3, §6.1, §6.2; M7 step 6): what the
//! system knows, drawn over what it describes. Holding `Super` alone peeks
//! (read-only); `Super+I` latches it, gives every item a hint letter, and
//! a verb key then acts on the selected item. Every verb is a command
//! line (`vros-command`), shown before it runs and logged when it does.
//!
//! This module holds the Lens's state, the facts the host measures, the
//! verbs and their command lines, and the drawing. [`crate::Shell`] owns
//! the surface and the keys.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use vros_command::{Command, Target, Verb};
use vros_ui::text::{Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

use crate::geometry::Grid;
use crate::model::{Model, WinId};
use crate::{Fonts, SANS};

/// How long `Super` is held alone before the peek shows.
pub const PEEK_NS: u64 = 300_000_000;
/// Width of the keys card shown while peeking, and where its second
/// column (what a key does) starts, in logical pixels.
const KEYS_W: f32 = 480.0;
const KEYS_COLUMN: f32 = 190.0;

/// Hint letters, in order. None of them is a verb key, so a letter always
/// selects and a verb always acts.
pub const HINTS: &str = "asfghjlqwertyuoxvbnz";

/// CPU share (thousandths of one CPU) and memory of something.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub cpu_permille: u32,
    pub memory: u64,
}

/// An account's counts and its limits (0: no limit), M18.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Memory committed and its limit, bytes.
    pub memory: (u64, u64),
    pub handles: (u64, u64),
    pub threads: (u64, u64),
    pub processes: (u64, u64),
}

impl Limits {
    /// One line: each count, "of" its limit where there is one.
    pub fn line(&self) -> String {
        let of = |(used, limit): (u64, u64)| {
            if limit == 0 {
                format!("{used}")
            } else {
                format!("{used} of {limit}")
            }
        };
        let memory = if self.memory.1 == 0 {
            mem(self.memory.0)
        } else {
            format!("{} of {}", mem(self.memory.0), mem(self.memory.1))
        };
        format!(
            "memory {memory} · handles {} · threads {} · processes {}",
            of(self.handles),
            of(self.threads),
            of(self.processes)
        )
    }
}

/// How a refused limit is raised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Raise<'a> {
    /// By this command and an option (`vros proc limit task1/web`).
    Line(&'a str),
    /// A service's or driver's: a number of the system manifest.
    Manifest,
    /// The account is not one the shell knows (it may have ended).
    Unknown,
}

/// What a limit refused, as a notification's text: what, the limit, and
/// how it is raised.
pub fn refusal_text(kind: u32, limit: u64, wanted: u64, count: u32, raise: Raise<'_>) -> String {
    use vros_abi::refused;
    let (what, option, is, more) = match kind {
        refused::MEMORY => (
            "memory",
            "--memory",
            mem(limit),
            // Twice the limit, in whole MiB, at least what was asked.
            format!("{}M", (wanted.max(limit * 2)).div_ceil(1 << 20)),
        ),
        refused::HANDLES => (
            "handles",
            "--handles",
            format!("{limit}"),
            format!("{}", limit * 2),
        ),
        refused::THREADS => (
            "threads",
            "--threads",
            format!("{limit}"),
            format!("{}", limit * 2),
        ),
        _ => (
            "processes",
            "--processes",
            format!("{limit}"),
            format!("{}", limit * 2),
        ),
    };
    let times = if count > 1 {
        format!(" ({count} times)")
    } else {
        String::new()
    };
    match raise {
        Raise::Line(line) => {
            format!("refused{times}: its limit of {what} is {is}. More: {line} {option} {more}")
        }
        Raise::Manifest => {
            format!("refused{times}: its limit of {what} is {is}, set in system/manifest.toml")
        }
        Raise::Unknown => format!("refused{times}: its limit of {what} is {is}"),
    }
}

/// What the Lens says about a window's app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Annotation {
    pub pid: u64,
    /// Its provenance cause (`UserIntent`, `Spawned`).
    pub cause: String,
    /// The app and everything it started.
    pub usage: Usage,
    /// Its CPU limit, thousandths of one CPU.
    pub limit: Option<u32>,
    /// Its account's other counts and limits.
    pub limits: Limits,
    pub paused: bool,
    pub background: bool,
    /// Processes it started: (name, pid, CPU permille).
    pub children: Vec<(String, u64, u32)>,
}

/// A process without a window (a service or driver), on the ground strip.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ground {
    pub name: String,
    pub pid: u64,
    pub usage: Usage,
    /// A supervisor service (it can be turned off), not a driver.
    pub service: bool,
    /// Its account's counts and limits, when the shell can see them.
    pub limits: Option<Limits>,
}

/// The live facts the host measures (refreshed while the Lens is open).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub windows: BTreeMap<WinId, Annotation>,
    /// Per task (by index): everything it started.
    pub tasks: Vec<Usage>,
    pub ground: Vec<Ground>,
    /// CPUs online (for the pin prompt's hint).
    pub cpus: u32,
}

/// Something the Lens can select.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Window(WinId),
    /// A task, by index.
    Task(usize),
    /// A ground process, by name.
    Ground(String),
}

/// A verb that asks for a value first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// A CPU limit in percent, or a memory limit as a size (`256M`).
    Limit,
    /// CPUs to pin to.
    Pin,
}

/// The Lens as it is now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lens {
    /// Latched (`Super+I`): hint letters and verbs work.
    pub latched: bool,
    pub selected: Option<Item>,
    /// A verb waiting for its value, and what has been typed.
    pub asking: Option<(Ask, String)>,
    /// The last command's line and its answer (or why it failed).
    pub said: Option<(String, String)>,
}

/// The items, in hint order: the current task's windows left to right,
/// the tasks, then the ground.
pub fn items(model: &Model, facts: &Facts) -> Vec<Item> {
    let mut out: Vec<Item> = model
        .task()
        .windows
        .iter()
        .map(|w| Item::Window(w.id))
        .collect();
    out.extend((0..model.tasks.len()).map(Item::Task));
    out.extend(facts.ground.iter().map(|g| Item::Ground(g.name.clone())));
    out.truncate(HINTS.len());
    out
}

/// The hint letter of item `i`.
pub fn hint(i: usize) -> char {
    HINTS.as_bytes().get(i).map_or('?', |&b| char::from(b))
}

/// How commands name a window.
pub fn target(model: &Model, win: WinId) -> Option<Target> {
    let (task, name, nth) = model.target_of(win)?;
    Some(Target::App { task, name, nth })
}

/// The verbs `item` offers: (key, label).
pub fn verbs(item: &Item, facts: &Facts) -> Vec<(char, &'static str)> {
    match item {
        Item::Window(w) => {
            let paused = facts.windows.get(w).is_some_and(|a| a.paused);
            alloc::vec![
                ('k', "stop"),
                ('p', if paused { "resume" } else { "pause" }),
                ('m', "limit"),
                ('c', "pin"),
                ('`', "log"),
                ('i', "details"),
            ]
        }
        Item::Task(_) => alloc::vec![('k', "stop"), ('m', "limit")],
        Item::Ground(name) => {
            let service = facts.ground.iter().any(|g| &g.name == name && g.service);
            if service {
                alloc::vec![('k', "turn off"), ('`', "log")]
            } else {
                Vec::new()
            }
        }
    }
}

/// What verb key `key` on `item` means: a command to run now, a value to
/// ask for, or nothing (`None`). `` ` `` and `i` are left to the shell.
pub fn verb(item: &Item, key: char, model: &Model, facts: &Facts) -> Option<Result<Command, Ask>> {
    match (item, key) {
        (Item::Window(w), _) => {
            let t = target(model, *w)?;
            let paused = facts.windows.get(w).is_some_and(|a| a.paused);
            match key {
                'i' => Some(Ok(Command::Run {
                    app: "monitor".into(),
                    task: Some(model.current as u32 + 1),
                    args: alloc::vec::Vec::new(),
                })),
                'k' => Some(Ok(Command::Proc(Verb::Stop, t))),
                'p' if paused => Some(Ok(Command::Proc(Verb::Resume, t))),
                'p' => Some(Ok(Command::Proc(Verb::Pause, t))),
                'm' => Some(Err(Ask::Limit)),
                'c' => Some(Err(Ask::Pin)),
                _ => None,
            }
        }
        (Item::Task(n), 'k') => Some(Ok(Command::TaskStop(*n as u32 + 1))),
        (Item::Task(_), 'm') => Some(Err(Ask::Limit)),
        (Item::Ground(name), 'k') if verbs(item, facts).iter().any(|v| v.0 == 'k') => {
            Some(Ok(Command::Svc(vros_command::SvcVerb::Off, name.clone())))
        }
        (Item::Ground(name), '`') if !verbs(item, facts).is_empty() => {
            Some(Ok(Command::Svc(vros_command::SvcVerb::Log, name.clone())))
        }
        _ => None,
    }
}

/// The command line a value being typed makes (what the bottom line shows
/// and what `Enter` runs).
pub fn asked_line(item: &Item, ask: Ask, typed: &str, model: &Model) -> Option<String> {
    let value = if typed.is_empty() { "_" } else { typed };
    // A size (`256M`, `2G`) is memory; a bare number is CPU percent.
    let limit = if typed.ends_with(['M', 'G', 'm', 'g']) {
        format!("--memory {}", typed.to_ascii_uppercase())
    } else {
        format!("--cpu {value}%")
    };
    match (item, ask) {
        (Item::Window(w), Ask::Limit) => {
            Some(format!("vros proc limit {} {limit}", target(model, *w)?))
        }
        (Item::Window(w), Ask::Pin) => Some(format!(
            "vros proc pin {} --cpus {value}",
            target(model, *w)?
        )),
        (Item::Task(n), Ask::Limit) => Some(format!("vros task limit {} {limit}", n + 1)),
        _ => None,
    }
}

/// Whether `c` may be typed into an asked value.
pub fn value_char(ask: Ask, c: char) -> bool {
    match ask {
        Ask::Limit => c.is_ascii_digit() || matches!(c, '.' | 'M' | 'G' | 'm' | 'g'),
        Ask::Pin => c.is_ascii_digit() || c == '-' || c == ',',
    }
}

fn percent(permille: u32) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

fn mem(bytes: u64) -> String {
    let kib = bytes / 1024;
    if kib < 1024 {
        format!("{kib} KiB")
    } else {
        format!("{}.{} MiB", kib / 1024, kib % 1024 * 10 / 1024)
    }
}

/// An item's name as the Lens shows it.
fn item_name(item: &Item, model: &Model) -> String {
    match item {
        Item::Window(w) => target(model, *w).map_or(String::new(), |t| format!("{t}")),
        Item::Task(n) => format!("task {}", n + 1),
        Item::Ground(name) => name.clone(),
    }
}

/// The bottom line: the verbs of the selected item, or the command being
/// typed, or the last command and its answer.
pub fn bottom_line(lens: &Lens, model: &Model, facts: &Facts) -> String {
    if let (Some(item), Some((ask, typed))) = (&lens.selected, &lens.asking) {
        let hint = match ask {
            Ask::Limit => "type a CPU percentage, or a size such as 256M for memory; Enter runs it",
            Ask::Pin => "type CPUs such as 0-1, Enter to run, Esc to cancel",
        };
        return format!(
            "{}    {hint}",
            asked_line(item, *ask, typed, model).unwrap_or_default()
        );
    }
    let mut out = String::new();
    if let Some(item) = &lens.selected {
        out.push_str(&item_name(item, model));
        // A service's or driver's counts and limits (a window's are on
        // its card).
        if let Item::Ground(name) = item
            && let Some(l) = facts
                .ground
                .iter()
                .find(|g| &g.name == name)
                .and_then(|g| g.limits)
        {
            out.push_str(&format!("   {}", l.line()));
        }
        for (k, label) in verbs(item, facts) {
            out.push_str(&format!("   {k} {label}"));
        }
        out.push_str("   esc close");
    } else {
        out.push_str("press a letter to select   esc close");
    }
    if let Some((line, answer)) = &lens.said {
        let answer = answer.lines().next().unwrap_or("");
        out.push_str(&format!("      {line}"));
        if !answer.is_empty() {
            out.push_str(&format!(": {answer}"));
        }
    }
    out
}

/// Where the peek's keys card is on an output of `w` by `h`: bottom right,
/// above the ground strip.
pub fn keys_rect(t: &Tokens, scale: f32, w: i32, h: i32, rail_w: i32) -> Rect {
    let s = Scale(scale);
    let line = s.px(t.scale.small.line_height);
    let pad = s.px(t.space[3]);
    // The ground strip of the peek is one line high.
    let strip_y = h - pad - (line + 2 * pad);
    let rows = crate::keys::lines().count() as i32
        + crate::keys::lines().filter(|l| l.0.is_some()).count() as i32;
    let card_w = s.px(KEYS_W).min(w - rail_w - 2 * pad);
    let card_h = rows * line + 2 * pad;
    Rect::new(w - pad - card_w, strip_y - pad - card_h, card_w, card_h)
}

/// Draws the Lens over the whole output: annotation cards over the
/// current task's windows, the spine (tasks with live totals) at the
/// bottom left, the ground strip, and, when latched, hint letters and the bottom
/// line.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    grid: &Grid,
    rail_w: i32,
    model: &Model,
    facts: &Facts,
    lens: &Lens,
    clock: Option<&str>,
    notes: &[String],
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    c.clear(Rect::new(0, 0, w, h));
    let style = Style {
        size: t.scale.small.size * scale,
        weight: t.scale.small.weight,
        tabular: true,
    };
    let m = fonts.sans.metrics(style.size);
    let line = s.px(t.scale.small.line_height);
    let pad = s.px(t.space[3]);
    let radius = s.px(t.radius.medium);
    let items = items(model, facts);
    let hint_of = |item: &Item| {
        lens.latched
            .then(|| items.iter().position(|i| i == item).map(hint))
            .flatten()
    };
    let selected = |item: &Item| lens.selected.as_ref() == Some(item);
    let ring = match &t.focus.ring {
        vros_ui::tokens::Ring::Task => t.task.color(model.task().hue),
        vros_ui::tokens::Ring::Color(c) => *c,
    };
    let mut text = |c: &mut Canvas<'_>, x: i32, top: i32, s: &str, paint: Paint| -> i32 {
        let shaped = shape(&fonts.sans, s, style);
        let baseline = top + libm::roundf((line as f32 + m.ascent - m.descent) / 2.0) as i32;
        c.text(
            raster,
            SANS,
            &fonts.sans,
            style,
            &shaped,
            x as f32,
            baseline,
            paint,
        );
        libm::ceilf(shaped.width) as i32
    };
    // A card: hairline edge, overlay fill, the selection ring when selected.
    let card = |c: &mut Canvas<'_>, r: Rect, sel: bool| {
        let edge = if sel { &ring } else { &t.line.hairline };
        let ring = if sel { s.px(t.stroke_focus).max(1) } else { 1 };
        c.fill_rounded(r, radius, Paint::from(edge));
        c.fill_rounded(
            Rect::new(r.x + ring, r.y + ring, r.w - 2 * ring, r.h - 2 * ring),
            (radius - ring).max(0),
            Paint::from(&t.surface.overlay),
        );
    };
    let primary = Paint::from(&t.text.primary);
    let secondary = Paint::from(&t.text.secondary);
    let accent = Paint::from(&ring);

    // Annotations over the current task's windows.
    for win in &model.task().windows {
        let item = Item::Window(win.id);
        let a = facts.windows.get(&win.id).cloned().unwrap_or_default();
        let mut lines: Vec<(String, Paint)> = Vec::new();
        let name = target(model, win.id).map_or(win.app.clone(), |t| format!("{t}"));
        lines.push((format!("{name}  pid {}", a.pid), primary));
        lines.push((
            format!("{} · {}", a.cause, model.tasks[model.current].name),
            secondary,
        ));
        let mut state = format!(
            "CPU {}  MEM {}",
            percent(a.usage.cpu_permille),
            mem(a.usage.memory)
        );
        if let Some(l) = a.limit {
            state.push_str(&format!("  limit {}", percent(l)));
        }
        if a.background {
            state.push_str("  background");
        }
        if a.paused {
            state.push_str("  paused");
        }
        lines.push((state, primary));
        lines.push((a.limits.line(), secondary));
        for (i, (name, pid, cpu)) in a.children.iter().enumerate() {
            let branch = if i + 1 == a.children.len() {
                "└"
            } else {
                "├"
            };
            lines.push((
                format!("{branch} {name}  {pid}  {}", percent(*cpu)),
                secondary,
            ));
        }
        let area = grid.content(grid.window(win.col, win.span));
        let r = Rect::new(
            area.x + pad,
            area.y + pad,
            (area.w - 2 * pad).clamp(1, s.px(360.0)),
            lines.len() as i32 * line + 2 * pad,
        );
        card(c, r, selected(&item));
        let mut x = r.x + pad;
        if let Some(letter) = hint_of(&item) {
            x += text(c, x, r.y + pad, &format!("[{letter}] "), accent);
        }
        for (i, (l, paint)) in lines.iter().enumerate() {
            text(c, x, r.y + pad + i as i32 * line, l, *paint);
        }
    }

    // The ground strip and, when latched, the bottom line.
    let bottom_rows = if lens.latched { 2 } else { 1 };
    let strip = Rect::new(
        rail_w + pad,
        h - pad - (bottom_rows * line + 2 * pad),
        w - rail_w - 2 * pad,
        bottom_rows * line + 2 * pad,
    );
    card(c, strip, false);
    let mut x = strip.x + pad;
    x += text(c, x, strip.y + pad, "GROUND  ", secondary);
    for g in &facts.ground {
        let item = Item::Ground(g.name.clone());
        if x > strip.right() - s.px(120.0) {
            text(c, x, strip.y + pad, "…", secondary);
            break;
        }
        if let Some(letter) = hint_of(&item) {
            x += text(c, x, strip.y + pad, &format!("[{letter}] "), accent);
        }
        let paint = if selected(&item) { accent } else { primary };
        x += text(
            c,
            x,
            strip.y + pad,
            &format!("{} {}   ", g.name, percent(g.usage.cpu_permille)),
            paint,
        );
    }
    if lens.latched {
        let line_text = bottom_line(lens, model, facts);
        text(c, strip.x + pad, strip.y + pad + line, &line_text, primary);
    }

    // The spine: tasks with live totals, the clock at its foot.
    let spine_w = s.px(260.0);
    let rows = model.tasks.len() as i32 + 1 + i32::from(clock.is_some());
    // Bottom left, above the ground strip, clear of titles and cards.
    let spine_h = rows * line + 2 * pad;
    let spine = Rect::new(rail_w + pad, strip.y - pad - spine_h, spine_w, spine_h);
    card(c, spine, false);
    text(c, spine.x + pad, spine.y + pad, "TASKS", secondary);
    for (i, task) in model.tasks.iter().enumerate() {
        let item = Item::Task(i);
        let top = spine.y + pad + (i as i32 + 1) * line;
        if selected(&item) {
            c.fill_rounded(
                Rect::new(spine.x + 1, top, spine.w - 2, line),
                s.px(t.radius.small),
                Paint::from(&t.focus.selection),
            );
        }
        let mut x = spine.x + pad;
        if let Some(letter) = hint_of(&item) {
            x += text(c, x, top, &format!("[{letter}] "), accent);
        }
        let side = s.px(t.space[3]);
        c.fill_rounded(
            Rect::new(x, top + (line - side) / 2, side, side),
            1,
            Paint::from(&t.task.color(task.hue)),
        );
        x += side + s.px(t.space[2]);
        let u = facts.tasks.get(i).copied().unwrap_or_default();
        let mark = if i == model.current { " ·" } else { "" };
        text(
            c,
            x,
            top,
            &format!(
                "{}{mark}  CPU {}  {}",
                task.name,
                percent(u.cpu_permille),
                mem(u.memory)
            ),
            primary,
        );
    }
    if let Some(clock) = clock {
        let top = spine.y + pad + (model.tasks.len() as i32 + 1) * line;
        text(c, spine.x + pad, top, clock, secondary);
    }

    // While peeking (Super held), every key the system takes, at the
    // bottom right: the table the shell matches key presses against.
    if !lens.latched {
        let r = keys_rect(t, scale, w, h, rail_w);
        card(c, r, false);
        c.set_clip(Rect::new(r.x, r.y.max(0), r.w - pad, r.h));
        let mut top = r.y + pad;
        for (heading, keys, what) in crate::keys::lines() {
            if let Some(h) = heading {
                text(c, r.x + pad, top, h, secondary);
                top += line;
            }
            text(c, r.x + pad, top, keys, primary);
            text(c, r.x + pad + s.px(KEYS_COLUMN), top, what, secondary);
            top += line;
        }
        c.set_clip(Rect::new(0, 0, w, h));
    }

    // Notifications that came since the Lens was last open, above the
    // spine.
    if !notes.is_empty() {
        let card_h = (notes.len() as i32 + 1) * line + 2 * pad;
        let r = Rect::new(
            spine.x,
            spine.y - pad - card_h,
            (w - rail_w - 2 * pad).min(s.px(560.0)),
            card_h,
        );
        card(c, r, false);
        text(c, r.x + pad, r.y + pad, "NOTIFICATIONS", secondary);
        c.set_clip(Rect::new(r.x, r.y, r.w - pad, r.h));
        for (i, n) in notes.iter().enumerate() {
            text(c, r.x + pad, r.y + pad + (i as i32 + 1) * line, n, primary);
        }
        c.set_clip(Rect::new(0, 0, w, h));
    }
}
