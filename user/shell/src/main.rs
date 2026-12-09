//! `shell`: the VROS shell (DESIGN.md §6) as a service, the window manager
//! (the display lets the client named `shell` be one; docs/plans/M6.md
//! steps 6-8). Capabilities:
//!
//! - `boot-archive`: fonts, `etc/apps.toml` and the apps' programs;
//! - `connect:devmgr`: the display, for itself and for each app;
//! - `connect:input`: keys and the pointer (without it the shell only
//!   shows itself, as in the M5 images);
//! - `spawn`: the account apps start in (one account per task below it);
//! - `inspect`: passed on to apps that ask for it (`term`'s `ps`, `why`).
//!
//! An app gets its own display connection, a channel to the shell
//! (`vros_abi::appproto`), the capabilities `etc/apps.toml` lists for it,
//! and the intent of the key press that started it, so its provenance is
//! `UserIntent`. Its output goes to the shell's log.
//!
//! Arguments: `--command-open` shows the Command surface from the start
//! (the M5 goldens); `--exit-when-shown` (test images) ends 3 s after the
//! first frame is on screen.
//!
//! Log lines for test harnesses: `shell: ready ...` after the first
//! frame, `shell: started <app> as window N in task T (pid P)`, and
//! `shell: settled N (live x,y,w,h ...)` each time windows and the
//! Command surface come to rest after a change, with the screen regions
//! that change by themselves (live statistics).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use platform_vros::{VrosPlatform, client_id};
use vros_archive::{Archive, Node};
use vros_rt::appproto;
use vros_rt::inputproto::{PAGE_KEYBOARD, Record, flag};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{clock_ns, env, perm, println, signal};
use vros_shell::model::WinId;
use vros_shell::{App, Arrange, Fonts, Host, Shell};
use vros_ui::Rect;
use vros_ui::platform::{Event, Key, Placement, Platform};
use vros_ui::text::Font;
use vros_ui::tokens::Tokens;

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// Waitset keys: the window-manager event, then one per app window.
const KEY_WM: u64 = 1;
const KEY_APP: u64 = 1000;
/// How often the title strips' statistics are refreshed.
const STATS_NS: u64 = 1_000_000_000;

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("shell: {why}");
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

