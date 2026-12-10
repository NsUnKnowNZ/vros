//! `input`: the input service (M6, docs/plans/M6.md step 3; ARCHITECTURE.md
//! §8.3 and §7.2). It opens every driver of class `input` through `devmgr`
//! (by instance name, so both virtio devices and the i8042), keeps the
//! modifier state, applies the keymap (`etc/keymaps/<name>.toml` from the
//! boot archive, `us` unless `--keymap <name>`; a client switches it with
//! a `keymap NAME` call, M17), repeats a held key (500 ms,
//! then 30 per second) and mints an `Intent` for every key and button
//! press. It follows `devmgr`'s changes (`watch`): drivers of USB devices
//! come and go. Clients connect with `connect:input` and get
//! `vros_abi::inputproto` records.
//!
//! Capabilities: `connect:devmgr`, `accept`, `intent-mint`, `boot-archive`.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use vros_archive::{Archive, Node};
use vros_input::Event;
use vros_keymap::{Keymap, Modifiers, Repeat};
use vros_rt::inputproto::{self, Record, flag};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, WaitResult, clock_ns, env, perm, println, process, signal};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_ACCEPT: u64 = 0;
const KEY_WATCH: u64 = 1;
const KEY_DRIVER: u64 = 1 << 32;
const KEY_CLIENT: u64 = 2 << 32;
/// How long to wait before opening a driver whose channel closed again.
const REOPEN_NS: u64 = 250_000_000;

struct Driver {
    /// Its instance name (`input-virtio@01:00.0`).
    name: String,
    channel: Option<Handle>,
    /// When to try opening it again.
    reopen_at: Option<u64>,
}

struct Client {
    channel: Handle,
    name: String,
}

struct Service {
    devmgr: Handle,
    mint: Handle,
    waitset: Handle,
    /// The keymaps the boot archive has, and the one in use.
    keymaps: Vec<Keymap>,
    keymap: usize,
    modifiers: Modifiers,
    repeat: Repeat,
    /// The pointer's last position.
    pointer: (u16, u16),
    drivers: Vec<Driver>,
    clients: Vec<Option<Client>>,
}

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(why) => {
            println!("input: {why}");
            1
        }
    }
}

/// Every keymap in the boot archive's `etc/keymaps/` (a file that does
/// not parse is reported and left out).
fn keymaps(archive: Handle) -> Result<Vec<Keymap>, String> {
    let mut header = [0u8; 16];
    sys::mo_read(archive, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let map =
        sys::vm_map(archive, 0, len, perm::READ).map_err(|_| "cannot map the boot archive")?;
    let result = (|| {
        let archive = Archive::parse(map.bytes()).ok_or("the boot archive is malformed")?;
        let mut out = Vec::new();
        for e in archive.list(b"etc/keymaps") {
            let mut path = Vec::from(&b"etc/keymaps/"[..]);
            path.extend_from_slice(e.name);
            let Some(Node::File(f)) = archive.lookup(&path) else {
                continue;
            };
            match core::str::from_utf8(f.data)
                .map_err(|_| String::from("not UTF-8"))
                .and_then(Keymap::parse)
            {
                Ok(k) => out.push(k),
                Err(why) => println!("input: {}: {why}", String::from_utf8_lossy(&path)),
            }
        }
        Ok(out)
    })();
    let _ = map.unmap();
    result
}

fn run() -> Result<(), String> {
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let accept = env::capability("accept").ok_or("no accept channel")?;
    let mint = env::capability("intent-mint").ok_or("no intent mint")?;
    let archive = env::capability("boot-archive").ok_or("no boot archive")?;
    let mut args = env::args();
    let mut name = String::from("us");
    while let Some(a) = args.next() {
        if a == b"--keymap"
            && let Some(n) = args.next()
        {
            name = String::from_utf8_lossy(n).into_owned();
        }
    }
    let keymaps = keymaps(archive)?;
    let keymap = keymaps
        .iter()
        .position(|k| k.name == name)
        .ok_or_else(|| alloc::format!("no keymap etc/keymaps/{name}.toml in the boot archive"))?;
    let waitset = sys::waitset_create().map_err(|_| "no waitset")?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(|_| "cannot wait")?;
    // Watch first, then list: no change is missed in between.
    let watch = process::watch_devices(devmgr).ok();
    if let Some(w) = watch {
        let _ = sys::waitset_add(waitset, w, signal::READABLE, KEY_WATCH);
    }
    let mut names = [0u8; 1024];
    let n = process::list_devices(devmgr, "input", &mut names)
        .map_err(|e| alloc::format!("devmgr cannot list class input: {e:?}"))?;
    let mut s = Service {
        devmgr,
        mint,
        waitset,
        keymaps,
        keymap,
        modifiers: Modifiers::default(),
        repeat: Repeat::default(),
        pointer: (0, 0),
        drivers: String::from_utf8_lossy(&names[..n])
            .lines()
            .map(|l| Driver {
                name: l.into(),
                channel: None,
                reopen_at: Some(0),
            })
            .collect(),
        clients: Vec::new(),
    };
    let list: Vec<&str> = s.drivers.iter().map(|d| d.name.as_str()).collect();
    let names: Vec<&str> = s.keymaps.iter().map(|k| k.name.as_str()).collect();
    println!(
        "input: keymap {} (of {}), drivers {}",
        s.keymap().name,
        names.join(" "),
        list.join(", ")
    );
    let mut results = [WaitResult::default(); 16];
    loop {
        let now = clock_ns();
        for i in 0..s.drivers.len() {
            if s.drivers[i].reopen_at.is_some_and(|t| t <= now) {
                s.open(i);
            }
        }
        while let Some(usage) = s.repeat.due(clock_ns()) {
            let r = Record {
                time_ns: clock_ns(),
                page: vros_input::PAGE_KEYBOARD,
                usage,
                flags: flag::PRESSED | flag::REPEAT,
                modifiers: s.keymap().modifiers(&s.modifiers),
                ch: s
                    .keymap()
                    .char_of(usage, s.keymap().modifiers(&s.modifiers))
                    .unwrap_or('\0'),
                ..Record::default()
            };
            s.send(&r);
        }
        let deadline = s
            .drivers
            .iter()
            .filter_map(|d| d.reopen_at)
            .chain(s.repeat.deadline())
            .min()
            .unwrap_or(0);
        let n = match sys::waitset_wait(waitset, &mut results, deadline) {
            Ok(n) => n,
            Err(Error::TimedOut) => 0,
            Err(e) => return Err(alloc::format!("waitset_wait: {e:?}")),
        };
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => s.accept(accept),
                KEY_WATCH => {
                    if let Some(w) = watch {
                        let mut b = [0u8; 16];
                        while sys::channel_recv(w, &mut b, &mut [], 1).is_ok() {}
                    }
                    s.relist();
                }
                k if k >= KEY_CLIENT => s.serve((k - KEY_CLIENT) as usize),
                k => s.driver_events((k - KEY_DRIVER) as usize),
            }
        }
    }
}

