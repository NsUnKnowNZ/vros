//! `monitor`: the full-detail view behind the Lens (DESIGN.md §6.5; M7,
//! docs/plans/M7.md step 8). Every process the shell can see, grouped by
//! task (the `task N` accounts) then by process tree, with the rest under
//! `system`: NAME, PID, CAUSE, CPU, MEM and WAKE, refreshed every second;
//! all six are measured by the kernel. The selected process's provenance
//! is shown at the bottom. It acts through `control`, with the same
//! command lines as the Lens and the `vros` CLI: `k` stop, `p` pause,
//! `r` resume (apps the shell started); `s` shows the supervisor's
//! services, where `Enter` turns the selected one off or on.
//!
//! Capabilities: `display`, `app` (keys, size, close), `boot-archive`
//! (fonts), `inspect` (what it shows), `control` (what it does).
//!
//! Keys: Up/Down select, `k` `p` `r` act, `s` services, `n` network,
//! `a` audio, `d` display (Up/Down pick an output, `-` `=` its scale by
//! 0.05 through `vros display <n> scale <s>`), Escape back.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use platform_vros::{VrosPlatform, key_of};
use vros_archive::{Archive, Node};
use vros_rt::inputproto::Record;
use vros_rt::sys::{self, Handle};
use vros_rt::{AccountStats, MESSAGE_BYTES_MAX, appproto, clock_ns, env, perm, println, signal};
use vros_ui::platform::{Event, Platform, SurfaceId};
use vros_ui::text::{Font, Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_APP: u64 = 1;
const REFRESH_NS: u64 = 1_000_000_000;
/// HID usages it reads.
const UP: u16 = 0x52;
const DOWN: u16 = 0x51;
const ENTER: u16 = 0x28;
const ESCAPE: u16 = 0x29;

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("monitor: {why}");
            1
        }
    }
}

fn font(mo: Handle) -> Result<Font<'static>, &'static str> {
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    let archive = Archive::parse(bytes).ok_or("the boot archive is malformed")?;
    match archive.lookup(b"fonts/IBMPlexSans-Variable.ttf") {
        Some(Node::File(f)) => Font::new(f.data).ok_or("the sans font is not a font"),
        _ => Err("IBM Plex Sans is missing from the boot archive"),
    }
}

/// One row of the table.
#[derive(Clone)]
struct Row {
    /// Group heading (a task, or `system`) or a process.
    pid: Option<u64>,
    depth: usize,
    name: String,
    cause: &'static str,
    cpu_permille: u64,
    memory: u64,
    wakes_per_s: u64,
}

struct Monitor {
    p: VrosPlatform,
    app: Handle,
    view: Handle,
    control: Option<Handle>,
    tokens: Tokens,
    font: Font<'static>,
    raster: Rasterizer,
    surface: Option<(SurfaceId, u32, u32, f32)>,
    rows: Vec<Row>,
    /// The selected process (rows move as processes come and go).
    selected: Option<u64>,
    /// The services view, and the services as `vros svc list` gave them.
    services: Option<Vec<(String, String, String)>>,
    service_at: usize,
    /// A panel view: `n` network (`vros net`), `a` audio (`vros audio`)
    /// or `d` display (`vros display`), and its lines.
    network: Option<(char, Vec<String>)>,
    /// The output picked in the display view (its line's index).
    display_at: usize,
    /// The last command's line and answer.
    said: String,
    /// CPU and wake-ups at the last refresh, by pid, and when.
    last: BTreeMap<u64, (u64, u64)>,
    last_ns: u64,
    /// Time services spent for others and time billed to clients, by
    /// account, at the last refresh; and the line they make.
    last_billing: BTreeMap<u64, (u64, u64)>,
    billing: String,
}

