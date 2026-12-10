//! The shell (DESIGN.md §6): the rail (a 4 px strip on the left edge, one
//! segment per task, the current one lit in its colour), tasks whose
//! windows sit on a 12-column grid with hairline frames and title strips
//! (M6), the Command surface (`Super+Space`) and the switcher
//! (`Super+Tab`). Everything is drawn from design tokens at the output's
//! scale, on any [`Platform`]: `platform-vros` on VROS, `platform-host` in
//! a window on the development machine. What only a system can do (start
//! apps, hand them keys, place their content) goes through [`Host`].
//!
//! Every action that changes the system has a command line
//! (`vros-command`); [`Shell::execute`] runs them, whether they come from
//! a key, the Command surface or the `vros` CLI, and tells the host each
//! one that ran so it can log its line (M7).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use vros_abi::appproto::{CLIPBOARD_MAX, PASTE_WINDOW_NS, pointer};
use vros_ui::icons::Icons;
use vros_ui::platform::{
    Error, Event, Key, Mode, Output, OutputAt, Placement, Platform, SurfaceId, modifier,
};
use vros_ui::text::{Font, Rasterizer, Style, shape};
use vros_ui::tokens::{Color, Tokens};
use vros_ui::{Canvas, Paint, Rect, Scale};

pub mod clock;
pub mod command;
pub mod drawer;
mod everyday;
pub mod geometry;
pub mod keys;
pub mod lens;
pub mod lock;
pub mod model;
pub mod notes;
pub mod settings;

pub use command::{App, Group, Item, Service};
pub use drawer::LogOf;
use geometry::Grid;
use model::{Model, WinId};
pub use vros_command::{Command, Target};

/// A QOI image's size (for wallpapers), or `None` if it is not one.
pub fn qoi_size(data: &[u8]) -> Option<(u32, u32)> {
    vros_qoi::Header::read(data).map(|h| (h.width, h.height))
}

#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod shell_tests;
#[cfg(test)]
mod tests;

/// What the input line shows while empty.
pub const PLACEHOLDER: &str = "Search apps, settings, processes, files and tasks";
/// The prompt before the input.
const PROMPT: &str = "\u{203A}";
/// Rail segment length, logical px.
const SEGMENT: f32 = 40.0;
/// The Command surface's top edge, as a fraction of the output's height.
const COMMAND_TOP: f32 = 0.2;
/// Font numbers in the glyph cache.
pub(crate) const SANS: usize = 0;
/// What the switcher's input line shows while empty.
pub const SWITCHER_PLACEHOLDER: &str = "Switch to a window: type to filter";
/// Most result rows the Command surface and the switcher show.
pub const MAX_ROWS: usize = 8;
/// What the Command surface says while the shell waits for the store.
pub const STORE_WORKING: &str =
    "working: the store is reading and checking packages (this can take a minute)…";
/// Most characters a paste may bring the Command input to.
const QUERY_MAX: usize = 512;
/// Stacking: windows (frame, then content above it), rail, Command.
const Z_WALLPAPER: i32 = -100;
const Z_WINDOWS: i32 = 100;
const Z_RAIL: i32 = 1000;
const Z_DRAWER: i32 = 1200;
const Z_LENS: i32 = 1500;
const Z_COMMAND: i32 = 2000;
const Z_POINTER: i32 = 3000;
/// The home folder as the shell lists it (apps with `home` see it as `/`).
const HOME: &str = "/volume/home/";

/// HID usages (keyboard page) the shell acts on.
pub mod usage {
    pub const A: u16 = 0x04;
    pub const Z: u16 = 0x1D;
    pub const H: u16 = 0x0B;
    pub const L: u16 = 0x0F;
    pub const N: u16 = 0x11;
    pub const V: u16 = 0x19;
    pub const O: u16 = 0x12;
    pub const W: u16 = 0x1A;
    pub const I: u16 = 0x0C;
    pub const GRAVE: u16 = 0x35;
    pub const ONE: u16 = 0x1E;
    pub const NINE: u16 = 0x26;
    pub const ENTER: u16 = 0x28;
    pub const ESCAPE: u16 = 0x29;
    pub const BACKSPACE: u16 = 0x2A;
    pub const TAB: u16 = 0x2B;
    pub const SPACE: u16 = 0x2C;
    pub const LEFT_BRACKET: u16 = 0x2F;
    pub const RIGHT_BRACKET: u16 = 0x30;
    pub const RIGHT: u16 = 0x4F;
    pub const LEFT: u16 = 0x50;
    pub const DOWN: u16 = 0x51;
    pub const UP: u16 = 0x52;
    pub const LEFT_SUPER: u16 = 0xE3;
    pub const RIGHT_SUPER: u16 = 0xE7;
}

/// A mode as it is said: `1920x1080 at 60 Hz`.
fn mode_text(m: Mode) -> String {
    alloc::format!(
        "{}x{} at {} Hz",
        m.width,
        m.height,
        vros_command::print_scale(m.refresh_mhz)
    )
}

/// A scale as thousandths.
fn scale_milli(scale: f32) -> u32 {
    (scale * 1000.0 + 0.5) as u32
}

/// The fonts the shell draws with (IBM Plex, DESIGN.md §7).
pub struct Fonts<'a> {
    pub sans: Font<'a>,
    pub mono: Font<'a>,
}

/// Where the shell's surfaces go on an output, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub rail: Rect,
    pub command: Rect,
}

impl Layout {
    pub fn new(t: &Tokens, out: &Output) -> Self {
        let s = Scale(out.scale);
        let (w, h) = (out.width as i32, out.height as i32);
        let rail = Rect::new(0, 0, s.px(t.layout.rail_width), h);
        let margin = s.px(t.space[8]);
        let cw = s.px(t.layout.command_width).min(w - 2 * margin).max(1);
        let ch = s.px(2.0 * t.space[5] + t.scale.body.line_height);
        let top = libm::roundf(h as f32 * COMMAND_TOP) as i32;
        Layout {
            rail,
            command: Rect::new((w - cw) / 2, top, cw, ch),
        }
    }
}

/// The rail: `tasks` segments from the top, `current` lit in its task
/// colour, the others in `line.strong`; with `mark`, a short segment at
/// its foot in `state.info` (unread notifications).
pub fn draw_rail(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    tasks: usize,
    current: usize,
    mark: bool,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    c.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.sunken));
    let top = t.space[5];
    for i in 0..tasks {
        let y = top + i as f32 * (SEGMENT + t.space[2]);
        let r = s.rect(0.0, y, t.layout.rail_width, SEGMENT);
        let color = if i == current {
            t.task.color(i)
        } else {
            t.line.strong
        };
        c.fill(Rect::new(0, r.y, w, r.h), Paint::from(&color));
    }
    if mark {
        let side = s.px(SEGMENT / 4.0);
        c.fill(
            Rect::new(0, h - s.px(t.space[5]) - side, w, side),
            Paint::from(&t.state.info),
        );
    }
}

/// One row of a list under the input line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// A heading drawn above the row when it differs from the row
    /// before's.
    pub group: Option<Group>,
    pub name: String,
    pub detail: String,
    /// A task colour swatch before the name.
    pub hue: Option<usize>,
    /// The theme icon before the name (none drawn if the theme has none).
    pub icon: Option<String>,
}

/// Heights of the parts of a panel, physical px.
struct PanelMetrics {
    input: i32,
    row: i32,
    heading: i32,
    pad: i32,
}

impl PanelMetrics {
    fn new(t: &Tokens, scale: f32) -> Self {
        let s = Scale(scale);
        PanelMetrics {
            input: s.px(2.0 * t.space[5] + t.scale.body.line_height),
            row: s.px(t.scale.body.line_height + t.space[3]),
            heading: s.px(t.scale.caption.line_height + t.space[2]),
            pad: s.px(t.space[3]),
        }
    }

    /// The panel's height with `rows` (headings counted).
    fn height(&self, rows: &[Row]) -> i32 {
        if rows.is_empty() {
            return self.input;
        }
        let headings = headings(rows).count() as i32;
        self.input + self.pad + headings * self.heading + rows.len() as i32 * self.row + self.pad
    }
}

/// The rows that start a new group.
fn headings(rows: &[Row]) -> impl Iterator<Item = (usize, Group)> + '_ {
    rows.iter().enumerate().filter_map(|(i, r)| {
        let g = r.group?;
        (i == 0 || rows[i - 1].group != Some(g)).then_some((i, g))
    })
}

/// The tallest a panel gets: the input line, two headings and
/// [`MAX_ROWS`] rows.
pub fn panel_max_height(t: &Tokens, scale: f32) -> i32 {
    let m = PanelMetrics::new(t, scale);
    m.input + 2 * m.pad + 2 * m.heading + MAX_ROWS as i32 * m.row
}

/// The empty Command surface: a raised panel with a hairline edge, the
/// prompt, the caret in the current task's colour, and the placeholder.
pub fn draw_command(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    task: usize,
) {
    let mut none = Icons::new(&[][..]);
    draw_panel(
        c,
        t,
        scale,
        fonts,
        raster,
        task,
        "",
        PLACEHOLDER,
        &[],
        0,
        &mut none,
    );
}

fn body_style(t: &Tokens, scale: f32) -> Style {
    Style {
        size: t.scale.body.size * scale,
        weight: t.scale.body.weight,
        tabular: false,
    }
}

/// A panel (the Command surface or the switcher): the input line with the
/// prompt, `query` (or `placeholder` while it is empty) and the caret in
/// task `task`'s colour; below it `rows`, `selected` highlighted. Clears
/// the rest of the canvas.
#[allow(clippy::too_many_arguments)]
pub fn draw_panel(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    task: usize,
    query: &str,
    placeholder: &str,
    rows: &[Row],
    selected: usize,
    icons: &mut Icons<&[u8]>,
) {
    let s = Scale(scale);
    let m = PanelMetrics::new(t, scale);
    let w = c.width();
    c.clear(Rect::new(0, 0, w, c.height()));
    let panel = Rect::new(0, 0, w, m.height(rows).min(c.height()));
    let radius = s.px(t.radius.large);
    let hair = 1;
    c.fill_rounded(panel, radius, Paint::from(&t.line.hairline));
    c.fill_rounded(
        Rect::new(hair, hair, w - 2 * hair, panel.h - 2 * hair),
        (radius - hair).max(0),
        Paint::from(&t.surface.overlay),
    );

    let style = body_style(t, scale);
    let metrics = fonts.sans.metrics(style.size);
    let pad = s.px(t.space[5]);
    let line_h = s.px(t.scale.body.line_height);
    // Centre the ascent-to-descent box in a line of height `h` at `top`.
    let baseline_in = |top: i32, h: i32, m: &vros_ui::text::LineMetrics| {
        top + libm::roundf((h as f32 + m.ascent - m.descent) / 2.0) as i32
    };
    let baseline = baseline_in(pad, line_h, &metrics);
    let mut x = pad as f32;
    let prompt = shape(&fonts.sans, PROMPT, style);
    c.text(
        raster,
        SANS,
        &fonts.sans,
        style,
        &prompt,
        x,
        baseline,
        Paint::from(&t.text.secondary),
    );
    x += prompt.width + s.px(t.space[3]) as f32;
    if !query.is_empty() {
        let typed = shape(&fonts.sans, query, style);
        c.text(
            raster,
            SANS,
            &fonts.sans,
            style,
            &typed,
            x,
            baseline,
            Paint::from(&t.text.primary),
        );
        x += typed.width + s.px(t.space[1]) as f32;
    }
    // The caret: focus stroke wide, ascent plus descent tall, in the
    // task's colour (focus ring = "task").
    let caret_w = s.px(t.stroke_focus).max(1);
    let caret_h = libm::roundf(metrics.ascent + metrics.descent) as i32;
    let caret_x = libm::roundf(x) as i32;
    c.fill(
        Rect::new(
            caret_x,
            baseline - libm::roundf(metrics.ascent) as i32,
            caret_w,
            caret_h,
        ),
        Paint::from(&caret_color(t, task)),
    );
    if query.is_empty() {
        x = (caret_x + caret_w + s.px(t.space[2])) as f32;
        let placeholder = shape(&fonts.sans, placeholder, style);
        c.text(
            raster,
            SANS,
            &fonts.sans,
            style,
            &placeholder,
            x,
            baseline,
            Paint::from(&t.text.muted),
        );
    }
    if rows.is_empty() {
        return;
    }
    // The list.
    c.fill(
        Rect::new(hair, m.input, w - 2 * hair, 1),
        Paint::from(&t.line.hairline),
    );
    let caption = Style {
        size: t.scale.caption.size * scale,
        weight: t.scale.caption.weight,
        tabular: false,
    };
    let caption_m = fonts.sans.metrics(caption.size);
    let inner = s.px(t.space[3]);
    let mut y = m.input + m.pad;
    for (i, row) in rows.iter().enumerate() {
        if let Some(g) = row.group
            && (i == 0 || rows[i - 1].group != Some(g))
        {
            let b = baseline_in(y, m.heading, &caption_m);
            let label = shape(&fonts.sans, g.label(), caption);
            c.text(
                raster,
                SANS,
                &fonts.sans,
                caption,
                &label,
                pad as f32,
                b,
                Paint::from(&t.text.muted),
            );
            y += m.heading;
        }
        if i == selected {
            c.fill_rounded(
                Rect::new(inner, y, w - 2 * inner, m.row),
                s.px(t.radius.small),
                Paint::from(&t.focus.selection),
            );
        }
        let b = baseline_in(y, m.row, &metrics);
        let mut x = pad as f32;
        if let Some(hue) = row.hue {
            let side = s.px(t.space[3]);
            c.fill_rounded(
                Rect::new(pad, y + (m.row - side) / 2, side, side),
                s.px(t.radius.small) / 2,
                Paint::from(&t.task.color(hue)),
            );
            x += (side + s.px(t.space[3])) as f32;
        }
        if let Some(icon) = &row.icon {
            let side = (m.row * 3 / 5).max(1);
            if icons.draw(
                c,
                icon,
                x as i32,
                y + (m.row - side) / 2,
                side as u32,
                Paint::from(&t.text.secondary),
            ) {
                x += (side + s.px(t.space[3])) as f32;
            }
        }
        let name = shape(&fonts.sans, &row.name, style);
        c.text(
            raster,
            SANS,
            &fonts.sans,
            style,
            &name,
            x,
            b,
            Paint::from(&t.text.primary),
        );
        x += name.width + s.px(t.space[4]) as f32;
        let detail = shape(&fonts.sans, &row.detail, style);
        c.text(
            raster,
            SANS,
            &fonts.sans,
            style,
            &detail,
            x,
            b,
            Paint::from(&t.text.secondary),
        );
        y += m.row;
    }
}

