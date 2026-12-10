//! `term`: the terminal (DESIGN.md §6.5; M6, docs/plans/M6.md step 5). The
//! shell starts it in a task with these capabilities:
//!
//! - `display`: its own connection to the display service;
//! - `app`: the channel to the shell (`vros_abi::appproto`: keys, size,
//!   close; it sends its title);
//! - `boot-archive`: read-only, for IBM Plex Mono and `bin/vros`;
//! - `inspect`: a view of the system's accounts, for `ps` and `why`;
//! - `control` (M7): the shell's command executor; a `vros ...` line runs
//!   `bin/vros` with a control connection of its own and shows what it
//!   prints;
//! - a spawn account (M7), where it starts `vros`.
//!
//! It shows a prompt and runs `help`, `echo`, `clear`, `ps`, `why <pid>`
//! and `vros ...`.
//! Each command line and its output are also written to stdout, prefixed
//! `term: `, so test harnesses can read them from the log.
//!
//! Key-to-glyph latency: from a key's time stamp (when its driver took it
//! from the device) to the moment the frame showing its glyph is presented
//! (the display signals the commit as shown). Printed after each command
//! line as `term: key-to-glyph ...`, with every sample.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use platform_vros::{VrosPlatform, key_of};
use vros_archive::{Archive, Node};
use vros_rt::appproto;
use vros_rt::inputproto::Record;
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{clock_ns, controlproto, env, fsproto, perm, println, signal, state};
use vros_term::{Edit, Grid, Term, draw};
use vros_ui::platform::{Event, Platform, SurfaceId, modifier};
use vros_ui::text::{Font, Rasterizer};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Rect};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_APP: u64 = 1;
/// How long a `vros` line may take.
const VROS_NS: u64 = 10_000_000_000;

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("term: {why}");
            1
        }
    }
}

fn archive(mo: Handle) -> Result<Archive<'static>, &'static str> {
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    Archive::parse(bytes).ok_or("the boot archive is malformed")
}

fn mono_font(archive: &Archive<'static>) -> Result<Font<'static>, &'static str> {
    match archive.lookup(b"fonts/IBMPlexMono-Regular.ttf") {
        Some(Node::File(f)) => Font::new(f.data).ok_or("the mono font is not a font"),
        _ => Err("IBM Plex Mono is missing from the boot archive"),
    }
}

/// What the terminal shows and where.
struct Window {
    surface: SurfaceId,
    width: u32,
    height: u32,
    scale: f32,
    grid: Grid,
    /// Rows and cursor as last drawn.
    shown: (Vec<String>, (usize, usize)),
}

struct App<'a> {
    p: VrosPlatform,
    app: Handle,
    inspect: Option<Handle>,
    /// The shell's command executor (for `vros` lines).
    control: Option<Handle>,
    archive_mo: Handle,
    archive: Archive<'static>,
    tokens: Tokens,
    font: Font<'a>,
    raster: Rasterizer,
    term: Term,
    task: usize,
    window: Option<Window>,
    /// Keys whose glyphs are drawn but not yet shown: their time stamps.
    waiting: Vec<u64>,
    /// Key-to-glyph times (us) since the last report.
    latencies: Vec<u64>,
}

fn run() -> Result<(), &'static str> {
    let display = env::capability("display").ok_or("no display connection")?;
    let app = env::capability("app").ok_or("no channel to the shell")?;
    let archive_mo = env::capability("boot-archive").ok_or("no boot archive")?;
    let archive = archive(archive_mo)?;
    let font = mono_font(&archive)?;
    let task = env::args()
        .skip_while(|a| *a != b"--task")
        .nth(1)
        .and_then(|a| core::str::from_utf8(a).ok()?.parse().ok())
        .unwrap_or(0);
    let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
    p.watch(app, signal::READABLE | signal::PEER_CLOSED, KEY_APP)
        .map_err(|_| "cannot wait for the shell")?;
    let mut title = Vec::from(appproto::TITLE.to_le_bytes());
    title.extend_from_slice(b"term");
    sys::channel_send(app, &title, &[]).map_err(|_| "the shell is gone")?;
    let mut a = App {
        p,
        app,
        inspect: env::capability("inspect"),
        control: env::capability("control"),
        archive_mo,
        archive,
        tokens: Tokens::base(),
        font,
        raster: Rasterizer::new(),
        term: Term::new(),
        task,
        window: None,
        waiting: Vec::new(),
        latencies: Vec::new(),
    };
    println!("term: started (pid {})", own_pid());
    loop {
        match a.p.next_event(None) {
            Some(Event::Wake(KEY_APP)) => {
                if !a.shell_messages()? {
                    return Ok(());
                }
            }
            Some(Event::Frame { .. }) => {
                // Every commit made so far is on screen.
                let now = clock_ns();
                for t in a.waiting.drain(..) {
                    a.latencies.push(now.saturating_sub(t) / 1000);
                }
            }
            Some(Event::Close) => return Ok(()),
            _ => {}
        }
    }
}

