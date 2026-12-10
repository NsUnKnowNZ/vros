//! `shell`: the VROS shell (DESIGN.md §6) as a service, the window manager
//! (the display lets the client named `shell` be one; docs/plans/M6.md
//! steps 6-8). Capabilities:
//!
//! - `boot-archive`: fonts, `etc/apps.toml` and the apps' programs;
//! - `connect:devmgr`: the display, for itself and for each app;
//! - `connect:input`: keys and the pointer (without it the shell only
//!   shows itself, as in the M5 images);
//! - `spawn`: the account apps start in (one account per task below it);
//! - `inspect`: passed on to apps that ask for it (`term`'s `ps`, `why`),
//!   and read for `vros why`;
//! - `supervisor`: services for `vros svc list|on|off|log`;
//! - `network`: the network panel (`vros net`);
//! - `connect:audio`: the audio panel and volumes (`vros audio`);
//! - `connect:store`: installed packages (M14): `vros install`, `remove`,
//!   `apply`, `upgrade`, `approve`, `generations`, `rollback`, `gc`, and
//!   `vros exec APP` (also `vros run APP` for an app not in
//!   `etc/apps.toml`), which runs an installed program with the
//!   permissions approved for it and answers with what it printed. Once
//!   the desktop is shown the shell tells the store the generation
//!   started well (`--never-good` leaves that out, for the M14 test).
//!
//! An app gets its own display connection, a channel to the shell
//! (`vros_abi::appproto`), the capabilities `etc/apps.toml` lists for it,
//! and the intent of the key press that started it, so its provenance is
//! `UserIntent`. Each app runs in an account of its own below its task's
//! (`task N` / `<app>`), so stopping, pausing and limiting act on it and
//! everything it started. Its output goes to a log channel: the shell
//! keeps the last 64 KiB per window and copies it to the shell's log.
//!
//! Commands (M7): every action that changes the system has a command line
//! (`vros-command`). The shell runs them from keys, the Command surface
//! and its `control` connections (`vros_abi::controlproto`; apps listed
//! with `control` get one, and the `vros` CLI is given its own), and logs
//! each as `shell: command: vros ...`, so a session can be replayed.
//!
//! Arguments: `--command-open` shows the Command surface from the start
//! (the M5 goldens); `--exit-when-shown` (test images) ends 3 s after the
//! first frame is on screen.
//!
//! Log lines for test harnesses: `shell: ready ...` after the first
//! frame, `shell: started <app> as window N in task T (pid P)`, and
//! `shell: settled N (live x,y,w,h ...)` each time windows and the
//! Command surface come to rest after a change, with the screen regions
//! that change by themselves (live statistics) and, in the files scope,
//! the paths listed.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use platform_vros::{VrosPlatform, client_id};
use vros_archive::{Archive, Node};
use vros_command::{SvcVerb, Verb};
use vros_rt::appproto;
use vros_rt::inputproto::{PAGE_KEYBOARD, Record, flag};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::stdio::{self, Output};
use vros_rt::sys::{self, Handle};
use vros_rt::{
    AccountLimits, Error, MESSAGE_BYTES_MAX, class, clock_ns, controlproto, env, perm, println,
    rights, signal, storeproto, superproto, topic,
};
use vros_shell::lens::{Annotation, Facts, Ground, Raise, Usage};
use vros_shell::model::{Model, WinId};
use vros_shell::{
    Answer, App, Arrange, Command, Fail, Fonts, Host, LogOf, PointerAt, Service, Shell, Target,
};
use vros_ui::Rect;
use vros_ui::platform::{Event, Key, Placement, Platform};
use vros_ui::text::Font;
use vros_ui::tokens::Tokens;

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// Waitset keys: the window-manager event, one per control connection,
/// one per app window, and one per app window's log.
const KEY_WM: u64 = 1;
const KEY_CONTROL: u64 = 100;
const KEY_APP: u64 = 1000;
const KEY_LOG: u64 = 1 << 32;
/// Most control connections at once.
const CONTROLS_MAX: usize = 800;
/// Bytes of output kept per window.
const LOG_KEEP: usize = 64 * 1024;
/// Bytes of it `vros proc log` answers with.
const LOG_ANSWER: usize = 4096;
/// The quota period CPU limits use.
const LIMIT_PERIOD_NS: u64 = 100_000_000;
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

/// The theme the desktop starts with (a setting may change it).
const THEME: &str = "graphite";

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
    /// Its own account (below its task's): what commands act on.
    account: Handle,
    /// Its output, and the last [`LOG_KEEP`] bytes of it.
    log: Handle,
    ring: VecDeque<u8>,
    /// Its display connection's client id.
    client: u64,
    /// Its newest surface.
    surface: Option<u32>,
    /// Where the shell wants the content.
    want: Option<Arrange>,
    /// The content size last sent, and the task colour.
    /// Content size, task colour and scale last sent.
    sent: (i32, i32, usize, u32),
    /// Where its surface was last placed: (surface, rect, shown).
    placed: Option<(u32, Rect, bool)>,
    /// CPU time at the last statistics refresh.
    cpu_ns: u64,
}

/// A control request: its call id, bytes and handle.
type Request = (u64, Vec<u8>, Option<Handle>);

/// Starts apps and places their content ([`Host`] for VROS).
struct Apps {
    archive_mo: Handle,
    archive: Archive<'static>,
    devmgr: Handle,
    inspect: Option<Handle>,
    /// The channel to the supervisor (services).
    supervisor: Option<Handle>,
    /// The channel to the store (installed packages, M14).
    store: Option<Handle>,
    spawn: Option<Handle>,
    /// One account per task, made when the task starts its first app.
    accounts: Vec<Option<Handle>>,
    /// The last key press's intent.
    intent: Option<Handle>,
    windows: BTreeMap<WinId, AppWindow>,
    /// App channels to watch (the platform owns the waitset).
    to_watch: Vec<(Handle, u64)>,
    /// Control connections (by waitset key - KEY_CONTROL).
    controls: Vec<Option<Handle>>,
    /// Receive buffer for logs and control requests.
    scratch: Vec<u8>,
    /// For the Lens's CPU shares: CPU time at the last facts, by account
    /// id and by pid, and when that was.
    last_account_cpu: BTreeMap<u64, u64>,
    last_pid_cpu: BTreeMap<u64, u64>,
    /// The newest limit refusal already looked at (kernel time), and when
    /// each (account, kind) last got a notice (M18).
    refusals_seen: u64,
    refusal_noted: BTreeMap<(u64, u32), u64>,
    last_facts_ns: u64,
    /// The theme's package as a memory object and its length (`None`:
    /// the base theme), sent to every app.
    theme: Option<(Handle, usize)>,
    /// Its name.
    theme_name: String,
    /// Themes read so far: `theme.toml` and wallpaper (read once each;
    /// switching back costs nothing).
    loaded: BTreeMap<String, ThemeFiles>,
    /// The command running came from a program and is a query: its
    /// answer is not echoed to the log.
    quiet: bool,
    /// The store's apps may have changed (a package command ran): Command
    /// asks it again (M16).
    apps_changed: bool,
    /// The password's record once its file was read (`Some(None)`: none
    /// is set).
    password: Option<Option<vros_password::Record>>,
}

/// An installed app's program: image, its length, where it comes from,
/// the capabilities to give (M16).
type StoreProgram = (Handle, u64, Option<String>, Vec<String>);

/// Sends the theme (`appproto::THEME`): a read-only handle to its
/// package (`theme.toml`, icons), which every app maps, not copies.
fn send_theme(channel: Handle, package: Option<(Handle, usize)>) {
    let Some((mo, len)) = package else {
        return;
    };
    let mut m = Vec::from(appproto::THEME.to_le_bytes());
    m.extend_from_slice(&(len as u32).to_le_bytes());
    let sent =
        sys::handle_duplicate(mo, rights::READ | rights::MAP | rights::TRANSFER).and_then(|h| {
            sys::channel_send(channel, &m, &[h]).inspect_err(|_| {
                let _ = sys::handle_close(h);
            })
        });
    if let Err(e) = sent {
        println!("shell: cannot send the theme ({len} bytes): {e:?}");
    }
}

/// What an app sent the shell (`appproto`).
enum AppMessage {
    Title(String),
    /// Text for the clipboard.
    Copy(String),
    /// It asks for the clipboard.
    Paste,
    /// A notification's text (M17).
    Notify(String),
}

/// Most bytes one `mo_read` or `mo_write` moves.
const MO_STEP: usize = 64 * 1024;

/// The `len` bytes of text in `mo` (an app's `COPY`), if they are at most
/// the clipboard's size and UTF-8.
fn copied(mo: Handle, len: usize) -> Option<String> {
    if len > appproto::CLIPBOARD_MAX {
        return None;
    }
    let mut bytes = alloc::vec![0u8; len];
    for (i, chunk) in bytes.chunks_mut(MO_STEP).enumerate() {
        sys::mo_read(mo, (i * MO_STEP) as u64, chunk).ok()?;
    }
    String::from_utf8(bytes).ok()
}

/// A handle to a new memory object holding `bytes` that can be read,
/// mapped and passed on, not written.
fn text_object(bytes: &[u8]) -> Result<Handle, Error> {
    let mo = sys::mo_create(bytes.len() as u64)?;
    let made = (|| {
        for (i, chunk) in bytes.chunks(MO_STEP).enumerate() {
            sys::mo_write(mo, (i * MO_STEP) as u64, chunk)?;
        }
        sys::handle_duplicate(mo, rights::READ | rights::MAP | rights::TRANSFER)
    })();
    let _ = sys::handle_close(mo);
    made
}