/// A window frame of the canvas's size: the hairline edge with the
/// window radius, the title strip with `title` on the left and `stats`
/// (tabular figures) on the right, and, when focused, a 2 px mark in the
/// task's colour on the left edge. The content area is left to the app's
/// surface, placed above it.
#[allow(clippy::too_many_arguments)]
pub fn draw_frame(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    grid: &Grid,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    title: &str,
    stats: &str,
    focus: Option<usize>,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    let all = Rect::new(0, 0, w, h);
    let hair = 1;
    let raised = Paint::from(&t.surface.raised);
    // An opaque body covers everything but the edges: only bands as wide
    // as the corners are cleared and outlined first (one pass over a
    // large frame instead of three, which a scale change has to redraw
    // before the next vblank).
    let band = grid.radius.max(hair) + hair;
    let edges = if raised.alpha() == 255 {
        [
            Rect::new(0, 0, w, band),
            Rect::new(0, h - band, w, band),
            Rect::new(0, band, band, h - 2 * band),
            Rect::new(w - band, band, band, h - 2 * band),
        ]
    } else {
        [
            all,
            Rect::new(0, 0, 0, 0),
            Rect::new(0, 0, 0, 0),
            Rect::new(0, 0, 0, 0),
        ]
    };
    for e in edges {
        c.set_clip(e);
        c.clear(all);
        c.fill_rounded(all, grid.radius, Paint::from(&t.line.hairline));
    }
    c.set_clip(all);
    c.fill_rounded(
        Rect::new(hair, hair, w - 2 * hair, h - 2 * hair),
        (grid.radius - hair).max(0),
        raised,
    );
    c.fill(
        Rect::new(hair, grid.strip - 1, w - 2 * hair, 1),
        Paint::from(&t.line.hairline),
    );
    let style = Style {
        size: t.scale.small.size * scale,
        weight: t.scale.small.weight,
        tabular: false,
    };
    let m = fonts.sans.metrics(style.size);
    let baseline = libm::roundf((grid.strip as f32 + m.ascent - m.descent) / 2.0) as i32;
    let pad = s.px(t.space[4]);
    let stats_line = shape(
        &fonts.sans,
        stats,
        Style {
            tabular: true,
            ..style
        },
    );
    let stats_x = w as f32 - pad as f32 - stats_line.width;
    c.set_clip(Rect::new(0, 0, (stats_x as i32 - pad).max(0), h));
    let title_line = shape(&fonts.sans, title, style);
    c.text(
        raster,
        SANS,
        &fonts.sans,
        style,
        &title_line,
        pad as f32,
        baseline,
        Paint::from(&t.text.primary),
    );
    c.set_clip(all);
    c.text(
        raster,
        SANS,
        &fonts.sans,
        Style {
            tabular: true,
            ..style
        },
        &stats_line,
        stats_x,
        baseline,
        Paint::from(&t.text.secondary),
    );
    if let Some(hue) = focus {
        let mark = s.px(t.stroke_focus).max(1);
        c.fill(
            Rect::new(0, grid.radius, mark, (h - 2 * grid.radius).max(0)),
            Paint::from(&t.task.color(hue)),
        );
    }
}

/// The pointer: a wedge pointing up-left, light with a dark edge, its tip
/// at (0, 0).
pub fn draw_pointer(c: &mut Canvas<'_>, t: &Tokens) {
    let (w, h) = (c.width(), c.height());
    c.clear(Rect::new(0, 0, w, h));
    let edge = Paint::from(&t.text.inverse);
    let body = Paint::from(&t.text.primary);
    let width = |r: i32| ((r as f32 * 0.62) as i32 + 1).min(w);
    for r in 0..h {
        c.fill(Rect::new(0, r, width(r), 1), edge);
        if r > 1 && r < h - 1 {
            c.fill(Rect::new(1, r, (width(r) - 2).max(0), 1), body);
        }
    }
}

fn caret_color(t: &Tokens, task: usize) -> Color {
    t.task.color(task)
}

/// Where an app window's content goes (output pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arrange {
    pub content: Rect,
    /// False while the window's task is not the current one.
    pub shown: bool,
    pub z: i32,
    /// Move there by the clock: (duration in ms, curve).
    pub animate: Option<(u32, [f32; 4])>,
    /// The window's task colour.
    pub hue: usize,
    /// The scale of the output it is on (thousandths).
    pub scale_milli: u32,
}

/// What the pointer did over a window's content, for its app
/// (`appproto::POINTER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerAt {
    /// An `appproto::pointer` kind.
    pub kind: u8,
    /// The button of a press or release (1 left, 2 right, 3 middle).
    pub button: u8,
    /// Modifier keys held.
    pub modifiers: u8,
    /// Pixels from the content's top left corner.
    pub x: i32,
    pub y: i32,
    /// Wheel notches (positive: away from the user).
    pub dy: i32,
}

/// Why a command did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fail {
    /// The task, app, process or service it names does not exist.
    NotFound,
    /// It names something the shell may not act on.
    Denied,
    /// This shell cannot do that (yet, or on this host).
    Unsupported,
    /// The system refused or failed.
    Failed,
}

/// A command's answer: text to show, or why it did not run.
pub type Answer = Result<String, (Fail, String)>;

/// A theme as the host reads it: tokens and the wallpaper (QOI), if any.
/// The third part is the theme package (`vros_ui::icons`) with its icons.
pub type Theme = (Tokens, Option<&'static [u8]>, &'static [u8]);

/// What the shell needs from the system for app windows.
pub trait Host {
    /// Starts `app` as window `win` in task `task`, with the intent of the
    /// key press that asked for it; false if it could not.
    fn launch(&mut self, app: &App, task: usize, win: WinId, args: &[String]) -> bool;
    /// A key for window `win`'s app.
    fn key(&mut self, win: WinId, key: &Key);
    /// The pointer did something over window `win`'s content.
    fn pointer(&mut self, _win: WinId, _at: &PointerAt) {}
    /// Window `win` was closed (`Super+W`): its app should end.
    fn close(&mut self, win: WinId);
    /// Where window `win`'s content goes now.
    fn arrange(&mut self, win: WinId, a: Arrange);
    /// Runs a command the shell does not carry out itself (stopping,
    /// pausing and limiting apps and tasks, `why`, logs, `ps`, services),
    /// with the tasks and windows as they are.
    fn system(&mut self, cmd: &Command, model: &Model) -> Answer {
        let _ = model;
        Err((Fail::Unsupported, alloc::format!("{cmd}: not on this host")))
    }
    /// Task `task` was stopped and its windows are gone: drop what the
    /// host keeps for it (later tasks move down one); false keeps the
    /// task (something in it still runs).
    fn task_removed(&mut self, task: usize) -> bool {
        let _ = task;
        true
    }
    /// Command `line` (canonical form) ran, or failed with `failed`
    /// (queries, which change nothing, are not reported).
    fn ran(&mut self, line: &str, failed: Option<&str>) {
        let _ = (line, failed);
    }
    /// What command `line` answered (every command, queries too).
    fn answered(&mut self, line: &str, answer: &Answer) {
        let _ = (line, answer);
    }
    /// The log the drawer shows (the last part of it is enough).
    fn log_text(&mut self, of: &LogOf) -> String {
        let _ = of;
        String::new()
    }
    /// The supervisor's services, for `:services`.
    fn services(&mut self) -> Vec<Service> {
        Vec::new()
    }
    /// Theme `name`'s tokens and wallpaper (QOI), for `vros theme use`;
    /// on success the host also tells its apps (`appproto::THEME`).
    fn theme(&mut self, name: &str) -> Result<Theme, (Fail, String)> {
        Err((Fail::NotFound, alloc::format!("no theme {name}")))
    }

    /// The entries of directory `path` (`/` first), for the files scope.
    fn list_dir(&mut self, path: &str) -> Vec<command::Entry> {
        let _ = path;
        Vec::new()
    }
    /// Keeps the settings file's new text ([`settings::FILE`]).
    fn save_settings(&mut self, text: &str) {
        let _ = text;
    }
    /// Whether a password is set (M17): only then does the screen lock.
    fn has_password(&mut self) -> bool {
        false
    }
    /// Whether `entry` is the password.
    fn check_password(&mut self, entry: &str) -> bool {
        let _ = entry;
        false
    }
    /// Keeps a new password (its salted hash), or none; why not, if it
    /// could not be kept.
    fn set_password(&mut self, new: Option<&str>) -> Result<(), String> {
        let _ = new;
        Err(String::from("this host keeps no password"))
    }
}

/// A host without apps (the development window, tests).
pub struct NoApps;

impl Host for NoApps {
    fn launch(&mut self, _: &App, _: usize, _: WinId, _: &[String]) -> bool {
        false
    }
    fn key(&mut self, _: WinId, _: &Key) {}
    fn close(&mut self, _: WinId) {}
    fn arrange(&mut self, _: WinId, _: Arrange) {}
}

/// A window's frame surface and what it shows.
struct Frame {
    surface: SurfaceId,
    rect: Rect,
    shown: bool,
    /// The screen it is on (index into `Shell::screens`) and that screen's
    /// scale when it was made.
    screen: usize,
    scale: f32,
    /// Title, stats and focus mark as last drawn.
    drawn: Option<(String, String, Option<usize>)>,
}

/// What the panel surface is showing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Panel {
    Closed,
    Command,
    /// The switcher: the window list is the MRU order when it opened.
    Switcher(Vec<WinId>),
    /// `vros password` asking in the Command surface; what is typed is
    /// shown as dots.
    Password(lock::Ask),
}

/// An opacity fade of the panel.
struct Fade {
    start_ns: u64,
    from: u8,
    to: u8,
    ms: f32,
    curve: [f32; 4],
}

/// The running shell: its surfaces on one platform.
/// An output the shell shows a task on (DESIGN.md §6.6), with its rail.
struct Screen {
    at: OutputAt,
    /// The task it shows.
    task: usize,
    rail: SurfaceId,
    grid: Grid,
    /// Its wallpaper surface, once scaled, the size it was made for and
    /// the wallpaper's generation (`Shell::wall_gen`).
    wall: Option<(SurfaceId, (u32, u32), u32)>,
}

/// Output rows of a wallpaper scaled per step of the event loop, so input
/// keeps flowing while it is made (about 1 ms each on KVM for a 5120 ×
/// 2880 image on a 1080p output).
const WALL_ROWS_PER_STEP: u32 = 8;

/// The wallpaper being scaled for one output.
struct WallJob<'a> {
    /// The output's index.
    output: u32,
    generation: u32,
    size: (u32, u32),
    surface: SurfaceId,
    scaler: vros_qoi::Scaler<'a>,
}

pub struct Shell<'a> {
    tokens: Tokens,
    fonts: Fonts<'a>,
    raster: Rasterizer,
    /// Every output, left to right; the focused one's output, grid and
    /// origin are also in `output`, `grid` and `origin`.
    screens: Vec<Screen>,
    focus: usize,
    output: Output,
    grid: Grid,
    origin: (i32, i32),
    panel_surface: SurfaceId,
    /// Where the panel is (plane pixels), and the output and scale it was
    /// made for.
    panel_rect: Rect,
    panel_for: (u32, u32, u32),
    apps: Vec<App>,
    model: Model,
    frames: BTreeMap<WinId, Frame>,
    stats: BTreeMap<WinId, String>,
    panel: Panel,
    query: String,
    selected: usize,
    /// Panel opacity as last placed.
    opacity: u8,
    fade: Option<Fade>,
    /// Key presses the shell kept, so their releases are kept too.
    kept: Vec<u16>,
    /// The clipboard's text (M17): what an app or the shell last copied.
    clipboard: String,
    /// The window the last key press went to, and when: its app may ask
    /// for the clipboard for a moment after (`PASTE_WINDOW_NS`).
    last_key: Option<(WinId, u64)>,
    /// The pointer's surface, once it has moved, and where it is.
    pointer: Option<SurfaceId>,
    pointer_at: (i32, i32),
    /// The scale the pointer was drawn at.
    pointer_scale: f32,
    /// The window whose app was last told where the pointer is.
    pointer_in: Option<WinId>,
    /// The window a held button went down in, and the button: its app
    /// gets the moves and the release.
    pointer_grab: Option<(WinId, u8)>,
    /// Modifier keys as of the last key.
    modifiers: u8,
    /// Something changed since the shell last said it was settled.
    unsettled: bool,
    /// When the last move ends.
    busy_until: u64,
    /// The Lens, while shown, its surface (made on first use) and the
    /// facts it shows.
    lens: Option<lens::Lens>,
    lens_surface: Option<SurfaceId>,
    facts: lens::Facts,
    /// The host should measure facts now.
    want_facts: bool,
    /// When `Super` went down alone (for the peek).
    super_down: Option<u64>,
    /// The services `:services` lists (asked when it is typed).
    services: Vec<Service>,
    /// What the settings file holds (every setting command that ran).
    settings: settings::Settings,
    /// The settings `:` lists (made when it is typed).
    setting_rows: Vec<settings::Setting>,
    /// The modes of the output a typed `vros display N mode` line names.
    mode_rows: Option<(u32, Vec<Mode>)>,
    /// The files scope's directory and its entries (listed once per
    /// directory typed).
    files: Option<(String, Vec<command::Entry>)>,
    /// The home folder's entries, listed once two characters are typed
    /// (plain text finds files by name; M18).
    home: Option<Vec<command::Entry>>,
    /// The welcome lines are showing; the next key records that.
    welcoming: bool,
    /// Key presses taken since the start (repeats not counted).
    keys_seen: u64,
    /// The last re-layout's parts: rails, panel, windows, the rest.
    relayout_ns: [u64; 4],
    /// What the last command run from the Command surface answered.
    answer: Option<Vec<String>>,
    /// The log drawer: whose log, its surface, and the text shown.
    drawer: Option<LogOf>,
    drawer_surface: Option<SurfaceId>,
    drawer_text: String,
    /// The theme's wallpaper (QOI), if it has one.
    wallpaper: Option<&'a [u8]>,
    /// Counts wallpaper changes: a screen's wallpaper of an older one is
    /// made again (and shown until then).
    wall_gen: u32,
    wall_job: Option<WallJob<'a>>,
    /// Outputs whose wallpaper was shown since the host last asked.
    walls_shown: Vec<u32>,
    /// The theme's icons (from its package).
    icons: Icons<&'a [u8]>,
    /// The clock, notifications and the lock (M17).
    ev: everyday::Everyday,
}