impl Service {
    /// Drivers came or went: open new ones, forget gone ones.
    fn relist(&mut self) {
        let mut names = [0u8; 1024];
        let Ok(n) = process::list_devices(self.devmgr, "input", &mut names) else {
            return;
        };
        let listed: Vec<String> = String::from_utf8_lossy(&names[..n])
            .lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        for i in 0..self.drivers.len() {
            let d = &mut self.drivers[i];
            if !d.name.is_empty() && !listed.contains(&d.name) {
                println!("input: {} gone", d.name);
                if let Some(ch) = d.channel.take() {
                    let _ = sys::waitset_remove(self.waitset, KEY_DRIVER + i as u64);
                    let _ = sys::handle_close(ch);
                }
                d.name.clear();
                d.reopen_at = None;
            }
        }
        for name in listed {
            if !self.drivers.iter().any(|d| d.name == name) {
                println!("input: new driver {name}");
                self.drivers.push(Driver {
                    name,
                    channel: None,
                    reopen_at: Some(0),
                });
            }
        }
    }

    /// Opens driver `i` and waits until it has taken the connection on.
    fn open(&mut self, i: usize) {
        let d = &mut self.drivers[i];
        d.reopen_at = None;
        if d.name.is_empty() {
            return;
        }
        let opened = process::open_device(self.devmgr, &d.name).and_then(|ch| {
            let mut buf = *b"sync";
            match sys::channel_call(ch, &mut buf, 4, &mut [], 0, clock_ns() + 2_000_000_000) {
                Ok(_) => Ok(ch),
                Err(e) => {
                    let _ = sys::handle_close(ch);
                    Err(e)
                }
            }
        });
        match opened {
            Ok(ch) => {
                let _ = sys::waitset_add(
                    self.waitset,
                    ch,
                    signal::READABLE | signal::PEER_CLOSED,
                    KEY_DRIVER + i as u64,
                );
                d.channel = Some(ch);
            }
            Err(_) => d.reopen_at = Some(clock_ns() + REOPEN_NS * 4),
        }
    }