/// `bytes` in a new memory object, mapped here: the object and the
/// bytes as mapped.
fn shared(bytes: &[u8]) -> Result<(Handle, &'static [u8]), Error> {
    let mo = sys::mo_create(bytes.len() as u64)?;
    let mapped = sys::vm_map(mo, 0, bytes.len(), perm::READ | perm::WRITE);
    let mut mapped = match mapped {
        Ok(m) => m,
        Err(e) => {
            let _ = sys::handle_close(mo);
            return Err(e);
        }
    };
    mapped.bytes_mut()[..bytes.len()].copy_from_slice(bytes);
    let _ = mapped.protect(perm::READ);
    Ok((mo, &mapped.leak()[..bytes.len()]))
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

    /// Serves `h` as a control connection.
    fn add_control(&mut self, h: Handle) -> bool {
        let i = match self.controls.iter().position(Option::is_none) {
            Some(i) => i,
            None if self.controls.len() < CONTROLS_MAX => {
                self.controls.push(None);
                self.controls.len() - 1
            }
            None => return false,
        };
        self.controls[i] = Some(h);
        self.to_watch.push((h, KEY_CONTROL + i as u64));
        true
    }

    fn start(
        &mut self,
        app: &App,
        task: usize,
        win: WinId,
        args: &[String],
    ) -> Result<AppWindow, &'static str> {
        let (image, image_len, from_store, capabilities) = if app.store {
            self.store_program(&app.name)?
        } else {
            let path = app.image.as_bytes();
            let Some(Node::File(f)) = self.archive.lookup(path) else {
                return Err("its program is not in the boot archive");
            };
            let image = sys::mo_copy(self.archive_mo, f.offset as u64, f.data.len() as u64)
                .map_err(|_| "cannot copy its program")?;
            (image, f.data.len() as u64, None, app.capabilities.clone())
        };
        let task_account = self.account(task).ok_or("no account to start it in");
        let account = task_account
            .and_then(|t| sys::account_create(t, &app.name).map_err(|_| "cannot make its account"));
        let account = match account {
            Ok(a) => a,
            Err(e) => {
                let _ = sys::handle_close(image);
                return Err(e);
            }
        };
        let display =
            process::open_device(self.devmgr, "display").map_err(|_| "cannot open the display")?;
        let client = client_id(display).map_err(|_| "the display did not answer")?;
        let (ours, theirs) = sys::channel_create().map_err(|_| "no channel")?;
        let (log, log_theirs) = sys::channel_create().map_err(|_| "no channel")?;
        let mut control = None;
        let mut programs = None;
        let mut home = None;
        let mut network = None;
        let mut caps: Vec<(&str, Handle)> = Vec::new();
        for c in &capabilities {
            let h = match c.as_str() {
                "display" => Some(display),
                "app" => Some(theirs),
                "boot-archive" => Some(self.archive_mo),
                "inspect" => self.inspect,
                "control" => {
                    let (c_ours, c_theirs) = sys::channel_create().map_err(|_| "no channel")?;
                    if self.add_control(c_ours) {
                        control = Some(c_theirs);
                    } else {
                        let _ = sys::handle_close(c_ours);
                        let _ = sys::handle_close(c_theirs);
                    }
                    control
                }
                // Where it may start programs: an account below its own,
                // so its limits cover them.
                "spawn" => {
                    programs = sys::account_create(account, "programs").ok();
                    continue;
                }
                // Its own connection to `net`.
                "network" => {
                    let name = format!("task{task}/{}", app.name);
                    match vros_rt::net::open_for(name.as_bytes()) {
                        Ok(h) => network = Some(h),
                        Err(e) => println!("shell: {}: no network: {e:?}", app.name),
                    }
                    continue;
                }
                // Its namespace: the home directory on the root volume.
                "home" => {
                    home = home_directory();
                    if home.is_none() {
                        println!("shell: {}: no home directory (no root volume)", app.name);
                    }
                    continue;
                }
                _ => None,
            };
            match h {
                Some(h) => caps.push((c.as_str(), h)),
                None => println!("shell: {}: no capability {c} to give", app.name),
            }
        }
        let task_arg = format!("{task}");
        let how = if self.intent.is_some() {
            "started from the Command surface"
        } else {
            "started by a vros run command"
        };
        let reason = match &from_store {
            Some(what) => format!("{what}, {how}"),
            None => String::from(how),
        };
        let s = Spawn {
            image,
            image_len,
            account,
            name: app.name.as_bytes(),
            reason: reason.as_bytes(),
            args: &[app.name.as_bytes(), b"--task", task_arg.as_bytes()]
                .into_iter()
                .chain(args.iter().map(|a| a.as_bytes()))
                .collect::<Vec<_>>(),
            env: &[],
            stdio: [
                Stdio::Null,
                Stdio::Channel(log_theirs),
                Stdio::Channel(log_theirs),
            ],
            namespace: home,
            spawn_account: programs,
            network,
            extra: &[],
            intent: self.intent,
        };
        let started = process::spawn_with_caps(&s, &caps);
        for h in [
            Some(image),
            Some(display),
            Some(theirs),
            Some(log_theirs),
            control,
            programs,
            home,
            network,
        ]
        .into_iter()
        .flatten()
        {
            let _ = sys::handle_close(h);
        }
        if let Some(i) = self.intent.take() {
            let _ = sys::handle_close(i);
        }
        let process = match started {
            Ok(p) => p,
            Err(e) => {
                println!("shell: spawn {}: {e:?}", app.name);
                for h in [ours, log, account] {
                    let _ = sys::handle_close(h);
                }
                return Err("it did not start");
            }
        };
        let record = sys::process_record(process).unwrap_or_default();
        self.to_watch.push((ours, KEY_APP + u64::from(win.0)));
        self.to_watch.push((log, KEY_LOG + u64::from(win.0)));
        Ok(AppWindow {
            channel: ours,
            process,
            pid: record.pid,
            account,
            log,
            ring: VecDeque::new(),
            client,
            surface: None,
            want: None,
            sent: (0, 0, task, 0),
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
            if (cw, ch, a.scale_milli) != (w.sent.0, w.sent.1, w.sent.3) {
                let mut body = Vec::new();
                for v in [cw as u32, ch as u32, a.scale_milli] {
                    body.extend_from_slice(&v.to_le_bytes());
                }
                send(w.channel, appproto::SIZE, &body);
                w.sent.0 = cw;
                w.sent.1 = ch;
                w.sent.3 = a.scale_milli;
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
    /// What window `win`'s app sent, in order; `Err` when it has gone.
    fn messages(&mut self, win: WinId) -> Result<Vec<AppMessage>, ()> {
        let Some(w) = self.windows.get(&win) else {
            return Err(());
        };
        let mut buf = [0u8; appproto::MAX];
        let mut out = Vec::new();
        loop {
            let mut handles = [0; 1];
            match sys::channel_recv(w.channel, &mut buf, &mut handles, 1) {
                Ok(got) => {
                    let given = (got.handles == 1).then_some(handles[0]);
                    if let Some((kind, body)) = buf[..got.bytes].split_first_chunk::<4>() {
                        match u32::from_le_bytes(*kind) {
                            appproto::TITLE => {
                                // Only the last title matters.
                                out.retain(|m| !matches!(m, AppMessage::Title(_)));
                                out.push(AppMessage::Title(
                                    String::from_utf8_lossy(body).into_owned(),
                                ));
                            }
                            appproto::COPY => {
                                let len = body
                                    .first_chunk::<4>()
                                    .map(|b| u32::from_le_bytes(*b) as usize);
                                match (len, given) {
                                    (Some(len), Some(mo)) => match copied(mo, len) {
                                        Some(text) => out.push(AppMessage::Copy(text)),
                                        None => println!(
                                            "shell: window {}: a copy of {len} bytes was not taken (too large, unreadable or not UTF-8)",
                                            win.0
                                        ),
                                    },
                                    (Some(0), None) => out.push(AppMessage::Copy(String::new())),
                                    _ => {}
                                }
                            }
                            appproto::PASTE => out.push(AppMessage::Paste),
                            appproto::NOTIFY => out.push(AppMessage::Notify(
                                String::from_utf8_lossy(body).into_owned(),
                            )),
                            _ => {}
                        }
                    }
                    if let Some(h) = given {
                        let _ = sys::handle_close(h);
                    }
                }
                Err(vros_rt::Error::ShouldWait | vros_rt::Error::TimedOut) => return Ok(out),
                Err(_) => return Err(()),
            }
        }
    }

    /// Answers window `win`'s `PASTE`: the clipboard in a memory object
    /// the app can only read, or why not.
    fn answer_paste(&mut self, win: WinId, answer: Result<&str, &str>) {
        let Some(w) = self.windows.get(&win) else {
            return;
        };
        match answer {
            Err(why) => send(w.channel, appproto::REFUSED, why.as_bytes()),
            Ok("") => send(w.channel, appproto::CLIPBOARD, &0u32.to_le_bytes()),
            Ok(text) => {
                let mut m = Vec::from(appproto::CLIPBOARD.to_le_bytes());
                m.extend_from_slice(&(text.len() as u32).to_le_bytes());
                let sent = text_object(text.as_bytes()).and_then(|h| {
                    sys::channel_send(w.channel, &m, &[h]).inspect_err(|_| {
                        let _ = sys::handle_close(h);
                    })
                });
                if let Err(e) = sent {
                    println!("shell: cannot give window {} the clipboard: {e:?}", win.0);
                    send(
                        w.channel,
                        appproto::REFUSED,
                        b"the shell could not share it",
                    );
                }
            }
        }
    }

    fn remove(&mut self, p: &mut VrosPlatform, win: WinId) {
        self.read_log(win);
        if let Some(w) = self.windows.remove(&win) {
            p.unwatch(KEY_APP + u64::from(win.0));
            p.unwatch(KEY_LOG + u64::from(win.0));
            for h in [w.channel, w.process, w.log, w.account] {
                let _ = sys::handle_close(h);
            }
        }
    }

    /// Takes what window `win`'s app wrote: into its ring and the shell's
    /// own log.
    fn read_log(&mut self, win: WinId) {
        let Some(w) = self.windows.get_mut(&win) else {
            return;
        };
        while let Ok(got) = sys::channel_recv(w.log, &mut self.scratch, &mut [], 1) {
            let data = &self.scratch[..got.bytes];
            w.ring.extend(data);
            let extra = w.ring.len().saturating_sub(LOG_KEEP);
            w.ring.drain(..extra);
            let mut at = 0;
            while at < data.len() {
                match stdio::write(Output::Stdout, &data[at..]) {
                    Ok(n) => at += n,
                    Err(_) => break,
                }
            }
        }
    }

    /// Requests waiting on control connection `i`, and whether the client
    /// has gone.
    fn control_requests(&mut self, i: usize) -> (Vec<Request>, bool) {
        let mut out = Vec::new();
        let Some(Some(conn)) = self.controls.get(i).copied() else {
            return (out, true);
        };
        loop {
            let mut handles = [0; 1];
            match sys::channel_recv(conn, &mut self.scratch, &mut handles, 1) {
                Ok(got) => {
                    let h = (got.handles == 1).then_some(handles[0]);
                    out.push((got.call_id, self.scratch[..got.bytes].to_vec(), h));
                }
                Err(Error::ShouldWait | Error::TimedOut) => return (out, false),
                Err(_) => return (out, true),
            }
        }
    }

    fn drop_control(&mut self, p: &mut VrosPlatform, i: usize) {
        if let Some(slot) = self.controls.get_mut(i)
            && let Some(h) = slot.take()
        {
            p.unwatch(KEY_CONTROL + i as u64);
            let _ = sys::handle_close(h);
        }
    }

    /// The window a target names (only apps the shell started).
    fn window_of(&self, target: &Target, model: &Model) -> Result<WinId, (Fail, String)> {
        let found = match target {
            Target::App { task, name, nth } => model.resolve(*task, name, *nth),
            Target::Pid(pid) => self
                .windows
                .iter()
                .find(|(_, w)| w.pid == *pid)
                .map(|(&id, _)| id),
        };
        match (found, target) {
            (Some(id), _) if self.windows.contains_key(&id) => Ok(id),
            (_, Target::Pid(pid)) => Err((
                Fail::Denied,
                format!("pid {pid} is not an app the shell started"),
            )),
            _ => Err((Fail::NotFound, format!("no app {target}"))),
        }
    }

    /// Task `n`'s account (made now if it has none yet).
    fn task_account(&mut self, n: u32, model: &Model) -> Result<Handle, (Fail, String)> {
        if n == 0 || n as usize > model.tasks.len() {
            return Err((Fail::NotFound, format!("no task {n}")));
        }
        self.account(n as usize - 1).ok_or((
            Fail::Failed,
            String::from("the shell may not make accounts"),
        ))
    }

    fn proc(&mut self, verb: Verb, target: &Target, model: &Model) -> Answer {
        if verb == Verb::Why {
            let pid = match (target, self.window_of(target, model)) {
                (Target::Pid(pid), _) => *pid,
                (_, Ok(win)) => self.windows[&win].pid,
                (_, Err(e)) => return Err(e),
            };
            let view = self
                .inspect
                .ok_or((Fail::Unsupported, "no inspect capability".into()))?;
            return vros_inspect::why(view, pid).map_err(|e| (Fail::NotFound, e));
        }
        let win = self.window_of(target, model)?;
        if verb == Verb::Log {
            self.read_log(win);
        }
        let w = &self.windows[&win];
        let failed = |e: Error| (Fail::Failed, format!("{e:?}"));
        match verb {
            Verb::Stop => {
                let n = sys::account_kill(w.account, -1).map_err(failed)?;
                Ok(format!("{target}: {n} process(es) ended"))
            }
            Verb::Pause | Verb::Resume => {
                sys::account_suspend(w.account, verb == Verb::Pause).map_err(failed)?;
                Ok(String::new())
            }
            Verb::Log => {
                let (a, b) = w.ring.as_slices();
                let mut all = Vec::from(a);
                all.extend_from_slice(b);
                let mut from = all.len().saturating_sub(LOG_ANSWER);
                if from > 0
                    && let Some(nl) = all[from..].iter().position(|&c| c == b'\n')
                {
                    from += nl + 1;
                }
                Ok(String::from(
                    String::from_utf8_lossy(&all[from..]).trim_end(),
                ))
            }
            Verb::Why => unreachable!("answered above"),
        }
    }

    /// Changes account `account`'s limits with `f`.
    fn limit(account: Handle, f: impl FnOnce(&mut AccountLimits)) -> Answer {
        let failed = |e: Error| (Fail::Failed, format!("{e:?}"));
        let mut l = sys::account_stats(account).map_err(failed)?.limits;
        f(&mut l);
        sys::account_set_limits(account, &l).map_err(failed)?;
        Ok(String::new())
    }

    /// Asks the supervisor `request` + `name`.
    fn ask_supervisor(&self, request: &[u8], name: &str) -> Answer {
        let ch = self.supervisor.ok_or((
            Fail::Unsupported,
            String::from("this shell has no supervisor capability"),
        ))?;
        let mut buf = alloc::vec![0u8; superproto::LOG_ANSWER + 1024];
        let len = request.len() + name.len();
        if len > 256 {
            return Err((Fail::NotFound, String::from("no service by that name")));
        }
        buf[..request.len()].copy_from_slice(request);
        buf[request.len()..len].copy_from_slice(name.as_bytes());
        let got = sys::channel_call(ch, &mut buf, len, &mut [], 0, clock_ns() + 5_000_000_000)
            .map_err(|e| {
                (
                    Fail::Failed,
                    format!("the supervisor did not answer: {e:?}"),
                )
            })?;
        let reply = &buf[..got.bytes];
        let Some((status, text)) = reply.split_first_chunk::<4>() else {
            return Err((Fail::Failed, String::from("malformed answer")));
        };
        let text = String::from_utf8_lossy(text).into_owned();
        match Error::from_code(i32::from_le_bytes(*status)) {
            None => Ok(text),
            Some(Error::NotFound) => Err((Fail::NotFound, text)),
            Some(Error::AccessDenied) => Err((Fail::Denied, text)),
            Some(_) => Err((Fail::Failed, text)),
        }
    }

    /// A request to the store; its answer and the handles it carried.
    fn ask_store(
        &self,
        request: &[u8],
        handles: &[Handle],
    ) -> Result<(String, Vec<Handle>), (Fail, String)> {
        let ch = self.store.ok_or((
            Fail::Unsupported,
            String::from("this shell has no store (connect:store)"),
        ))?;
        let mut buf = alloc::vec![0u8; storeproto::REPLY_MAX + 64];
        if request.len() > 4096 {
            return Err((Fail::Failed, String::from("request too long")));
        }
        buf[..request.len()].copy_from_slice(request);
        let mut hs = [0 as Handle; 2];
        hs[..handles.len()].copy_from_slice(handles);
        // Fetching packages takes a while: the shell waits, as for vros
        // copy.
        let got = sys::channel_call(
            ch,
            &mut buf,
            request.len(),
            &mut hs[..handles.len().max(1)],
            handles.len(),
            clock_ns() + 300_000_000_000,
        )
        .map_err(|e| (Fail::Failed, format!("the store did not answer: {e:?}")))?;
        let got_handles = hs[..got.handles].to_vec();
        let reply = &buf[..got.bytes];
        let Some((status, text)) = reply.split_first_chunk::<4>() else {
            return Err((Fail::Failed, String::from("malformed answer")));
        };
        let text = String::from_utf8_lossy(text).into_owned();
        let fail = match Error::from_code(i32::from_le_bytes(*status)) {
            None => return Ok((text, got_handles)),
            Some(Error::NotFound) => Fail::NotFound,
            Some(Error::AccessDenied) => Fail::Denied,
            Some(_) => Fail::Failed,
        };
        for h in got_handles {
            let _ = sys::handle_close(h);
        }
        Err((fail, text))
    }

    /// `vros generations` as a table.
    fn generations(&self) -> Answer {
        let list = self.ask_store(storeproto::GENERATIONS, &[])?.0;
        let mut out = String::from("GEN  STATE    PACKAGES");
        for line in list.lines() {
            let mut f = line.splitn(4, ' ');
            match (f.next(), f.next(), f.next(), f.next()) {
                (Some(n), Some(cur), Some(good), Some(pkgs)) if n.parse::<u32>().is_ok() => {
                    let state = match (cur, good) {
                        ("current", "good") => "current",
                        ("current", _) => "current?",
                        (_, "good") => "good",
                        _ => "",
                    };
                    out.push_str(&format!("\n{n:>3}  {state:<8} {pkgs}"));
                }
                _ => return Ok(String::from(list.as_str())),
            }
        }
        out.push_str("\n(current? = not yet known to start well)");
        // What the bootloader started (M15): the kernel passes it on.
        let mut b = [0u8; vros_rt::BootRecord::SIZE];
        if let Ok(n) = sys::object_inspect(vros_rt::startup::PROCESS, vros_rt::topic::BOOT, &mut b)
            && n == b.len()
        {
            let r = vros_rt::BootRecord::decode(&b);
            out.push_str(&match (r.generation, r.base_str()) {
                (0, _) => String::from("\n(running now: the boot partition's system)"),
                (n, "") => format!("\n(running now: generation {n}, the boot partition's base)"),
                (n, base) => format!("\n(running now: generation {n}, {base})"),
            });
        }
        Ok(out)
    }

    /// An installed app's program, runnable (the store's `exec`), its
    /// length, where it comes from (for its provenance) and the
    /// capabilities to give: a window's (`display`, `app`, `boot-archive`
    /// for fonts and theme) and its package's approved permissions.
    fn store_program(&mut self, app: &str) -> Result<StoreProgram, &'static str> {
        let (text, handles) = self
            .ask_store(format!("exec {app}").as_bytes(), &[])
            .map_err(|_| "the store did not give its program")?;
        let Some(&image) = handles.first() else {
            return Err("the store sent no program");
        };
        // package version generation unsigned length permissions
        let f: Vec<&str> = text.split(' ').collect();
        let [package, version, generation, unsigned, len, perms] = f[..] else {
            let _ = sys::handle_close(image);
            return Err("malformed answer from the store");
        };
        let mut caps: Vec<String> = ["display", "app", "boot-archive"]
            .map(String::from)
            .to_vec();
        caps.extend(
            perms
                .split(',')
                .filter(|p| !matches!(*p, "-" | "display"))
                .map(String::from),
        );
        let what = format!(
            "{package} {version} from the store (generation {generation}{})",
            if unsigned == "1" { ", unsigned" } else { "" }
        );
        Ok((image, len.parse().unwrap_or(0), Some(what), caps))
    }

    /// The installed apps that have a window (permission `display`), for
    /// Command (M16).
    fn store_apps(&mut self) -> Vec<App> {
        let Ok((text, _)) = self.ask_store(storeproto::APPS, &[]) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.splitn(5, '\t').collect();
                let [name, _package, _version, perms, description] = f[..] else {
                    return None;
                };
                perms.split(',').any(|p| p == "display").then(|| App {
                    name: name.into(),
                    description: description.into(),
                    image: String::new(),
                    capabilities: Vec::new(),
                    store: true,
                })
            })
            .collect()
    }

    /// `vros exec APP ARGS`: the store makes the app's program runnable;
    /// it runs in an account of its own below the shell's with the
    /// permissions approved for its package, and the answer is what it
    /// printed and why it ran.
    fn run_installed(&mut self, app: &str, args: &[String]) -> Answer {
        let failed = |why: &str| Err((Fail::Failed, format!("{app}: {why}")));
        let (text, handles) = self.ask_store(format!("exec {app}").as_bytes(), &[])?;
        let Some(&image) = handles.first() else {
            return failed("the store sent no program");
        };
        // package version generation unsigned length permissions
        let f: Vec<&str> = text.split(' ').collect();
        let [package, version, generation, unsigned, len, perms] = f[..] else {
            let _ = sys::handle_close(image);
            return failed("malformed answer from the store");
        };
        let image_len: u64 = len.parse().unwrap_or(0);
        let reason = format!(
            "{package} {version} from the store (generation {generation}{})",
            if unsigned == "1" { ", unsigned" } else { "" }
        );
        let close_all = |hs: &[Option<Handle>]| {
            for h in hs.iter().flatten() {
                let _ = sys::handle_close(*h);
            }
        };
        let Some(parent) = self.spawn else {
            close_all(&[Some(image)]);
            return failed("no account to run it in");
        };
        let Ok(account) = sys::account_create(parent, app) else {
            close_all(&[Some(image)]);
            return failed("cannot make its account");
        };
        let mut home = None;
        let mut network = None;
        let mut programs = None;
        let mut caps: Vec<(&str, Handle)> = Vec::new();
        let mut not_given = Vec::new();
        for perm in perms.split(',').filter(|p| *p != "-") {
            match perm {
                "home" => home = home_directory(),
                "network" => network = vros_rt::net::open_for(app.as_bytes()).ok(),
                "spawn" => programs = sys::account_create(account, "programs").ok(),
                "inspect" => match self.inspect {
                    Some(h) => caps.push(("inspect", h)),
                    None => not_given.push(perm),
                },
                other => not_given.push(other),
            }
        }
        if !not_given.is_empty() {
            println!(
                "shell: {app}: {} not given to a program without a window",
                not_given.join(", ")
            );
        }
        let Ok((out, out_theirs)) = sys::channel_create() else {
            close_all(&[Some(image), Some(account), home, network, programs]);
            return failed("no channel");
        };
        let mut argv: Vec<&[u8]> = alloc::vec![app.as_bytes()];
        argv.extend(args.iter().map(|a| a.as_bytes()));
        let s = Spawn {
            image,
            image_len,
            account,
            name: app.as_bytes(),
            reason: reason.as_bytes(),
            args: &argv,
            env: &[],
            stdio: [
                Stdio::Null,
                Stdio::Channel(out_theirs),
                Stdio::Channel(out_theirs),
            ],
            namespace: home,
            spawn_account: programs,
            network,
            extra: &[],
            intent: self.intent,
        };
        let started = process::spawn_with_caps(&s, &caps);
        close_all(&[Some(image), Some(out_theirs), home, network, programs]);
        if let Some(i) = self.intent.take() {
            let _ = sys::handle_close(i);
        }
        let process = match started {
            Ok(p) => p,
            Err(e) => {
                close_all(&[Some(out), Some(account)]);
                return failed(&format!("did not start: {e:?}"));
            }
        };
        let pid = sys::process_record(process).map_or(0, |r| r.pid);
        let why = sys::provenance(process)
            .map(|p| String::from(p.reason_str()))
            .unwrap_or_default();
        println!("shell: {app} (pid {pid}): {why}");
        let deadline = clock_ns() + 60_000_000_000;
        let mut printed = Vec::new();
        loop {
            match sys::channel_recv(out, &mut self.scratch, &mut [], 1) {
                Ok(got) => {
                    printed.extend_from_slice(&self.scratch[..got.bytes]);
                    continue;
                }
                Err(Error::ShouldWait | Error::TimedOut) => {}
                Err(_) => break,
            }
            if clock_ns() >= deadline {
                let _ = sys::process_kill(process, -1);
                printed.extend_from_slice(b"\n(stopped after 60 s)");
                break;
            }
            let _ = sys::object_wait_one(out, signal::READABLE | signal::PEER_CLOSED, deadline);
        }
        let _ = sys::object_wait_one(process, signal::TERMINATED, clock_ns() + 1_000_000_000);
        let record = sys::process_record(process).unwrap_or_default();
        // What it was refused (a permission it was not given): the
        // kernel's record, not the program's word.
        let mut ring = alloc::vec![0u8; 16 * vros_rt::Denial::SIZE];
        let denied: Vec<String> = sys::object_inspect(process, topic::DENIALS, &mut ring)
            .map(|len| {
                ring[..len]
                    .as_chunks::<{ vros_rt::Denial::SIZE }>()
                    .0
                    .iter()
                    .map(|b| {
                        let d = vros_rt::Denial::decode(b);
                        match vros_rt::absent::name(d.handle) {
                            Some(cap) => format!("call {} without {cap}", d.call),
                            None => format!("call {} on handle {}", d.call, d.handle),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        close_all(&[Some(out), Some(process), Some(account)]);
        let mut text = String::from(String::from_utf8_lossy(&printed).trim_end());
        text.push_str(&format!(
            "\nwhy: pid {pid}: {why}; exit {}{}",
            record.exit_code,
            if denied.is_empty() {
                String::new()
            } else {
                format!("; refused: {}", denied.join(", "))
            }
        ));
        if record.exit_code == 0 {
            Ok(text)
        } else {
            Err((Fail::Failed, text))
        }
    }

    /// `vros svc list`: the supervisor's services as a table.
    fn service_table(&self) -> Answer {
        let list = self.ask_supervisor(superproto::SERVICES, "")?;
        let mut out = String::from("SERVICE      STATE      PID  RESTARTS  DEPENDS");
        for line in list.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            if let [name, state, pid, restarts, depends] = f[..] {
                out.push_str(&format!(
                    "\n{name:<12} {state:<8} {pid:>5} {restarts:>9}  {depends}"
                ));
            }
        }
        Ok(out)
    }

    /// Runs `f` on the connection to `audio` (the shell sees every stream
    /// and sets any volume).
    fn audio(f: impl FnOnce(Handle) -> Result<String, Error>) -> Answer {
        let Some(ch) = env::capability("connect:audio") else {
            return Err((
                Fail::Denied,
                "the shell was not given a connection to audio".into(),
            ));
        };
        f(ch).map_err(|e| match e {
            Error::NotFound => (Fail::Failed, "no such stream".into()),
            e => (Fail::Failed, format!("audio: {e:?}")),
        })
    }

    /// The network panel, from `net` (the shell sees every program's
    /// sockets).
    fn net_status(&self) -> Answer {
        use vros_rt::netproto::sock::{DATA_MAX, HEAD, Head, op};
        let mut buf = alloc::vec![0u8; HEAD + DATA_MAX];
        let head = Head {
            op: op::STATUS,
            ..Head::default()
        };
        match vros_rt::net::call(&mut buf, &head, 0) {
            Ok(r) => Ok(String::from_utf8_lossy(&buf[r]).trim_end().into()),
            Err(Error::AccessDenied) => Err((
                Fail::Denied,
                "the shell was not given the network capability".into(),
            )),
            Err(e) => Err((Fail::Failed, format!("net: {e:?}"))),
        }
    }

    /// What the Lens shows: each window's app (and what it started), each
    /// task, and the processes without a window, with CPU shares since
    /// the last call.
    fn facts(&mut self, model: &Model) -> Facts {
        let now = clock_ns();
        let interval = now.saturating_sub(self.last_facts_ns).max(1);
        self.last_facts_ns = now;
        let mut account_cpu = BTreeMap::new();
        let mut pid_cpu = BTreeMap::new();
        let share = |map: &mut BTreeMap<u64, u64>, last: &BTreeMap<u64, u64>, id: u64, cpu: u64| {
            map.insert(id, cpu);
            let used = cpu.saturating_sub(last.get(&id).copied().unwrap_or(cpu));
            (used * 1000 / interval) as u32
        };
        let mut facts = Facts {
            cpus: vros_rt::thread::cpus() as u32,
            ..Facts::default()
        };
        let mut records = [vros_rt::ProcessRecord::default(); 32];
        for (&id, w) in &self.windows {
            let Ok(st) = sys::account_stats(w.account) else {
                continue;
            };
            let l = st.limits;
            let mut a = Annotation {
                pid: w.pid,
                cause: String::from(vros_inspect::cause_name(
                    sys::process_record(w.process).map_or(0, |r| r.cause),
                )),
                usage: Usage {
                    cpu_permille: share(&mut account_cpu, &self.last_account_cpu, st.id, st.cpu_ns),
                    memory: st.committed,
                },
                limit: (l.cpu_budget_ns != 0)
                    .then(|| (l.cpu_budget_ns * 1000 / l.cpu_period_ns.max(1)) as u32),
                limits: limits_of(&st),
                paused: st.suspended != 0,
                background: l.class == class::BACKGROUND,
                children: Vec::new(),
            };
            let n = sys::account_processes(w.account, &mut records).unwrap_or(0);
            for r in records[..n.min(records.len())]
                .iter()
                .filter(|r| r.state == vros_rt::state::RUNNING && r.pid != w.pid)
                .take(3)
            {
                let cpu = share(&mut pid_cpu, &self.last_pid_cpu, r.pid, r.cpu_ns);
                a.children.push((String::from(r.name_str()), r.pid, cpu));
            }
            facts.windows.insert(id, a);
        }
        // Tasks, and which processes they hold.
        let mut in_tasks = Vec::new();
        for i in 0..model.tasks.len() {
            let Some(Some(account)) = self.accounts.get(i).copied() else {
                facts.tasks.push(Usage::default());
                continue;
            };
            let Ok(st) = sys::account_stats(account) else {
                facts.tasks.push(Usage::default());
                continue;
            };
            facts.tasks.push(Usage {
                cpu_permille: share(&mut account_cpu, &self.last_account_cpu, st.id, st.cpu_ns),
                memory: st.committed,
            });
            let n = sys::account_processes(account, &mut records).unwrap_or(0);
            in_tasks.extend(records[..n.min(records.len())].iter().map(|r| r.pid));
        }
        // The ground: everything else the shell can see.
        let services: Vec<String> = self
            .ask_supervisor(superproto::SERVICES, "")
            .map(|list| {
                list.lines()
                    .filter_map(|l| l.split(' ').next().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(view) = self.inspect
            && let Ok(all) = vros_inspect::processes(view)
        {
            // Every account's counts and limits, to show a service's own.
            let mut accounts = alloc::vec![vros_rt::AccountStats::default(); 64];
            let n = sys::account_list(view, &mut accounts).unwrap_or(0);
            accounts.truncate(n.min(64));
            for r in all
                .iter()
                .filter(|r| r.state == vros_rt::state::RUNNING && !in_tasks.contains(&r.pid))
            {
                let name = String::from(r.name_str());
                facts.ground.push(Ground {
                    service: services.contains(&name),
                    usage: Usage {
                        cpu_permille: share(&mut pid_cpu, &self.last_pid_cpu, r.pid, r.cpu_ns),
                        memory: r.memory,
                    },
                    name,
                    pid: r.pid,
                    limits: accounts.iter().find(|a| a.id == r.account).map(limits_of),
                });
            }
        }
        self.last_account_cpu = account_cpu;
        self.last_pid_cpu = pid_cpu;
        facts
    }

    /// What accounts' limits refused since the last look, as notifications:
    /// who it is from and the text. One for an account and kind a minute.
    fn refusals(&mut self, model: &Model) -> Vec<(String, String)> {
        const AGAIN_NS: u64 = 60_000_000_000;
        let Some(view) = self.inspect else {
            return Vec::new();
        };
        let mut records = [vros_rt::Refusal::default(); 16];
        let n = match sys::account_refusals(view, &mut records) {
            Ok(n) => n,
            Err(e) => {
                // Said once: without this, limits refuse in silence.
                if self.refusals_seen != u64::MAX {
                    self.refusals_seen = u64::MAX;
                    println!("shell: refusals by limits cannot be read: {e:?}");
                }
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        let seen = self.refusals_seen;
        for r in records[..n].iter().filter(|r| r.time_ns > seen) {
            self.refusals_seen = self.refusals_seen.max(r.time_ns);
            let key = (r.account, r.kind);
            if self
                .refusal_noted
                .get(&key)
                .is_some_and(|&at| r.time_ns < at + AGAIN_NS)
            {
                continue;
            }
            self.refusal_noted
                .retain(|_, at| r.time_ns < *at + AGAIN_NS);
            self.refusal_noted.insert(key, r.time_ns);
            let is =
                |account: Handle| sys::account_stats(account).is_ok_and(|st| st.id == r.account);
            let window = self
                .windows
                .iter()
                .find(|(_, w)| is(w.account))
                .and_then(|(&id, _)| vros_shell::lens::target(model, id));
            let task = self.accounts.iter().position(|a| a.is_some_and(is));
            let name = String::from(r.name_str());
            let (from, line) = match (window, task) {
                (Some(t), _) => (format!("{t}"), Some(format!("vros proc limit {t}"))),
                (None, Some(i)) => (
                    format!("task {}", i + 1),
                    Some(format!("vros task limit {}", i + 1)),
                ),
                (None, None) => (name.clone(), None),
            };
            let raise = match &line {
                Some(l) => Raise::Line(l),
                None if self
                    .ask_supervisor(superproto::SERVICES, "")
                    .is_ok_and(|list| list.lines().any(|l| l.split(' ').next() == Some(&name))) =>
                {
                    Raise::Manifest
                }
                None => Raise::Unknown,
            };
            out.push((
                from,
                vros_shell::lens::refusal_text(r.kind, r.limit, r.wanted, r.count, raise),
            ));
        }
        out
    }

    /// `vros ps`: the apps the shell started, by task.
    fn ps(&mut self, model: &Model) -> Answer {
        let all = (1u64 << vros_rt::thread::cpus().min(64)).wrapping_sub(1);
        let mut out =
            String::from("TARGET               PID   CPU ms  LIMIT   CPUS   CLASS       STATE");
        for (t, task) in model.tasks.iter().enumerate() {
            let mut ids: Vec<WinId> = task.windows.iter().map(|w| w.id).collect();
            ids.sort_unstable();
            for id in ids {
                let (Some(w), Some((tn, app, nth))) = (self.windows.get(&id), model.target_of(id))
                else {
                    continue;
                };
                let target = Target::App {
                    task: tn,
                    name: app,
                    nth,
                };
                let Ok(st) = sys::account_stats(w.account) else {
                    continue;
                };
                let l = st.limits;
                let limit = if l.cpu_budget_ns == 0 {
                    String::from("-")
                } else {
                    let permille = l.cpu_budget_ns * 1000 / l.cpu_period_ns.max(1);
                    format!("{}.{}%", permille / 10, permille % 10)
                };
                let cpus = if l.affinity & all == all {
                    String::from("all")
                } else {
                    vros_command::print_cpus(l.affinity & all)
                };
                out.push_str(&format!(
                    "\n{:<20} {:>4} {:>8}  {:<7} {:<6} {:<11} {}",
                    format!("{target}"),
                    w.pid,
                    st.cpu_ns / 1_000_000,
                    limit,
                    cpus,
                    if l.class == class::BACKGROUND {
                        "background"
                    } else {
                        "fair"
                    },
                    if st.suspended != 0 {
                        "paused"
                    } else {
                        "running"
                    }
                ));
            }
            let _ = t;
        }
        out.push_str(&format!("\nat {} ms", clock_ns() / 1_000_000));
        Ok(out)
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

impl Apps {
    /// Theme `name`'s `theme.toml` and wallpaper: installed
    /// (`/volume/themes/<name>/`) first, else the boot archive's.
    fn read_theme(&self, name: &str) -> Result<ThemeFiles, (Fail, String)> {
        let installed = format!("volume/themes/{name}");
        let from_volume = read_file(&format!("{installed}/theme.toml")).ok();
        let (text, dir): (&'static [u8], String) = match from_volume {
            Some(t) => (t.leak(), installed),
            None => {
                let dir = format!("themes/{name}");
                match file(&self.archive, &format!("{dir}/theme.toml")) {
                    Some(t) => (t, dir),
                    None => {
                        return Err((Fail::NotFound, format!("no theme {name} (vros theme list)")));
                    }
                }
            }
        };
        let tokens = Tokens::from_toml(core::str::from_utf8(text).unwrap_or(""))
            .map_err(|e| (Fail::Failed, format!("theme {name}: theme.toml: {e}")))?;
        let wallpaper = match &tokens.wallpaper {
            None => None,
            Some(w) => {
                let path = format!("{dir}/{}", w.file);
                let data: Option<&'static [u8]> = if dir.starts_with("volume/") {
                    read_file(&path).ok().map(|d| &*d.leak())
                } else {
                    file(&self.archive, &path)
                };
                match data.filter(|d| vros_shell::qoi_size(d).is_some()) {
                    Some(d) => Some(d),
                    None => {
                        return Err((
                            Fail::Failed,
                            format!(
                                "theme {name}: wallpaper {path} missing or not QOI (install it with vros theme install)"
                            ),
                        ));
                    }
                }
            }
        };
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for sub in ["icons", "apps"] {
            let at = format!("{dir}/{sub}/");
            if dir.starts_with("volume/") {
                for e in list_dir(&format!("/{dir}/{sub}")).unwrap_or_default() {
                    if let (false, Ok(d)) = (e.dir, read_file(&format!("{at}{}", e.name))) {
                        files.push((format!("{sub}/{}", e.name), d));
                    }
                }
            } else {
                for f in self.archive.files() {
                    if let Some(rest) = f.path.strip_prefix(at.as_bytes()) {
                        let rest = String::from_utf8_lossy(rest);
                        files.push((format!("{sub}/{rest}"), f.data.into()));
                    }
                }
            }
        }
        let mut entries: Vec<(&str, u16, &[u8])> = alloc::vec![("theme.toml", 0, text)];
        entries.extend(files.iter().map(|(n, d)| (n.as_str(), 0, d.as_slice())));
        entries.sort_by_key(|e| e.0.as_bytes());
        entries.dedup_by_key(|e| e.0);
        let mut package = alloc::vec![0; vros_archive::built_len(&entries)];
        let n = vros_archive::write(&entries, &mut package)
            .map_err(|e| (Fail::Failed, format!("theme {name}: package: {e:?}")))?;
        package.truncate(n);
        let (mo, package) = shared(&package)
            .map_err(|e| (Fail::Failed, format!("theme {name}: package: {e:?}")))?;
        println!(
            "shell: theme {name}: {} icon(s), package {} KiB",
            files.len(),
            package.len() / 1024
        );
        Ok(ThemeFiles {
            text,
            wallpaper,
            package,
            mo,
        })
    }

    /// The themes there are, the one in use marked.
    fn theme_list(&self) -> String {
        let mut names: Vec<(String, &str)> = self
            .archive
            .list(b"themes")
            .filter(|e| e.dir)
            .map(|e| (String::from_utf8_lossy(e.name).into_owned(), "built in"))
            .collect();
        for e in list_dir("/volume/themes").unwrap_or_default() {
            if !e.dir {
                continue;
            }
            match names.iter_mut().find(|(n, _)| *n == e.name) {
                Some(n) => n.1 = "installed, replaces the built-in one",
                None => names.push((e.name, "installed")),
            }
        }
        names.sort();
        let lines: Vec<String> = names
            .iter()
            .map(|(n, from)| {
                let mark = if *n == self.theme_name { "* " } else { "  " };
                format!("{mark}{n} ({from})")
            })
            .collect();
        lines.join("\n")
    }

    /// Runs `bin/theme <verb> <dir>` (a std program) with the shell's
    /// namespace and answers with what it printed.
    fn run_theme(&mut self, verb: &[u8], dir: &str) -> Answer {
        let failed = |why: &str| Err((Fail::Failed, format!("theme: {why}")));
        let Some(Node::File(f)) = self.archive.lookup(b"bin/theme") else {
            return failed("bin/theme is not in the boot archive");
        };
        let Some(parent) = self.spawn else {
            return failed("no account to run it in");
        };
        let Ok(account) = sys::account_create(parent, "theme") else {
            return failed("cannot make its account");
        };
        let Ok(image) = sys::mo_copy(self.archive_mo, f.offset as u64, f.data.len() as u64) else {
            let _ = sys::handle_close(account);
            return failed("cannot copy its program");
        };
        let Ok((out, out_theirs)) = sys::channel_create() else {
            let _ = sys::handle_close(account);
            let _ = sys::handle_close(image);
            return failed("no channel");
        };
        let root = vros_rt::fs::connect_at(b"").ok();
        let s = Spawn {
            image,
            image_len: f.data.len() as u64,
            account,
            name: b"theme",
            reason: b"vros theme",
            args: &[b"theme", verb, dir.as_bytes()],
            env: &[],
            stdio: [
                Stdio::Null,
                Stdio::Channel(out_theirs),
                Stdio::Channel(out_theirs),
            ],
            namespace: root,
            spawn_account: None,
            network: None,
            extra: &[],
            intent: None,
        };
        let started = process::spawn_with_caps(&s, &[]);
        for h in [Some(image), Some(out_theirs), root].into_iter().flatten() {
            let _ = sys::handle_close(h);
        }
        let process = match started {
            Ok(p) => p,
            Err(e) => {
                let _ = sys::handle_close(out);
                let _ = sys::handle_close(account);
                return failed(&format!("did not start: {e:?}"));
            }
        };
        // Its output until it ends (decoding a 5120 x 2880 wallpaper takes
        // a few seconds; the shell waits, as for vros copy).
        let deadline = clock_ns() + 120_000_000_000;
        let mut text = Vec::new();
        loop {
            match sys::channel_recv(out, &mut self.scratch, &mut [], 1) {
                Ok(got) => {
                    text.extend_from_slice(&self.scratch[..got.bytes]);
                    continue;
                }
                Err(Error::ShouldWait | Error::TimedOut) => {}
                Err(_) => break,
            }
            if clock_ns() >= deadline {
                let _ = sys::process_kill(process, -1);
                text.extend_from_slice(b"\n(stopped after 120 s)");
                break;
            }
            let _ = sys::object_wait_one(out, signal::READABLE | signal::PEER_CLOSED, deadline);
        }
        let _ = sys::object_wait_one(process, signal::TERMINATED, clock_ns() + 1_000_000_000);
        let code = sys::process_record(process).map_or(-1, |r| r.exit_code);
        for h in [out, process, account] {
            let _ = sys::handle_close(h);
        }
        let text = String::from(String::from_utf8_lossy(&text).trim_end());
        if code == 0 {
            Ok(text)
        } else {
            Err((Fail::Failed, text))
        }
    }
}

/// A theme as read: `theme.toml`, its wallpaper (QOI) and the package
/// sent to apps (`theme.toml`, `icons/`, `apps/` as a `vros-archive`).
#[derive(Clone, Copy)]
struct ThemeFiles {
    text: &'static [u8],
    wallpaper: Option<&'static [u8]>,
    package: &'static [u8],
    /// The package's memory object (what apps get a handle to).
    mo: Handle,
}

/// The whole of file `path` (from the namespace's root).
fn read_file(path: &str) -> Result<Vec<u8>, Error> {
    use vros_rt::fs::{Opened, close, open_file, read_at};
    use vros_rt::fsproto::{DATA_MAX, kind};
    let (stat, opened) = open_file(path.trim_start_matches('/').as_bytes(), 0)?;
    if stat.kind == kind::DIR {
        return Err(Error::IsADirectory);
    }
    let size = stat.size as usize;
    let mut out = alloc::vec![0u8; size];
    let result = match &opened {
        Opened::Object(mo) => sys::mo_read(*mo, 0, &mut out),
        Opened::Session(s) => {
            let mut buf = alloc::vec![0u8; DATA_MAX + 4];
            let mut at = 0;
            loop {
                if at >= size {
                    break Ok(());
                }
                match read_at(*s, at as u64, &mut buf) {
                    Ok(0) => break Err(Error::IoError),
                    Ok(n) => {
                        let n = n.min(size - at);
                        out[at..at + n].copy_from_slice(&buf[..n]);
                        at += n;
                    }
                    Err(e) => break Err(e),
                }
            }
        }
    };
    match opened {
        Opened::Session(s) => {
            let _ = close(s);
        }
        Opened::Object(mo) => {
            let _ = sys::handle_close(mo);
        }
    }
    result.map(|()| out)
}

impl Apps {
    /// The password's record, read from its file once the volume is
    /// there (and kept: only `vros password` changes it).
    fn password(&mut self) -> Option<vros_password::Record> {
        if let Some(known) = &self.password {
            return known.clone();
        }
        let record = match read_file(vros_password::FILE) {
            Ok(bytes) => {
                let record = vros_password::Record::parse(&String::from_utf8_lossy(&bytes));
                if record.is_none() {
                    println!(
                        "shell: {} is not a password record: no password is set",
                        vros_password::FILE
                    );
                }
                record
            }
            // No volume yet: asked again later.
            Err(Error::NotFound) if vros_rt::fs::stat(b"volume").is_err() => return None,
            Err(_) => None,
        };
        self.password = Some(record.clone());
        record
    }
}

impl Host for Apps {
    fn launch(&mut self, app: &App, task: usize, win: WinId, args: &[String]) -> bool {
        match self.start(app, task, win, args) {
            Ok(w) => {
                println!(
                    "shell: started {} as window {} in task {} (pid {})",
                    app.name,
                    win.0,
                    task + 1,
                    w.pid
                );
                send_theme(w.channel, self.theme);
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
            delta: 0,
        };
        let mut b = [0u8; Record::SIZE];
        r.encode(&mut b);
        send(w.channel, appproto::KEY, &b);
    }

    fn pointer(&mut self, win: WinId, at: &PointerAt) {
        let Some(w) = self.windows.get(&win) else {
            return;
        };
        let mut b = [0u8; appproto::pointer::SIZE];
        b[0] = at.kind;
        b[1] = at.button;
        b[2] = at.modifiers;
        b[4..8].copy_from_slice(&at.x.to_le_bytes());
        b[8..12].copy_from_slice(&at.y.to_le_bytes());
        b[12..16].copy_from_slice(&at.dy.to_le_bytes());
        send(w.channel, appproto::POINTER, &b);
    }

    fn close(&mut self, win: WinId) {
        if let Some(w) = self.windows.get(&win) {
            send(w.channel, appproto::CLOSE, &[]);
        }
    }

    fn task_removed(&mut self, task: usize) -> bool {
        let Some(slot) = self.accounts.get(task).copied() else {
            return true;
        };
        if let Some(account) = slot {
            if sys::account_stats(account).is_ok_and(|st| st.processes > 0) {
                return false;
            }
            let _ = sys::handle_close(account);
        }
        self.accounts.remove(task);
        true
    }

    fn arrange(&mut self, win: WinId, a: Arrange) {
        if let Some(w) = self.windows.get_mut(&win) {
            w.want = Some(a);
        }
    }

    fn system(&mut self, cmd: &Command, model: &Model) -> Answer {
        let failed = |e: Error| (Fail::Failed, format!("{e:?}"));
        use vros_command::Limit;
        // Sets one limit of an account. A CPU limit answers nothing (as
        // since M7); the others answer the account's counts beside its
        // limits, so what is used against the new number shows at once.
        let set = |account: Handle, limit: Limit| -> Answer {
            Self::limit(account, |l: &mut AccountLimits| match limit {
                Limit::Cpu(permille) => {
                    l.cpu_period_ns = LIMIT_PERIOD_NS;
                    l.cpu_budget_ns = u64::from(permille) * LIMIT_PERIOD_NS / 1000;
                }
                Limit::Memory(mib) => l.memory_commit = mib << 20,
                Limit::Handles(n) => l.handles = n,
                Limit::Threads(n) => l.threads = n,
                Limit::Processes(n) => l.processes = n,
            })?;
            Ok(match (limit, sys::account_stats(account)) {
                (Limit::Cpu(_), _) | (_, Err(_)) => String::new(),
                (_, Ok(st)) => limits_of(&st).line(),
            })
        };
        match cmd {
            Command::TaskStop(n) => {
                let account = self.task_account(*n, model)?;
                let ended = sys::account_kill(account, -1).map_err(failed)?;
                // Wait (briefly) until they are gone, and say how many are
                // left.
                let deadline = clock_ns() + 2_000_000_000;
                let left = loop {
                    let left = sys::account_stats(account).map_or(0, |st| st.processes);
                    if left == 0 || clock_ns() >= deadline {
                        break left;
                    }
                    if let Ok(t) = sys::timer_create() {
                        let _ = sys::timer_set(t, clock_ns() + 5_000_000, 0);
                        let _ = sys::object_wait_one(t, signal::SIGNALED, deadline);
                        let _ = sys::handle_close(t);
                    }
                };
                Ok(format!("task {n}: {ended} process(es) ended, {left} left"))
            }
            Command::TaskLimit { task, limit } => {
                let account = self.task_account(*task, model)?;
                set(account, *limit)
            }
            Command::Proc(verb, target) => self.proc(*verb, target, model),
            Command::Limit { target, limit } => {
                let win = self.window_of(target, model)?;
                set(self.windows[&win].account, *limit)
            }
            Command::Pin { target, cpus } => {
                let all = (1u64 << vros_rt::thread::cpus().min(64)).wrapping_sub(1);
                if cpus & all == 0 {
                    return Err((
                        Fail::NotFound,
                        format!("no such CPU (this machine has {})", vros_rt::thread::cpus()),
                    ));
                }
                let win = self.window_of(target, model)?;
                Self::limit(self.windows[&win].account, |l| l.affinity = cpus & all)
            }
            Command::Class { target, background } => {
                let win = self.window_of(target, model)?;
                Self::limit(self.windows[&win].account, |l| {
                    l.class = if *background {
                        class::BACKGROUND
                    } else {
                        class::FAIR
                    }
                })
            }
            Command::Ps => self.ps(model),
            Command::SvcList => self.service_table(),
            Command::Net => self.net_status(),
            Command::Audio => Self::audio(|ch| {
                let mut out = alloc::vec![0u8; 4096];
                let n = vros_rt::audio::status(ch, &mut out)?;
                Ok(String::from_utf8_lossy(&out[..n]).trim_end().into())
            }),
            Command::AudioVolume { target, percent } => Self::audio(|ch| {
                vros_rt::audio::set_volume(ch, target, *percent)?;
                Ok(format!("{target}: volume {percent}%"))
            }),
            Command::Copy { from, to } => match copy_file(from, to) {
                Ok(bytes) => Ok(format!(
                    "copied {from} to {to} ({})",
                    vros_shell::command::size_text(bytes)
                )),
                Err(e) => Err((Fail::Failed, format!("cannot copy: {}", e.describe()))),
            },
            Command::Svc(verb, name) => {
                let request = match verb {
                    SvcVerb::On => superproto::ON,
                    SvcVerb::Off => superproto::OFF,
                    SvcVerb::Log => superproto::LOG,
                };
                self.ask_supervisor(request, name)
            }
            Command::Pkg(change) => {
                self.apps_changed = true;
                let mut request = Vec::from(storeproto::PLAN);
                request.extend_from_slice(change.request().as_bytes());
                self.ask_store(&request, &[]).map(|(t, _)| t)
            }
            Command::Approve => {
                // Only the key press that typed it can approve; a line from
                // a program carries none (serve_control drops it).
                let intent: Vec<Handle> = self.intent.take().into_iter().collect();
                self.apps_changed = true;
                let r = self.ask_store(storeproto::APPROVE, &intent).map(|(t, _)| t);
                for h in intent {
                    let _ = sys::handle_close(h);
                }
                r
            }
            Command::Generations => self.generations(),
            Command::Rollback(n) => {
                self.apps_changed = true;
                let request = match n {
                    Some(n) => format!("rollback {n}"),
                    None => String::from("rollback"),
                };
                self.ask_store(request.as_bytes(), &[]).map(|(t, _)| t)
            }
            Command::Gc => self.ask_store(storeproto::GC, &[]).map(|(t, _)| t),
            Command::Exec { app, args } => self.run_installed(app, args),
            Command::ThemeList => Ok(self.theme_list()),
            Command::ThemeCheck(dir) => self.run_theme(b"check", dir),
            Command::ThemeInstall(dir) => self.run_theme(b"install", dir),
            _ => Err((Fail::Unsupported, format!("{cmd}: not here"))),
        }
    }

    fn theme(&mut self, name: &str) -> Result<vros_shell::Theme, (Fail, String)> {
        let t = match self.loaded.get(name) {
            Some(&t) => t,
            None => {
                let t = self.read_theme(name)?;
                self.loaded.insert(name.into(), t);
                t
            }
        };
        let tokens = Tokens::from_toml(core::str::from_utf8(t.text).unwrap_or(""))
            .map_err(|e| (Fail::Failed, format!("theme {name}: theme.toml: {e}")))?;
        self.theme = Some((t.mo, t.package.len()));
        self.theme_name = name.into();
        for w in self.windows.values() {
            send_theme(w.channel, self.theme);
        }
        println!("shell: theme {} {} in use", tokens.name, tokens.version);
        Ok((tokens, t.wallpaper, t.package))
    }

    fn log_text(&mut self, of: &LogOf) -> String {
        match of {
            LogOf::Window(win) => {
                self.read_log(*win);
                let Some(w) = self.windows.get(win) else {
                    return String::from("(the app has ended)");
                };
                let (a, b) = w.ring.as_slices();
                let mut all = Vec::from(a);
                all.extend_from_slice(b);
                String::from_utf8_lossy(&all).into_owned()
            }
            LogOf::Service(name) => self
                .ask_supervisor(superproto::LOG, name)
                .unwrap_or_else(|(_, why)| why),
        }
    }

    fn services(&mut self) -> Vec<Service> {
        let Ok(list) = self.ask_supervisor(superproto::SERVICES, "") else {
            return Vec::new();
        };
        list.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split(' ').collect();
                let [name, state, pid, restarts, depends] = f[..] else {
                    return None;
                };
                Some(Service {
                    name: name.into(),
                    state: state.into(),
                    detail: format!("pid {pid}  restarts {restarts}  needs {depends}"),
                })
            })
            .collect()
    }

    fn list_dir(&mut self, path: &str) -> Vec<vros_shell::command::Entry> {
        list_dir(path).unwrap_or_default()
    }

    fn answered(&mut self, line: &str, answer: &vros_shell::Answer) {
        if self.quiet {
            return;
        }
        let (how, text) = match answer {
            Ok(t) => ("answered", t),
            Err((_, t)) => ("refused", t),
        };
        let text: Vec<&str> = text.lines().collect();
        println!("shell: {line} {how}: {}", text.join(" | "));
    }

    fn ran(&mut self, line: &str, failed: Option<&str>) {
        match failed {
            None => println!("shell: command: {line}"),
            Some(why) => println!("shell: command failed: {line}: {why}"),
        }
    }

    fn has_password(&mut self) -> bool {
        self.password().is_some()
    }

    fn check_password(&mut self, entry: &str) -> bool {
        let Some(record) = self.password() else {
            return false;
        };
        let start = clock_ns();
        let right = record.matches(entry);
        println!(
            "shell: password checked in {} ms: {}",
            (clock_ns() - start) / 1_000_000,
            if right { "right" } else { "wrong" }
        );
        right
    }

    fn set_password(&mut self, new: Option<&str>) -> Result<(), String> {
        let path = vros_password::FILE;
        let Some(new) = new else {
            return match vros_rt::fs::remove(path.trim_start_matches('/').as_bytes(), false) {
                Ok(()) | Err(Error::NotFound) => {
                    self.password = Some(None);
                    println!("shell: password removed ({path})");
                    Ok(())
                }
                Err(e) => Err(format!("{path}: {}", e.describe())),
            };
        };
        let mut salt = [0u8; vros_password::SALT];
        sys::random_get(&mut salt).map_err(|e| format!("no random salt: {}", e.describe()))?;
        let start = clock_ns();
        let record =
            vros_password::Record::new(new, salt).map_err(|e| format!("cannot hash it: {e:?}"))?;
        let ms = (clock_ns() - start) / 1_000_000;
        match vros_rt::fs::mkdir(b"volume/etc") {
            Ok(()) | Err(Error::AlreadyExists) => {}
            Err(e) => return Err(format!("/volume/etc: {}", e.describe())),
        }
        write_file(path, record.to_text().as_bytes())
            .map_err(|e| format!("{path}: {}", e.describe()))?;
        println!("shell: password kept in {path} (Argon2id, hashed in {ms} ms)");
        self.password = Some(Some(record));
        Ok(())
    }

    fn save_settings(&mut self, text: &str) {
        let path = vros_shell::settings::FILE;
        let made = match vros_rt::fs::mkdir(b"volume/etc") {
            Ok(()) | Err(Error::AlreadyExists) => write_file(path, text.as_bytes()),
            Err(e) => Err(e),
        };
        match made {
            Ok(()) => println!("shell: settings kept in {path}"),
            Err(e) => println!("shell: settings not kept: {path}: {}", e.describe()),
        }
    }
}

/// Writes `data` as the whole of file `path` (made if missing).
fn write_file(path: &str, data: &[u8]) -> Result<(), Error> {
    use vros_rt::fs::{Opened, close, open_file, sync, write_at};
    use vros_rt::fsproto::{DATA_MAX, open};
    let (_, target) = open_file(
        path.trim_start_matches('/').as_bytes(),
        open::WRITE | open::CREATE | open::TRUNCATE,
    )?;
    let Opened::Session(target) = target else {
        return Err(Error::AccessDenied);
    };
    let mut buf = alloc::vec![0u8; 13 + DATA_MAX];
    let mut written = Ok(());
    for (i, chunk) in data.chunks(DATA_MAX).enumerate() {
        buf[13..13 + chunk.len()].copy_from_slice(chunk);
        match write_at(target, (i * DATA_MAX) as u64, &mut buf, chunk.len()) {
            Ok(n) if n == chunk.len() => {}
            Ok(_) => written = Err(Error::NoSpace),
            Err(e) => written = Err(e),
        }
        if written.is_err() {
            break;
        }
    }
    let synced = sync(target);
    let _ = close(target);
    written?;
    synced
}

/// An account's counts beside its limits, for the Lens.
fn limits_of(st: &vros_rt::AccountStats) -> vros_shell::lens::Limits {
    let l = st.limits;
    vros_shell::lens::Limits {
        memory: (st.committed, l.memory_commit),
        handles: (st.handles, l.handles),
        threads: (st.threads, l.threads),
        processes: (st.processes, l.processes),
    }
}

/// Settings from [`vros_shell::settings::FILE`], once the root volume is
/// there: run again at start (the theme, scales, volume and services last
/// set). Returns false while the volume is not there yet.
fn apply_settings(shell: &mut Shell<'static>, p: &mut VrosPlatform, apps: &mut Apps) -> bool {
    let path = vros_shell::settings::FILE;
    let text = match read_file(path) {
        Ok(bytes) => bytes,
        Err(Error::NotFound) if vros_rt::fs::stat(b"volume").is_ok() => {
            println!("shell: no settings yet ({path})");
            return true;
        }
        Err(Error::NotFound) => return false,
        Err(e) => {
            println!("shell: settings: {path}: {}", e.describe());
            return true;
        }
    };
    match shell.apply_settings(p, apps, &String::from_utf8_lossy(&text)) {
        Ok(ran) => println!("shell: settings from {path}: {} command(s) run", ran.len()),
        Err(why) => println!("shell: settings: {path}: {why}; nothing applied"),
    }
    true
}

/// The entries of directory `path` (from the namespace's root), at most
/// [`LIST_MAX`]; sizes of files.
fn list_dir(path: &str) -> Result<Vec<vros_shell::command::Entry>, Error> {
    const LIST_MAX: usize = 256;
    let dir = path.trim_matches('/');
    let mut buf = alloc::vec![0u8; MESSAGE_BYTES_MAX];
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let (entries, next) = vros_rt::fs::list(dir.as_bytes(), start, &mut buf)?;
        for e in vros_rt::fsproto::dir_entries(entries) {
            out.push(vros_shell::command::Entry {
                name: String::from_utf8_lossy(e.name).into_owned(),
                dir: e.kind == vros_rt::fsproto::kind::DIR,
                size: 0,
            });
        }
        if next == 0 || out.len() >= LIST_MAX {
            break;
        }
        start = next;
    }
    for e in out.iter_mut().filter(|e| !e.dir) {
        let p = if dir.is_empty() {
            e.name.clone()
        } else {
            format!("{dir}/{}", e.name)
        };
        e.size = vros_rt::fs::stat(p.as_bytes()).map_or(0, |s| s.size);
    }
    Ok(out)
}

/// Copies file `from` to `to` (made or replaced) and makes it durable;
/// the bytes copied.
fn copy_file(from: &str, to: &str) -> Result<u64, Error> {
    use vros_rt::fs::{Opened, close, open_file, read_at, sync, write_at};
    use vros_rt::fsproto::{DATA_MAX, kind, open};
    let (stat, source) = open_file(from.trim_start_matches('/').as_bytes(), 0)?;
    if stat.kind == kind::DIR {
        return Err(Error::IsADirectory);
    }
    let (_, target) = open_file(
        to.trim_start_matches('/').as_bytes(),
        open::WRITE | open::CREATE | open::TRUNCATE,
    )?;
    let Opened::Session(target) = target else {
        return Err(Error::AccessDenied);
    };
    let mut rbuf = alloc::vec![0u8; DATA_MAX + 4];
    let mut wbuf = alloc::vec![0u8; 13 + DATA_MAX];
    let mut at = 0u64;
    let result = loop {
        let n = match &source {
            Opened::Session(s) => match read_at(*s, at, &mut rbuf) {
                Ok(n) => n,
                Err(e) => break Err(e),
            },
            Opened::Object(mo) => {
                let n = (stat.size.saturating_sub(at) as usize).min(DATA_MAX);
                if let Err(e) = sys::mo_read(*mo, at, &mut rbuf[..n]) {
                    break Err(e);
                }
                n
            }
        };
        if n == 0 {
            break Ok(at);
        }
        wbuf[13..13 + n].copy_from_slice(&rbuf[..n]);
        match write_at(target, at, &mut wbuf, n) {
            Ok(w) if w == n => at += n as u64,
            Ok(_) => break Err(Error::NoSpace),
            Err(e) => break Err(e),
        }
    };
    let synced = sync(target);
    let _ = close(target);
    match source {
        Opened::Session(s) => {
            let _ = close(s);
        }
        Opened::Object(mo) => {
            let _ = sys::handle_close(mo);
        }
    }
    let n = result?;
    synced?;
    Ok(n)
}

/// Answers a control request.
fn answer(conn: Handle, call_id: u64, status: Result<String, (Error, String)>) {
    let (code, text) = match status {
        Ok(text) => (0, text),
        Err((e, text)) => (e as i32, text),
    };
    let mut m = Vec::from(code.to_le_bytes());
    let mut n = text.len().min(MESSAGE_BYTES_MAX - 4);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    m.extend_from_slice(&text.as_bytes()[..n]);
    let _ = if call_id != 0 {
        sys::channel_reply(conn, call_id, &m, &[])
    } else {
        sys::channel_send(conn, &m, &[])
    };
}

fn error_of(f: Fail) -> Error {
    match f {
        Fail::NotFound => Error::NotFound,
        Fail::Denied => Error::AccessDenied,
        Fail::Unsupported => Error::UnknownCall,
        Fail::Failed => Error::InvalidArgument,
    }
}

/// Runs what control connection `i` asked for.
fn serve_control(p: &mut VrosPlatform, shell: &mut Shell<'_>, apps: &mut Apps, i: usize) {
    let (requests, gone) = apps.control_requests(i);
    let conn = apps.controls.get(i).copied().flatten();
    for (call_id, bytes, handle) in requests {
        let Some(conn) = conn else { break };
        if bytes == controlproto::CONNECT {
            let r = match handle {
                Some(h) if apps.add_control(h) => Ok(String::new()),
                Some(h) => {
                    let _ = sys::handle_close(h);
                    Err((
                        Error::LimitReached,
                        String::from("too many control connections"),
                    ))
                }
                None => Err((
                    Error::InvalidArgument,
                    String::from("connect needs a channel"),
                )),
            };
            answer(conn, call_id, r);
            continue;
        }
        if let Some(h) = handle {
            let _ = sys::handle_close(h);
        }
        let line = String::from_utf8_lossy(&bytes);
        let r = match Command::parse(&line) {
            Err(e) => Err((Error::InvalidArgument, format!("{e}"))),
            Ok(cmd) => {
                // A command from a program is not a key press: its apps
                // start with cause Spawned.
                if let Some(old) = apps.intent.take() {
                    let _ = sys::handle_close(old);
                }
                // Programs poll queries (the monitor asks `vros net`
                // each second): those answers are not echoed to the log.
                apps.quiet = cmd.is_query();
                let r = shell
                    .execute(p, apps, &cmd)
                    .map_err(|(f, why)| (error_of(f), why));
                apps.quiet = false;
                r
            }
        };
        answer(conn, call_id, r);
    }
    if gone {
        apps.drop_control(p, i);
    }
}

fn run() -> Result<(), &'static str> {
    let has = |flag: &[u8]| env::args().any(|a| a == flag);
    let (exit_when_shown, command_open) = (has(b"--exit-when-shown"), has(b"--command-open"));
    let never_good = has(b"--never-good");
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
    let mut apps = Apps {
        archive_mo,
        archive,
        devmgr,
        inspect: env::capability("inspect"),
        supervisor: env::capability("supervisor"),
        store: env::capability("connect:store"),
        spawn: process::spawn_account().ok(),
        accounts: Vec::new(),
        intent: None,
        windows: BTreeMap::new(),
        to_watch: Vec::new(),
        controls: Vec::new(),
        scratch: alloc::vec![0; MESSAGE_BYTES_MAX],
        last_account_cpu: BTreeMap::new(),
        last_pid_cpu: BTreeMap::new(),
        refusals_seen: 0,
        refusal_noted: BTreeMap::new(),
        last_facts_ns: clock_ns(),
        theme: None,
        theme_name: String::from(THEME),
        loaded: BTreeMap::new(),
        quiet: false,
        apps_changed: false,
        password: None,
    };
    let start = clock_ns();
    let (tokens, wallpaper, package) = match apps.read_theme(THEME) {
        Ok(t) => {
            apps.loaded.insert(THEME.into(), t);
            apps.theme = Some((t.mo, t.package.len()));
            let tokens = Tokens::from_toml(core::str::from_utf8(t.text).unwrap_or(""))
                .unwrap_or_else(|_| Tokens::base());
            if let (Some(file), Some((w, h))) = (
                tokens.wallpaper.as_ref().map(|w| w.file.as_str()),
                t.wallpaper.and_then(vros_shell::qoi_size),
            ) {
                println!("shell: wallpaper themes/{THEME}/{file} {w}x{h}");
            }
            println!("shell: theme {} {}", tokens.name, tokens.version);
            (tokens, t.wallpaper, t.package)
        }
        Err((_, why)) => {
            println!("shell: {why}; using the base theme");
            (Tokens::base(), None, &[][..])
        }
    };
    if wm.is_some() {
        let _ = p.set_background(vros_ui::Paint::from(&tokens.surface.sunken).0);
    }
    let mut shell = Shell::start(&mut p, tokens, fonts, self::apps(&archive), command_open)
        .map_err(|_| "cannot make surfaces")?;
    shell.set_wallpaper(&mut p, wallpaper);
    shell.set_icons(package);
    // The wall clock, read once: it runs with the monotonic one (M17).
    let wall = vros_rt::wall_ns();
    shell.set_wall(wall.map(|ns| (ns / 1_000_000_000) as i64), clock_ns());
    // A machine with a password shows the lock before any window. The
    // password is on the root volume; if that is not there yet, this is
    // asked again when it is (with the settings).
    let mut password_asked = vros_rt::fs::stat(b"volume").is_ok();
    if password_asked {
        shell.start_locked(&mut p, &mut apps);
        if shell.locked() {
            println!("shell: a password is set: starting locked");
        }
    }
    p.request_frame();
    let mut shown = false;
    let mut settled = 0u32;
    let mut say_settled = false;
    let mut next_stats = clock_ns() + STATS_NS;
    let mut next_facts = 0;
    // Settings are read once the desktop is shown and the root volume is
    // there (retried every 100 ms for up to 5 s).
    let mut settings_at: Option<(u64, u64)> = None;
    loop {
        let now = clock_ns();
        if let Some((at, until)) = settings_at
            && now >= at
        {
            settings_at = if apply_settings(&mut shell, &mut p, &mut apps) {
                if !password_asked {
                    password_asked = true;
                    shell.start_locked(&mut p, &mut apps);
                    if shell.locked() {
                        println!("shell: a password is set: locked");
                    }
                }
                // A volume that has not seen a key yet: the welcome lines.
                if shell.first_start(&mut p) {
                    println!("shell: first start: the welcome lines are shown");
                }
                None
            } else if now >= until {
                println!("shell: no root volume: settings are not read or kept");
                None
            } else {
                Some((now + 100_000_000, until))
            };
        }
        let mut deadline = shell.deadline(now);
        if let Some((at, _)) = settings_at {
            deadline = Some(deadline.map_or(at, |d| d.min(at)));
        }
        if !apps.windows.is_empty() || shell.drawer().is_some() {
            deadline = Some(deadline.map_or(next_stats, |d| d.min(next_stats)));
        }
        if shell.lens_open() {
            deadline = Some(deadline.map_or(next_facts, |d| d.min(next_facts)));
        }
        if exit_when_shown && shown {
            deadline = Some(now + 3_000_000_000);
        }
        let event = p.next_event(deadline);
        match event {
            Some(Event::Frame { .. }) if !shown => {
                shown = true;
                settings_at = Some((0, clock_ns() + 5_000_000_000));
                // The current generation started well: boots fall back
                // to it (M14).
                if apps.store.is_some() {
                    apps.apps_changed = true;
                    if never_good {
                        println!("shell: --never-good: not telling the store");
                    } else {
                        match apps.ask_store(storeproto::GOOD, &[]) {
                            Ok((text, _)) => println!("shell: store: {text}"),
                            Err((_, why)) => println!("shell: store: {why}"),
                        }
                    }
                }
                let o = p.output();
                // The clock reading lets the harness add up the boot to
                // the desktop: bootloader, kernel up to init (whose line
                // gives the clock then), and this.
                let now = clock_ns();
                println!(
                    "shell: ready at {}x{} scale {} ({} ms; clock {} us)",
                    o.width,
                    o.height,
                    o.scale,
                    (now - start) / 1_000_000,
                    now / 1000
                );
            }
            Some(Event::Wake(KEY_WM)) => {
                if let Some(wm) = wm {
                    let _ = sys::object_signal(wm, signal::SIGNALED, 0);
                }
                // Outputs that came, went or changed (M12).
                if p.refresh_outputs() {
                    shell.outputs_changed(&mut p, &mut apps);
                    let list: Vec<String> = p
                        .outputs()
                        .iter()
                        .map(|o| {
                            alloc::format!(
                                "{} {}x{} at {}",
                                o.index,
                                o.output.width,
                                o.output.height,
                                o.output.scale
                            )
                        })
                        .collect();
                    println!("shell: outputs now {}", list.join(", "));
                }
                apps.surfaces_changed(&p);
            }
            Some(Event::Wake(k)) if k >= KEY_LOG => {
                let win = WinId((k - KEY_LOG) as u32);
                apps.read_log(win);
                if shell.drawer() == Some(&LogOf::Window(win)) {
                    shell.refresh_drawer(&mut p, &mut apps);
                }
            }
            Some(Event::Wake(k)) if (KEY_CONTROL..KEY_APP).contains(&k) => {
                serve_control(&mut p, &mut shell, &mut apps, (k - KEY_CONTROL) as usize);
            }
            Some(Event::Wake(k)) if k >= KEY_APP => {
                let win = WinId((k - KEY_APP) as u32);
                match apps.messages(win) {
                    Ok(messages) => {
                        for m in messages {
                            match m {
                                AppMessage::Title(title) => shell.set_title(&mut p, win, &title),
                                AppMessage::Copy(text) => {
                                    let len = text.len();
                                    if shell.copy(text) {
                                        println!("shell: window {} copied {len} byte(s)", win.0);
                                    }
                                }
                                AppMessage::Paste => {
                                    let answer = shell.paste(win, clock_ns());
                                    match answer {
                                        Ok(t) => println!(
                                            "shell: window {} pasted {} byte(s)",
                                            win.0,
                                            t.len()
                                        ),
                                        Err(why) => println!(
                                            "shell: window {} was refused the clipboard: {why}",
                                            win.0
                                        ),
                                    }
                                    apps.answer_paste(win, answer);
                                }
                                AppMessage::Notify(text) => {
                                    let shown = shell.notify_from(&mut p, win, &text);
                                    println!(
                                        "shell: window {} notified{}: {}",
                                        win.0,
                                        if shown { "" } else { " (not shown)" },
                                        text.lines().next().unwrap_or("")
                                    );
                                }
                            }
                        }
                    }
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
        if apps.apps_changed {
            apps.apps_changed = false;
            let list = apps.store_apps();
            if !list.is_empty() {
                let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
                println!("shell: apps from the store: {}", names.join(" "));
            }
            shell.set_store_apps(list);
        }
        let now = clock_ns();
        if now >= next_stats {
            let interval = now - next_stats + STATS_NS;
            for (win, text) in apps.stats(interval) {
                shell.set_stats(&mut p, win, text);
            }
            if matches!(shell.drawer(), Some(LogOf::Service(_))) {
                shell.refresh_drawer(&mut p, &mut apps);
            }
            // What a limit refused since the last look becomes a notice.
            for (from, text) in apps.refusals(shell.model()) {
                println!("shell: limit: {from} {text}");
                shell.notify(&mut p, &from, &text);
            }
            next_stats = now + STATS_NS;
        }
        if shell.idle_lock_due(now) {
            println!("shell: no key for the set time: locking");
            let _ = shell.execute(&mut p, &mut apps, &Command::Lock);
        }
        say_settled |= shell.tick(&mut p, now);
        for output in shell.take_walls_shown() {
            println!(
                "shell: wallpaper shown on output {output} ({} ms after start)",
                (clock_ns() - start) / 1_000_000
            );
        }
        if shell.take_facts_request() || (shell.lens_open() && now >= next_facts) {
            let facts = apps.facts(shell.model());
            shell.set_facts(&mut p, facts);
            next_facts = now + STATS_NS;
        }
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
            let drawer = match shell.drawer_summary() {
                Some((n, last)) => format!(", drawer {n} line(s) last {last:?}"),
                None => String::new(),
            };
            let files = shell.file_results();
            let drawer = if files.is_empty() {
                drawer
            } else {
                format!("{drawer}, files {files:?}")
            };
            let found = shell.setting_results();
            let drawer = if found.is_empty() {
                drawer
            } else {
                format!("{drawer}, settings {found:?}")
            };
            let actions = shell.action_results();
            let drawer = if actions.is_empty() {
                drawer
            } else {
                format!("{drawer}, actions {actions:?}")
            };
            let drawer = if shell.welcoming() {
                format!("{drawer}, welcome")
            } else {
                drawer
            };
            let drawer = match shell.lens() {
                Some(l) if l.latched => format!("{drawer}, lens"),
                Some(_) => format!("{drawer}, peek"),
                None => drawer,
            };
            let drawer = match shell.lock_state() {
                Some((typed, wrong)) => {
                    format!("{drawer}, locked ({typed} typed, {wrong} wrong)")
                }
                None => drawer,
            };
            let drawer = match shell.asking() {
                Some((what, typed)) => format!("{drawer}, asking {what:?} ({typed} typed)"),
                None => drawer,
            };
            let drawer = match (shell.note_shown(), shell.unread()) {
                (true, n) => format!("{drawer}, notification shown ({n} unread)"),
                (false, 0) => drawer,
                (false, n) => format!("{drawer}, {n} unread"),
            };
            // With more than one output: each one's task, size and scale.
            let screens = shell.screens();
            let drawer = if screens.len() < 2 {
                drawer
            } else {
                let list: Vec<String> = screens
                    .iter()
                    .map(|&(index, task, w, h, scale, focused)| {
                        format!(
                            "{index}{}: task {} {w}x{h} at {scale}",
                            if focused { "*" } else { "" },
                            task + 1
                        )
                    })
                    .collect();
                format!("{drawer}, outputs [{}]", list.join(", "))
            };
            println!(
                "shell: settled {settled}: task {} of {}, {} window(s), command {command}{drawer}, keys {} (live{live})",
                m.current + 1,
                m.tasks.len(),
                m.task().windows.len(),
                shell.keys_seen(),
            );
        }
    }
}

/// A channel rooted at the home directory (`volume/home`, made if
/// missing) through the shell's own namespace; `None` without a root
/// volume.
fn home_directory() -> Option<Handle> {
    match vros_rt::fs::mkdir(b"volume/home") {
        Ok(()) => println!("shell: made the home directory volume/home"),
        Err(Error::AlreadyExists) => {}
        Err(_) => return None,
    }
    vros_rt::fs::connect_at(b"volume/home").ok()
}