impl<'a> Shell<'a> {
    /// Makes, draws and places the shell's surfaces: the rail, and the
    /// Command surface (shown if `command_open`, as in the M5 goldens).
    pub fn start(
        p: &mut dyn Platform,
        tokens: Tokens,
        fonts: Fonts<'a>,
        apps: Vec<App>,
        command_open: bool,
    ) -> Result<Self, Error> {
        let outputs = p.outputs();
        let first = outputs.first().copied().ok_or(Error::Invalid)?;
        let output = first.output;
        let layout = Layout::new(&tokens, &output);
        let max_h = panel_max_height(&tokens, output.scale).max(layout.command.h);
        let panel_surface = p.create_surface(layout.command.w as u32, max_h as u32, false)?;
        let grid = Grid::new(&tokens, &output);
        let mut shell = Shell {
            model: Model::new(grid.columns),
            tokens,
            fonts,
            raster: Rasterizer::new(),
            screens: Vec::new(),
            focus: 0,
            output,
            grid,
            origin: (first.x, first.y),
            panel_surface,
            panel_rect: Rect::new(
                layout.command.x + first.x,
                layout.command.y + first.y,
                layout.command.w,
                max_h,
            ),
            panel_for: (first.index, scale_milli(output.scale), output.width),
            apps,
            frames: BTreeMap::new(),
            stats: BTreeMap::new(),
            panel: if command_open {
                Panel::Command
            } else {
                Panel::Closed
            },
            query: String::new(),
            selected: 0,
            opacity: if command_open { 255 } else { 0 },
            fade: None,
            kept: Vec::new(),
            pointer: None,
            pointer_at: (0, 0),
            pointer_scale: 0.0,
            pointer_in: None,
            pointer_grab: None,
            modifiers: 0,
            unsettled: true,
            busy_until: 0,
            lens: None,
            lens_surface: None,
            facts: lens::Facts::default(),
            want_facts: false,
            super_down: None,
            services: Vec::new(),
            clipboard: String::new(),
            last_key: None,
            settings: settings::Settings::default(),
            setting_rows: Vec::new(),
            mode_rows: None,
            files: None,
            home: None,
            welcoming: false,
            keys_seen: 0,
            relayout_ns: [0; 4],
            answer: None,
            drawer: None,
            drawer_surface: None,
            drawer_text: String::new(),
            wallpaper: None,
            wall_gen: 0,
            wall_job: None,
            walls_shown: Vec::new(),
            icons: Icons::new(&[]),
            ev: everyday::Everyday::default(),
        };
        for at in outputs {
            shell.add_screen(p, at)?;
        }
        shell.model.current = shell.screens[0].task;
        shell.draw_rails(p);
        shell.draw_panel(p)?;
        shell.place_panel(p, shell.opacity)?;
        Ok(shell)
    }

    /// Shows output `at`: the first task no output shows (or a new one),
    /// with a rail. The rail is drawn by `draw_rails`.
    fn add_screen(&mut self, p: &mut dyn Platform, at: OutputAt) -> Result<(), Error> {
        let task = match (0..self.model.tasks.len())
            .find(|t| !self.screens.iter().any(|s| s.task == *t))
        {
            Some(t) => t,
            None if self.screens.is_empty() => 0,
            None => {
                let current = self.model.current;
                let t = self.model.new_task();
                self.model.current = current;
                t
            }
        };
        let layout = Layout::new(&self.tokens, &at.output);
        let rail = p.create_surface(layout.rail.w as u32, layout.rail.h as u32, true)?;
        self.screens.push(Screen {
            at,
            task,
            rail,
            grid: Grid::new(&self.tokens, &at.output),
            wall: None,
        });
        self.unsettled = true;
        Ok(())
    }

    /// The installed packages' apps with a window (M16), offered after
    /// the boot archive's; one whose name a boot archive app has is left
    /// out.
    pub fn set_store_apps(&mut self, list: Vec<App>) {
        self.apps.retain(|a| !a.store);
        for mut a in list {
            if !self.apps.iter().any(|b| b.name == a.name) {
                a.store = true;
                self.apps.push(a);
            }
        }
    }

    /// Takes the theme's icons from its package (`vros_ui::icons`); drawn
    /// from the next frame of the Command surface on.
    pub fn set_icons(&mut self, package: &'a [u8]) {
        self.icons = Icons::new(package);
    }

    /// Shows `qoi` (the theme's wallpaper, a QOI image) behind everything
    /// on every output, scaled to cover each around the theme's
    /// `wallpaper.focus`. Until it is ready the wallpaper before it (or
    /// the background colour) shows. `None` takes it away.
    pub fn set_wallpaper(&mut self, p: &mut dyn Platform, qoi: Option<&'a [u8]>) {
        self.wallpaper = qoi.filter(|d| vros_qoi::Header::read(d).is_some());
        self.wall_gen = self.wall_gen.wrapping_add(1);
        if let Some(job) = self.wall_job.take() {
            let _ = p.destroy_surface(job.surface);
        }
        if self.wallpaper.is_none() {
            for s in &mut self.screens {
                if let Some((id, ..)) = s.wall.take() {
                    let _ = p.destroy_surface(id);
                }
            }
        }
        self.unsettled = true;
    }

    /// Whether screen `s` needs its wallpaper made (again).
    fn wall_stale(&self, s: &Screen) -> bool {
        s.wall.is_none_or(|(_, size, generation)| {
            size != (s.at.output.width, s.at.output.height) || generation != self.wall_gen
        })
    }

    /// Draws everything again with `tokens` (a theme change at run time):
    /// rails, panel and window frames are made again, the display's
    /// background follows `surface.sunken`, and `wallpaper` replaces the
    /// wallpaper once it is scaled (the old one shows until then). The
    /// host tells the apps (`appproto::THEME`).
    pub fn set_theme(
        &mut self,
        p: &mut dyn Platform,
        host: &mut dyn Host,
        tokens: Tokens,
        wallpaper: Option<&'a [u8]>,
    ) {
        self.tokens = tokens;
        let _ = p.set_background(Paint::from(&self.tokens.surface.sunken).0);
        let mut retired = Vec::new();
        for s in &mut self.screens {
            let layout = Layout::new(&self.tokens, &s.at.output);
            if let Ok(rail) = p.create_surface(layout.rail.w as u32, layout.rail.h as u32, true) {
                retired.push(core::mem::replace(&mut s.rail, rail));
            }
            s.grid = Grid::new(&self.tokens, &s.at.output);
        }
        for f in self.frames.values_mut() {
            f.drawn = None;
        }
        if self.drawer.is_some() {
            self.close_drawer(p);
        }
        // Made again by `sync_focus` whatever it was made for.
        self.panel_for = (u32::MAX, 0, 0);
        self.draw_rails(p);
        self.sync_focus(p, &mut retired);
        self.arrange(p, host, false);
        if self.pointer.is_some() {
            self.pointer_scale = 0.0;
            let (x, y) = self.pointer_at;
            self.pointer(p, x, y);
        }
        for id in retired {
            let _ = p.destroy_surface(id);
        }
        self.everyday_outputs(p);
        self.set_wallpaper(p, wallpaper);
    }

    /// The tokens it draws with.
    pub fn tokens(&self) -> &Tokens {
        &self.tokens
    }

