//! `monitor`: the full-detail view behind the Lens (DESIGN.md §6.5; M7,
//! docs/plans/M7.md step 8; to the full spec in M13 step 5). Every process
//! the shell can see, grouped by task (the `task N` accounts) then by
//! process tree, with the rest under `system` (or one flat list by CPU):
//! NAME, PID, CAUSE, CPU, MEM, DISK, NET and WAKE, refreshed every second.
//! Each column says where its data comes from: `·k` measured by the
//! kernel, `·s` reported by a service (NET from `net`; DISK shows `–`
//! until the file service reports per-program I/O). The header totals CPU,
//! memory (used of the machine's) and wake-ups. The selected process's
//! provenance, log or dependencies are shown at the bottom. It acts
//! through `control`, with the same command lines as the Lens and the
//! `vros` CLI.
//!
//! Capabilities: `display`, `app` (keys, size, close), `boot-archive`
//! (fonts), `inspect` (what it shows), `control` (what it does).
//!
//! Keys: Up/Down select; `k` stop, `p` pause, `r` resume, `m` limit and
//! `c` pin (the command goes in the edit line: change it, Enter runs it),
//! `` ` `` its log, `d` its dependencies; `/` filter by name, `g` group by
//! task or not; `s` services ("what runs on this machine": the manifest's
//! services as a dependency tree, Enter turns one off or on), `n` network,
//! `a` audio, `o` outputs (Up/Down pick one, `-` `=` its scale by 0.05
//! through `vros display <n> scale <s>`); Escape back.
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
use vros_rt::sys::{self, Handle, Mapping};
use vros_rt::{AccountStats, MESSAGE_BYTES_MAX, appproto, clock_ns, env, perm, println, signal};
use vros_ui::icons::Icons;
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
const BACKSPACE: u16 = 0x2A;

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
    /// Its name at `net` (`task2/term`, or a service's name).
    key: String,
    /// Its parent's pid (processes).
    parent: u64,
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
    /// The theme's icons (mapped from the shell's theme package).
    icons: Option<Icons<Mapping>>,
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
    /// One flat list by CPU instead of by task.
    flat: bool,
    /// Rows whose name contains it (typed after `/`, while `filtering`).
    filter: String,
    filtering: bool,
    /// A command line being edited (`m` limit, `c` pin): Enter runs it.
    editing: Option<String>,
    /// What the bottom shows for the selected process.
    bottom: Bottom,
    /// Network bytes per second (in plus out) by client, from `net`, and
    /// the counts at the last refresh.
    net: BTreeMap<String, u64>,
    last_net: BTreeMap<String, u64>,
    /// Machine memory: used and total bytes; `None` where this account
    /// may not read the system's figures (only the root account may).
    memory: Option<(u64, u64)>,
}