fn run() -> Result<(), &'static str> {
    let display = env::capability("display").ok_or("no display connection")?;
    let app = env::capability("app").ok_or("no channel to the shell")?;
    let view = env::capability("inspect").ok_or("no inspect capability")?;
    let font = font(env::capability("boot-archive").ok_or("no boot archive")?)?;
    let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
    p.watch(app, signal::READABLE | signal::PEER_CLOSED, KEY_APP)
        .map_err(|_| "cannot wait for the shell")?;
    let mut title = Vec::from(appproto::TITLE.to_le_bytes());
    title.extend_from_slice(b"monitor");
    sys::channel_send(app, &title, &[]).map_err(|_| "the shell is gone")?;
    let mut m = Monitor {
        p,
        app,
        view,
        control: env::capability("control"),
        tokens: Tokens::base(),
        font,
        raster: Rasterizer::new(),
        surface: None,
        rows: Vec::new(),
        selected: None,
        services: None,
        service_at: 0,
        network: None,
        display_at: 0,
        said: String::new(),
        last: BTreeMap::new(),
        last_ns: clock_ns(),
        last_billing: BTreeMap::new(),
        billing: String::new(),
    };
    println!("monitor: started");
    let mut next = clock_ns();
    loop {
        if clock_ns() >= next {
            m.refresh();
            m.redraw()?;
            next = clock_ns() + REFRESH_NS;
        }
        match m.p.next_event(Some(next)) {
            Some(Event::Wake(KEY_APP)) => {
                if !m.shell_messages()? {
                    return Ok(());
                }
            }
            Some(Event::Close) => return Ok(()),
            _ => {}
        }
    }
}

fn cause_short(c: u32) -> &'static str {
    vros_inspect::cause_name(c)
}