    /// The outputs whose wallpaper was shown since the last call.
    pub fn take_walls_shown(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.walls_shown)
    }

    /// Whether a wallpaper is still being made (the event loop should come
    /// back at once).
    fn wallpaper_pending(&self) -> bool {
        self.wallpaper.is_some()
            && (self.wall_job.is_some() || self.screens.iter().any(|s| self.wall_stale(s)))
    }

    /// One step of making wallpapers: starts the next output's, or scales
    /// a few more rows of the current one, or shows it once complete.
    fn wallpaper_step(&mut self, p: &mut dyn Platform) {
        let Some(data) = self.wallpaper else {
            return;
        };
        if self.wall_job.is_none() {
            let Some(s) = self.screens.iter().find(|s| self.wall_stale(s)) else {
                return;
            };
            let size = (s.at.output.width, s.at.output.height);
            let (focus, dim) = self
                .tokens
                .wallpaper
                .as_ref()
                .map_or(([0.5, 0.5], 0.0), |w| (w.focus, w.dim));
            let (Some(decoder), Ok(surface)) = (
                vros_qoi::Decoder::new(data),
                p.create_surface(size.0, size.1, true),
            ) else {
                self.wallpaper = None;
                return;
            };
            let cover = vros_qoi::Cover {
                width: size.0,
                height: size.1,
                focus,
                dim,
            };
            self.wall_job = Some(WallJob {
                output: s.at.index,
                generation: self.wall_gen,
                size,
                surface,
                scaler: vros_qoi::Scaler::new(decoder, cover),
            });
        }
        let Some(job) = self.wall_job.as_mut() else {
            return;
        };
        let mut done = false;
        let _ = p.draw_unshown(job.surface, &mut |c| {
            for _ in 0..WALL_ROWS_PER_STEP {
                match job.scaler.next_row() {
                    Some((y, row)) => {
                        c.blit(row, row.len() as i32, 1, row.len(), 0, y as i32, 255, true);
                    }
                    None => {
                        done = true;
                        break;
                    }
                }
            }
        });
        if !done {
            return;
        }
        let Some(job) = self.wall_job.take() else {
            return;
        };
        let full = Rect::new(0, 0, job.size.0 as i32, job.size.1 as i32);
        let screen = self.screens.iter_mut().find(|s| {
            s.at.index == job.output && (s.at.output.width, s.at.output.height) == job.size
        });
        match screen {
            Some(s) => {
                let _ = p.draw(job.surface, &[full], &mut |_| {});
                let _ = p.place(
                    job.surface,
                    Placement {
                        x: s.at.x,
                        y: s.at.y,
                        opacity: 255,
                        z: Z_WALLPAPER,
                    },
                );
                if let Some((old, ..)) = s.wall.replace((job.surface, job.size, job.generation)) {
                    let _ = p.destroy_surface(old);
                }
                self.walls_shown.push(job.output);
                // Settled once the display has shown it (its next frame).
                self.busy_until = self.busy_until.max(p.now_ns() + 50_000_000);
            }
            // The output went or changed size while it was made.
            None => {
                let _ = p.destroy_surface(job.surface);
            }
        }
        self.unsettled = true;
    }

    /// The display's outputs changed (one came or went, or its mode or
    /// scale changed): screens follow, and everything on a changed output
    /// is made again at its size and scale before the old surfaces go, so
    /// the display shows the change whole.
    pub fn outputs_changed(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        let outputs = p.outputs();
        if outputs.is_empty() {
            return;
        }
        let mut retired = Vec::new();
        // Gone outputs: their tasks stay, unshown.
        let mut i = 0;
        while i < self.screens.len() {
            if outputs.iter().any(|o| o.index == self.screens[i].at.index) {
                i += 1;
            } else {
                let s = self.screens.remove(i);
                retired.push(s.rail);
                retired.extend(s.wall.map(|(id, ..)| id));
                if self.focus >= i && self.focus > 0 {
                    self.focus -= 1;
                }
            }
        }
        for at in &outputs {
            match self.screens.iter().position(|s| s.at.index == at.index) {
                Some(i) if self.screens[i].at != *at => {
                    let layout = Layout::new(&self.tokens, &at.output);
                    if let Ok(rail) =
                        p.create_surface(layout.rail.w as u32, layout.rail.h as u32, true)
                    {
                        retired.push(core::mem::replace(&mut self.screens[i].rail, rail));
                    }
                    self.screens[i].at = *at;
                    self.screens[i].grid = Grid::new(&self.tokens, &at.output);
                    // Same size elsewhere in the plane: move it; another
                    // size is made again (`wallpaper_step`), the old one
                    // showing until then.
                    if let Some((id, size, _)) = self.screens[i].wall
                        && size == (at.output.width, at.output.height)
                    {
                        let _ = p.place(
                            id,
                            Placement {
                                x: at.x,
                                y: at.y,
                                opacity: 255,
                                z: Z_WALLPAPER,
                            },
                        );
                    }
                }
                Some(_) => {}
                None => {
                    let _ = self.add_screen(p, *at);
                }
            }
        }
        self.screens.sort_by_key(|s| s.at.x);
        self.focus = self.focus.min(self.screens.len() - 1);
        self.model.current = self.screens[self.focus].task;
        // Where the time of a re-layout goes (`vros display N scale`
        // answers with it): rails, panel, windows, the rest.
        let t0 = p.now_ns();
        self.draw_rails(p);
        let t1 = p.now_ns();
        self.sync_focus(p, &mut retired);
        let t2 = p.now_ns();
        self.arrange(p, host, false);
        let t3 = p.now_ns();
        if self.pointer.is_some() {
            self.pointer_scale = 0.0;
            let (x, y) = self.pointer_at;
            self.pointer(p, x, y);
        }
        for id in retired {
            let _ = p.destroy_surface(id);
        }
        self.everyday_outputs(p);
        let t4 = p.now_ns();
        self.relayout_ns = [
            t1.saturating_sub(t0),
            t2.saturating_sub(t1),
            t3.saturating_sub(t2),
            t4.saturating_sub(t3),
        ];
        self.unsettled = true;
    }

    /// The focused screen's output, grid and origin into `output`, `grid`
    /// and `origin`; the panel is made again if that output's size or scale
    /// differs from the one it was made for, and the Lens and drawer close.
    fn sync_focus(&mut self, p: &mut dyn Platform, retired: &mut Vec<SurfaceId>) {
        let s = &self.screens[self.focus];
        let (at, grid) = (s.at, s.grid);
        self.output = at.output;
        self.grid = grid;
        self.origin = (at.x, at.y);
        let layout = Layout::new(&self.tokens, &at.output);
        let made_for = (at.index, scale_milli(at.output.scale), at.output.width);
        let max_h = panel_max_height(&self.tokens, at.output.scale).max(layout.command.h);
        if made_for != self.panel_for
            && let Ok(id) = p.create_surface(layout.command.w as u32, max_h as u32, false)
        {
            retired.push(core::mem::replace(&mut self.panel_surface, id));
            self.panel_for = made_for;
        }
        self.panel_rect = Rect::new(
            layout.command.x + at.x,
            layout.command.y + at.y,
            layout.command.w,
            max_h,
        );
        let _ = self.draw_panel(p);
        let _ = self.place_panel(p, self.opacity);
        if self.lens.is_some() {
            self.close_lens(p);
        }
        if let Some(id) = self.lens_surface.take() {
            retired.push(id);
        }
        if self.drawer.is_some() {
            self.drawer = None;
        }
        if let Some(id) = self.drawer_surface.take() {
            retired.push(id);
        }
    }

    /// Moves focus to screen `i` (its task becomes current).
    fn focus_screen(&mut self, p: &mut dyn Platform, host: &mut dyn Host, i: usize) {
        if i >= self.screens.len() || i == self.focus {
            return;
        }
        self.focus = i;
        self.model.current = self.screens[i].task;
        let mut retired = Vec::new();
        self.sync_focus(p, &mut retired);
        for id in retired {
            let _ = p.destroy_surface(id);
        }
        self.changed(p, host, false);
    }

    /// Task `gone` was removed from the model: outputs showing later tasks
    /// follow them down one, and an output that showed it shows a task no
    /// other output shows. The focused output's task becomes current.
    fn task_removed(&mut self, gone: usize) {
        let mut lost = Vec::new();
        for (i, s) in self.screens.iter_mut().enumerate() {
            match s.task.cmp(&gone) {
                core::cmp::Ordering::Greater => s.task -= 1,
                core::cmp::Ordering::Equal => lost.push(i),
                core::cmp::Ordering::Less => {}
            }
        }
        for i in lost {
            let shown = |t: usize, screens: &[Screen]| {
                screens
                    .iter()
                    .enumerate()
                    .any(|(j, s)| j != i && s.task == t)
            };
            if let Some(t) = (0..self.model.tasks.len()).find(|&t| !shown(t, &self.screens)) {
                self.screens[i].task = t;
            }
        }
        if let Some(s) = self.screens.get(self.focus) {
            self.model.current = s.task;
        }
    }

    /// After a model change: a current task shown on another screen moves
    /// focus there; otherwise the focused screen shows the current task.
    fn follow_model(&mut self, p: &mut dyn Platform) {
        let current = self.model.current;
        match self.screens.iter().position(|s| s.task == current) {
            Some(i) if i != self.focus => {
                self.focus = i;
                let mut retired = Vec::new();
                self.sync_focus(p, &mut retired);
                for id in retired {
                    let _ = p.destroy_surface(id);
                }
            }
            Some(_) => {}
            None => {
                if let Some(s) = self.screens.get_mut(self.focus) {
                    s.task = current;
                }
            }
        }
    }

    /// The outputs the shell shows, left to right: (index, task shown,
    /// size, scale), with the focused one marked (for logs and tests).
    pub fn screens(&self) -> Vec<(u32, usize, u32, u32, f32, bool)> {
        self.screens
            .iter()
            .enumerate()
            .map(|(i, s)| {
                (
                    s.at.index,
                    s.task,
                    s.at.output.width,
                    s.at.output.height,
                    s.at.output.scale,
                    i == self.focus,
                )
            })
            .collect()
    }

    /// Tasks and windows.
    pub fn model(&self) -> &Model {
        &self.model
    }

    /// What was typed into the open Command surface or switcher.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Shows the welcome lines in the Command surface on a volume's first
    /// start: when the settings (already read) do not say they were shown,
    /// and Command is open and untouched. The next key records it.
    pub fn first_start(&mut self, p: &mut dyn Platform) -> bool {
        if self.settings.welcomed
            || self.locked()
            || self.panel != Panel::Command
            || !self.query.is_empty()
            || self.answer.is_some()
        {
            return false;
        }
        self.answer = Some(keys::welcome());
        self.welcoming = true;
        let _ = self.draw_panel(p);
        self.unsettled = true;
        true
    }

    /// Key presses taken since the start, repeats not counted (a test
    /// that sends keys compares its own count: none may be lost).
    pub fn keys_seen(&self) -> u64 {
        self.keys_seen
    }

    /// Whether the welcome lines are showing.
    pub fn welcoming(&self) -> bool {
        self.welcoming
    }

    /// Whether the Command surface is open.
    pub fn command_open(&self) -> bool {
        self.panel == Panel::Command
    }

    /// Draws and places every screen's rail: the tasks, the one it shows lit.
    fn draw_rails(&mut self, p: &mut dyn Platform) {
        let t = &self.tokens;
        let tasks = self.model.tasks.len();
        let mark = self.ev_unread();
        for s in &self.screens {
            let layout = Layout::new(t, &s.at.output);
            let scale = s.at.output.scale;
            let lit = s.task;
            let _ = p.draw(
                s.rail,
                &[Rect::new(0, 0, layout.rail.w, layout.rail.h)],
                &mut |c| draw_rail(c, t, scale, tasks, lit, mark),
            );
            let _ = p.place(
                s.rail,
                Placement {
                    x: layout.rail.x + s.at.x,
                    y: layout.rail.y + s.at.y,
                    opacity: 255,
                    z: Z_RAIL,
                },
            );
        }
    }

    /// The rows the panel lists now.
    fn rows(&self) -> Vec<Row> {
        match &self.panel {
            Panel::Closed => Vec::new(),
            Panel::Password(a) if a.said.is_empty() => Vec::new(),
            Panel::Password(a) => alloc::vec![Row {
                group: None,
                name: a.said.clone(),
                detail: String::new(),
                hue: None,
                icon: None,
            }],
            Panel::Command if self.answer.is_some() => self
                .answer
                .iter()
                .flatten()
                .take(MAX_ROWS)
                .map(|line| Row {
                    group: Some(Group::Command),
                    name: line.clone(),
                    detail: String::new(),
                    hue: None,
                    icon: None,
                })
                .collect(),
            Panel::Command => self
                .results()
                .into_iter()
                .take(MAX_ROWS)
                .map(|item| match item {
                    Item::Line => {
                        let line = self.query.trim();
                        Row {
                            group: Some(Group::Command),
                            name: line.into(),
                            detail: match Command::parse(line) {
                                Ok(_) => "Enter runs it".into(),
                                Err(e) => alloc::format!("{e}"),
                            },
                            hue: None,
                            icon: Some("terminal".into()),
                        }
                    }
                    Item::Panel(i) => {
                        let (name, what, _) = command::PANELS[i];
                        Row {
                            group: Some(Group::Panel),
                            name: String::from(name),
                            detail: alloc::format!("{what}  Enter shows it"),
                            hue: None,
                            icon: Some(
                                match name {
                                    "services" => "service",
                                    n => n,
                                }
                                .into(),
                            ),
                        }
                    }
                    Item::Setting(i) => {
                        let s = &self.setting_rows[i];
                        Row {
                            group: Some(Group::Setting),
                            name: alloc::format!("{}  {}", s.name, s.value),
                            detail: alloc::format!("{}  Enter edits it", s.command),
                            hue: None,
                            icon: Some("setting".into()),
                        }
                    }
                    Item::Why(id) => {
                        let (t, _) = self.model.find(id).unwrap_or((0, 0));
                        Row {
                            group: Some(Group::Process),
                            name: lens::target(&self.model, id)
                                .map_or(String::new(), |t| alloc::format!("{t}")),
                            detail: "Enter: how it came to run".into(),
                            hue: Some(self.model.tasks[t].hue),
                            icon: Some("why".into()),
                        }
                    }
                    Item::Service(i) => {
                        let svc = &self.services[i];
                        Row {
                            group: Some(Group::Service),
                            name: svc.name.clone(),
                            detail: alloc::format!(
                                "{}  {}  Enter turns it {}",
                                svc.state,
                                svc.detail,
                                if svc.state == "off" { "on" } else { "off" }
                            ),
                            hue: None,
                            icon: Some(
                                match svc.state.as_str() {
                                    "off" => "stop",
                                    "running" | "on" => "ok",
                                    _ => "warn",
                                }
                                .into(),
                            ),
                        }
                    }
                    Item::File(i) => {
                        let dir = self.files.as_ref().map_or("", |(d, _)| d.as_str());
                        let e = self.files.as_ref().and_then(|(_, f)| f.get(i));
                        Row {
                            group: Some(Group::File),
                            name: e.map_or(String::new(), |e| {
                                alloc::format!("{dir}{}{}", e.name, if e.dir { "/" } else { "" })
                            }),
                            detail: e.map_or(String::new(), |e| {
                                if e.dir {
                                    "folder  Enter opens it".into()
                                } else {
                                    command::size_text(e.size)
                                }
                            }),
                            hue: None,
                            icon: e.map(|e| if e.dir { "folder" } else { "file" }.into()),
                        }
                    }
                    Item::Action(i) => {
                        let a = &command::ACTIONS[i];
                        let key = a.key.and_then(keys::keys_for);
                        Row {
                            group: Some(Group::Action),
                            name: String::from(a.name),
                            detail: match key {
                                Some(k) => alloc::format!("{}  {k}", a.what),
                                None => String::from(a.what),
                            },
                            hue: None,
                            icon: Some("action".into()),
                        }
                    }
                    Item::DisplayMode(i) => {
                        let output = command::mode_line(&self.query).map(|m| m.0);
                        let now = self
                            .screens
                            .iter()
                            .find(|s| Some(s.at.index) == output)
                            .map(|s| s.at.output);
                        let (name, detail) = match self.mode_choices().get(i) {
                            Some(&command::Choice::Size(w, h)) => (
                                alloc::format!("{w}x{h}"),
                                if now.is_some_and(|o| (o.width, o.height) == (w, h)) {
                                    "in use  Enter lists its refresh rates"
                                } else {
                                    "Enter lists its refresh rates"
                                },
                            ),
                            Some(&command::Choice::Rate(m)) => (
                                mode_text(m),
                                if now.is_some_and(|o| {
                                    (o.width, o.height, o.refresh_mhz)
                                        == (m.width, m.height, m.refresh_mhz)
                                }) {
                                    "in use"
                                } else {
                                    "Enter sets it"
                                },
                            ),
                            None => (String::new(), ""),
                        };
                        Row {
                            group: Some(Group::Setting),
                            name,
                            detail: detail.into(),
                            hue: None,
                            icon: Some("setting".into()),
                        }
                    }
                    Item::Named(i) => {
                        let (name, what) = command::SETTINGS[i];
                        Row {
                            group: Some(Group::Setting),
                            name: String::from(name),
                            detail: alloc::format!("{what}  Enter shows it"),
                            hue: None,
                            icon: Some("setting".into()),
                        }
                    }
                    Item::Home(i) => {
                        let e = self.home.as_ref().and_then(|h| h.get(i));
                        Row {
                            group: Some(Group::File),
                            name: e.map_or(String::new(), |e| {
                                alloc::format!("{}{}", e.name, if e.dir { "/" } else { "" })
                            }),
                            detail: e.map_or(String::new(), |e| {
                                if e.dir {
                                    "folder in home  Enter opens it".into()
                                } else {
                                    alloc::format!(
                                        "in home  Enter opens it in {}",
                                        command::opener(&e.name)
                                    )
                                }
                            }),
                            hue: None,
                            icon: e.map(|e| if e.dir { "folder" } else { "file" }.into()),
                        }
                    }
                    Item::App(i) => Row {
                        group: Some(Group::App),
                        name: self.apps[i].name.clone(),
                        detail: self.apps[i].description.clone(),
                        hue: None,
                        icon: Some(if self.icons.has(&self.apps[i].name) {
                            self.apps[i].name.clone()
                        } else {
                            "app".into()
                        }),
                    },
                    Item::Task(n) => {
                        let task = &self.model.tasks[n];
                        let count = task.windows.len();
                        Row {
                            group: Some(Group::Task),
                            name: task.name.clone(),
                            detail: alloc::format!(
                                "{count} window{}",
                                if count == 1 { "" } else { "s" }
                            ),
                            hue: Some(task.hue),
                            icon: None,
                        }
                    }
                })
                .collect(),
            Panel::Switcher(_) => self
                .switcher_list()
                .into_iter()
                .take(MAX_ROWS)
                .filter_map(|id| {
                    let w = self.model.window(id)?;
                    let (t, _) = self.model.find(id)?;
                    Some(Row {
                        group: None,
                        name: w.title.clone(),
                        detail: self.model.tasks[t].name.clone(),
                        hue: Some(self.model.tasks[t].hue),
                        icon: None,
                    })
                })
                .collect(),
        }
    }

    /// What a typed `vros display N mode` line offers (sizes, then one
    /// size's rates), from the modes held for that output.
    fn mode_choices(&self) -> Vec<command::Choice> {
        match (command::mode_line(&self.query), &self.mode_rows) {
            (Some((n, part)), Some((output, modes))) if n == *output => {
                command::mode_choices(modes, part)
            }
            _ => Vec::new(),
        }
    }

    /// The Command surface's results for what was typed.
    pub fn results(&self) -> Vec<Item> {
        match command::mode(&self.query) {
            command::Mode::Line(line) => {
                // A display's sizes and rates to pick from, under the
                // line itself once it is one that runs.
                let choices = self.mode_choices().len();
                let has = |w: u32, h: u32| {
                    self.mode_rows
                        .as_ref()
                        .is_some_and(|(_, m)| m.iter().any(|m| (m.width, m.height) == (w, h)))
                };
                let runs = matches!(
                    Command::parse(line),
                    Ok(Command::DisplayMode { width, height, .. }) if has(width, height)
                );
                let mut out = Vec::new();
                if choices == 0 || runs {
                    out.push(Item::Line);
                }
                out.extend((0..choices).map(Item::DisplayMode));
                out
            }
            command::Mode::Why(name) => {
                let mut ids: Vec<WinId> = self
                    .model
                    .tasks
                    .iter()
                    .flat_map(|t| t.windows.iter().map(|w| w.id))
                    .filter(|&id| {
                        lens::target(&self.model, id)
                            .is_some_and(|t| command::matches(&alloc::format!("{t}"), name))
                    })
                    .collect();
                ids.sort_unstable();
                ids.into_iter().map(Item::Why).collect()
            }
            command::Mode::Services => (0..self.services.len()).map(Item::Service).collect(),
            command::Mode::Settings(q) => command::panel_results(q)
                .into_iter()
                .chain(
                    (0..self.setting_rows.len())
                        .filter(|&i| self.setting_rows[i].matches(q))
                        .map(Item::Setting),
                )
                .collect(),
            command::Mode::Files(q) => match &self.files {
                Some((_, entries)) => command::file_results(entries, command::split_path(q).1),
                None => Vec::new(),
            },
            command::Mode::Search(q) => {
                let names: Vec<&str> = self.model.tasks.iter().map(|t| t.name.as_str()).collect();
                let home = self.home.as_deref().unwrap_or(&[]);
                command::find(q, &self.apps, &names, home)
            }
        }
    }

    /// The switcher's windows, filtered by what was typed.
    fn switcher_list(&self) -> Vec<WinId> {
        let Panel::Switcher(list) = &self.panel else {
            return Vec::new();
        };
        list.iter()
            .copied()
            .filter(|&id| {
                self.model
                    .window(id)
                    .is_some_and(|w| command::matches(&w.title, &self.query))
            })
            .collect()
    }

    fn draw_panel(&mut self, p: &mut dyn Platform) -> Result<(), Error> {
        let rows = self.rows();
        let placeholder = match &self.panel {
            Panel::Switcher(_) => SWITCHER_PLACEHOLDER,
            Panel::Password(a) => a.prompt(),
            _ => PLACEHOLDER,
        };
        // A password being typed shows as dots.
        let dots = match &self.panel {
            Panel::Password(a) => Some(lock::dots(a.entry.chars().count())),
            _ => None,
        };
        let scale = self.output.scale;
        let (t, fonts, raster, icons) =
            (&self.tokens, &self.fonts, &mut self.raster, &mut self.icons);
        // An answer has no selection.
        let selected = if (self.answer.is_some() && self.panel == Panel::Command) || dots.is_some()
        {
            usize::MAX
        } else {
            self.selected
        };
        let (query, task) = (dots.as_ref().unwrap_or(&self.query), self.model.task().hue);
        let r = self.panel_rect;
        p.draw(self.panel_surface, &[Rect::new(0, 0, r.w, r.h)], &mut |c| {
            draw_panel(
                c,
                t,
                scale,
                fonts,
                raster,
                task,
                query,
                placeholder,
                &rows,
                selected,
                icons,
            )
        })
    }

    fn place_panel(&mut self, p: &mut dyn Platform, opacity: u8) -> Result<(), Error> {
        self.opacity = opacity;
        p.place(
            self.panel_surface,
            Placement {
                x: self.panel_rect.x,
                y: self.panel_rect.y,
                opacity,
                z: Z_COMMAND,
            },
        )
    }

    /// Opens the panel as `panel` with a fade in, or closes it with a fade
    /// out (`Panel::Closed`).
    fn set_panel(&mut self, p: &mut dyn Platform, panel: Panel) {
        let opening = panel != Panel::Closed;
        let was_open = self.panel != Panel::Closed;
        self.panel = panel;
        if opening {
            self.query.clear();
            self.selected = usize::from(matches!(&self.panel, Panel::Switcher(l) if l.len() > 1));
            let _ = self.draw_panel(p);
        }
        if opening != was_open {
            let m = &self.tokens.motion;
            let (to, curve) = if opening {
                (255, m.ease_enter)
            } else {
                (0, m.ease_exit)
            };
            self.fade = Some(Fade {
                start_ns: p.now_ns(),
                from: self.opacity,
                to,
                ms: m.duration(m.quick),
                curve,
            });
            self.unsettled = true;
        }
    }

    /// When the shell next wants [`Shell::tick`] called, if at all.
    pub fn deadline(&self, now: u64) -> Option<u64> {
        let peek = self
            .super_down
            .filter(|_| self.lens.is_none())
            .map(|t| t + lens::PEEK_NS);
        let own = if self.wallpaper_pending() {
            Some(now)
        } else if self.fade.is_some() {
            Some(now + 8_000_000)
        } else if self.unsettled {
            Some(self.busy_until.max(now))
        } else {
            None
        };
        [own, peek, self.everyday_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Advances fades; true once everything has come to rest after a
    /// change (the program may then say so, for screenshots).
    pub fn tick(&mut self, p: &mut dyn Platform, now: u64) -> bool {
        self.everyday_tick(p, now);
        // Over Command too (the welcome lines say to try it); not over the
        // switcher or a password being typed.
        if self.lens.is_none()
            && matches!(self.panel, Panel::Closed | Panel::Command)
            && self.super_down.is_some_and(|t| now >= t + lens::PEEK_NS)
        {
            self.super_down = None;
            self.open_lens(p, false);
        }
        if let Some(f) = &self.fade {
            let k = if f.ms <= 0.0 {
                1.0
            } else {
                ((now.saturating_sub(f.start_ns)) as f32 / (f.ms * 1e6)).min(1.0)
            };
            let e = vros_ui::motion::ease(f.curve, k);
            let o = f32::from(f.from) + (f32::from(f.to) - f32::from(f.from)) * e;
            let done = k >= 1.0;
            let o = if done { f.to } else { libm::roundf(o) as u8 };
            let _ = self.place_panel(p, o);
            if done {
                self.fade = None;
            }
        }
        if self.wallpaper_pending() {
            self.wallpaper_step(p);
            return false;
        }
        if self.unsettled && self.fade.is_none() && now >= self.busy_until {
            self.unsettled = false;
            return true;
        }
        false
    }

    /// The parts of the screen that change by themselves (the shown
    /// windows' live statistics), in the plane of all outputs (output 0
    /// at x 0). The log drawer's lines are live too, while it is open.
    pub fn live_regions(&self) -> Vec<Rect> {
        let mut out: Vec<Rect> = self
            .frames
            .values()
            .filter(|f| f.shown)
            .map(|f| {
                let strip = self
                    .screens
                    .get(f.screen)
                    .map_or(self.grid.strip, |s| s.grid.strip);
                Rect::new(f.rect.x + f.rect.w / 2, f.rect.y, f.rect.w / 2, strip)
            })
            .collect();
        if self.drawer.is_some() {
            let r = self.drawer_rect();
            let top = drawer::text_top(&self.tokens, self.output.scale);
            out.push(Rect::new(r.x, r.y + top, r.w, r.h - top));
        }
        out.extend(self.lock_live());
        // The Lens shows live numbers everywhere but on the peek's keys
        // card.
        if let Some(l) = &self.lens {
            let (w, h) = (self.output.width as i32, self.output.height as i32);
            if l.latched {
                out.push(Rect::new(0, 0, w, h));
            } else {
                let rail_w = Layout::new(&self.tokens, &self.output).rail.w;
                let r = lens::keys_rect(&self.tokens, self.output.scale, w, h, rail_w);
                out.extend([
                    Rect::new(0, 0, w, r.y),
                    Rect::new(0, r.y, r.x, r.h),
                    Rect::new(r.x + r.w, r.y, w - r.x - r.w, r.h),
                    Rect::new(0, r.y + r.h, w, h - r.y - r.h),
                ]);
            }
        }
        out
    }

    /// The plain search's action rows as shown (for logs and tests).
    pub fn action_results(&self) -> Vec<String> {
        self.rows()
            .into_iter()
            .filter(|r| r.group == Some(Group::Action))
            .map(|r| r.name)
            .collect()
    }

    /// The open drawer's log: how many lines it has and the last one.
    pub fn drawer_summary(&self) -> Option<(usize, &str)> {
        self.drawer.as_ref()?;
        let lines = self.drawer_text.lines();
        Some((lines.clone().count(), lines.last().unwrap_or("")))
    }

    /// Whether the Lens is showing (the host then measures facts each
    /// second).
    pub fn lens_open(&self) -> bool {
        self.lens.is_some()
    }

    /// The Lens is showing and wants facts now (just opened, or a verb
    /// ran).
    pub fn take_facts_request(&mut self) -> bool {
        core::mem::take(&mut self.want_facts) && self.lens.is_some()
    }

    /// The Lens's state (for tests and logs).
    pub fn lens(&self) -> Option<&lens::Lens> {
        self.lens.as_ref()
    }

    /// New facts from the host: the Lens shows them.
    pub fn set_facts(&mut self, p: &mut dyn Platform, facts: lens::Facts) {
        if facts != self.facts {
            self.facts = facts;
            self.draw_lens(p);
        }
    }

    /// Whose log the drawer shows, while it is open.
    pub fn drawer(&self) -> Option<&LogOf> {
        self.drawer.as_ref()
    }

    /// Where the drawer sits when open (output pixels): the bottom third,
    /// right of the rail.
    fn drawer_rect(&self) -> Rect {
        let o = self.output;
        let rail = Layout::new(&self.tokens, &o).rail.w;
        let gap = Scale(o.scale).px(self.tokens.layout.window_gap);
        let h = o.height as i32 / 3;
        Rect::new(
            self.origin.0 + rail + gap,
            self.origin.1 + o.height as i32 - h,
            o.width as i32 - rail - 2 * gap,
            h,
        )
    }

    fn open_drawer(&mut self, p: &mut dyn Platform, host: &mut dyn Host, of: LogOf) {
        let r = self.drawer_rect();
        if self.drawer_surface.is_none() {
            self.drawer_surface = p.create_surface(r.w as u32, r.h as u32, false).ok();
        }
        let Some(id) = self.drawer_surface else {
            return;
        };
        self.drawer = Some(of);
        self.drawer_text.clear();
        self.refresh_drawer(p, host);
        let hidden = self.origin.1 + self.output.height as i32;
        let _ = p.place(
            id,
            Placement {
                x: r.x,
                y: hidden,
                opacity: 255,
                z: Z_DRAWER,
            },
        );
        self.slide(p, id, r.x, r.y);
    }

    fn close_drawer(&mut self, p: &mut dyn Platform) {
        if self.drawer.take().is_some()
            && let Some(id) = self.drawer_surface
        {
            let r = self.drawer_rect();
            self.slide(p, id, r.x, self.origin.1 + self.output.height as i32);
        }
    }

    /// Moves the drawer by the clock (`motion.standard`).
    fn slide(&mut self, p: &mut dyn Platform, id: SurfaceId, x: i32, y: i32) {
        let m = &self.tokens.motion;
        let (ms, curve) = (m.duration(m.standard), m.ease_move);
        if ms <= 0.0 || p.move_to(id, x, y, ms as u32, curve).is_err() {
            let _ = p.place(
                id,
                Placement {
                    x,
                    y,
                    opacity: 255,
                    z: Z_DRAWER,
                },
            );
        }
        self.busy_until = p.now_ns() + (ms * 1e6) as u64;
        self.unsettled = true;
    }

    /// Reads the drawer's log again from the host and redraws if it
    /// changed (the program calls this when the log grows).
    pub fn refresh_drawer(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        let (Some(of), Some(id)) = (self.drawer.clone(), self.drawer_surface) else {
            return;
        };
        let text = host.log_text(&of);
        if text == self.drawer_text && !text.is_empty() {
            return;
        }
        self.drawer_text = text;
        let name = match &of {
            LogOf::Window(w) => lens::target(&self.model, *w).map_or(String::new(), |t| {
                let pid = self.facts.windows.get(w).map_or(0, |a| a.pid);
                if pid == 0 {
                    alloc::format!("{t}")
                } else {
                    alloc::format!("{t}  pid {pid}")
                }
            }),
            LogOf::Service(s) => s.clone(),
        };
        let title = drawer::title(&of, &name);
        let r = self.drawer_rect();
        let scale = self.output.scale;
        let (t, fonts, raster, text) = (
            &self.tokens,
            &self.fonts,
            &mut self.raster,
            &self.drawer_text,
        );
        let _ = p.draw(id, &[Rect::new(0, 0, r.w, r.h)], &mut |c| {
            drawer::draw(c, t, scale, fonts, raster, &title, text)
        });
    }

    fn open_lens(&mut self, p: &mut dyn Platform, latched: bool) {
        let selected = if latched {
            self.model.focused().map(lens::Item::Window)
        } else {
            None
        };
        self.lens = Some(lens::Lens {
            latched,
            selected,
            ..lens::Lens::default()
        });
        if self.lens_surface.is_none() {
            let o = self.output;
            self.lens_surface = p.create_surface(o.width, o.height, false).ok();
        }
        self.want_facts = true;
        self.lens_opened(p);
        self.draw_lens(p);
        if let Some(id) = self.lens_surface {
            let _ = p.place(
                id,
                Placement {
                    x: self.origin.0,
                    y: self.origin.1,
                    opacity: 255,
                    z: Z_LENS,
                },
            );
        }
        self.unsettled = true;
    }

    /// Closes the Lens and gives its surface back: it is as large as the
    /// output, and the display's memory is better spent on windows.
    fn close_lens(&mut self, p: &mut dyn Platform) {
        if self.lens.take().is_some()
            && let Some(id) = self.lens_surface.take()
        {
            let _ = p.destroy_surface(id);
            self.unsettled = true;
        }
    }

    fn draw_lens(&mut self, p: &mut dyn Platform) {
        let clock = self.civil(p.now_ns()).map(|c| c.line());
        let (Some(l), Some(id)) = (self.lens.as_mut(), self.lens_surface) else {
            return;
        };
        // A selection whose item has gone is dropped.
        let items = lens::items(&self.model, &self.facts);
        if l.selected.as_ref().is_some_and(|i| !items.contains(i)) {
            l.selected = None;
            l.asking = None;
        }
        let scale = self.output.scale;
        let rail_w = Layout::new(&self.tokens, &self.output).rail.w;
        let notes = &self.ev.lens_notes;
        let (t, fonts, raster, grid, model, facts) = (
            &self.tokens,
            &self.fonts,
            &mut self.raster,
            &self.grid,
            &self.model,
            &self.facts,
        );
        let full = Rect::new(0, 0, self.output.width as i32, self.output.height as i32);
        let _ = p.draw(id, &[full], &mut |c| {
            lens::draw(
                c,
                t,
                scale,
                fonts,
                raster,
                grid,
                rail_w,
                model,
                facts,
                l,
                clock.as_deref(),
                notes,
            )
        });
        self.unsettled = true;
    }

    /// A key (without `Super`) while the Lens is latched.
    fn lens_key(&mut self, p: &mut dyn Platform, host: &mut dyn Host, k: Key) {
        let Some(l) = self.lens.as_mut() else { return };
        if k.usage == usage::ESCAPE {
            if l.asking.take().is_none() {
                self.close_lens(p);
                return;
            }
            self.draw_lens(p);
            return;
        }
        if let (Some(item), Some((ask, typed))) = (l.selected.clone(), l.asking.as_mut()) {
            match k.usage {
                usage::ENTER => {
                    let ask = *ask;
                    let typed = core::mem::take(typed);
                    l.asking = None;
                    if let Some(line) = lens::asked_line(&item, ask, &typed, &self.model) {
                        match Command::parse(&line) {
                            Ok(cmd) => self.lens_run(p, host, &cmd),
                            Err(e) => {
                                if let Some(l) = self.lens.as_mut() {
                                    l.said = Some((line, alloc::format!("{e}")));
                                }
                            }
                        }
                    }
                }
                usage::BACKSPACE => {
                    typed.pop();
                }
                _ => {
                    if let Some(c) = k.ch
                        && lens::value_char(*ask, c)
                        && typed.len() < 16
                    {
                        typed.push(c);
                    }
                }
            }
            self.draw_lens(p);
            return;
        }
        let Some(c) = k.ch else { return };
        let items = lens::items(&self.model, &self.facts);
        if let Some(i) = lens::HINTS.find(c).filter(|&i| i < items.len()) {
            l.selected = Some(items[i].clone());
            l.said = None;
        } else if let Some(item) = l.selected.clone() {
            let log = match (&item, c) {
                (lens::Item::Window(w), '`') => Some(LogOf::Window(*w)),
                (lens::Item::Ground(name), '`') if !lens::verbs(&item, &self.facts).is_empty() => {
                    Some(LogOf::Service(name.clone()))
                }
                _ => None,
            };
            if let Some(of) = log {
                self.close_lens(p);
                self.open_drawer(p, host, of);
                return;
            }
            match lens::verb(&item, c, &self.model, &self.facts) {
                Some(Ok(cmd)) => self.lens_run(p, host, &cmd),
                Some(Err(ask)) => l.asking = Some((ask, String::new())),
                None => {}
            }
        }
        self.draw_lens(p);
    }

    /// Runs a Lens verb's command; its line and answer show at the bottom.
    fn lens_run(&mut self, p: &mut dyn Platform, host: &mut dyn Host, cmd: &Command) {
        let answer = self.execute(p, host, cmd);
        let said = match answer {
            Ok(text) => text,
            Err((_, why)) => why,
        };
        if let Some(l) = self.lens.as_mut() {
            l.said = Some((alloc::format!("{cmd}"), said));
        }
        self.want_facts = true;
    }

    /// Runs `cmd` (from a key, the Command surface or a control client)
    /// and tells the host its line. Task and app commands change the
    /// model here; the rest go to [`Host::system`].
    pub fn execute(&mut self, p: &mut dyn Platform, host: &mut dyn Host, cmd: &Command) -> Answer {
        // The logged line names the task, so it means the same on replay.
        let cmd = match cmd {
            Command::Run {
                app,
                task: None,
                args,
            } => &Command::Run {
                app: app.clone(),
                task: Some(self.model.current as u32 + 1),
                args: args.clone(),
            },
            other => other,
        };
        let answer = self.carry_out(p, host, cmd);
        let line = alloc::format!("{cmd}");
        if !cmd.is_query() {
            host.ran(&line, answer.as_ref().err().map(|(_, why)| why.as_str()));
            if answer.is_ok() && self.settings.record(cmd) {
                host.save_settings(&self.settings.to_toml());
            }
        }
        host.answered(&line, &answer);
        answer
    }

    fn task_index(&self, n: u32) -> Result<usize, (Fail, String)> {
        match (n as usize).checked_sub(1) {
            Some(i) if i < self.model.tasks.len() => Ok(i),
            _ => Err((Fail::NotFound, alloc::format!("no task {n}"))),
        }
    }

    fn carry_out(&mut self, p: &mut dyn Platform, host: &mut dyn Host, cmd: &Command) -> Answer {
        if let Some(answer) = self.everyday_command(p, host, cmd) {
            return answer;
        }
        match cmd {
            Command::TaskNew => {
                let n = self.model.new_task();
                self.changed(p, host, false);
                Ok(alloc::format!("task {}", n + 1))
            }
            Command::TaskStop(n) => {
                let i = self.task_index(*n)?;
                let mut said = host.system(cmd, &self.model)?;
                // Its windows' apps have ended: the windows go, and the
                // task too unless it is the only one.
                let wins: Vec<WinId> = self.model.tasks[i].windows.iter().map(|w| w.id).collect();
                for w in wins {
                    self.model.close(w);
                }
                // Each output keeps a task to show, so a task is removed
                // only while there are more tasks than outputs.
                if self.model.tasks.len() > self.screens.len().max(1)
                    && host.task_removed(i)
                    && self.model.remove_task(i)
                {
                    self.task_removed(i);
                    said.push_str("; task removed");
                }
                self.changed(p, host, true);
                Ok(said)
            }
            Command::TaskSwitch(n) => {
                let i = self.task_index(*n)?;
                if self.model.switch(i) {
                    self.changed(p, host, false);
                }
                Ok(String::new())
            }
            // A program with a window is started as one, whichever word
            // asked (a terminal runs a bare name as `vros exec`).
            Command::Exec { app, args } if self.apps.iter().any(|a| &a.name == app) => self
                .execute(
                    p,
                    host,
                    &Command::Run {
                        app: app.clone(),
                        task: None,
                        args: args.clone(),
                    },
                ),
            Command::Run { app, task, args } => {
                let Some(app) = self.apps.iter().find(|a| &a.name == app).cloned() else {
                    // Not a boot-archive app: maybe an installed package's
                    // (M14), run as `vros exec APP`.
                    let exec = Command::Exec {
                        app: app.clone(),
                        args: Vec::new(),
                    };
                    return match host.system(&exec, &self.model) {
                        Err((Fail::Unsupported, _)) => Err((
                            Fail::NotFound,
                            alloc::format!("no app {app} in etc/apps.toml"),
                        )),
                        other => other,
                    };
                };
                let task = match task {
                    Some(n) => self.task_index(*n)?,
                    None => self.model.current,
                };
                let win = self.model.open(task, &app.name);
                let target = self.model.target_of(win);
                if !host.launch(&app, task, win, args) {
                    self.model.close(win);
                    return Err((Fail::Failed, alloc::format!("{} did not start", app.name)));
                }
                self.changed(p, host, false);
                Ok(target.map_or(String::new(), |(t, a, n)| {
                    let target = Target::App {
                        task: t,
                        name: a,
                        nth: n,
                    };
                    alloc::format!("{target}")
                }))
            }
            Command::Welcome => Ok(keys::welcome().join("\n")),
            Command::Display => Ok(self.display_text(p)),
            Command::Settings => Ok(settings::table(&self.setting_list(host))),
            Command::Clip => Ok(if self.clipboard.is_empty() {
                String::from("the clipboard is empty")
            } else {
                let first = self.clipboard.lines().next().unwrap_or("");
                let shown: String = first.chars().take(60).collect();
                alloc::format!(
                    "{} byte(s), {} line(s): {shown}{}",
                    self.clipboard.len(),
                    self.clipboard.lines().count(),
                    if shown.len() < self.clipboard.trim_end().len() {
                        "…"
                    } else {
                        ""
                    }
                )
            }),
            Command::ClipClear => {
                self.clipboard = String::new();
                Ok(String::from("the clipboard is empty"))
            }
            Command::Close(target) => {
                let win = match target {
                    None => self
                        .model
                        .focused()
                        .ok_or_else(|| (Fail::NotFound, String::from("no window to close")))?,
                    Some(t @ Target::App { task, name, nth }) => self
                        .model
                        .resolve(*task, name, *nth)
                        .ok_or_else(|| (Fail::NotFound, alloc::format!("no app {t}")))?,
                    Some(Target::Pid(_)) => {
                        return Err((
                            Fail::NotFound,
                            String::from(
                                "close takes a window such as task1/settings \
                                 (vros proc stop ends any process)",
                            ),
                        ));
                    }
                };
                let named = self.model.target_of(win);
                host.close(win);
                if self.model.close(win) {
                    self.changed(p, host, true);
                }
                Ok(named.map_or(String::new(), |(task, name, nth)| {
                    alloc::format!("closed {}", Target::App { task, name, nth })
                }))
            }
            Command::ThemeUse(name) => {
                let start = p.now_ns();
                let (tokens, wallpaper, package) = host.theme(name)?;
                let has_wallpaper = wallpaper.is_some();
                self.set_icons(package);
                self.set_theme(p, host, tokens, wallpaper);
                let us = p.now_ns().saturating_sub(start) / 1000;
                Ok(alloc::format!(
                    "theme {name}: redrawn in {}.{} ms{}",
                    us / 1000,
                    us % 1000 / 100,
                    if has_wallpaper {
                        ", wallpaper follows"
                    } else {
                        ""
                    }
                ))
            }
            Command::DisplayScale {
                output,
                scale_milli,
            } => {
                let start = p.now_ns();
                self.configure(
                    p,
                    host,
                    *output,
                    Mode {
                        width: 0,
                        height: 0,
                        refresh_mhz: 0,
                    },
                    *scale_milli,
                )?;
                let us = p.now_ns().saturating_sub(start) / 1000;
                let ms =
                    |ns: u64| alloc::format!("{}.{}", ns / 1_000_000, ns % 1_000_000 / 100_000);
                let [rails, panel, windows, rest] = self.relayout_ns;
                Ok(alloc::format!(
                    "output {output}: scale {}, redrawn in {}.{} ms (rails {}, panel {}, windows {}, the rest {})",
                    vros_command::print_scale(*scale_milli),
                    us / 1000,
                    us % 1000 / 100,
                    ms(rails),
                    ms(panel),
                    ms(windows),
                    ms(rest)
                ))
            }
            Command::DisplayMode {
                output,
                width,
                height,
                refresh_mhz,
            } => {
                let modes = p.modes(*output);
                let at = |r: u32| {
                    modes.iter().find(|m| {
                        (m.width, m.height) == (*width, *height) && m.refresh_mhz.abs_diff(r) < 500
                    })
                };
                let in_use = self
                    .screens
                    .iter()
                    .find(|s| s.at.index == *output)
                    .map(|s| s.at.output.refresh_mhz);
                let mode = match refresh_mhz {
                    Some(r) => at(*r),
                    // No rate named: the one in use where the size has it,
                    // else the size's highest.
                    None => in_use
                        .and_then(at)
                        .or_else(|| modes.iter().find(|m| (m.width, m.height) == (*width, *height))),
                }
                .copied()
                .ok_or_else(|| {
                    let rate = refresh_mhz
                        .map(|r| alloc::format!(" at {} Hz", vros_command::print_scale(r)))
                        .unwrap_or_default();
                    (
                        Fail::NotFound,
                        alloc::format!(
                            "output {output} has no mode {width}x{height}{rate}: vros display lists its modes"
                        ),
                    )
                })?;
                self.configure(p, host, *output, mode, 0)?;
                Ok(alloc::format!("output {output}: {}", mode_text(mode)))
            }
            other => {
                if matches!(other, Command::Pkg(_) | Command::Rollback(_) | Command::Gc) {
                    self.working(p);
                }
                host.system(other, &self.model)
            }
        }
    }

    /// The store is about to be asked, and the shell waits for it: the
    /// open Command surface says so first, so a slow source (a USB stick,
    /// a download) does not look like a freeze.
    fn working(&mut self, p: &mut dyn Platform) {
        if self.panel == Panel::Command {
            self.answer = Some(alloc::vec![String::from(STORE_WORKING)]);
            let _ = self.draw_panel(p);
        }
    }

    /// Changes output `index` through the display, then shows everything
    /// on it again at its new size or scale.
    fn configure(
        &mut self,
        p: &mut dyn Platform,
        host: &mut dyn Host,
        index: u32,
        mode: Mode,
        scale_milli: u32,
    ) -> Result<(), (Fail, String)> {
        if !self.screens.iter().any(|s| s.at.index == index) {
            return Err((Fail::NotFound, alloc::format!("no output {index}")));
        }
        p.configure(index, mode, scale_milli)
            .map_err(|e| (Fail::Failed, alloc::format!("the display refused: {e:?}")))?;
        self.outputs_changed(p, host);
        Ok(())
    }

    /// The display panel's text (`vros display`): per output its mode,
    /// refresh, scale, the task it shows, its modes and its frame times.
    /// Every setting with its value now: the theme, each output's scale,
    /// the master volume (as `audio` reports it) and each service.
    fn setting_list(&self, host: &mut dyn Host) -> Vec<settings::Setting> {
        use settings::Setting;
        let mut out = alloc::vec![Setting::new(
            "theme",
            self.tokens.name.clone(),
            &Command::ThemeUse(self.tokens.name.clone()),
        )];
        for s in &self.screens {
            let scale_milli = scale_milli(s.at.output.scale);
            let output = s.at.index;
            let o = s.at.output;
            let now = Mode {
                width: o.width,
                height: o.height,
                refresh_mhz: o.refresh_mhz,
            };
            out.push(Setting::new(
                alloc::format!("display {output} mode"),
                mode_text(now),
                &Command::DisplayMode {
                    output,
                    width: o.width,
                    height: o.height,
                    refresh_mhz: Some(o.refresh_mhz),
                },
            ));
            out.push(Setting::new(
                alloc::format!("display {output} scale"),
                vros_command::print_scale(scale_milli),
                &Command::DisplayScale {
                    output,
                    scale_milli,
                },
            ));
        }
        let audio = host
            .system(&Command::Audio, &self.model)
            .unwrap_or_default();
        let master = audio
            .lines()
            .find_map(|l| l.trim().strip_prefix("master volume "))
            .and_then(|v| v.trim_end_matches('%').parse::<u32>().ok())
            .or(self.settings.volume);
        if let Some(percent) = master {
            out.push(Setting::new(
                "volume",
                alloc::format!("{percent}%"),
                &Command::AudioVolume {
                    target: "master".into(),
                    percent,
                },
            ));
        }
        for svc in host.services() {
            let on = svc.state != "off";
            let verb = if on {
                vros_command::SvcVerb::On
            } else {
                vros_command::SvcVerb::Off
            };
            out.push(Setting::new(
                alloc::format!("service {}", svc.name),
                if on { "on" } else { "off" },
                &Command::Svc(verb, svc.name),
            ));
        }
        out.extend(self.everyday_settings());
        out
    }

    /// Runs the commands a settings file holds (its text), as at start;
    /// the theme is skipped when it is already the one in use. Returns
    /// each command's line and answer, or what is wrong with the file.
    pub fn apply_settings(
        &mut self,
        p: &mut dyn Platform,
        host: &mut dyn Host,
        text: &str,
    ) -> Result<Vec<(String, Answer)>, String> {
        let wanted = settings::Settings::parse(text)?;
        self.settings = wanted.clone();
        let mut out = Vec::new();
        for cmd in wanted.commands() {
            if matches!(&cmd, Command::ThemeUse(t) if *t == self.tokens.name) {
                continue;
            }
            let answer = self.execute(p, host, &cmd);
            out.push((alloc::format!("{cmd}"), answer));
        }
        Ok(out)
    }

    fn display_text(&self, p: &mut dyn Platform) -> String {
        const BUCKETS: [&str; 7] = ["1", "2", "4", "8", "16.7", "33.3", "more"];
        let mut out = String::new();
        for (i, s) in self.screens.iter().enumerate() {
            let o = s.at.output;
            out.push_str(&alloc::format!(
                "output {}: {}x{} at {} Hz, scale {}, task {}{}\n",
                s.at.index,
                o.width,
                o.height,
                vros_command::print_scale(o.refresh_mhz),
                vros_command::print_scale(scale_milli(o.scale)),
                s.task + 1,
                if i == self.focus { ", focused" } else { "" }
            ));
            // Its modes: a line per size with that size's rates.
            let modes = p.modes(s.at.index);
            let mut sizes: Vec<(u32, u32)> = modes.iter().map(|m| (m.width, m.height)).collect();
            sizes.dedup();
            for (w, h) in sizes {
                let rates: Vec<String> = modes
                    .iter()
                    .filter(|m| (m.width, m.height) == (w, h))
                    .map(|m| vros_command::print_scale(m.refresh_mhz))
                    .collect();
                out.push_str(&alloc::format!(
                    "  mode {w}x{h} at {} Hz\n",
                    rates.join(", ")
                ));
            }
            if let Some(f) = p.frame_stats(s.at.index) {
                let ms = |us: u32| alloc::format!("{}.{} ms", us / 1000, us % 1000 / 100);
                out.push_str(&alloc::format!(
                    "  frames {}, missed {}, p50 {}, p99 {}, max {}\n",
                    f.frames,
                    f.missed,
                    ms(f.p50_us),
                    ms(f.p99_us),
                    ms(f.max_us)
                ));
                let bars: Vec<String> = BUCKETS
                    .iter()
                    .zip(f.histogram)
                    .map(|(b, n)| {
                        if *b == "more" {
                            alloc::format!("more {n}")
                        } else {
                            alloc::format!("<={b} ms {n}")
                        }
                    })
                    .collect();
                out.push_str(&alloc::format!("  histogram {}\n", bars.join(" | ")));
            }
        }
        while out.ends_with('\n') {
            out.pop();
        }
        out
    }

    /// The model changed: windows, rail and (if open) the Command list.
    fn changed(&mut self, p: &mut dyn Platform, host: &mut dyn Host, animate: bool) {
        self.arrange(p, host, animate);
        self.draw_rails(p);
        if self.panel == Panel::Command {
            let _ = self.draw_panel(p);
        }
    }

    /// The window's app says its title is `title`.
    pub fn set_title(&mut self, p: &mut dyn Platform, win: WinId, title: &str) {
        self.model.set_title(win, title);
        self.redraw_frame(p, win);
    }

    /// The window's app's live statistics, as the title strip shows them.
    pub fn set_stats(&mut self, p: &mut dyn Platform, win: WinId, stats: String) {
        if self.stats.get(&win) != Some(&stats) {
            self.stats.insert(win, stats);
            self.redraw_frame(p, win);
        }
    }

    /// The window's app ended: the window goes.
    pub fn app_gone(&mut self, p: &mut dyn Platform, host: &mut dyn Host, win: WinId) {
        if self.model.close(win) {
            self.arrange(p, host, true);
            self.draw_rails(p);
        }
    }

    fn redraw_frame(&mut self, p: &mut dyn Platform, win: WinId) {
        let Some(w) = self.model.window(win) else {
            return;
        };
        let Some((t, _)) = self.model.find(win) else {
            return;
        };
        let task = &self.model.tasks[t];
        let focus = (task.focus == Some(win)).then_some(task.hue);
        let want = (
            w.title.clone(),
            self.stats.get(&win).cloned().unwrap_or_default(),
            focus,
        );
        let Some(f) = self.frames.get_mut(&win) else {
            return;
        };
        if f.drawn.as_ref() == Some(&want) {
            return;
        }
        let scale = f.scale;
        let grid = self.screens.get(f.screen).map_or(&self.grid, |s| &s.grid);
        let (tk, fonts, raster) = (&self.tokens, &self.fonts, &mut self.raster);
        let r = Rect::new(0, 0, f.rect.w, f.rect.h);
        let _ = p.draw(f.surface, &[r], &mut |c| {
            draw_frame(c, tk, scale, grid, fonts, raster, &want.0, &want.1, want.2)
        });
        f.drawn = Some(want);
    }

    /// Puts every window where the model says: frames and (through the
    /// host) content; moves within the current task are animated when
    /// `animate`.
    fn arrange(&mut self, p: &mut dyn Platform, host: &mut dyn Host, animate: bool) {
        self.follow_model(p);
        let m = &self.tokens.motion;
        let motion = (m.duration(m.standard), m.ease_move);
        let mut moved = false;
        let mut seen = Vec::new();
        let mut retired = Vec::new();
        for (ti, task) in self.model.tasks.iter().enumerate() {
            // The screen showing the task; a hidden task's windows stay on
            // the screen they were on (or the focused one), transparent.
            let showing = self.screens.iter().position(|s| s.task == ti);
            // A locked screen shows no window.
            let shown = showing.is_some() && self.ev.lock.is_none();
            for w in &task.windows {
                seen.push(w.id);
                let si = showing
                    .or_else(|| self.frames.get(&w.id).map(|f| f.screen))
                    .filter(|&i| i < self.screens.len())
                    .unwrap_or(self.focus);
                let screen = &self.screens[si];
                let (ox, oy) = (screen.at.x, screen.at.y);
                let scale = screen.at.output.scale;
                let rect = screen.grid.window(w.col, w.span).offset(ox, oy);
                let opacity = if shown { 255 } else { 0 };
                let at = |x: i32, y: i32| Placement {
                    x,
                    y,
                    opacity,
                    z: Z_WINDOWS,
                };
                let mut glide = None;
                match self.frames.get_mut(&w.id) {
                    Some(f) if f.rect.w == rect.w && f.rect.h == rect.h && f.scale == scale => {
                        if f.rect != rect
                            && animate
                            && shown
                            && f.shown
                            && f.screen == si
                            && motion.0 > 0.0
                        {
                            if p.move_to(f.surface, rect.x, rect.y, motion.0 as u32, motion.1)
                                .is_err()
                            {
                                let _ = p.place(f.surface, at(rect.x, rect.y));
                            }
                            glide = Some((motion.0 as u32, motion.1));
                            moved = true;
                        } else if f.rect != rect || f.shown != shown {
                            let _ = p.place(f.surface, at(rect.x, rect.y));
                        }
                        f.rect = rect;
                        f.shown = shown;
                        f.screen = si;
                    }
                    old => {
                        // The new frame first; the old one goes once the
                        // new one is drawn (below), so no frame shows none.
                        let Ok(surface) = p.create_surface(rect.w as u32, rect.h as u32, false)
                        else {
                            continue;
                        };
                        if let Some(f) = old {
                            retired.push(f.surface);
                        }
                        let _ = p.place(surface, at(rect.x, rect.y));
                        self.frames.insert(
                            w.id,
                            Frame {
                                surface,
                                rect,
                                shown,
                                screen: si,
                                scale,
                                drawn: None,
                            },
                        );
                    }
                }
                host.arrange(
                    w.id,
                    Arrange {
                        content: self.screens[si].grid.content(rect),
                        shown,
                        z: Z_WINDOWS + 1,
                        animate: glide,
                        hue: task.hue,
                        scale_milli: scale_milli(scale),
                    },
                );
            }
        }
        let gone: Vec<WinId> = self
            .frames
            .keys()
            .copied()
            .filter(|id| !seen.contains(id))
            .collect();
        for id in gone {
            if let Some(f) = self.frames.remove(&id) {
                let _ = p.destroy_surface(f.surface);
            }
            self.stats.remove(&id);
        }
        for id in seen {
            self.redraw_frame(p, id);
        }
        for id in retired {
            let _ = p.destroy_surface(id);
        }
        if moved {
            self.busy_until = p.now_ns() + (motion.0 * 1e6) as u64;
        }
        self.unsettled = true;
    }

    /// Handles one event; false once the shell should end. (Output
    /// changes come with multi-output support; there is one fixed output.)
    pub fn handle(&mut self, p: &mut dyn Platform, host: &mut dyn Host, event: Event) -> bool {
        match event {
            Event::Close => return false,
            Event::Key(k) => self.key(p, host, k),
            Event::Pointer { x, y } => {
                self.input_at(p.now_ns());
                self.pointer(p, x, y);
                self.tell_pointer(host, pointer::MOVE, 0, 0);
            }
            Event::Button { button, pressed } => {
                self.input_at(p.now_ns());
                if button == 1 && pressed && !self.locked() {
                    self.click(p, host);
                }
                let kind = if pressed { pointer::DOWN } else { pointer::UP };
                self.tell_pointer(host, kind, button, 0);
            }
            Event::Scroll { dy } => {
                self.input_at(p.now_ns());
                self.tell_pointer(host, pointer::WHEEL, 0, dy);
            }
            _ => {}
        }
        true
    }

    /// The window whose content the pointer is over, and where in it;
    /// none while the screen is locked or a panel, the Lens or the log
    /// drawer covers the windows there.
    fn window_under_pointer(&self) -> Option<(WinId, i32, i32)> {
        if self.locked() || self.panel != Panel::Closed || self.lens.is_some() {
            return None;
        }
        let (x, y) = self.pointer_at;
        if self.drawer.is_some() && self.drawer_rect().contains(x, y) {
            return None;
        }
        self.frames.iter().find_map(|(id, f)| {
            let c = self.screens.get(f.screen)?.grid.content(f.rect);
            (f.shown && c.contains(x, y)).then_some((*id, x - c.x, y - c.y))
        })
    }

    /// Where the pointer is in window `win`'s content (outside it too).
    fn pointer_in_window(&self, win: WinId) -> Option<(i32, i32)> {
        let f = self.frames.get(&win)?;
        let c = self.screens.get(f.screen)?.grid.content(f.rect);
        Some((self.pointer_at.0 - c.x, self.pointer_at.1 - c.y))
    }

    /// Tells the app under the pointer (or the one holding a button)
    /// what the pointer did (`appproto::POINTER`).
    fn tell_pointer(&mut self, host: &mut dyn Host, kind: u8, button: u8, dy: i32) {
        let modifiers = self.modifiers;
        let at = |x: i32, y: i32| PointerAt {
            kind,
            button,
            modifiers,
            x,
            y,
            dy,
        };
        if self.locked() {
            // Nothing reaches an app, and no button stays held.
            self.pointer_grab = None;
            self.pointer_in = None;
            return;
        }
        // A held button: its window gets the moves and the release.
        if let Some((win, held)) = self.pointer_grab {
            match self.pointer_in_window(win) {
                Some((x, y)) if kind == pointer::MOVE => {
                    host.pointer(win, &at(x, y));
                    return;
                }
                Some((x, y)) if kind == pointer::UP && button == held => {
                    host.pointer(win, &at(x, y));
                    self.pointer_grab = None;
                    // Where the pointer is now may be another window.
                    self.tell_pointer(host, pointer::MOVE, 0, 0);
                    return;
                }
                Some(_) => return,
                None => self.pointer_grab = None,
            }
        }
        let under = self.window_under_pointer();
        let now = under.map(|(win, ..)| win);
        if self.pointer_in != now {
            if let Some(old) = self.pointer_in.take() {
                host.pointer(
                    old,
                    &PointerAt {
                        kind: pointer::LEAVE,
                        button: 0,
                        modifiers,
                        x: 0,
                        y: 0,
                        dy: 0,
                    },
                );
            }
            self.pointer_in = now;
        }
        let Some((win, x, y)) = under else {
            return;
        };
        if kind == pointer::UP {
            // Its press went elsewhere.
            return;
        }
        if kind == pointer::DOWN {
            self.pointer_grab = Some((win, button));
        }
        host.pointer(win, &at(x, y));
    }

    /// Shows the pointer at (`x`, `y`) (made on its first move).
    fn pointer(&mut self, p: &mut dyn Platform, x: i32, y: i32) {
        self.pointer_at = (x, y);
        // Drawn at the scale of the output it is on.
        let scale = self
            .screen_at(x)
            .map_or(self.output.scale, |i| self.screens[i].at.output.scale);
        if self.pointer.is_none() || scale != self.pointer_scale {
            let s = Scale(scale);
            let (w, h) = (s.px(12.0), s.px(18.0));
            let Ok(id) = p.create_surface(w as u32, h as u32, false) else {
                return;
            };
            let t = &self.tokens;
            let _ = p.draw(id, &[Rect::new(0, 0, w, h)], &mut |c| draw_pointer(c, t));
            if let Some(old) = self.pointer.replace(id) {
                let _ = p.place(
                    id,
                    Placement {
                        x,
                        y,
                        opacity: 255,
                        z: Z_POINTER,
                    },
                );
                let _ = p.destroy_surface(old);
            }
            self.pointer_scale = scale;
        }
        if let Some(id) = self.pointer {
            let _ = p.place(
                id,
                Placement {
                    x,
                    y,
                    opacity: 255,
                    z: Z_POINTER,
                },
            );
        }
    }

    /// The screen whose output holds plane column `x`.
    fn screen_at(&self, x: i32) -> Option<usize> {
        self.screens
            .iter()
            .position(|s| x >= s.at.x && x < s.at.x + s.at.output.width as i32)
    }

    /// A left click: focus the window under the pointer.
    fn click(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        if self.panel != Panel::Closed {
            return;
        }
        let (x, y) = self.pointer_at;
        // A click on another output moves focus there first.
        if let Some(i) = self.screen_at(x)
            && i != self.focus
        {
            self.focus_screen(p, host, i);
        }
        let (ox, oy) = self.origin;
        let hit = self
            .model
            .task()
            .windows
            .iter()
            .find(|w| self.grid.window(w.col, w.span).contains(x - ox, y - oy))
            .map(|w| w.id);
        if let Some(id) = hit
            && self.model.focused() != Some(id)
        {
            self.model.focus(id);
            self.arrange(p, host, false);
        }
    }

    fn key(&mut self, p: &mut dyn Platform, host: &mut dyn Host, k: Key) {
        self.input_at(p.now_ns());
        self.modifiers = k.modifiers;
        if k.pressed && !k.repeat {
            self.keys_seen += 1;
        }
        if self.locked() {
            self.lock_key(p, host, k);
            return;
        }
        let sup = k.modifiers & modifier::SUPER != 0;
        let shift = k.modifiers & modifier::SHIFT != 0;
        let is_super = matches!(k.usage, usage::LEFT_SUPER | usage::RIGHT_SUPER);
        if self.welcoming && k.pressed && !is_super {
            // Seen: not shown at the next start. Enter (which would start
            // the first app of the list underneath) only puts them away.
            self.welcoming = false;
            self.settings.welcomed = true;
            host.save_settings(&self.settings.to_toml());
            if k.usage == usage::ENTER && !sup && self.panel == Panel::Command {
                self.keep(k.usage);
                self.answer = None;
                let _ = self.draw_panel(p);
                self.unsettled = true;
                return;
            }
        }
        let peeking = self.lens.as_ref().is_some_and(|l| !l.latched);
        if is_super && k.pressed {
            if !k.repeat {
                self.super_down = Some(p.now_ns());
            }
        } else if k.pressed || is_super {
            // Super released, or another key: no peek.
            self.super_down = None;
            if peeking {
                self.close_lens(p);
            }
        }
        if k.pressed && self.lens.as_ref().is_some_and(|l| l.latched) && !is_super {
            self.keep(k.usage);
            if !sup {
                self.lens_key(p, host, k);
                return;
            }
            self.close_lens(p);
            if k.usage == usage::I {
                return;
            }
        }
        if !k.pressed {
            if matches!(self.panel, Panel::Switcher(_)) && (is_super || !sup) {
                self.switch_to_selected(p, host);
            }
            if let Some(i) = self.kept.iter().position(|&u| u == k.usage) {
                self.kept.swap_remove(i);
            } else if self.panel == Panel::Closed
                && let Some(win) = self.model.focused()
            {
                host.key(win, &k);
            }
            return;
        }
        if matches!(self.panel, Panel::Switcher(_)) {
            self.keep(k.usage);
            self.switcher_key(p, k.usage, shift);
            return;
        }
        if sup {
            self.keep(k.usage);
            if !k.repeat || matches!(k.usage, usage::LEFT_BRACKET | usage::RIGHT_BRACKET) {
                self.command_key(p, host, k.usage, shift);
            }
            return;
        }
        if matches!(self.panel, Panel::Password(_)) {
            self.keep(k.usage);
            self.password_key(p, host, k);
            return;
        }
        if self.panel == Panel::Command {
            self.keep(k.usage);
            self.typing(p, host, k);
            return;
        }
        if let Some(win) = self.model.focused() {
            self.last_key = Some((win, p.now_ns()));
            host.key(win, &k);
        }
    }

    /// An app (or a command) copied `text`: it is the clipboard now. Text
    /// over `CLIPBOARD_MAX` bytes is refused (false).
    pub fn copy(&mut self, text: String) -> bool {
        if text.len() > CLIPBOARD_MAX {
            return false;
        }
        self.clipboard = text;
        true
    }

    /// Window `win`'s app asks for the clipboard at `now`: its text, or
    /// why not. Only the focused window's app, and only just after a key
    /// press went to it, so no app reads the clipboard unseen.
    pub fn paste(&self, win: WinId, now: u64) -> Result<&str, &'static str> {
        if self.locked() {
            return Err("the screen is locked");
        }
        if self.panel != Panel::Closed || self.model.focused() != Some(win) {
            return Err("the window does not have the keyboard");
        }
        match self.last_key {
            Some((w, at)) if w == win && now.saturating_sub(at) <= PASTE_WINDOW_NS => {
                Ok(&self.clipboard)
            }
            _ => Err("no key was pressed in the window just now"),
        }
    }

    /// The clipboard's text.
    pub fn clipboard(&self) -> &str {
        &self.clipboard
    }

    fn keep(&mut self, usage: u16) {
        if !self.kept.contains(&usage) {
            self.kept.push(usage);
        }
    }

    /// A `Super` combination: what the key table ([`keys`]) says it does.
    fn command_key(&mut self, p: &mut dyn Platform, host: &mut dyn Host, u: u16, shift: bool) {
        use keys::Action;
        let Some(action) = keys::action(u, shift) else {
            return;
        };
        let mut changed = false;
        match action {
            Action::Command => {
                let next = if self.panel == Panel::Command {
                    Panel::Closed
                } else {
                    Panel::Command
                };
                self.set_panel(p, next);
            }
            Action::Terminal => {
                let run = Command::Run {
                    app: String::from("term"),
                    task: Some(self.model.current as u32 + 1),
                    args: Vec::new(),
                };
                match self.execute(p, host, &run) {
                    // The new window is what the keys are for now: Command
                    // does not stay over it.
                    Ok(_) if self.panel == Panel::Command => self.set_panel(p, Panel::Closed),
                    Ok(_) => {}
                    Err((_, why)) => {
                        self.notify(p, "term", &why);
                    }
                }
            }
            Action::Switcher => {
                let list = self.model.mru.clone();
                if !list.is_empty() {
                    self.set_panel(p, Panel::Switcher(list));
                }
            }
            Action::NewTask => {
                let _ = self.execute(p, host, &Command::TaskNew);
            }
            Action::NextOutput => {
                // The next output (docs/plans/M12.md).
                if self.screens.len() > 1 {
                    let next = (self.focus + 1) % self.screens.len();
                    self.focus_screen(p, host, next);
                }
            }
            Action::ToTask(n) => changed = self.model.move_to_task(n).is_some(),
            Action::Task(n) => {
                if n < self.model.tasks.len() && n != self.model.current {
                    let _ = self.execute(p, host, &Command::TaskSwitch(n as u32 + 1));
                }
            }
            Action::Move(dir) => changed = self.model.move_window(dir),
            Action::Focus(dir) => changed = self.model.move_focus(dir),
            Action::Narrow => changed = self.model.resize(-1),
            Action::Widen => changed = self.model.resize(1),
            Action::Close => {
                if let Some(win) = self.model.focused() {
                    host.close(win);
                    changed = self.model.close(win);
                }
            }
            Action::Inspect => {
                self.set_panel(p, Panel::Closed);
                self.open_lens(p, true);
            }
            // Lock (DESIGN.md §6); without a password it says why not.
            Action::Lock => {
                if let Err((_, why)) = self.execute(p, host, &Command::Lock) {
                    self.notify(p, "lock", &why);
                }
            }
            Action::Log => match (&self.drawer, self.model.focused()) {
                (Some(_), _) => self.close_drawer(p),
                (None, Some(win)) => self.open_drawer(p, host, LogOf::Window(win)),
                (None, None) => {}
            },
        }
        if changed {
            self.changed(p, host, true);
        }
    }

    /// Typing into the open Command surface.
    fn typing(&mut self, p: &mut dyn Platform, host: &mut dyn Host, k: Key) {
        let count = self.results().len().min(MAX_ROWS);
        match k.usage {
            usage::ESCAPE => {
                self.set_panel(p, Panel::Closed);
                return;
            }
            usage::ENTER => {
                self.run_selected(p, host);
                return;
            }
            usage::DOWN if count > 0 => self.selected = (self.selected + 1) % count,
            usage::UP if count > 0 => self.selected = (self.selected + count - 1) % count,
            usage::BACKSPACE => {
                self.query.pop();
                self.selected = 0;
                self.answer = None;
            }
            // Ctrl+V: the clipboard's first line goes into the input.
            usage::V if k.modifiers & modifier::CTRL != 0 => {
                let line = self.clipboard.lines().next().unwrap_or("");
                let room = QUERY_MAX.saturating_sub(self.query.chars().count());
                self.query
                    .extend(line.chars().filter(|c| !c.is_control()).take(room));
                self.selected = 0;
                self.answer = None;
            }
            _ => match k.ch {
                Some(ch) if !ch.is_control() => {
                    self.query.push(ch);
                    self.selected = 0;
                    self.answer = None;
                }
                _ => return,
            },
        }
        self.refresh_lists(&*p, host);
        let _ = self.draw_panel(p);
        self.unsettled = true;
    }

    /// Asks the host for what the query's mode lists (services, a
    /// directory's entries) when that changed.
    fn refresh_lists(&mut self, p: &dyn Platform, host: &mut dyn Host) {
        // A display's modes, asked once per output named.
        match command::mode_line(&self.query) {
            Some((n, _)) if self.mode_rows.as_ref().is_some_and(|m| m.0 == n) => {}
            Some((n, _)) => self.mode_rows = Some((n, p.modes(n))),
            None => self.mode_rows = None,
        }
        let mode = command::mode(&self.query);
        if mode == command::Mode::Services && self.services.is_empty() {
            self.services = host.services();
        } else if mode != command::Mode::Services {
            self.services.clear();
        }
        if matches!(mode, command::Mode::Settings(_)) {
            if self.setting_rows.is_empty() {
                self.setting_rows = self.setting_list(host);
            }
        } else {
            self.setting_rows.clear();
        }
        // Plain text finds the home folder's files by name once two
        // characters are typed: one listing per search.
        let finding = matches!(mode, command::Mode::Search(q)
            if q.trim().chars().count() >= command::FIND_MIN);
        if !finding {
            self.home = None;
        } else if self.home.is_none() {
            self.home = Some(host.list_dir(HOME));
        }
        match mode {
            command::Mode::Files(q) => {
                let dir = command::split_path(q).0;
                if self.files.as_ref().is_none_or(|(d, _)| d != dir) {
                    let entries = host.list_dir(dir);
                    self.files = Some((String::from(dir), entries));
                }
            }
            _ => self.files = None,
        }
    }

    /// The settings scope's results as shown (`name  value`, for logs and
    /// tests).
    pub fn setting_results(&self) -> Vec<String> {
        self.rows()
            .into_iter()
            .filter(|r| r.group == Some(Group::Setting))
            .map(|r| r.name)
            .collect()
    }

    /// The files scope's results as shown (for logs and tests).
    pub fn file_results(&self) -> Vec<String> {
        self.rows()
            .into_iter()
            .filter(|r| r.group == Some(Group::File))
            .map(|r| r.name)
            .collect()
    }

    /// `Enter` in the Command surface: starts the selected app in the
    /// current task, or switches to the selected task.
    fn run_selected(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        let results = self.results();
        let Some(&item) = results.get(self.selected) else {
            return;
        };
        // Commands typed or picked here answer in the panel, which stays.
        let answered = match item {
            Item::Line => {
                Some(Command::parse(self.query.trim()).map_err(|e| alloc::format!("{e}")))
            }
            Item::Why(id) => {
                lens::target(&self.model, id).map(|t| Ok(Command::Proc(vros_command::Verb::Why, t)))
            }
            Item::Service(i) => self.services.get(i).map(|svc| {
                let verb = if svc.state == "off" {
                    vros_command::SvcVerb::On
                } else {
                    vros_command::SvcVerb::Off
                };
                Ok(Command::Svc(verb, svc.name.clone()))
            }),
            Item::File(i) => {
                let Some((dir, entries)) = &self.files else {
                    return;
                };
                let Some(e) = entries.get(i) else {
                    return;
                };
                let path = alloc::format!("{dir}{}", e.name);
                if e.dir {
                    // Into the folder: the query names it.
                    self.query = alloc::format!("{path}/");
                    self.selected = 0;
                    self.refresh_lists(&*p, host);
                } else {
                    self.answer = Some(alloc::vec![
                        alloc::format!("{path}: {}", command::size_text(e.size)),
                        alloc::format!("copy it: vros copy {path} <to>"),
                    ]);
                }
                let _ = self.draw_panel(p);
                self.unsettled = true;
                return;
            }
            Item::Panel(i) => {
                let line = command::PANELS[i].2;
                if line.starts_with(':') {
                    self.query = String::from(line);
                    self.selected = 0;
                    self.refresh_lists(&*p, host);
                    let _ = self.draw_panel(p);
                    self.unsettled = true;
                    return;
                }
                Some(Command::parse(line).map_err(|e| alloc::format!("{e}")))
            }
            Item::Action(i) => {
                let a = &command::ACTIONS[i];
                match a.line {
                    // The settings scope, or the keys as lines.
                    ":" => {
                        self.query = String::from(":");
                        self.selected = 0;
                        self.refresh_lists(&*p, host);
                    }
                    "keys" => {
                        // The peek, as when Super is held: it has room for
                        // every key, and goes at the next key.
                        self.set_panel(p, Panel::Closed);
                        self.open_lens(p, false);
                        return;
                    }
                    line => {
                        let said = match Command::parse(line) {
                            Ok(cmd) => match self.execute(p, host, &cmd) {
                                // Done with nothing to say (a lock, a
                                // closed window): the panel goes.
                                Ok(text) if text.is_empty() => {
                                    if self.panel == Panel::Command {
                                        self.set_panel(p, Panel::Closed);
                                    }
                                    return;
                                }
                                Ok(text) => text,
                                Err((_, why)) => alloc::format!("{line}: {why}"),
                            },
                            Err(e) => alloc::format!("{line}: {e}"),
                        };
                        // A command that opened its own panel (the
                        // password prompt) keeps it.
                        if self.panel != Panel::Command {
                            return;
                        }
                        self.answer = Some(said.lines().map(String::from).collect());
                    }
                }
                let _ = self.draw_panel(p);
                self.unsettled = true;
                return;
            }
            Item::Named(i) => {
                // The settings scope, narrowed to it, with its value.
                self.query = alloc::format!(":{}", command::scope_of(command::SETTINGS[i].0));
                self.selected = 0;
                self.refresh_lists(&*p, host);
                let _ = self.draw_panel(p);
                self.unsettled = true;
                return;
            }
            Item::Home(i) => {
                let Some(e) = self.home.as_ref().and_then(|h| h.get(i)).cloned() else {
                    return;
                };
                if e.dir {
                    // Into the folder: the files scope shows it.
                    self.query = alloc::format!("{HOME}{}/", e.name);
                    self.selected = 0;
                    self.refresh_lists(&*p, host);
                    let _ = self.draw_panel(p);
                    self.unsettled = true;
                    return;
                }
                // The app that opens it has to be there: a name that is no
                // app would run as a package's command, without the file.
                let app = command::opener(&e.name);
                if !self.apps.iter().any(|a| a.name == app) {
                    self.answer = Some(alloc::vec![alloc::format!(
                        "{} opens in {app}, which is not installed: vros install {app}",
                        e.name
                    )]);
                    let _ = self.draw_panel(p);
                    self.unsettled = true;
                    return;
                }
                // The app sees the home folder as its root.
                let run = Command::Run {
                    app: String::from(app),
                    task: Some(self.model.current as u32 + 1),
                    args: alloc::vec![alloc::format!("/{}", e.name)],
                };
                match self.execute(p, host, &run) {
                    Ok(_) => self.set_panel(p, Panel::Closed),
                    Err((_, why)) => {
                        self.answer = Some(alloc::vec![alloc::format!("{run}: {why}")]);
                        let _ = self.draw_panel(p);
                        self.unsettled = true;
                    }
                }
                return;
            }
            Item::DisplayMode(i) => {
                let Some((output, _)) = command::mode_line(&self.query) else {
                    return;
                };
                match self.mode_choices().get(i) {
                    Some(&command::Choice::Size(w, h)) => {
                        // On to that size's rates.
                        self.query = alloc::format!("vros display {output} mode {w}x{h}@");
                        self.selected = 0;
                        self.refresh_lists(&*p, host);
                        let _ = self.draw_panel(p);
                        self.unsettled = true;
                        return;
                    }
                    Some(&command::Choice::Rate(m)) => Some(Ok(Command::DisplayMode {
                        output,
                        width: m.width,
                        height: m.height,
                        refresh_mhz: Some(m.refresh_mhz),
                    })),
                    None => return,
                }
            }
            Item::Setting(i) => {
                // Its command goes in the input: edit the value, Enter runs
                // it. A display's mode is picked instead: its command
                // without the value lists the sizes.
                if let Some(s) = self.setting_rows.get(i) {
                    self.query = match command::mode_line(&s.command) {
                        Some((output, _)) => alloc::format!("vros display {output} mode "),
                        None => s.command.clone(),
                    };
                    self.selected = 0;
                    self.refresh_lists(&*p, host);
                    let _ = self.draw_panel(p);
                    self.unsettled = true;
                }
                return;
            }
            Item::App(_) | Item::Task(_) => None,
        };
        if let Some(parsed) = answered {
            let (text, ok) = match parsed {
                Ok(cmd) => match self.execute(p, host, &cmd) {
                    Ok(text) if text.is_empty() => (alloc::format!("{cmd}: done"), true),
                    Ok(text) => (text, true),
                    Err((_, why)) => (alloc::format!("{cmd}: {why}"), false),
                },
                Err(why) => (why, false),
            };
            // The services list shows the change itself; a refusal shows.
            if matches!(item, Item::Service(_)) && ok {
                self.services = host.services();
                self.answer = None;
            } else {
                self.answer = Some(text.lines().map(String::from).collect());
            }
            let _ = self.draw_panel(p);
            self.unsettled = true;
            return;
        }
        self.set_panel(p, Panel::Closed);
        let cmd = match item {
            Item::App(i) => Command::Run {
                app: self.apps[i].name.clone(),
                task: Some(self.model.current as u32 + 1),
                args: Vec::new(),
            },
            Item::Task(n) if n != self.model.current => Command::TaskSwitch(n as u32 + 1),
            _ => return,
        };
        let _ = self.execute(p, host, &cmd);
    }

    /// A key while the switcher is open (`Super` held).
    fn switcher_key(&mut self, p: &mut dyn Platform, u: u16, shift: bool) {
        let count = self.switcher_list().len().min(MAX_ROWS);
        match u {
            usage::ESCAPE => {
                self.set_panel(p, Panel::Closed);
                return;
            }
            usage::TAB if count > 0 => {
                self.selected = if shift {
                    (self.selected + count - 1) % count
                } else {
                    (self.selected + 1) % count
                };
            }
            usage::BACKSPACE => {
                self.query.pop();
                self.selected = 0;
            }
            // Super is held, so the keymap gives no characters: letters by
            // usage.
            usage::A..=usage::Z => {
                self.query.push(char::from(b'a' + (u - usage::A) as u8));
                self.selected = 0;
            }
            _ => return,
        }
        let _ = self.draw_panel(p);
    }

    /// `Super` released with the switcher open: focus the selected window
    /// (switching to its task).
    fn switch_to_selected(&mut self, p: &mut dyn Platform, host: &mut dyn Host) {
        let target = self.switcher_list().get(self.selected).copied();
        self.set_panel(p, Panel::Closed);
        if let Some(id) = target {
            self.model.focus(id);
            self.arrange(p, host, false);
            self.draw_rails(p);
        }
    }
}