fn file(archive: &Archive<'static>, path: &str) -> Option<&'static [u8]> {
    match archive.lookup(path.as_bytes()) {
        Some(Node::File(f)) => Some(f.data),
        _ => None,
    }
}

fn font(archive: &Archive<'static>, path: &str) -> Result<Font<'static>, &'static str> {
    Font::new(file(archive, path).ok_or("a font is missing from the boot archive")?)
        .ok_or("a font file is not a font")
}

fn apps(archive: &Archive<'static>) -> Vec<App> {
    let Some(text) = file(archive, "etc/apps.toml") else {
        println!("shell: no etc/apps.toml: no apps to offer");
        return Vec::new();
    };
    match vros_shell::command::parse_apps(core::str::from_utf8(text).unwrap_or("")) {
        Ok(apps) => apps,
        Err(e) => {
            println!("shell: etc/apps.toml: {e}");
            Vec::new()
        }
    }
}

/// An app window's process and where its content is.
struct AppWindow {
    channel: Handle,
    process: Handle,
    pid: u64,
    /// Its display connection's client id.
    client: u64,
    /// Its newest surface.
    surface: Option<u32>,
    /// Where the shell wants the content.
    want: Option<Arrange>,
    /// The content size last sent, and the task colour.
    sent: (i32, i32, usize),
    /// Where its surface was last placed: (surface, rect, shown).
    placed: Option<(u32, Rect, bool)>,
    /// CPU time at the last statistics refresh.
    cpu_ns: u64,
}

/// Starts apps and places their content ([`Host`] for VROS).
struct Apps {
    archive_mo: Handle,
    archive: Archive<'static>,
    devmgr: Handle,
    inspect: Option<Handle>,
    spawn: Option<Handle>,
    /// One account per task, made when the task starts its first app.
    accounts: Vec<Option<Handle>>,
    stdout: Stdio,
    scale_milli: u32,
    /// The last key press's intent.
    intent: Option<Handle>,
    windows: BTreeMap<WinId, AppWindow>,
    /// App channels to watch (the platform owns the waitset).
    to_watch: Vec<(Handle, u64)>,
}

fn send(channel: Handle, kind: u32, body: &[u8]) {
    let mut m = Vec::from(kind.to_le_bytes());
    m.extend_from_slice(body);
    let _ = sys::channel_send(channel, &m, &[]);
}

impl Apps {
    fn account(&mut self, task: usize) -> Option<Handle> {
        if self.accounts.len() <= task {
            self.accounts.resize(task + 1, None);
        }
        if self.accounts[task].is_none() {
            let name = format!("task {}", task + 1);
            self.accounts[task] = sys::account_create(self.spawn?, &name).ok();
        }
        self.accounts[task]
    }

    fn start(&mut self, app: &App, task: usize, win: WinId) -> Result<AppWindow, &'static str> {
        let path = app.image.as_bytes();
        let Some(Node::File(f)) = self.archive.lookup(path) else {
            return Err("its program is not in the boot archive");
        };
        let account = self.account(task).ok_or("no account to start it in")?;
        let image = sys::mo_copy(self.archive_mo, f.offset as u64, f.data.len() as u64)
            .map_err(|_| "cannot copy its program")?;
        let display =
            process::open_device(self.devmgr, "display").map_err(|_| "cannot open the display")?;
        let client = client_id(display).map_err(|_| "the display did not answer")?;
        let (ours, theirs) = sys::channel_create().map_err(|_| "no channel")?;
        let mut caps: Vec<(&str, Handle)> = Vec::new();
        for c in &app.capabilities {
            let h = match c.as_str() {
                "display" => Some(display),
                "app" => Some(theirs),
                "boot-archive" => Some(self.archive_mo),
                "inspect" => self.inspect,
                _ => None,
            };
            match h {
                Some(h) => caps.push((c.as_str(), h)),
                None => println!("shell: {}: no capability {c} to give", app.name),
            }
        }
        let task_arg = format!("{task}");
        let s = Spawn {
            image,
            image_len: f.data.len() as u64,
            account,
            name: app.name.as_bytes(),
            reason: b"started from the Command surface",
            args: &[app.name.as_bytes(), b"--task", task_arg.as_bytes()],
            env: &[],
            stdio: [Stdio::Null, self.stdout, self.stdout],
            namespace: None,
            spawn_account: None,
            extra: &[],
            intent: self.intent,
        };
        let started = process::spawn_with_caps(&s, &caps);
        for h in [image, display, theirs] {
            let _ = sys::handle_close(h);
        }
        if let Some(i) = self.intent.take() {
            let _ = sys::handle_close(i);
        }
        let process = started.map_err(|e| {
            println!("shell: spawn {}: {e:?}", app.name);
            "it did not start"
        })?;
        let record = sys::process_record(process).unwrap_or_default();
        self.to_watch.push((ours, KEY_APP + u64::from(win.0)));
        Ok(AppWindow {
            channel: ours,
            process,
            pid: record.pid,
            client,
            surface: None,
            want: None,
            sent: (0, 0, task),
            placed: None,
            cpu_ns: record.cpu_ns,
        })
    }

    /// The display's surfaces changed: each window's newest surface.
    fn surfaces_changed(&mut self, p: &VrosPlatform) {
        let Ok(list) = p.surfaces() else { return };
        for w in self.windows.values_mut() {
            w.surface = list
                .iter()
                .filter(|s| s.client == w.client)
                .map(|s| s.id)
                .max();
        }
    }

    /// Sends sizes and task colours, and places content, as wanted.
    fn apply(&mut self, p: &mut VrosPlatform) {
        for (h, key) in self.to_watch.drain(..) {
            let _ = p.watch(h, signal::READABLE | signal::PEER_CLOSED, key);
        }
        for w in self.windows.values_mut() {
            let Some(a) = w.want.as_mut() else { continue };
            let (cw, ch) = (a.content.w, a.content.h);
            if (cw, ch) != (w.sent.0, w.sent.1) {
                let mut body = Vec::new();
                for v in [cw as u32, ch as u32, self.scale_milli] {
                    body.extend_from_slice(&v.to_le_bytes());
                }
                send(w.channel, appproto::SIZE, &body);
                w.sent.0 = cw;
                w.sent.1 = ch;
            }
            if a.hue != w.sent.2 {
                send(w.channel, appproto::TASK, &(a.hue as u32).to_le_bytes());
                w.sent.2 = a.hue;
            }
            let Some(id) = w.surface else { continue };
            let now = (id, a.content, a.shown);
            if w.placed == Some(now) {
                continue;
            }
            let glide = a.animate.take();
            let same_surface_shown = w.placed.is_some_and(|(s, _, shown)| s == id && shown);
            let r = match glide {
                Some((ms, curve)) if same_surface_shown && a.shown => {
                    p.move_any(id, a.content.x, a.content.y, ms, curve)
                }
                _ => p.place_any(
                    id,
                    Placement {
                        x: a.content.x,
                        y: a.content.y,
                        opacity: if a.shown { 255 } else { 0 },
                        z: a.z,
                    },
                ),
            };
            if r.is_ok() {
                w.placed = Some(now);
            }
        }
    }

    /// Whether every window's content is where the shell wants it.
    fn all_placed(&self) -> bool {
        self.windows.values().all(|w| {
            w.want.is_some_and(|a| {
                w.placed.is_some_and(|(s, r, shown)| {
                    Some(s) == w.surface && r == a.content && shown == a.shown
                })
            })
        })
    }

    /// Reads what window `win`'s app sent: its title, if it sent one;
    /// `Err` once it has gone.
    fn messages(&mut self, win: WinId) -> Result<Option<String>, ()> {
        let Some(w) = self.windows.get(&win) else {
            return Err(());
        };
        let mut buf = [0u8; appproto::MAX];
        let mut title = None;
        loop {
            match sys::channel_recv(w.channel, &mut buf, &mut [], 1) {
                Ok(got) => {
                    if let Some((kind, body)) = buf[..got.bytes].split_first_chunk::<4>()
                        && u32::from_le_bytes(*kind) == appproto::TITLE
                    {
                        title = Some(String::from_utf8_lossy(body).into_owned());
                    }
                }
                Err(vros_rt::Error::ShouldWait | vros_rt::Error::TimedOut) => return Ok(title),
                Err(_) => return Err(()),
            }
        }
    }

    fn remove(&mut self, p: &mut VrosPlatform, win: WinId) {
        if let Some(w) = self.windows.remove(&win) {
            p.unwatch(KEY_APP + u64::from(win.0));
            let _ = sys::handle_close(w.channel);
            let _ = sys::handle_close(w.process);
        }
    }

    /// Each window's title-strip statistics: CPU share since the last
    /// refresh and the memory its process made.
    fn stats(&mut self, interval_ns: u64) -> Vec<(WinId, String)> {
        let mut out = Vec::new();
        for (&id, w) in &mut self.windows {
            let Ok(r) = sys::process_record(w.process) else {
                continue;
            };
            let used = r.cpu_ns.saturating_sub(w.cpu_ns);
            w.cpu_ns = r.cpu_ns;
            let permille = used * 1000 / interval_ns.max(1);
            let kib = r.memory / 1024;
            let mem = if kib < 1024 {
                format!("{kib} KiB")
            } else {
                format!("{}.{} MiB", kib / 1024, kib % 1024 * 10 / 1024)
            };
            out.push((
                id,
                format!("CPU {}.{}%  {mem}", permille / 10, permille % 10),
            ));
        }
        out
    }
}