/// HID usages of C and V.
const USAGE_C: u16 = 0x06;
const USAGE_V: u16 = 0x19;

fn own_pid() -> u64 {
    sys::process_record(vros_rt::startup::PROCESS).map_or(0, |r| r.pid)
}

impl App<'_> {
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
                        self.key(&Record::decode(r))?;
                    }
                }
                appproto::SIZE if body.len() >= 12 => {
                    let w = |i: usize| {
                        u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]])
                    };
                    self.resize(w(0), w(4), w(8) as f32 / 1000.0)?;
                }
                appproto::TASK if body.len() >= 4 => {
                    self.task = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
                    self.redraw(true)?;
                }
                appproto::THEME if body.len() >= 4 && got.handles == 1 => {
                    let len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                    if let Some(t) = platform_vros::theme_tokens(handles[0], len) {
                        println!("term: theme {} {}", t.name, t.version);
                        self.tokens = t;
                        self.redraw(true)?;
                    }
                }
                appproto::CLOSE => return Ok(false),
                appproto::CLIPBOARD if body.len() >= 4 => {
                    let len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
                    // A line is enough: the first 4 KiB at most.
                    let mut bytes = alloc::vec![0u8; len.min(4096)];
                    let read = len == 0
                        || (got.handles == 1 && sys::mo_read(handles[0], 0, &mut bytes).is_ok());
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                    if read {
                        // Cut where the bytes stop being whole characters.
                        let text = match core::str::from_utf8(&bytes) {
                            Ok(t) => t,
                            Err(e) => core::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or(""),
                        };
                        self.term.paste(text);
                        println!("term: pasted {} byte(s)", len);
                        self.redraw(false)?;
                    }
                }
                appproto::REFUSED => {
                    println!("term: no clipboard: {}", String::from_utf8_lossy(body));
                }
                _ => {
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                }
            }
        }
    }

    fn resize(&mut self, width: u32, height: u32, scale: f32) -> Result<(), &'static str> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if let Some(w) = self.window.take() {
            let _ = self.p.destroy_surface(w.surface);
        }
        let surface = self.p.create_surface(width, height, true).map_err(|e| {
            println!("term: the display refused a {width}x{height} surface: {e:?}");
            "cannot make a surface"
        })?;
        let grid = Grid::new(&self.tokens, &self.font, scale, width, height);
        self.window = Some(Window {
            surface,
            width,
            height,
            scale,
            grid,
            shown: (Vec::new(), (usize::MAX, usize::MAX)),
        });
        self.redraw(true)
    }

    /// Makes the line being typed the clipboard.
    fn copy(&mut self) {
        let text = self.term.input();
        let mut m = Vec::from(appproto::COPY.to_le_bytes());
        m.extend_from_slice(&(text.len() as u32).to_le_bytes());
        if text.is_empty() {
            return;
        }
        let Ok(mo) = sys::mo_create(text.len() as u64) else {
            return;
        };
        // A line fits one write (64 KiB at most).
        if sys::mo_write(mo, 0, text.as_bytes()).is_err()
            || sys::channel_send(self.app, &m, &[mo]).is_err()
        {
            let _ = sys::handle_close(mo);
        }
    }

    fn key(&mut self, r: &Record) -> Result<(), &'static str> {
        let k = key_of(r);
        if !k.pressed {
            return Ok(());
        }
        // Ctrl+Shift+V asks the shell for the clipboard (the answer comes
        // as a message); Ctrl+Shift+C copies the line being typed.
        const BOTH: u8 = modifier::CTRL | modifier::SHIFT;
        if k.modifiers & BOTH == BOTH && !k.repeat {
            match k.usage {
                USAGE_V => {
                    let _ = sys::channel_send(self.app, &appproto::PASTE.to_le_bytes(), &[]);
                    return Ok(());
                }
                USAGE_C => {
                    self.copy();
                    return Ok(());
                }
                _ => {}
            }
        }
        match self.term.key(k.usage, k.ch) {
            Edit::None => return Ok(()),
            Edit::Line => {
                if k.ch.is_some() {
                    self.waiting.push(k.time_ns);
                }
            }
            Edit::Entered(line) => {
                println!("term: $ {line}");
                self.run(line.trim());
                self.report();
            }
        }
        self.redraw(false)
    }

    /// Redraws the rows that changed (all with `all`) and commits them.
    fn redraw(&mut self, all: bool) -> Result<(), &'static str> {
        let Some(w) = self.window.as_mut() else {
            return Ok(());
        };
        let now = self.term.rows(w.grid.cols, w.grid.rows);
        let changed: Vec<usize> = (0..w.grid.rows)
            .filter(|&r| {
                all || now.0.get(r) != w.shown.0.get(r)
                    || (r == now.1.1) != (r == w.shown.1.1)
                    || (r == now.1.1 && now.1 != w.shown.1)
            })
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let (first, last) = (changed[0], changed[changed.len() - 1]);
        let damage = if all {
            Rect::new(0, 0, w.width as i32, w.height as i32)
        } else {
            let a = w.grid.row_rect(first, w.width as i32);
            let b = w.grid.row_rect(last, w.width as i32);
            Rect::new(0, a.y, w.width as i32, b.bottom() - a.y)
        };
        let (t, font, raster, term, task, grid) = (
            &self.tokens,
            &self.font,
            &mut self.raster,
            &self.term,
            self.task,
            w.grid,
        );
        let rows = if all { None } else { Some(first..last + 1) };
        let _ = w.scale;
        self.p
            .draw(w.surface, &[damage], &mut |c: &mut Canvas<'_>| {
                draw(c, t, &grid, font, raster, term, task, rows.clone());
            })
            .map_err(|_| "the display is gone")?;
        w.shown = now;
        self.p.request_frame();
        Ok(())
    }

    /// Writes `text` to the window and the log.
    fn out(&mut self, text: &str) {
        for line in text.split('\n') {
            println!("term: {line}");
        }
        self.term.write(text);
    }

    fn report(&mut self) {
        if self.latencies.is_empty() {
            return;
        }
        let mut l = core::mem::take(&mut self.latencies);
        l.sort_unstable();
        let samples: Vec<String> = l.iter().map(|us| format!("{us}")).collect();
        println!(
            "term: key-to-glyph over {} keys: median {} us, worst {} us, samples {}",
            l.len(),
            l[l.len() / 2],
            l[l.len() - 1],
            samples.join(",")
        );
    }

    fn run(&mut self, line: &str) {
        // `a; b` runs a, then b.
        if line.contains(';') {
            for part in line.split(';') {
                self.run(part.trim());
            }
            return;
        }
        let mut words = line.split_whitespace();
        match words.next() {
            None => {}
            Some("help") => self.out(
                "help        this list\n\
                 echo TEXT   print TEXT\n\
                 clear       clear the window\n\
                 ps          processes: pid, name, cause, CPU time, memory\n\
                 why PID     how a process came to run (its provenance)\n\
                 vros ...    a shell command (vros help lists them)\n\
                 NAME ...    an installed command (such as ls, cat, grep)\n\
                 a; b        run a, then b",
            ),
            Some("echo") => {
                let rest: Vec<&str> = words.collect();
                self.out(&rest.join(" "));
            }
            Some("clear") => self.term.clear(),
            Some("vros") => {
                let text = self.vros(line);
                if !text.is_empty() {
                    self.out(&text);
                }
            }
            Some("ps") => {
                let text = self.ps();
                self.out(&text);
            }
            Some("why") => {
                let text = match words.next().and_then(|w| w.parse::<u64>().ok()) {
                    Some(pid) => self.why(pid),
                    None => "usage: why PID".into(),
                };
                self.out(&text);
            }
            // Anything else: an installed package's command (M16), such
            // as `ls` from the `tools` package, run as `vros exec`.
            Some(other) => {
                let text = self.vros(&alloc::format!("vros exec {line}"));
                let text = if text.contains("no installed package has it")
                    || text.contains("no package is installed")
                {
                    alloc::format!("{other}: no such command (try help)")
                } else {
                    quiet_why(&text)
                };
                if !text.is_empty() {
                    self.out(&text);
                }
            }
        }
    }

    fn ps(&self) -> String {
        let Some(view) = self.inspect else {
            return "ps: no inspect capability".into();
        };
        let records = match vros_inspect::processes(view) {
            Ok(r) => r,
            Err(e) => return alloc::format!("ps: {e:?}"),
        };
        let mut out = String::from("  PID NAME             CAUSE       CPU ms    MEM KiB");
        for r in records.iter().filter(|r| r.state == state::RUNNING) {
            out.push_str(&alloc::format!(
                "\n{:>5} {:<16} {:<10} {:>7} {:>10}",
                r.pid,
                r.name_str(),
                cause_name(r.cause),
                r.cpu_ns / 1_000_000,
                r.memory / 1024
            ));
        }
        out
    }

    fn why(&self, pid: u64) -> String {
        let Some(view) = self.inspect else {
            return "why: no inspect capability".into();
        };
        vros_inspect::why(view, pid).unwrap_or_else(|e| alloc::format!("why: {e}"))
    }

    /// Runs `bin/vros` with the words of `line`, with a control connection
    /// of its own, and returns what it printed.
    fn vros(&mut self, line: &str) -> String {
        let Some(control) = self.control else {
            return "vros: term has no control capability".into();
        };
        let Ok(account) = process::spawn_account() else {
            return "vros: term may not start programs".into();
        };
        let Some(Node::File(f)) = self.archive.lookup(b"bin/vros") else {
            return "vros: bin/vros is not in the boot archive".into();
        };
        let (offset, len) = (f.offset as u64, f.data.len() as u64);
        let deadline = clock_ns() + VROS_NS;
        let Ok((ours, theirs)) = sys::channel_create() else {
            return "vros: no channel".into();
        };
        let mut buf = [0u8; 64];
        let connect = controlproto::CONNECT;
        buf[..connect.len()].copy_from_slice(connect);
        let mut handles = [theirs];
        let asked = sys::channel_call(control, &mut buf, connect.len(), &mut handles, 1, deadline);
        if let Err(e) = asked.and_then(|got| fsproto::reply_status(&buf[..got.bytes]).map(|_| ())) {
            let _ = sys::handle_close(ours);
            return alloc::format!("vros: the shell refused a connection ({e:?})");
        }
        let (Ok(image), Ok((output, out_w))) = (
            sys::mo_copy(self.archive_mo, offset, len),
            sys::channel_create(),
        ) else {
            let _ = sys::handle_close(ours);
            return "vros: cannot start it".into();
        };
        let args: Vec<&[u8]> = line.split_whitespace().map(str::as_bytes).collect();
        let s = Spawn {
            image,
            image_len: len,
            account,
            name: b"vros",
            reason: b"a vros line typed in term",
            args: &args,
            env: &[],
            stdio: [Stdio::Null, Stdio::Channel(out_w), Stdio::Channel(out_w)],
            namespace: None,
            spawn_account: None,
            network: None,
            extra: &[],
            intent: None,
        };
        let started = process::spawn_with_caps(&s, &[("control", ours)]);
        for h in [image, ours, out_w] {
            let _ = sys::handle_close(h);
        }
        let child = match started {
            Ok(p) => p,
            Err(e) => {
                let _ = sys::handle_close(output);
                return alloc::format!("vros: cannot start it ({e:?})");
            }
        };
        // Everything it prints, until it closes its output.
        let mut text = Vec::new();
        let mut chunk = alloc::vec![0u8; vros_rt::MESSAGE_BYTES_MAX];
        while let Ok(got) = sys::channel_recv(output, &mut chunk, &mut [], deadline) {
            text.extend_from_slice(&chunk[..got.bytes]);
        }
        let _ = sys::handle_close(output);
        let _ = sys::handle_close(child);
        let text = String::from_utf8_lossy(&text);
        String::from(text.trim_end())
    }
}

use vros_inspect::cause_name;

/// An installed command's output without its `why:` line when it ran
/// cleanly (exit 0, nothing refused); `why PID` still tells.
fn quiet_why(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    match lines.last() {
        Some(l) if l.starts_with("why: ") && l.ends_with("; exit 0") => {
            lines[..lines.len() - 1].join("\n")
        }
        _ => String::from(text),
    }
}