impl Monitor {
    /// Messages from the shell; false once the window is closed.
    fn shell_messages(&mut self) -> Result<bool, &'static str> {
        let mut buf = [0u8; appproto::MAX];
        loop {
            let mut handles = [0; 1];
            let got = match sys::channel_recv(self.app, &mut buf, &mut handles, 1) {
                Ok(got) => got,
                Err(vros_rt::Error::ShouldWait | vros_rt::Error::TimedOut) => return Ok(true),
                Err(_) => return Ok(false),
            };
            let Some((kind, body)) = buf[..got.bytes].split_first_chunk::<4>() else {
                continue;
            };
            match u32::from_le_bytes(*kind) {
                appproto::KEY => {
                    if let Some(r) = body.first_chunk::<{ Record::SIZE }>() {
                        self.key(&Record::decode(r));
                        self.redraw()?;
                    }
                }
                appproto::SIZE if body.len() >= 12 => {
                    let w = |i: usize| {
                        u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]])
                    };
                    let (width, height, scale) = (w(0), w(4), w(8) as f32 / 1000.0);
                    if width > 0 && height > 0 {
                        if let Some((old, ..)) = self.surface.take() {
                            let _ = self.p.destroy_surface(old);
                        }
                        let id = self
                            .p
                            .create_surface(width, height, true)
                            .map_err(|_| "cannot make a surface")?;
                        self.surface = Some((id, width, height, scale));
                        self.redraw()?;
                    }
                }
                appproto::THEME if body.len() >= 4 && got.handles == 1 => {
                    let len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                    if let Some(t) = platform_vros::theme_tokens(handles[0], len) {
                        println!("monitor: theme {} {}", t.name, t.version);
                        self.tokens = t;
                        self.redraw()?;
                    }
                }
                appproto::CLOSE => return Ok(false),
                _ => {
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                }
            }
        }
    }

    /// Reads the system again: groups, process trees and rates.
    fn refresh(&mut self) {
        let now = clock_ns();
        let interval = now.saturating_sub(self.last_ns).max(1);
        self.last_ns = now;
        let mut accounts = [AccountStats::default(); 64];
        let n = sys::account_list(self.view, &mut accounts)
            .unwrap_or(0)
            .min(64);
        let accounts = &accounts[..n];
        let parent_of = |id: u64| accounts.iter().find(|a| a.id == id).map(|a| a.parent);
        // The task an account is in: its nearest `task N` ancestor.
        let task_of = |mut id: u64| -> Option<u64> {
            for _ in 0..16 {
                let a = accounts.iter().find(|a| a.id == id)?;
                if a.name_str().starts_with("task ") {
                    return Some(a.id);
                }
                id = parent_of(id)?;
            }
            None
        };
        let procs = vros_inspect::processes(self.view).unwrap_or_default();
        let live: Vec<_> = procs
            .iter()
            .filter(|r| r.state == vros_rt::state::RUNNING)
            .collect();
        let mut rates = BTreeMap::new();
        let mut rate = |r: &vros_rt::ProcessRecord| {
            let (cpu0, wake0) = self
                .last
                .get(&r.pid)
                .copied()
                .unwrap_or((r.cpu_ns, r.wakeups));
            rates.insert(r.pid, (r.cpu_ns, r.wakeups));
            (
                r.cpu_ns.saturating_sub(cpu0) * 1000 / interval,
                r.wakeups.saturating_sub(wake0) * 1_000_000_000 / interval,
            )
        };
        let mut groups: Vec<(String, Option<u64>)> = accounts
            .iter()
            .filter(|a| a.name_str().starts_with("task "))
            .map(|a| (String::from(a.name_str()), Some(a.id)))
            .collect();
        groups.sort();
        groups.push((String::from("system"), None));
        let mut rows = Vec::new();
        for (name, task) in groups {
            let members: Vec<_> = live
                .iter()
                .filter(|r| task_of(r.account) == task)
                .copied()
                .collect();
            if members.is_empty() {
                continue;
            }
            let head = rows.len();
            rows.push(Row {
                pid: None,
                depth: 0,
                name,
                cause: "",
                cpu_permille: 0,
                memory: 0,
                wakes_per_s: 0,
            });
            // Depth-first by parent pid; roots are those whose parent is
            // not in the group.
            let mut stack: Vec<(u64, usize)> = members
                .iter()
                .filter(|r| !members.iter().any(|m| m.pid == r.parent))
                .map(|r| (r.pid, 1))
                .rev()
                .collect();
            while let Some((pid, depth)) = stack.pop() {
                let Some(r) = members.iter().find(|r| r.pid == pid) else {
                    continue;
                };
                let (cpu, wakes) = rate(r);
                rows.push(Row {
                    pid: Some(r.pid),
                    depth,
                    name: String::from(r.name_str()),
                    cause: cause_short(r.cause),
                    cpu_permille: cpu,
                    memory: r.memory,
                    wakes_per_s: wakes,
                });
                rows[head].cpu_permille += cpu;
                rows[head].memory += r.memory;
                rows[head].wakes_per_s += wakes;
                for child in members.iter().filter(|c| c.parent == pid).rev() {
                    stack.push((child.pid, depth + 1));
                }
            }
        }
        self.last = rates;
        self.rows = rows;
        self.billing = self.billing_line(accounts, interval);
        if self
            .selected
            .is_none_or(|s| !self.rows.iter().any(|r| r.pid == Some(s)))
        {
            self.selected = self.rows.iter().find_map(|r| r.pid);
        }
        if self.services.is_some() {
            self.services = Some(self.service_list());
        }
        if let Some((key, _)) = self.network {
            self.network = Some((key, self.panel_lines(key)));
        }
    }

    /// "for others: display 3.1%   billed: term 2.6%": the accounts that
    /// worked for others (through charges) and those billed for it, since
    /// the last refresh, from 0.1% up.
    fn billing_line(&mut self, accounts: &[AccountStats], interval: u64) -> String {
        // Rates by account; a parent's include its subtree's, so each
        // account shows only its own part.
        let mut rates = Vec::new();
        let mut now = BTreeMap::new();
        for a in accounts {
            now.insert(a.id, (a.cpu_for_others_ns, a.billed_cpu_ns));
            let (o0, b0) = self
                .last_billing
                .get(&a.id)
                .copied()
                .unwrap_or((a.cpu_for_others_ns, a.billed_cpu_ns));
            let o = a.cpu_for_others_ns.saturating_sub(o0) * 1000 / interval;
            let b = a.billed_cpu_ns.saturating_sub(b0) * 1000 / interval;
            rates.push((a.id, a.parent, a.name_str(), o, b));
        }
        let mut others = Vec::new();
        let mut billed = Vec::new();
        for &(id, _, name, o, b) in &rates {
            let (co, cb) = rates
                .iter()
                .filter(|r| r.1 == id && r.0 != id)
                .fold((0, 0), |(x, y), r| (x + r.3, y + r.4));
            let (o, b) = (o.saturating_sub(co), b.saturating_sub(cb));
            if o > 0 {
                others.push(format!("{name} {}", percent(o)));
            }
            if b > 0 {
                billed.push(format!("{name} {}", percent(b)));
            }
        }
        self.last_billing = now;
        if others.is_empty() && billed.is_empty() {
            return String::new();
        }
        format!(
            "for others: {}   billed: {}",
            others.join(", "),
            billed.join(", ")
        )
    }

    /// Sends a command line to the shell; its answer, or why it failed.
    fn command(&mut self, line: &str) -> String {
        let Some(control) = self.control else {
            return String::from("no control capability");
        };
        let mut buf = alloc::vec![0u8; MESSAGE_BYTES_MAX];
        buf[..line.len()].copy_from_slice(line.as_bytes());
        match sys::channel_call(
            control,
            &mut buf,
            line.len(),
            &mut [],
            0,
            clock_ns() + 5_000_000_000,
        ) {
            Ok(got) => {
                let reply = &buf[..got.bytes];
                match reply.split_first_chunk::<4>() {
                    Some((status, text)) => {
                        let text = String::from_utf8_lossy(text).into_owned();
                        if i32::from_le_bytes(*status) == 0 {
                            text
                        } else {
                            format!("refused: {text}")
                        }
                    }
                    None => String::from("malformed answer"),
                }
            }
            Err(e) => format!("the shell did not answer ({e:?})"),
        }
    }

    /// A panel's lines: `n` network (`vros net`), `a` audio (`vros audio`),
    /// `d` display (`vros display`).
    fn panel_lines(&mut self, key: char) -> Vec<String> {
        let line = match key {
            'a' => "vros audio",
            'd' => "vros display",
            _ => "vros net",
        };
        self.command(line).lines().map(String::from).collect()
    }

    /// (name, state, what it needs) of each service.
    fn service_list(&mut self) -> Vec<(String, String, String)> {
        self.command("vros svc list")
            .lines()
            .skip(1)
            .filter_map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                let [name, state, _pid, _restarts, depends] = w[..] else {
                    return None;
                };
                Some((name.into(), state.into(), depends.replace(',', ", ")))
            })
            .collect()
    }

    fn run_command(&mut self, line: String) {
        let answer = self.command(&line);
        println!("monitor: {line}: {}", answer.lines().next().unwrap_or(""));
        self.said = format!("{line}  {}", answer.lines().next().unwrap_or("done"));
        self.refresh();
    }

    fn key(&mut self, r: &Record) {
        let k = key_of(r);
        if !k.pressed {
            return;
        }
        if let Some((key, lines)) = &self.network {
            let key = *key;
            if k.usage == ESCAPE || k.ch == Some(key) {
                self.network = None;
            } else if key == 'd' {
                let outputs = display_outputs(lines);
                let at = self.display_at.min(outputs.len().saturating_sub(1));
                match (k.usage, k.ch) {
                    (UP, _) => self.display_at = at.saturating_sub(1),
                    (DOWN, _) => self.display_at = (at + 1).min(outputs.len().saturating_sub(1)),
                    (_, Some(c @ ('-' | '='))) => {
                        if let Some(&(n, scale)) = outputs.get(at) {
                            let to = if c == '-' {
                                scale.saturating_sub(50).max(1000)
                            } else {
                                (scale + 50).min(3000)
                            };
                            if to != scale {
                                let s = vros_command::print_scale(to);
                                self.run_command(format!("vros display {n} scale {s}"));
                            }
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        if let Some(list) = &self.services {
            match (k.usage, k.ch) {
                (UP, _) => self.service_at = self.service_at.saturating_sub(1),
                (DOWN, _) => {
                    self.service_at = (self.service_at + 1).min(list.len().saturating_sub(1))
                }
                (ENTER, _) => {
                    if let Some((name, state, _)) = list.get(self.service_at).cloned() {
                        let verb = if state == "off" { "on" } else { "off" };
                        self.run_command(format!("vros svc {verb} {name}"));
                    }
                }
                (ESCAPE, _) | (_, Some('s')) => self.services = None,
                _ => {}
            }
            return;
        }
        let pids: Vec<u64> = self.rows.iter().filter_map(|r| r.pid).collect();
        let at = self
            .selected
            .and_then(|s| pids.iter().position(|&p| p == s))
            .unwrap_or(0);
        match (k.usage, k.ch) {
            (UP, _) => self.selected = pids.get(at.saturating_sub(1)).copied(),
            (DOWN, _) => {
                self.selected = pids
                    .get((at + 1).min(pids.len().saturating_sub(1)))
                    .copied()
            }
            (_, Some(c @ ('k' | 'p' | 'r'))) => {
                if let Some(pid) = self.selected {
                    let verb = match c {
                        'k' => "stop",
                        'p' => "pause",
                        _ => "resume",
                    };
                    self.run_command(format!("vros proc {verb} pid:{pid}"));
                }
            }
            (_, Some('s')) => {
                self.service_at = 0;
                self.services = Some(self.service_list());
            }
            (_, Some(c @ ('n' | 'a' | 'd'))) => {
                self.display_at = 0;
                self.network = Some((c, self.panel_lines(c)))
            }
            _ => {}
        }
    }

    fn redraw(&mut self) -> Result<(), &'static str> {
        let Some((id, w, h, scale)) = self.surface else {
            return Ok(());
        };
        let why = match self.selected {
            Some(pid) if self.services.is_none() && self.network.is_none() => {
                vros_inspect::why(self.view, pid).unwrap_or_default()
            }
            _ => String::new(),
        };
        let (t, font, raster) = (&self.tokens, &self.font, &mut self.raster);
        let (rows, selected, services, service_at, said, billing, network, display_at) = (
            &self.rows,
            self.selected,
            &self.services,
            self.service_at,
            &self.said,
            &self.billing,
            &self.network,
            self.display_at,
        );
        self.p
            .draw(id, &[Rect::new(0, 0, w as i32, h as i32)], &mut |c| {
                draw(
                    c,
                    t,
                    scale,
                    font,
                    raster,
                    rows,
                    selected,
                    services.as_deref(),
                    service_at,
                    network
                        .as_ref()
                        .map(|(k, l)| (*k, l.as_slice(), display_at)),
                    &why,
                    said,
                    billing,
                )
            })
            .map_err(|_| "the display is gone")?;
        self.p.request_frame();
        Ok(())
    }
}

/// The outputs in `vros display` lines: (index, scale in thousandths),
/// from lines like `output 1: 2560x1440 at 60 Hz, scale 1.5, task 2`.
fn display_outputs(lines: &[String]) -> Vec<(u32, u32)> {
    lines
        .iter()
        .filter_map(|l| {
            let (n, rest) = l.strip_prefix("output ")?.split_once(':')?;
            let scale = rest.split(", ").find_map(|p| p.strip_prefix("scale "))?;
            Some((n.parse().ok()?, vros_command::parse_scale(scale)?))
        })
        .collect()
}

fn percent(permille: u64) -> String {
    format!("{}.{}%", permille / 10, permille % 10)
}

fn mem(bytes: u64) -> String {
    let kib = bytes / 1024;
    if kib < 1024 {
        format!("{kib}K")
    } else {
        format!("{}.{}M", kib / 1024, kib % 1024 * 10 / 1024)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    font: &Font<'_>,
    raster: &mut Rasterizer,
    rows: &[Row],
    selected: Option<u64>,
    services: Option<&[(String, String, String)]>,
    service_at: usize,
    network: Option<(char, &[String], usize)>,
    why: &str,
    said: &str,
    billing: &str,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    c.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.base));
    let style = Style {
        size: t.scale.small.size * scale,
        weight: t.scale.small.weight,
        tabular: true,
    };
    let line = s.px(t.scale.small.line_height + t.space[1]);
    let m = font.metrics(style.size);
    let pad = s.px(t.space[4]);
    let mut text = |c: &mut Canvas<'_>, x: i32, top: i32, s: &str, paint: Paint| {
        let shaped = shape(font, s, style);
        let b = top + libm::roundf((line as f32 + m.ascent - m.descent) / 2.0) as i32;
        c.text(raster, 0, font, style, &shaped, x as f32, b, paint);
    };
    let primary = Paint::from(&t.text.primary);
    let secondary = Paint::from(&t.text.secondary);
    let muted = Paint::from(&t.text.muted);
    // Columns: NAME, then right of it PID, CAUSE, CPU, MEM, WAKE.
    let col = |i: i32| pad + s.px(220.0) + i * s.px(90.0);
    let bottom_lines = 8;
    let table_bottom = h - pad - bottom_lines * line;
    c.set_clip(Rect::new(0, 0, w, table_bottom));
    let mut y = pad;
    if let Some((key, lines, display_at)) = network {
        let title = match key {
            'a' => "AUDIO",
            'd' => "DISPLAY",
            _ => "NETWORK",
        };
        text(c, pad, y, title, muted);
        y += line;
        let picked = format!(
            "output {}:",
            display_outputs(lines)
                .get(display_at)
                .map_or(u32::MAX, |o| o.0)
        );
        for l in lines {
            if key == 'd' && l.starts_with(&picked) {
                c.fill_rounded(
                    Rect::new(pad / 2, y, w - pad, line),
                    s.px(t.radius.small),
                    Paint::from(&t.focus.selection),
                );
            }
            let paint = if l.starts_with(' ') {
                secondary
            } else {
                primary
            };
            text(c, pad, y, l, paint);
            y += line;
        }
    } else if let Some(list) = services {
        text(c, pad, y, "SERVICE", muted);
        text(c, col(1), y, "STATE", muted);
        text(c, col(2), y, "NEEDS", muted);
        y += line;
        for (i, (name, state, needs)) in list.iter().enumerate() {
            if i == service_at {
                c.fill_rounded(
                    Rect::new(pad / 2, y, w - pad, line),
                    s.px(t.radius.small),
                    Paint::from(&t.focus.selection),
                );
            }
            text(c, pad, y, name, primary);
            text(c, col(1), y, state, secondary);
            text(c, col(2), y, needs, secondary);
            y += line;
        }
    } else {
        text(c, pad, y, "NAME", muted);
        for (i, head) in ["PID", "CAUSE", "CPU·k", "MEM·k", "WAKE·k"]
            .iter()
            .enumerate()
        {
            text(c, col(i as i32), y, head, muted);
        }
        y += line;
        for r in rows {
            if y > table_bottom {
                break;
            }
            if r.pid.is_some() && r.pid == selected {
                c.fill_rounded(
                    Rect::new(pad / 2, y, w - pad, line),
                    s.px(t.radius.small),
                    Paint::from(&t.focus.selection),
                );
            }
            let indent = s.px(14.0) * r.depth as i32;
            let (name_paint, name) = match r.pid {
                None => (secondary, r.name.to_ascii_uppercase()),
                Some(_) => (primary, r.name.clone()),
            };
            text(c, pad + indent, y, &name, name_paint);
            if let Some(pid) = r.pid {
                text(c, col(0), y, &format!("{pid}"), secondary);
                text(c, col(1), y, r.cause, secondary);
            }
            text(c, col(2), y, &percent(r.cpu_permille), primary);
            text(c, col(3), y, &mem(r.memory), primary);
            text(c, col(4), y, &format!("{}/s", r.wakes_per_s), primary);
            y += line;
        }
    }
    c.set_clip(Rect::new(0, 0, w, h));
    // The bottom: provenance, the last command, the keys.
    c.fill(
        Rect::new(0, table_bottom, w, 1),
        Paint::from(&t.line.hairline),
    );
    let mut y = table_bottom + pad / 2;
    for l in why.lines().take(bottom_lines as usize - 4) {
        text(c, pad, y, l, secondary);
        y += line;
    }
    let y = h - pad - 3 * line;
    text(c, pad, y, billing, secondary);
    let y = y + line;
    text(c, pad, y, said, primary);
    let keys = if let Some((key, _, _)) = network {
        match key {
            'a' => "a or Esc back",
            'd' => "Up/Down select output   - smaller   = larger   d or Esc back",
            _ => "n or Esc back",
        }
    } else if services.is_some() {
        "Up/Down select   Enter turns it off or on   s or Esc back"
    } else {
        "Up/Down select   k stop   p pause   r resume   s services   n network   a audio   d display   ·k kernel-measured"
    };
    text(c, pad, y + line, keys, muted);
}