impl Host for Apps {
    fn launch(&mut self, app: &App, task: usize, win: WinId) -> bool {
        match self.start(app, task, win) {
            Ok(w) => {
                println!(
                    "shell: started {} as window {} in task {} (pid {})",
                    app.name,
                    win.0,
                    task + 1,
                    w.pid
                );
                self.windows.insert(win, w);
                true
            }
            Err(why) => {
                println!("shell: cannot start {}: {why}", app.name);
                false
            }
        }
    }

    fn key(&mut self, win: WinId, k: &Key) {
        let Some(w) = self.windows.get(&win) else {
            return;
        };
        let r = Record {
            time_ns: k.time_ns,
            page: PAGE_KEYBOARD,
            usage: k.usage,
            flags: if k.pressed { flag::PRESSED } else { 0 }
                | if k.repeat { flag::REPEAT } else { 0 },
            modifiers: k.modifiers,
            x: 0,
            y: 0,
            ch: k.ch.unwrap_or('\0'),
        };
        let mut b = [0u8; Record::SIZE];
        r.encode(&mut b);
        send(w.channel, appproto::KEY, &b);
    }

    fn close(&mut self, win: WinId) {
        if let Some(w) = self.windows.get(&win) {
            send(w.channel, appproto::CLOSE, &[]);
        }
    }

    fn arrange(&mut self, win: WinId, a: Arrange) {
        if let Some(w) = self.windows.get_mut(&win) {
            w.want = Some(a);
        }
    }
}