    fn driver_events(&mut self, i: usize) {
        let Some(ch) = self.drivers.get(i).and_then(|d| d.channel) else {
            return;
        };
        let mut buf = [0u8; 64 * Event::SIZE];
        loop {
            match sys::channel_recv(ch, &mut buf, &mut [], 1) {
                Ok(got) => {
                    for chunk in buf[..got.bytes].as_chunks::<{ Event::SIZE }>().0 {
                        self.event(Event::decode(chunk));
                    }
                }
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => {
                    // The driver ended (devmgr restarts it): open it again.
                    let _ = sys::waitset_remove(self.waitset, KEY_DRIVER + i as u64);
                    let _ = sys::handle_close(ch);
                    let d = &mut self.drivers[i];
                    d.channel = None;
                    d.reopen_at = Some(clock_ns() + REOPEN_NS);
                    return;
                }
            }
        }
    }

    fn event(&mut self, e: Event) {
        let time_ns = if e.time_ns == 0 {
            clock_ns()
        } else {
            e.time_ns
        };
        let mut r = Record {
            time_ns,
            page: e.page,
            usage: e.usage,
            flags: if e.pressed { flag::PRESSED } else { 0 },
            x: e.x,
            y: e.y,
            ..Record::default()
        };
        match e.page {
            vros_input::PAGE_KEYBOARD => {
                if !self.modifiers.update(e.usage, e.pressed) {
                    if e.pressed {
                        self.repeat.press(e.usage, time_ns);
                    } else {
                        self.repeat.release(e.usage);
                    }
                }
                r.ch = self
                    .keymap()
                    .char_of(e.usage, self.keymap().modifiers(&self.modifiers))
                    .filter(|_| e.pressed)
                    .unwrap_or('\0');
            }
            vros_input::PAGE_DESKTOP | vros_input::PAGE_BUTTON => self.pointer = (e.x, e.y),
            _ => return,
        }
        r.modifiers = self.keymap().modifiers(&self.modifiers);
        self.send(&r);
    }

    /// Sends `r` to every client, each press with its own fresh intent. A
    /// client whose queue is full misses the event; one that has gone is
    /// dropped.
    fn send(&mut self, r: &Record) {
        let mut bytes = [0u8; Record::SIZE];
        r.encode(&mut bytes);
        for i in 0..self.clients.len() {
            let Some(c) = &self.clients[i] else { continue };
            let intent = if r.is_press() {
                sys::intent_mint(self.mint).ok()
            } else {
                None
            };
            let handles: &[Handle] = match &intent {
                Some(h) => core::slice::from_ref(h),
                None => &[],
            };
            match sys::channel_send(c.channel, &bytes, handles) {
                Ok(()) => {}
                Err(Error::PeerClosed | Error::BadHandle) => {
                    if let Some(h) = intent {
                        let _ = sys::handle_close(h);
                    }
                    self.drop_client(i);
                }
                Err(_) => {
                    if let Some(h) = intent {
                        let _ = sys::handle_close(h);
                    }
                }
            }
        }
    }

    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            let slot = self
                .clients
                .iter()
                .position(Option::is_none)
                .unwrap_or_else(|| {
                    self.clients.push(None);
                    self.clients.len() - 1
                });
            let _ = sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                KEY_CLIENT + slot as u64,
            );
            let name = String::from_utf8_lossy(&name[..got.bytes]).into_owned();
            println!("input: client {name}");
            self.clients[slot] = Some(Client {
                channel: handles[0],
                name,
            });
        }
    }

    fn drop_client(&mut self, i: usize) {
        if let Some(c) = self.clients.get_mut(i).and_then(Option::take) {
            println!("input: client {} gone", c.name);
            let _ = sys::waitset_remove(self.waitset, KEY_CLIENT + i as u64);
            let _ = sys::handle_close(c.channel);
        }
    }

    fn keymap(&self) -> &Keymap {
        &self.keymaps[self.keymap]
    }

    /// A call from a client: `keymap NAME` switches the keymap (status 0,
    /// or -1 if there is none of that name); anything else is answered
    /// with status 0 (it knows it is served).
    fn serve(&mut self, i: usize) {
        let Some(Some(c)) = self.clients.get(i) else {
            return;
        };
        let ch = c.channel;
        let mut buf = [0u8; 64];
        loop {
            match sys::channel_recv(ch, &mut buf, &mut [], 1) {
                Ok(got) => {
                    let status = match buf[..got.bytes].strip_prefix(inputproto::KEYMAP) {
                        Some(name) => {
                            match self.keymaps.iter().position(|k| k.name.as_bytes() == name) {
                                Some(k) => {
                                    self.keymap = k;
                                    println!("input: keymap {}", self.keymaps[k].name);
                                    0i32
                                }
                                None => -1,
                            }
                        }
                        None => 0,
                    };
                    let _ = sys::channel_reply(ch, got.call_id, &status.to_le_bytes(), &[]);
                }
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => return self.drop_client(i),
            }
        }
    }
}
