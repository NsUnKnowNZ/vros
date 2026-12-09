//! `audio`: the audio service (ARCHITECTURE.md §10.1, docs/plans/M10.md).
//!
//! Programs open streams (`vros_abi::audioproto::stream`): a shared ring
//! they fill with 48 kHz, 16-bit stereo frames. One thread, in the CPU
//! reservation the manifest grants (capability `reservation`), wakes every
//! period (10 ms), reads how far the device has read (the driver's DMA
//! position, `audioproto::pcm`), and mixes the next periods of every
//! stream, each at its volume and then at the master volume, into the
//! device's ring, keeping a fixed lead ahead of the device. It counts
//! **device under-runs** (the device read past what was written) and
//! **stream under-runs** (a playing stream had less than a period). The
//! device runs only while a stream is open (and one second after), so an
//! idle system has no audio wake-ups.
//!
//! Capabilities: `connect:devmgr`, `accept`; `reservation` if granted.
//! Arguments: `--lead <periods>` (default 4).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;
use vros_rt::audioproto::stream::{self, Head, Opened, op};
use vros_rt::audioproto::{FRAME_BYTES, RATE, pcm};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{
    Error, MESSAGE_BYTES_MAX, WaitResult, clock_ns, env, perm, println, process, rights, signal,
};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const MS: u64 = 1_000_000;
/// Frames per period: 10 ms.
const PERIOD: u32 = 480;
const PERIOD_NS: u64 = 10 * MS;
/// Periods in the device's ring (the lead can be up to one less).
const DEVICE_PERIODS: u32 = 16;
/// Periods in a stream's ring.
const STREAM_PERIODS: u32 = 16;
/// How long the device keeps running after the last stream ends.
const IDLE_STOP_NS: u64 = 1000 * MS;
/// First retry interval for the driver; it doubles up to a minute, so a
/// machine without sound wakes `audio` rarely.
const RECONNECT_NS: u64 = 1000 * MS;
const RECONNECT_MAX_NS: u64 = 64_000 * MS;

const KEY_ACCEPT: u64 = 0;
const KEY_DRIVER: u64 = 1;
const KEY_CLIENT: u64 = 1 << 32;

/// The driver's stream.
struct Device {
    channel: Handle,
    mem: Registers,
    info: pcm::Info,
    ring_frames: u32,
    name: String,
}

/// While the device runs.
struct Playing {
    /// Frames the device has read (from its position).
    hw: u64,
    /// The position last seen, frames into the ring.
    last_pos: u32,
    /// Frames written to the ring.
    written: u64,
    last_service: u64,
    next_wake: u64,
}

struct Stream {
    owner: u64,
    id: u32,
    name: String,
    mem: Registers,
    event: Handle,
    capacity: u32,
    volume: u32,
    taken: u64,
    underruns: u64,
    /// It has given frames (before that, an empty ring is no under-run).
    started: bool,
    /// Closed by its owner: removed once played out.
    closing: bool,
}

struct Client {
    channel: Handle,
    name: String,
    next_stream: u32,
}

struct Audio {
    devmgr: Handle,
    waitset: Handle,
    device: Option<Device>,
    reconnect_at: u64,
    reconnect_ns: u64,
    playing: Option<Playing>,
    /// When the last stream went (0: streams open, or stopped).
    idle_since: u64,
    clients: BTreeMap<u64, Client>,
    next_client: u64,
    streams: Vec<Stream>,
    master: u32,
    device_underruns: u64,
    /// Under-runs of streams that have ended.
    ended_underruns: u64,
    /// Periods written ahead of the device.
    lead: u32,
    mix: Vec<i32>,
    reserved: bool,
    /// Periods served, and the latest wake-up after its period began.
    wakes: u64,
    late_max_ns: u64,
}

fn main() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(e) => {
            println!("audio: {e}");
            1
        }
    }
}