fn run() -> Result<(), &'static str> {
    let has = |flag: &[u8]| env::args().any(|a| a == flag);
    let (exit_when_shown, command_open) = (has(b"--exit-when-shown"), has(b"--command-open"));
    let archive_mo = env::capability("boot-archive").ok_or("no boot archive")?;
    let archive = archive(archive_mo)?;
    let fonts = Fonts {
        sans: font(&archive, "fonts/IBMPlexSans-Variable.ttf")?,
        mono: font(&archive, "fonts/IBMPlexMono-Regular.ttf")?,
    };
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let display = process::open_device(devmgr, "display").map_err(|_| "cannot open the display")?;
    let mut p = VrosPlatform::new(display).map_err(|_| "the display did not answer")?;
    let input = env::capability("connect:input");
    let mut wm = None;
    if let Some(input) = input {
        let event = p.become_wm().map_err(|_| "cannot be the window manager")?;
        p.watch(event, signal::SIGNALED, KEY_WM)
            .map_err(|_| "cannot watch the display")?;
        p.set_input(input).map_err(|_| "cannot read input")?;
        wm = Some(event);
    }
    let stdout = match env::handles().stdout {
        u32::MAX => Stdio::Console,
        h => Stdio::Channel(h),
    };
    let mut apps = Apps {
        archive_mo,
        archive,
        devmgr,
        inspect: env::capability("inspect"),
        spawn: process::spawn_account().ok(),
        accounts: Vec::new(),
        stdout,
        scale_milli: (p.output().scale * 1000.0 + 0.5) as u32,
        intent: None,
        windows: BTreeMap::new(),
        to_watch: Vec::new(),
    };
    let start = clock_ns();
    let tokens = Tokens::base();
    let mut shell = Shell::start(&mut p, tokens, fonts, self::apps(&archive), command_open)
        .map_err(|_| "cannot make surfaces")?;
    p.request_frame();
    let mut shown = false;
    let mut settled = 0u32;
    let mut say_settled = false;
    let mut next_stats = clock_ns() + STATS_NS;
    loop {
        let now = clock_ns();
        let mut deadline = shell.deadline(now);
        if !apps.windows.is_empty() {
            deadline = Some(deadline.map_or(next_stats, |d| d.min(next_stats)));
        }
        if exit_when_shown && shown {
            deadline = Some(now + 3_000_000_000);
        }
        let event = p.next_event(deadline);
        match event {
            Some(Event::Frame { .. }) if !shown => {
                shown = true;
                let o = p.output();
                println!(
                    "shell: ready at {}x{} scale {} ({} ms)",
                    o.width,
                    o.height,
                    o.scale,
                    (clock_ns() - start) / 1_000_000
                );
            }
            Some(Event::Wake(KEY_WM)) => {
                if let Some(wm) = wm {
                    let _ = sys::object_signal(wm, signal::SIGNALED, 0);
                }
                apps.surfaces_changed(&p);
            }
            Some(Event::Wake(k)) if k >= KEY_APP => {
                let win = WinId((k - KEY_APP) as u32);
                match apps.messages(win) {
                    Ok(Some(title)) => shell.set_title(&mut p, win, &title),
                    Ok(None) => {}
                    Err(()) => {
                        apps.remove(&mut p, win);
                        shell.app_gone(&mut p, &mut apps, win);
                    }
                }
            }
            Some(Event::Key(k)) => {
                if k.pressed
                    && !k.repeat
                    && let Some(i) = p.take_intent()
                    && let Some(old) = apps.intent.replace(i)
                {
                    let _ = sys::handle_close(old);
                }
                shell.handle(&mut p, &mut apps, Event::Key(k));
            }
            Some(e) => {
                if !shell.handle(&mut p, &mut apps, e) {
                    return Err("the display went away");
                }
            }
            None if exit_when_shown && shown => return Ok(()),
            None => {}
        }
        apps.apply(&mut p);
        let now = clock_ns();
        if now >= next_stats {
            let interval = now - next_stats + STATS_NS;
            for (win, text) in apps.stats(interval) {
                shell.set_stats(&mut p, win, text);
            }
            next_stats = now + STATS_NS;
        }
        say_settled |= shell.tick(&mut p, now);
        if say_settled && input.is_some() && apps.all_placed() {
            say_settled = false;
            settled += 1;
            let mut live = String::new();
            for r in shell.live_regions() {
                live.push_str(&format!(" {},{},{},{}", r.x, r.y, r.w, r.h));
            }
            let m = shell.model();
            let command = if shell.command_open() {
                format!("open {:?}", shell.query())
            } else {
                "closed".into()
            };
            println!(
                "shell: settled {settled}: task {} of {}, {} window(s), command {command} (live{live})",
                m.current + 1,
                m.tasks.len(),
                m.task().windows.len(),
            );
        }
    }
}