/// The bottom of the window.
#[derive(Clone, PartialEq)]
enum Bottom {
    /// How the selected process came to run.
    Why,
    /// Its log (`` ` ``).
    Log(Vec<String>),
    /// What it needs and what needs it (`d`).
    Deps(Vec<String>),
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
        icons: None,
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
        flat: false,
        filter: String::new(),
        filtering: false,
        editing: None,
        bottom: Bottom::Why,
        net: BTreeMap::new(),
        last_net: BTreeMap::new(),
        memory: None,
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
                    if let Some(t) = platform_vros::theme(handles[0], len) {
                        println!(
                            "monitor: theme {} {}, icons {}",
                            t.tokens.name,
                            t.tokens.version,
                            if t.icons.has("setting") {
                                "yes"
                            } else {
                                "none"
                            }
                        );
                        self.tokens = t.tokens;
                        if let Some(old) = self.icons.replace(t.icons) {
                            let _ = old.into_package().unmap();
                        }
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
            // `task 2` is `task2/` at net.
            let prefix = if task.is_some() {
                format!("{}/", name.replace(' ', ""))
            } else {
                String::new()
            };
            rows.push(Row {
                key: String::new(),
                parent: 0,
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
                    key: format!("{prefix}{}", r.name_str()),
                    parent: r.parent,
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
        self.memory = sys::system_stats(self.view).ok().map(|st| {
            (
                st.memory_total.saturating_sub(st.memory_free),
                st.memory_total,
            )
        });
        // Bytes each client moved since the last refresh, per second.
        let text = self.command("vros net");
        let mut counts = BTreeMap::new();
        for l in text.lines() {
            let w: Vec<&str> = l.split_whitespace().collect();
            if let ["client", name, "in", rx, "out", tx] = w[..] {
                let n = rx.parse::<u64>().unwrap_or(0) + tx.parse::<u64>().unwrap_or(0);
                counts.insert(String::from(name), n);
            }
        }
        self.net = counts
            .iter()
            .map(|(k, &n)| {
                let before = self.last_net.get(k).copied().unwrap_or(n);
                (
                    k.clone(),
                    n.saturating_sub(before) * 1_000_000_000 / interval,
                )
            })
            .collect();
        self.last_net = counts;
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
    /// `o` outputs (`vros display`).
    fn panel_lines(&mut self, key: char) -> Vec<String> {
        let line = match key {
            'a' => "vros audio",
            'o' => "vros display",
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

    /// The rows shown: filtered by name, grouped by task or one flat list
    /// by CPU.
    fn visible(&self) -> Vec<Row> {
        let f = self.filter.to_ascii_lowercase();
        let keep = |r: &Row| f.is_empty() || r.name.to_ascii_lowercase().contains(&f);
        if self.flat {
            let mut v: Vec<Row> = self
                .rows
                .iter()
                .filter(|r| r.pid.is_some() && keep(r))
                .cloned()
                .map(|mut r| {
                    r.depth = 0;
                    r
                })
                .collect();
            v.sort_by(|a, b| b.cpu_permille.cmp(&a.cpu_permille).then(a.pid.cmp(&b.pid)));
            return v;
        }
        let mut out: Vec<Row> = Vec::new();
        let mut head: Option<Row> = None;
        for r in &self.rows {
            if r.pid.is_none() {
                head = Some(r.clone());
            } else if keep(r) {
                if let Some(h) = head.take() {
                    out.push(h);
                }
                out.push(r.clone());
            }
        }
        out
    }

    /// What process `pid` needs and what needs it: for a service, the
    /// manifest's dependencies both ways; for any process, who started it.
    fn deps(&mut self, pid: u64) -> Vec<String> {
        let mut out = Vec::new();
        let Some(row) = self.rows.iter().find(|r| r.pid == Some(pid)).cloned() else {
            return out;
        };
        let services = self.service_list();
        if let Some((_, state, needs)) = services.iter().find(|(n, ..)| *n == row.name) {
            let needed_by: Vec<&str> = services
                .iter()
                .filter(|(_, _, d)| d.split(", ").any(|x| x == row.name))
                .map(|(n, ..)| n.as_str())
                .collect();
            out.push(format!("service {} ({state})", row.name));
            out.push(format!(
                "needs: {}",
                if needs == "-" || needs.is_empty() {
                    "nothing"
                } else {
                    needs
                }
            ));
            out.push(format!(
                "needed by: {}",
                if needed_by.is_empty() {
                    String::from("nothing")
                } else {
                    needed_by.join(", ")
                }
            ));
        }
        // Who started it, up to init.
        let mut chain = Vec::new();
        let mut at = row.parent;
        while let Some(p) = self.rows.iter().find(|r| r.pid == Some(at)) {
            chain.push(format!("{} {}", p.name, at));
            at = p.parent;
            if chain.len() > 16 {
                break;
            }
        }
        out.push(format!(
            "started by: {}",
            if chain.is_empty() {
                String::from("the kernel")
            } else {
                chain.join(" < ")
            }
        ));
        out
    }

    fn key(&mut self, r: &Record) {
        let k = key_of(r);
        if !k.pressed {
            return;
        }
        if let Some(line) = &mut self.editing {
            match (k.usage, k.ch) {
                (ESCAPE, _) => self.editing = None,
                (BACKSPACE, _) => {
                    line.pop();
                }
                (ENTER, _) => {
                    let line = core::mem::take(line);
                    self.editing = None;
                    self.run_command(line);
                }
                (_, Some(c)) if !c.is_control() => line.push(c),
                _ => {}
            }
            return;
        }
        if self.filtering {
            match (k.usage, k.ch) {
                (ESCAPE, _) => {
                    self.filter.clear();
                    self.filtering = false;
                }
                (ENTER, _) => self.filtering = false,
                (BACKSPACE, _) => {
                    self.filter.pop();
                }
                (_, Some(c)) if !c.is_control() => self.filter.push(c),
                _ => {}
            }
            return;
        }
        if let Some((key, lines)) = &self.network {
            let key = *key;
            if k.usage == ESCAPE || k.ch == Some(key) {
                self.network = None;
            } else if key == 'o' {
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
            let order = service_tree(list);
            match (k.usage, k.ch) {
                (UP, _) => self.service_at = self.service_at.saturating_sub(1),
                (DOWN, _) => {
                    self.service_at = (self.service_at + 1).min(order.len().saturating_sub(1))
                }
                (ENTER, _) => {
                    if let Some(&(i, _)) = order.get(self.service_at) {
                        let (name, state, _) = list[i].clone();
                        let verb = if state == "off" { "on" } else { "off" };
                        self.run_command(format!("vros svc {verb} {name}"));
                    }
                }
                (ESCAPE, _) | (_, Some('s')) => self.services = None,
                _ => {}
            }
            return;
        }
        let pids: Vec<u64> = self.visible().iter().filter_map(|r| r.pid).collect();
        let at = self
            .selected
            .and_then(|s| pids.iter().position(|&p| p == s))
            .unwrap_or(0);
        let before = self.selected;
        match (k.usage, k.ch) {
            (UP, _) => self.selected = pids.get(at.saturating_sub(1)).copied(),
            (DOWN, _) => {
                self.selected = pids
                    .get((at + 1).min(pids.len().saturating_sub(1)))
                    .copied()
            }
            (ESCAPE, _) => self.bottom = Bottom::Why,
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
            (_, Some('m')) => {
                if let Some(pid) = self.selected {
                    self.editing = Some(format!("vros proc limit pid:{pid} --cpu 50%"));
                }
            }
            (_, Some('c')) => {
                if let Some(pid) = self.selected {
                    self.editing = Some(format!("vros proc pin pid:{pid} --cpus 0"));
                }
            }
            (_, Some('`')) => {
                if let Some(pid) = self.selected {
                    let text = self.command(&format!("vros proc log pid:{pid}"));
                    self.bottom = Bottom::Log(text.lines().map(String::from).collect());
                }
            }
            (_, Some('d')) => {
                if let Some(pid) = self.selected {
                    self.bottom = Bottom::Deps(self.deps(pid));
                }
            }
            (_, Some('/')) => self.filtering = true,
            (_, Some('g')) => self.flat = !self.flat,
            (_, Some('s')) => {
                self.service_at = 0;
                self.services = Some(self.service_list());
            }
            (_, Some(c @ ('n' | 'a' | 'o'))) => {
                self.display_at = 0;
                self.network = Some((c, self.panel_lines(c)))
            }
            _ => {}
        }
        // A log or dependencies follow the selection.
        if self.selected != before {
            match &self.bottom {
                Bottom::Log(_) => {
                    if let Some(pid) = self.selected {
                        let text = self.command(&format!("vros proc log pid:{pid}"));
                        self.bottom = Bottom::Log(text.lines().map(String::from).collect());
                    }
                }
                Bottom::Deps(_) => {
                    if let Some(pid) = self.selected {
                        self.bottom = Bottom::Deps(self.deps(pid));
                    }
                }
                Bottom::Why => {}
            }
        }
    }

    fn redraw(&mut self) -> Result<(), &'static str> {
        let Some((id, w, h, scale)) = self.surface else {
            return Ok(());
        };
        let bottom: Vec<String> = match (&self.bottom, self.selected) {
            (Bottom::Log(l), _) => l.clone(),
            (Bottom::Deps(l), _) => l.clone(),
            (Bottom::Why, Some(pid)) if self.services.is_none() && self.network.is_none() => {
                vros_inspect::why(self.view, pid)
                    .unwrap_or_default()
                    .lines()
                    .map(String::from)
                    .collect()
            }
            _ => Vec::new(),
        };
        let rows = self.visible();
        let totals = self
            .rows
            .iter()
            .filter(|r| r.pid.is_none())
            .fold((0, 0), |(c, wk), r| {
                (c + r.cpu_permille, wk + r.wakes_per_s)
            });
        let view = View {
            rows: &rows,
            selected: self.selected,
            services: self.services.as_deref(),
            service_at: self.service_at,
            network: self
                .network
                .as_ref()
                .map(|(k, l)| (*k, l.as_slice(), self.display_at)),
            bottom: &bottom,
            said: &self.said,
            billing: &self.billing,
            flat: self.flat,
            filter: &self.filter,
            filtering: self.filtering,
            editing: self.editing.as_deref(),
            net: &self.net,
            cpu_permille: totals.0,
            wakes: totals.1,
            memory: self.memory,
            log: matches!(self.bottom, Bottom::Log(_)),
        };
        let (t, font, raster) = (&self.tokens, &self.font, &mut self.raster);
        let icons = &mut self.icons;
        self.p
            .draw(id, &[Rect::new(0, 0, w as i32, h as i32)], &mut |c| {
                draw(c, t, scale, font, raster, icons.as_mut(), &view)
            })
            .map_err(|_| "the display is gone")?;
        self.p.request_frame();
        Ok(())
    }
}

/// The services as a dependency tree: (index in `list`, depth), each
/// service under the first service it needs; roots need none (or only
/// services not in the list).
fn service_tree(list: &[(String, String, String)]) -> Vec<(usize, usize)> {
    // The first listed service each one needs, if any.
    let parent: Vec<Option<usize>> = list
        .iter()
        .map(|(_, _, needs)| {
            needs
                .split(", ")
                .find_map(|d| list.iter().position(|(n, ..)| n == d))
        })
        .collect();
    let mut out = Vec::new();
    let mut placed = alloc::vec![false; list.len()];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let roots: Vec<usize> = (0..list.len())
        .filter(|&i| parent[i].is_none())
        .chain(0..list.len())
        .collect();
    for root in roots {
        if placed[root] {
            continue;
        }
        stack.push((root, 0));
        while let Some((i, depth)) = stack.pop() {
            if placed[i] {
                continue;
            }
            placed[i] = true;
            out.push((i, depth));
            for j in (0..list.len()).rev() {
                if parent[j] == Some(i) && !placed[j] {
                    stack.push((j, depth + 1));
                }
            }
        }
    }
    out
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

/// What one frame of the monitor shows.
struct View<'a> {
    rows: &'a [Row],
    selected: Option<u64>,
    services: Option<&'a [(String, String, String)]>,
    service_at: usize,
    network: Option<(char, &'a [String], usize)>,
    bottom: &'a [String],
    said: &'a str,
    billing: &'a str,
    flat: bool,
    filter: &'a str,
    filtering: bool,
    editing: Option<&'a str>,
    net: &'a BTreeMap<String, u64>,
    cpu_permille: u64,
    wakes: u64,
    memory: Option<(u64, u64)>,
    log: bool,
}

/// Bytes per second as people read it (`40k/s`), `0` when idle.
fn rate(bytes: u64) -> String {
    if bytes == 0 {
        String::from("0")
    } else if bytes < 1024 {
        format!("{bytes}/s")
    } else if bytes < 1024 * 1024 {
        format!("{}k/s", bytes / 1024)
    } else {
        format!("{}.{}M/s", bytes >> 20, ((bytes & 0xF_FFFF) * 10) >> 20)
    }
}

/// The theme icons for a row of the process table, the first the theme
/// has drawn: an app's own glyph, else its kind.
fn icons_of(r: &Row) -> [&str; 2] {
    match r.pid {
        None if r.name == "system" => ["service"; 2],
        None => ["task"; 2],
        Some(_) if r.name.contains("virtio") || r.name.starts_with("usb") => ["driver"; 2],
        Some(_) => [r.name.as_str(), "process"],
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    font: &Font<'_>,
    raster: &mut Rasterizer,
    mut icons: Option<&mut Icons<Mapping>>,
    v: &View<'_>,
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
    // An icon before text at (x, y): the x the text starts at.
    let side = line * 3 / 4;
    let gap = s.px(t.space[1]);
    let mut icon = |c: &mut Canvas<'_>, names: &[&str], x: i32, y: i32| -> i32 {
        let Some(i) = icons.as_mut() else {
            return x;
        };
        let at = y + (line - side) / 2;
        if names
            .iter()
            .any(|n| i.draw(c, n, x, at, side as u32, secondary))
        {
            x + side + gap
        } else {
            x
        }
    };
    let select = |c: &mut Canvas<'_>, y: i32| {
        c.fill_rounded(
            Rect::new(pad / 2, y, w - pad, line),
            s.px(t.radius.small),
            Paint::from(&t.focus.selection),
        )
    };
    // The header: grouping, filter, totals.
    let mut y = pad / 2;
    let group = if v.flat { "group: none" } else { "group: task" };
    text(c, pad, y, group, secondary);
    let filter = if v.filtering {
        format!("filter: {}|", v.filter)
    } else if v.filter.is_empty() {
        String::from("filter: ____")
    } else {
        format!("filter: {}", v.filter)
    };
    text(c, pad + s.px(110.0), y, &filter, secondary);
    let memory = v.memory.map_or_else(
        || String::from("–"),
        |(used, total)| format!("{} / {}", mem(used), mem(total)),
    );
    let totals = format!(
        "cpu {}   mem {}   wake {}/s",
        percent(v.cpu_permille),
        memory,
        v.wakes
    );
    let tw = shape(font, &totals, style).width as i32;
    text(c, w - pad - tw, y, &totals, primary);
    y += line;
    c.fill(Rect::new(0, y, w, 1), Paint::from(&t.line.hairline));
    y += pad / 4;
    // Columns: NAME, then right of it PID, CAUSE, CPU, MEM, DISK, NET, WAKE.
    let col = |i: i32| pad + s.px(200.0) + i * s.px(78.0);
    let bottom_lines = 8;
    let table_bottom = h - pad - bottom_lines * line;
    c.set_clip(Rect::new(0, 0, w, table_bottom));
    if let Some((key, lines, display_at)) = v.network {
        let title = match key {
            'a' => "AUDIO",
            'o' => "DISPLAY",
            _ => "NETWORK",
        };
        let icon_name = match key {
            'a' => "audio",
            'o' => "display",
            _ => "network",
        };
        let x = icon(c, &[icon_name], pad, y);
        text(c, x, y, title, muted);
        y += line;
        let picked = format!(
            "output {}:",
            display_outputs(lines)
                .get(display_at)
                .map_or(u32::MAX, |o| o.0)
        );
        for l in lines {
            if key == 'o' && l.starts_with(&picked) {
                select(c, y);
            }
            let paint = if l.starts_with(' ') {
                secondary
            } else {
                primary
            };
            text(c, pad, y, l, paint);
            y += line;
        }
    } else if let Some(list) = v.services {
        text(c, pad, y, "WHAT RUNS ON THIS MACHINE", muted);
        text(c, col(2), y, "STATE", muted);
        text(c, col(3), y, "NEEDS", muted);
        y += line;
        for (at, (i, depth)) in service_tree(list).into_iter().enumerate() {
            let (name, state, needs) = &list[i];
            if at == v.service_at {
                select(c, y);
            }
            let branch = if depth == 0 { "" } else { "› " };
            let indent = s.px(16.0) * depth.saturating_sub(1) as i32;
            let x = icon(
                c,
                &[if state == "off" { "stop" } else { "ok" }],
                pad + indent,
                y,
            );
            text(c, x, y, &format!("{branch}{name}"), primary);
            let paint = if state == "off" { muted } else { secondary };
            text(c, col(2), y, state, paint);
            text(c, col(3), y, needs, secondary);
            y += line;
        }
    } else {
        text(c, pad, y, "NAME", muted);
        for (i, head) in [
            "PID", "CAUSE", "CPU·k", "MEM·k", "DISK·s", "NET·s", "WAKE·k",
        ]
        .iter()
        .enumerate()
        {
            text(c, col(i as i32), y, head, muted);
        }
        y += line;
        for r in v.rows {
            if y > table_bottom {
                break;
            }
            if r.pid.is_some() && r.pid == v.selected {
                select(c, y);
            }
            let indent = s.px(14.0) * r.depth as i32;
            let (name_paint, name) = match r.pid {
                None => (secondary, r.name.to_ascii_uppercase()),
                Some(_) => (primary, r.name.clone()),
            };
            let x = icon(c, &icons_of(r), pad + indent, y);
            text(c, x, y, &name, name_paint);
            if let Some(pid) = r.pid {
                text(c, col(0), y, &format!("{pid}"), secondary);
                text(c, col(1), y, r.cause, secondary);
                // The file service does not report per program (yet).
                text(c, col(4), y, "–", muted);
                match v.net.get(&r.key) {
                    Some(&b) => text(c, col(5), y, &rate(b), primary),
                    None => text(c, col(5), y, "–", muted),
                }
            }
            text(c, col(2), y, &percent(r.cpu_permille), primary);
            text(c, col(3), y, &mem(r.memory), primary);
            text(c, col(6), y, &format!("{}/s", r.wakes_per_s), primary);
            y += line;
        }
    }
    c.set_clip(Rect::new(0, 0, w, h));
    // The bottom: provenance (or log, or dependencies), the last command,
    // the keys.
    c.fill(
        Rect::new(0, table_bottom, w, 1),
        Paint::from(&t.line.hairline),
    );
    let mut y = table_bottom + pad / 2;
    let shown = bottom_lines as usize - 4;
    let from = if v.log {
        v.bottom.len().saturating_sub(shown)
    } else {
        0
    };
    for l in v.bottom.iter().skip(from).take(shown) {
        text(c, pad, y, l, secondary);
        y += line;
    }
    let y = h - pad - 3 * line;
    text(c, pad, y, v.billing, secondary);
    let y = y + line;
    match v.editing {
        Some(l) => text(
            c,
            pad,
            y,
            &format!("{l}|   Enter runs it   Esc cancels"),
            primary,
        ),
        None => text(c, pad, y, v.said, primary),
    }
    let keys = if let Some((key, _, _)) = v.network {
        match key {
            'a' => "a or Esc back",
            'o' => "Up/Down select output   - smaller   = larger   o or Esc back",
            _ => "n or Esc back",
        }
    } else if v.services.is_some() {
        "Up/Down select   Enter turns it off or on   s or Esc back"
    } else {
        "k stop  p pause  m limit  c pin  ` log  d deps   / filter  g group   s services  n network  a audio  o outputs   ·k kernel-measured  ·s service-reported"
    };
    text(c, pad, y + line, keys, muted);
}