fn run() -> Result<(), String> {
    let devmgr = env::capability("connect:devmgr").ok_or("no devmgr connection")?;
    let accept = env::capability("accept").ok_or("no accept channel")?;
    let mut lead = 4;
    let mut args = env::args();
    while let Some(a) = args.next() {
        if a == b"--lead" {
            lead = args
                .next()
                .and_then(|v| core::str::from_utf8(v).ok()?.parse().ok())
                .filter(|l| (2..DEVICE_PERIODS).contains(l))
                .ok_or("--lead wants a number of periods from 2 to 15")?;
        }
    }
    let reserved = match env::capability("reservation") {
        Some(r) => match sys::thread_reserve(0, r) {
            Ok(()) => true,
            Err(e) => {
                println!("audio: cannot run in the reservation: {e:?}");
                false
            }
        },
        None => false,
    };
    let waitset = sys::waitset_create().map_err(|_| "no waitset")?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(|_| "cannot wait")?;
    let mut a = Audio {
        devmgr,
        waitset,
        device: None,
        reconnect_at: 0,
        reconnect_ns: RECONNECT_NS,
        playing: None,
        idle_since: 0,
        clients: BTreeMap::new(),
        next_client: 0,
        streams: Vec::new(),
        master: 100,
        device_underruns: 0,
        ended_underruns: 0,
        lead,
        mix: vec![0; PERIOD as usize * 2],
        reserved,
        wakes: 0,
        late_max_ns: 0,
    };
    // The driver may still be starting: try for 10 s, then every second.
    let until = clock_ns() + 10_000 * MS;
    while a.device.is_none() && clock_ns() < until {
        if a.connect().is_err() {
            vros_rt::thread::sleep_until(clock_ns() + 100 * MS);
        }
    }
    match &a.device {
        Some(d) => println!(
            "audio: {}; period {} ms, lead {} periods{}",
            d.name,
            PERIOD_NS / MS,
            a.lead,
            if a.reserved { ", reserved CPU time" } else { "" }
        ),
        None => {
            println!("audio: no audio device yet");
            a.reconnect_at = clock_ns() + RECONNECT_NS;
        }
    }
    let mut buf = vec![0u8; MESSAGE_BYTES_MAX];
    let mut results = [WaitResult::default(); 16];
    loop {
        a.tick(clock_ns());
        let n = match sys::waitset_wait(waitset, &mut results, a.deadline()) {
            Ok(n) => n,
            Err(Error::TimedOut) => 0,
            Err(e) => return Err(format!("waitset_wait: {e:?}")),
        };
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => a.accept(accept),
                KEY_DRIVER => a.driver_gone(),
                k => a.receive(k, &mut buf),
            }
        }
    }
}

