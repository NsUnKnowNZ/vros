//! `term`: the terminal (DESIGN.md §6.5; M6, docs/plans/M6.md step 5). The
//! shell starts it in a task with these capabilities:
//!
//! - `display`: its own connection to the display service;
//! - `app`: the channel to the shell (`vros_abi::appproto`: keys, size,
//!   close; it sends its title);
//! - `boot-archive`: read-only, for IBM Plex Mono;
//! - `inspect`: a view of the system's accounts, for `ps` and `why`.
//!
//! It shows a prompt and runs `help`, `echo`, `clear`, `ps` and `why <pid>`.
//! Each command line and its output are also written to stdout, prefixed
//! `term: `, so test harnesses can read them from the log.
//!
//! Key-to-glyph latency: from a key's time stamp (when its driver took it
//! from the device) to the moment the frame showing its glyph is presented
//! (the display signals the commit as shown). Printed after each command
//! line as `term: key-to-glyph ...`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use platform_vros::{VrosPlatform, key_of};
use vros_archive::{Archive, Node};
use vros_rt::appproto;
use vros_rt::inputproto::Record;
use vros_rt::sys::{self, Handle};
use vros_rt::{cause, clock_ns, env, perm, println, signal, state};
use vros_term::{Edit, Grid, Term, draw};
use vros_ui::platform::{Event, Platform, SurfaceId};
use vros_ui::text::{Font, Rasterizer};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Rect};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_APP: u64 = 1;

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("term: {why}");
            1
        }
    }
}

fn mono_font(mo: Handle) -> Result<Font<'static>, &'static str> {
    let mut header = [0u8; 16];
    sys::mo_read(mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    let archive = Archive::parse(bytes).ok_or("the boot archive is malformed")?;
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
    let font = mono_font(env::capability("boot-archive").ok_or("no boot archive")?)?;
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

fn own_pid() -> u64 {
    sys::process_record(vros_rt::startup::PROCESS).map_or(0, |r| r.pid)
}

impl App<'_> {
    /// Messages from the shell; false once the window is closed.
    fn shell_messages(&mut self) -> Result<bool, &'static str> {
        let mut buf = [0u8; appproto::MAX];
        loop {
            let got = match sys::channel_recv(self.app, &mut buf, &mut [], 1) {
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
                appproto::CLOSE => return Ok(false),
                _ => {}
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
        let surface = self
            .p
            .create_surface(width, height, true)
            .map_err(|_| "cannot make a surface")?;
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

    fn key(&mut self, r: &Record) -> Result<(), &'static str> {
        let k = key_of(r);
        if !k.pressed {
            return Ok(());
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
        println!(
            "term: key-to-glyph over {} keys: median {} us, worst {} us",
            l.len(),
            l[l.len() / 2],
            l[l.len() - 1]
        );
    }

    fn run(&mut self, line: &str) {
        let mut words = line.split_whitespace();
        match words.next() {
            None => {}
            Some("help") => self.out(
                "help        this list\n\
                 echo TEXT   print TEXT\n\
                 clear       clear the window\n\
                 ps          processes: pid, name, cause, CPU time, memory\n\
                 why PID     how a process came to run (its provenance)",
            ),
            Some("echo") => {
                let rest: Vec<&str> = words.collect();
                self.out(&rest.join(" "));
            }
            Some("clear") => self.term.clear(),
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
            Some(other) => {
                let text = alloc::format!("{other}: no such command (try help)");
                self.out(&text);
            }
        }
    }

    fn ps(&self) -> String {
        let Some(view) = self.inspect else {
            return "ps: no inspect capability".into();
        };
        let mut records = [vros_rt::ProcessRecord::default(); 48];
        let n = match sys::account_processes(view, &mut records) {
            Ok(n) => n.min(records.len()),
            Err(e) => return alloc::format!("ps: {e:?}"),
        };
        let mut out = String::from("  PID NAME             CAUSE       CPU ms    MEM KiB");
        for r in records[..n].iter().filter(|r| r.state == state::RUNNING) {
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
        let mut buf = alloc::vec![0u8; 48 * vros_rt::ProvenanceRecord::SIZE];
        let found = match sys::account_provenances(view, &mut buf) {
            Ok(mut it) => it.find(|p| p.pid == pid),
            Err(e) => return alloc::format!("why: {e:?}"),
        };
        let Some(p) = found else {
            return alloc::format!("why: no process {pid} in view");
        };
        let mut records = [vros_rt::ProcessRecord::default(); 48];
        let n = sys::account_processes(view, &mut records)
            .unwrap_or(0)
            .min(48);
        let name_of = |pid: u64| {
            records[..n]
                .iter()
                .find(|r| r.pid == pid)
                .map_or(String::from("?"), |r| r.name_str().into())
        };
        let hash: String = p.image[..6]
            .iter()
            .map(|b| alloc::format!("{b:02x}"))
            .collect();
        let mut text = alloc::format!(
            "pid {} ({}): started by pid {} ({}) at {}.{:03} s\ncause {}",
            p.pid,
            name_of(p.pid),
            p.parent,
            name_of(p.parent),
            p.started_ns / 1_000_000_000,
            p.started_ns / 1_000_000 % 1000,
            cause_name(p.cause)
        );
        if p.cause == cause::USER_INTENT {
            text.push_str(&alloc::format!(" (intent {})", p.intent));
        }
        text.push_str(&alloc::format!(
            ", account {}\nreason \"{}\"\nimage blake3 {hash}…, {} bytes",
            p.account,
            p.reason_str(),
            p.image_len
        ));
        text
    }
}

fn cause_name(c: u32) -> &'static str {
    match c {
        cause::BOOT => "Boot",
        cause::SERVICE => "Service",
        cause::USER_INTENT => "UserIntent",
        cause::SPAWNED => "Spawned",
        _ => "?",
    }
}