/// A call to the driver; the reply body and handles.
fn pcm_call(channel: Handle, r: pcm::Request) -> Result<(Vec<u8>, Option<Handle>), Error> {
    let mut buf = [0u8; 512];
    let mut req = [0u8; pcm::Request::SIZE];
    r.encode(&mut req);
    buf[..req.len()].copy_from_slice(&req);
    let mut handles = [0 as Handle; 1];
    let got = sys::channel_call(channel, &mut buf, req.len(), &mut handles, 0, 0)?;
    let status = buf
        .get(..4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(Error::InvalidArgument)?;
    if status != 0 {
        for &h in &handles[..got.handles] {
            let _ = sys::handle_close(h);
        }
        return Err(Error::from_code(status).unwrap_or(Error::InvalidArgument));
    }
    Ok((
        buf[4..got.bytes].to_vec(),
        (got.handles == 1).then_some(handles[0]),
    ))
}

impl Audio {
    /// Opens the audio driver and sets up its stream.
    fn connect(&mut self) -> Result<(), Error> {
        let channel = process::open_device(self.devmgr, "audio")?;
        let set_up = || -> Result<Device, Error> {
            let (body, mo) = pcm_call(
                channel,
                pcm::Request {
                    op: pcm::op::OPEN,
                    period_frames: PERIOD,
                    periods: DEVICE_PERIODS,
                },
            )?;
            let mo = mo.ok_or(Error::InvalidArgument)?;
            let info = pcm::Info::decode(&body).ok_or(Error::InvalidArgument)?;
            let mapped = sys::vm_map(mo, 0, info.map_bytes as usize, perm::READ | perm::WRITE);
            let _ = sys::handle_close(mo);
            let mem = Registers::from_mapping(mapped?);
            let (status, _) = pcm_call(
                channel,
                pcm::Request {
                    op: pcm::op::STATUS,
                    ..Default::default()
                },
            )?;
            let name = String::from_utf8_lossy(&status)
                .lines()
                .next()
                .unwrap_or("")
                .into();
            Ok(Device {
                channel,
                mem,
                info,
                ring_frames: info.ring_bytes / FRAME_BYTES as u32,
                name,
            })
        };
        match set_up() {
            Ok(d) => {
                sys::waitset_add(self.waitset, channel, signal::PEER_CLOSED, KEY_DRIVER)?;
                self.device = Some(d);
                self.reconnect_at = 0;
                self.reconnect_ns = RECONNECT_NS;
                Ok(())
            }
            Err(e) => {
                let _ = sys::handle_close(channel);
                Err(e)
            }
        }
    }

    fn driver_gone(&mut self) {
        if let Some(d) = self.device.take() {
            println!("audio: the driver went away");
            let _ = sys::waitset_remove(self.waitset, KEY_DRIVER);
            let _ = sys::handle_close(d.channel);
            let _ = d.mem.unmap();
        }
        self.playing = None;
        self.reconnect_at = clock_ns() + RECONNECT_NS;
    }

    /// When the loop must wake next (0: only for a message).
    fn deadline(&self) -> u64 {
        if let Some(p) = &self.playing {
            return p.next_wake;
        }
        if self.device.is_none() {
            return self.reconnect_at;
        }
        0
    }

    /// Runs what is due at `now`.
    fn tick(&mut self, now: u64) {
        if self.device.is_none() {
            if self.reconnect_at != 0 && now >= self.reconnect_at {
                match self.connect() {
                    Ok(()) => println!("audio: {}", self.device.as_ref().map_or("", |d| &d.name)),
                    Err(_) => {
                        self.reconnect_ns = (self.reconnect_ns * 2).min(RECONNECT_MAX_NS);
                        self.reconnect_at = now + self.reconnect_ns;
                    }
                }
            }
            return;
        }
        if self.playing.is_none() {
            if !self.streams.is_empty() {
                self.start(now);
            }
            return;
        }
        let due = self.playing.as_ref().is_some_and(|p| now >= p.next_wake);
        if due {
            self.service(now);
        }
        if self.streams.is_empty() {
            if self.idle_since == 0 {
                self.idle_since = now;
            } else if now - self.idle_since >= IDLE_STOP_NS {
                self.stop();
            }
        } else {
            self.idle_since = 0;
        }
    }

    fn start(&mut self, now: u64) {
        let Some(d) = &self.device else { return };
        for i in 0..d.ring_frames as usize {
            d.mem.write::<u32>(i * FRAME_BYTES, 0);
        }
        let channel = d.channel;
        self.playing = Some(Playing {
            hw: 0,
            last_pos: 0,
            written: 0,
            last_service: now,
            next_wake: now + PERIOD_NS,
        });
        self.idle_since = 0;
        // Fill the lead before the device starts reading.
        self.write_ahead();
        if let Err(e) = pcm_call(
            channel,
            pcm::Request {
                op: pcm::op::START,
                ..Default::default()
            },
        ) {
            println!("audio: the device does not start: {e:?}");
            self.playing = None;
            return;
        }
        if let Some(p) = self.playing.as_mut() {
            p.last_service = clock_ns();
            p.next_wake = p.last_service + PERIOD_NS;
        }
    }

    fn stop(&mut self) {
        self.playing = None;
        self.idle_since = 0;
        if let Some(d) = &self.device {
            let _ = pcm_call(
                d.channel,
                pcm::Request {
                    op: pcm::op::STOP,
                    ..Default::default()
                },
            );
        }
    }

    /// One period: see where the device is and write ahead of it.
    fn service(&mut self, now: u64) {
        let (Some(d), Some(p)) = (&self.device, self.playing.as_mut()) else {
            return;
        };
        let late = now.saturating_sub(p.next_wake);
        self.late_max_ns = self.late_max_ns.max(late);
        self.wakes += 1;
        let ring = d.ring_frames;
        let bytes = d.mem.read::<u32>(d.info.position_at as usize).unwrap_or(0);
        let pos = (bytes / FRAME_BYTES as u32) % ring;
        let mut delta = u64::from((pos + ring - p.last_pos) % ring);
        // Away longer than the ring lasts: the position wrapped unseen.
        let elapsed_frames = (now - p.last_service) * u64::from(RATE) / 1_000_000_000;
        if elapsed_frames > u64::from(ring) {
            delta += (elapsed_frames - delta) / u64::from(ring) * u64::from(ring);
        }
        p.hw += delta;
        p.last_pos = pos;
        p.last_service = now;
        if p.hw > p.written {
            // The device read frames nobody wrote.
            self.device_underruns += 1;
            p.written = p.hw;
        }
        p.next_wake += PERIOD_NS;
        if p.next_wake <= now {
            p.next_wake = now + PERIOD_NS;
        }
        self.write_ahead();
        self.reap_closed();
    }

    /// Mixes periods until the lead is full.
    fn write_ahead(&mut self) {
        let Some(p) = self.playing.as_ref() else {
            return;
        };
        let target = p.hw + u64::from(self.lead * PERIOD);
        let mut at = p.written;
        while at < target {
            self.mix_period(at);
            at += u64::from(PERIOD);
        }
        if let Some(p) = self.playing.as_mut() {
            p.written = at;
        }
    }

    /// Mixes one period of every stream into the device ring at frame `at`.
    fn mix_period(&mut self, at: u64) {
        let Some(d) = &self.device else { return };
        self.mix.fill(0);
        for s in &mut self.streams {
            let written = s.mem.read::<u64>(stream::WRITTEN).unwrap_or(0);
            let avail = written
                .saturating_sub(s.taken)
                .min(u64::from(s.capacity));
            let n = avail.min(u64::from(PERIOD)) as usize;
            if n > 0 {
                s.started = true;
            }
            if n < PERIOD as usize && s.started && !s.closing {
                s.underruns += 1;
                s.mem.write::<u64>(stream::UNDERRUNS, s.underruns);
            }
            let gain = (s.volume * self.master) as i32;
            for i in 0..n {
                let index = ((s.taken + i as u64) % u64::from(s.capacity)) as usize;
                let frame = s
                    .mem
                    .read::<u32>(stream::HEADER + index * FRAME_BYTES)
                    .unwrap_or(0);
                let left = i32::from(frame as u16 as i16);
                let right = i32::from((frame >> 16) as u16 as i16);
                self.mix[2 * i] += left * gain / 10_000;
                self.mix[2 * i + 1] += right * gain / 10_000;
            }
            if n > 0 {
                s.taken += n as u64;
                s.mem.write::<u64>(stream::TAKEN, s.taken);
                let _ = sys::object_signal(s.event, 0, signal::SIGNALED);
            }
        }
        let clamp = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16 as u16;
        for i in 0..PERIOD as usize {
            let index = ((at + i as u64) % u64::from(d.ring_frames)) as usize;
            let word =
                u32::from(clamp(self.mix[2 * i])) | (u32::from(clamp(self.mix[2 * i + 1])) << 16);
            d.mem.write::<u32>(index * FRAME_BYTES, word);
        }
    }

    /// Removes closed streams that have played out.
    fn reap_closed(&mut self) {
        let mut i = 0;
        while i < self.streams.len() {
            let s = &self.streams[i];
            let written = s.mem.read::<u64>(stream::WRITTEN).unwrap_or(0);
            if s.closing && written <= s.taken {
                let s = self.streams.swap_remove(i);
                self.ended_underruns += s.underruns;
                Self::free(s);
            } else {
                i += 1;
            }
        }
    }

    fn free(s: Stream) {
        // Wake a client waiting for the last frames to go.
        let _ = sys::object_signal(s.event, 0, signal::SIGNALED);
        let _ = sys::handle_close(s.event);
        let _ = s.mem.unmap();
    }

    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            let key = KEY_CLIENT + self.next_client;
            self.next_client += 1;
            if sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                key,
            )
            .is_err()
            {
                let _ = sys::handle_close(handles[0]);
                continue;
            }
            self.clients.insert(
                key,
                Client {
                    channel: handles[0],
                    name: String::from_utf8_lossy(&name[..got.bytes]).into_owned(),
                    next_stream: 1,
                },
            );
        }
    }

    fn drop_client(&mut self, key: u64) {
        let Some(c) = self.clients.remove(&key) else {
            return;
        };
        let _ = sys::waitset_remove(self.waitset, key);
        let _ = sys::handle_close(c.channel);
        let mut i = 0;
        while i < self.streams.len() {
            if self.streams[i].owner == key {
                let s = self.streams.swap_remove(i);
                self.ended_underruns += s.underruns;
                Self::free(s);
            } else {
                i += 1;
            }
        }
    }

    /// Requests from client `key`, or its channel closed.
    fn receive(&mut self, key: u64, buf: &mut [u8]) {
        let Some(channel) = self.clients.get(&key).map(|c| c.channel) else {
            return;
        };
        let mut handles = [0 as Handle; 1];
        loop {
            match sys::channel_recv(channel, buf, &mut handles, 1) {
                Ok(got) => {
                    for &h in &handles[..got.handles] {
                        let _ = sys::handle_close(h);
                    }
                    let msg = &buf[..got.bytes];
                    let head = Head::decode(msg);
                    let data = msg.get(Head::SIZE..).unwrap_or(&[]);
                    let data = &data[..data.len().min(head.map_or(0, |h| h.len as usize))];
                    let data = String::from_utf8_lossy(data).into_owned();
                    let mut give = Vec::new();
                    let result = match head {
                        Some(h) if h.op == op::OPEN => self.open(key, &data).map(|(body, g)| {
                            give = g;
                            body
                        }),
                        Some(h) if h.op == op::CLOSE => self.close(key, h.stream),
                        Some(h) if h.op == op::VOLUME => self.volume(key, h, &data),
                        Some(h) if h.op == op::STATUS => Ok(self.status(key).into_bytes()),
                        _ => Err(Error::InvalidArgument),
                    };
                    let msg = match result {
                        Ok(body) => {
                            let mut m = Vec::with_capacity(4 + body.len());
                            m.extend_from_slice(&0i32.to_le_bytes());
                            m.extend_from_slice(&body[..body.len().min(MESSAGE_BYTES_MAX - 4)]);
                            m
                        }
                        Err(e) => e.code().to_le_bytes().to_vec(),
                    };
                    if sys::channel_reply(channel, got.call_id, &msg, &give).is_err() {
                        for h in give {
                            let _ = sys::handle_close(h);
                        }
                    }
                }
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => return self.drop_client(key),
            }
        }
    }

    fn open(&mut self, key: u64, name: &str) -> Result<(Vec<u8>, Vec<Handle>), Error> {
        if name.is_empty() || name.len() > stream::NAME_MAX || name.contains(['/', '\n']) {
            return Err(Error::InvalidArgument);
        }
        let client = self.clients.get_mut(&key).ok_or(Error::BadHandle)?;
        let capacity = STREAM_PERIODS * PERIOD;
        let map = (stream::HEADER + capacity as usize * FRAME_BYTES).next_multiple_of(4096);
        let mo = sys::mo_create(map as u64)?;
        let mapped = sys::vm_map(mo, 0, map, perm::READ | perm::WRITE);
        let mem = match mapped {
            Ok(m) => Registers::from_mapping(m),
            Err(e) => {
                let _ = sys::handle_close(mo);
                return Err(e);
            }
        };
        mem.write::<u32>(stream::VOLUME, 100);
        let event = sys::event_create()?;
        let give = (|| -> Result<Vec<Handle>, Error> {
            let theirs_mo = sys::handle_duplicate(
                mo,
                rights::READ | rights::WRITE | rights::MAP | rights::TRANSFER,
            )?;
            let theirs_event = sys::handle_duplicate(
                event,
                rights::WAIT | rights::SIGNAL | rights::TRANSFER,
            )
            .inspect_err(|_| {
                let _ = sys::handle_close(theirs_mo);
            })?;
            Ok(vec![theirs_mo, theirs_event])
        })();
        let _ = sys::handle_close(mo);
        let give = match give {
            Ok(g) => g,
            Err(e) => {
                let _ = sys::handle_close(event);
                let _ = mem.unmap();
                return Err(e);
            }
        };
        let id = client.next_stream;
        client.next_stream += 1;
        self.streams.push(Stream {
            owner: key,
            id,
            name: name.into(),
            mem,
            event,
            capacity,
            volume: 100,
            taken: 0,
            underruns: 0,
            started: false,
            closing: false,
        });
        let mut body = [0u8; Opened::SIZE];
        Opened {
            stream: id,
            capacity,
            period_frames: PERIOD,
            map_bytes: map as u32,
        }
        .encode(&mut body);
        Ok((body.to_vec(), give))
    }

    fn close(&mut self, key: u64, id: u32) -> Result<Vec<u8>, Error> {
        let s = self
            .streams
            .iter_mut()
            .find(|s| s.owner == key && s.id == id)
            .ok_or(Error::NotFound)?;
        s.closing = true;
        if self.playing.is_none() {
            // Nothing will play it out.
            self.reap_all_closing();
        }
        Ok(Vec::new())
    }

    fn reap_all_closing(&mut self) {
        let mut i = 0;
        while i < self.streams.len() {
            if self.streams[i].closing {
                let s = self.streams.swap_remove(i);
                self.ended_underruns += s.underruns;
                Self::free(s);
            } else {
                i += 1;
            }
        }
    }

    /// Whether client `key` sees and controls everything (the shell).
    fn is_shell(&self, key: u64) -> bool {
        self.clients.get(&key).is_some_and(|c| c.name == "shell")
    }

    fn volume(&mut self, key: u64, h: Head, target: &str) -> Result<Vec<u8>, Error> {
        if h.value > 100 {
            return Err(Error::InvalidArgument);
        }
        let shell = self.is_shell(key);
        if h.stream != 0 {
            let s = self
                .streams
                .iter_mut()
                .find(|s| s.owner == key && s.id == h.stream)
                .ok_or(Error::NotFound)?;
            s.volume = h.value;
            s.mem.write::<u32>(stream::VOLUME, h.value);
            return Ok(Vec::new());
        }
        if !shell {
            return Err(Error::AccessDenied);
        }
        if target == "master" {
            self.master = h.value;
            println!("audio: master volume {}%", h.value);
            return Ok(Vec::new());
        }
        let mut found = 0;
        for s in &mut self.streams {
            let owner = self.clients.get(&s.owner).map_or("", |c| c.name.as_str());
            let full = format!("{owner}/{}", s.name);
            if full == target || s.name == target {
                s.volume = h.value;
                s.mem.write::<u32>(stream::VOLUME, h.value);
                println!("audio: volume of {full} {}%", h.value);
                found += 1;
            }
        }
        if found == 0 {
            return Err(Error::NotFound);
        }
        Ok(Vec::new())
    }

    /// The audio panel: everything for the shell, else the client's own
    /// streams.
    fn status(&self, key: u64) -> String {
        let shell = self.is_shell(key);
        let mut s = String::new();
        if shell {
            match &self.device {
                Some(d) => {
                    let _ = writeln!(s, "device {}", d.name);
                }
                None => s.push_str("device none\n"),
            }
            let state = match &self.playing {
                Some(p) => format!(
                    "running, {:.1} s played",
                    p.hw as f64 / f64::from(RATE)
                ),
                None => "idle".into(),
            };
            let _ = writeln!(
                s,
                "{state}, period {} ms, lead {} ms{}",
                PERIOD_NS / MS,
                u64::from(self.lead) * PERIOD_NS / MS,
                if self.reserved { ", reserved" } else { "" }
            );
            let _ = writeln!(
                s,
                "under-runs device {} streams {}, latest wake-up {} us late",
                self.device_underruns,
                self.ended_underruns + self.streams.iter().map(|x| x.underruns).sum::<u64>(),
                self.late_max_ns / 1000
            );
            let _ = writeln!(s, "master volume {}%", self.master);
        }
        for st in &self.streams {
            if !shell && st.owner != key {
                continue;
            }
            let owner = self.clients.get(&st.owner).map_or("?", |c| c.name.as_str());
            let _ = writeln!(
                s,
                "stream {owner}/{} volume {}% played {:.1} s under-runs {}{}",
                st.name,
                st.volume,
                st.taken as f64 / f64::from(RATE),
                st.underruns,
                if st.closing { " closing" } else { "" }
            );
        }
        if !shell && s.is_empty() {
            s.push_str("no streams\n");
        }
        s
    }
}
