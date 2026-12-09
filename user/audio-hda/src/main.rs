//! `audio-hda`: the Intel High Definition Audio driver. Started by
//! `devmgr` with its `device`, `domain` and `accept` capabilities. It
//! resets the controller, talks to codecs one verb at a time through the
//! immediate command registers, finds an output path (an audio output
//! converter feeding an output pin, directly or through one mixer or
//! selector) and runs one output stream: 48 kHz, 16-bit, stereo. Its client
//! (`audio`) gets the PCM protocol (`vros_abi::audioproto::pcm`): one
//! memory object holding the sample ring the device reads by DMA and the
//! controller's DMA position buffer. No interrupts: the client paces itself
//! by the position. One client at a time: a new connection replaces the old
//! one.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use vros_rt::audioproto::FRAME_BYTES;
use vros_rt::audioproto::pcm::{Info, Request, op};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, WaitResult, clock_ns, env, pci, perm, println, rights, signal, thread};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

// Controller registers.
const GCAP: usize = 0x00;
const GCTL: usize = 0x08;
const STATESTS: usize = 0x0E;
const INTCTL: usize = 0x20;
const IC: usize = 0x60;
const IR: usize = 0x64;
const ICS: usize = 0x68;
const DPLBASE: usize = 0x70;
const DPUBASE: usize = 0x74;
const SD_BASE: usize = 0x80;
const SD_SIZE: usize = 0x20;
// Stream descriptor registers.
const SD_CTL: usize = 0x00;
const SD_LPIB: usize = 0x04;
const SD_CBL: usize = 0x08;
const SD_LVI: usize = 0x0C;
const SD_FMT: usize = 0x12;
const SD_BDPL: usize = 0x18;
const SD_BDPU: usize = 0x1C;
const CTL_RESET: u32 = 1 << 0;
const CTL_RUN: u32 = 1 << 1;

/// 48 kHz, 16 bits, two channels.
const FORMAT: u16 = 0x0011;
/// The stream tag shared by the stream descriptor and the converter.
const TAG: u32 = 1;

// Codec verbs (12-bit verbs with an 8-bit payload, or 4-bit verbs with a
// 16-bit payload) and parameters.
const GET_PARAMETER: u32 = 0xF00;
const GET_CONNECTIONS: u32 = 0xF02;
const SET_SELECT: u32 = 0x701;
const SET_POWER: u32 = 0x705;
const SET_STREAM: u32 = 0x706;
const SET_PIN: u32 = 0x707;
const SET_EAPD: u32 = 0x70C;
const GET_CONFIG: u32 = 0xF1C;
const SET_FORMAT4: u32 = 0x2;
const SET_AMP4: u32 = 0x3;
const PAR_VENDOR: u32 = 0x00;
const PAR_NODES: u32 = 0x04;
const PAR_FUNCTION: u32 = 0x05;
const PAR_WIDGET: u32 = 0x09;
const PAR_PIN: u32 = 0x0C;
const PAR_CONNECTIONS: u32 = 0x0E;
const PAR_OUT_AMP: u32 = 0x12;
const PAR_IN_AMP: u32 = 0x0D;

const KEY_ACCEPT: u64 = 0;
const KEY_CHANNEL: u64 = 1;

/// Limits on what a client may ask for.
const PERIODS: core::ops::RangeInclusive<u32> = 2..=32;
const PERIOD_FRAMES: core::ops::RangeInclusive<u32> = 32..=4800;

/// Widget types.
const W_OUTPUT: u32 = 0;
const W_MIXER: u32 = 2;
const W_SELECTOR: u32 = 3;
const W_PIN: u32 = 4;

#[derive(Clone, Debug, Default)]
struct Widget {
    nid: u32,
    kind: u32,
    connections: Vec<u32>,
}

/// The output path: converter, an optional mixer or selector, pin.
#[derive(Clone, Debug)]
struct Path {
    cad: u32,
    vendor: u32,
    nodes: Vec<u32>,
    pin_kind: &'static str,
}

/// The shared buffer: the sample ring, then the position block.
struct Buffer {
    mo: Handle,
    mem: Registers,
    iova: u64,
    info: Info,
}

struct Hda {
    regs: Registers,
    domain: Handle,
    /// Offset of the first output stream descriptor.
    sd: usize,
    /// Its index among all stream descriptors (for the position block).
    sd_index: usize,
    path: Path,
    /// The buffer descriptor list (private: only the device reads it).
    bdl: Registers,
    bdl_iova: u64,
    buffer: Option<Buffer>,
    running: bool,
    client: Option<Handle>,
    waitset: Handle,
    vendor_device: (u32, u32),
}

fn main() -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("audio-hda: missing device, domain or accept capability");
        return 1;
    };
    let mut d = match setup(device, domain) {
        Ok(d) => d,
        Err(e) => {
            println!("audio-hda: {e}");
            return 1;
        }
    };
    if sys::waitset_add(d.waitset, accept, signal::READABLE, KEY_ACCEPT).is_err() {
        println!("audio-hda: cannot wait");
        return 1;
    }
    println!("audio-hda: {}", d.describe());
    let mut results = [WaitResult::default(); 4];
    loop {
        let n = match sys::waitset_wait(d.waitset, &mut results, 0) {
            Ok(n) => n,
            Err(e) => {
                println!("audio-hda: waitset_wait: {e:?}");
                return 1;
            }
        };
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => d.accept(accept),
                _ => d.call(),
            }
        }
    }
}

/// Polls `done` every 50 µs for up to `ms` milliseconds.
fn wait_for(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let until = clock_ns() + ms * 1_000_000;
    loop {
        if done() {
            return true;
        }
        if clock_ns() >= until {
            return false;
        }
        thread::sleep_until(clock_ns() + 50_000);
    }
}

fn setup(device: Handle, domain: Handle) -> Result<Hda, String> {
    let e = |what: &str| {
        let what = String::from(what);
        move |e: Error| format!("{what}: {e:?}")
    };
    let id = sys::pci_config_read(device, 0, 4).map_err(e("config read"))?;
    let command = sys::pci_config_read(device, pci::COMMAND, 2).map_err(e("config read"))?;
    sys::pci_config_write(
        device,
        pci::COMMAND,
        2,
        command | u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER),
    )
    .map_err(e("enable decoding and bus mastering"))?;
    let bar = sys::pci_bar_get(device, 0).map_err(e("BAR 0"))?;
    let regs = sys::mmio_map(bar, perm::READ | perm::WRITE);
    let _ = sys::handle_close(bar);
    let regs = regs.map_err(e("map BAR 0"))?;
    let r32 = |at: usize| regs.read::<u32>(at).unwrap_or(0);

    // Controller reset: enter, leave, then give codecs time to report.
    regs.write::<u32>(GCTL, r32(GCTL) & !1);
    if !wait_for(100, || r32(GCTL) & 1 == 0) {
        return Err("the controller does not enter reset".into());
    }
    regs.write::<u32>(GCTL, r32(GCTL) | 1);
    if !wait_for(100, || r32(GCTL) & 1 == 1) {
        return Err("the controller does not leave reset".into());
    }
    thread::sleep_until(clock_ns() + 1_000_000);
    regs.write::<u32>(INTCTL, 0);
    let gcap = u32::from(regs.read::<u16>(GCAP).unwrap_or(0));
    let inputs = ((gcap >> 8) & 0xF) as usize;
    let outputs = ((gcap >> 12) & 0xF) as usize;
    if outputs == 0 {
        return Err("no output stream descriptors".into());
    }
    let codecs = u32::from(regs.read::<u16>(STATESTS).unwrap_or(0)) & 0x7FFF;
    let (bdl_mo, bdl_iova) = sys::dma_buffer_create(domain, 4096).map_err(e("BDL buffer"))?;
    let bdl_map =
        sys::vm_map(bdl_mo, 0, 4096, perm::READ | perm::WRITE).map_err(e("map the BDL"))?;
    let _ = sys::handle_close(bdl_mo);
    let bdl = Registers::from_mapping(bdl_map);
    let mut hda = Hda {
        regs,
        domain,
        sd: SD_BASE + inputs * SD_SIZE,
        sd_index: inputs,
        path: Path {
            cad: 0,
            vendor: 0,
            nodes: Vec::new(),
            pin_kind: "",
        },
        bdl,
        bdl_iova,
        buffer: None,
        running: false,
        client: None,
        waitset: sys::waitset_create().map_err(e("waitset"))?,
        vendor_device: (id & 0xFFFF, id >> 16),
    };
    let mut found = None;
    for cad in 0..15 {
        if codecs & (1 << cad) != 0
            && let Some(p) = hda.find_path(cad)
        {
            found = Some(p);
            break;
        }
    }
    hda.path = found.ok_or_else(|| format!("no codec with an output path (codecs {codecs:#x})"))?;
    hda.power_path();
    Ok(hda)
}

impl Hda {
    fn r32(&self, at: usize) -> u32 {
        self.regs.read::<u32>(at).unwrap_or(0)
    }

    /// Sends one verb through the immediate command registers; its
    /// response, or `None` after 10 ms without one.
    fn command(&self, cad: u32, nid: u32, verb: u32) -> Option<u32> {
        let ics = |h: &Self| h.regs.read::<u16>(ICS).unwrap_or(1);
        if !wait_for(10, || ics(self) & 1 == 0) {
            return None;
        }
        self.regs.write::<u32>(IC, (cad << 28) | (nid << 20) | verb);
        // Clear "response valid", set "busy".
        self.regs.write::<u16>(ICS, 0b11);
        if !wait_for(10, || ics(self) & 0b11 == 0b10) {
            return None;
        }
        Some(self.r32(IR))
    }

    fn verb(&self, cad: u32, nid: u32, verb: u32, payload: u32) -> Option<u32> {
        self.command(cad, nid, (verb << 8) | (payload & 0xFF))
    }

    fn verb4(&self, cad: u32, nid: u32, verb: u32, payload: u32) -> Option<u32> {
        self.command(cad, nid, (verb << 16) | (payload & 0xFFFF))
    }

    fn param(&self, cad: u32, nid: u32, param: u32) -> u32 {
        self.verb(cad, nid, GET_PARAMETER, param).unwrap_or(0)
    }

    /// The nodes a node's subordinate node count names.
    fn nodes(&self, cad: u32, nid: u32) -> core::ops::Range<u32> {
        let v = self.param(cad, nid, PAR_NODES);
        let start = (v >> 16) & 0xFF;
        start..start + (v & 0xFF)
    }

    /// A widget's connection list (ranges expanded).
    fn connections(&self, cad: u32, nid: u32) -> Vec<u32> {
        let len = self.param(cad, nid, PAR_CONNECTIONS);
        let long = len & 0x80 != 0;
        let count = len & 0x7F;
        let (per, bits) = if long { (2, 16) } else { (4, 8) };
        let mut out: Vec<u32> = Vec::new();
        let mut i = 0;
        while i < count {
            let word = self.verb(cad, nid, GET_CONNECTIONS, i).unwrap_or(0);
            for k in 0..per {
                if i + k >= count {
                    break;
                }
                let e = (word >> (k * bits)) & ((1 << bits) - 1);
                let range = e & (1 << (bits - 1)) != 0;
                let n = e & ((1 << (bits - 1)) - 1);
                match (range, out.last()) {
                    (true, Some(&prev)) if n > prev && n - prev <= 64 => {
                        out.extend(prev + 1..=n);
                    }
                    _ => out.push(n),
                }
            }
            i += per;
        }
        out
    }

    /// Walks codec `cad`'s audio function groups for an output path.
    fn find_path(&self, cad: u32) -> Option<Path> {
        let vendor = self.param(cad, 0, PAR_VENDOR);
        for fg in self.nodes(cad, 0) {
            if self.param(cad, fg, PAR_FUNCTION) & 0xFF != 1 {
                continue;
            }
            let _ = self.verb(cad, fg, SET_POWER, 0);
            let widgets: Vec<Widget> = self
                .nodes(cad, fg)
                .map(|nid| {
                    let caps = self.param(cad, nid, PAR_WIDGET);
                    let kind = (caps >> 20) & 0xF;
                    let connections = if caps & (1 << 8) != 0 {
                        self.connections(cad, nid)
                    } else {
                        Vec::new()
                    };
                    Widget {
                        nid,
                        kind,

                        connections,
                    }
                })
                .collect();
            let by = |nid: u32| widgets.iter().find(|w| w.nid == nid);
            // Pins that can output and are connected, best kind first.
            let mut pins: Vec<(u32, &Widget, &'static str)> = widgets
                .iter()
                .filter(|w| w.kind == W_PIN && self.param(cad, w.nid, PAR_PIN) & (1 << 4) != 0)
                .filter_map(|w| {
                    let config = self.verb(cad, w.nid, GET_CONFIG, 0).unwrap_or(0);
                    if config >> 30 == 1 {
                        return None; // No physical connection.
                    }
                    let (rank, name) = match (config >> 20) & 0xF {
                        0 => (0, "line out"),
                        1 => (1, "speaker"),
                        2 => (2, "headphones"),
                        _ => (3, "output pin"),
                    };
                    Some((rank, w, name))
                })
                .collect();
            pins.sort_by_key(|p| p.0);
            for (_, pin, name) in pins {
                for &c in &pin.connections {
                    let Some(w) = by(c) else { continue };
                    if w.kind == W_OUTPUT {
                        return Some(Path {
                            cad,
                            vendor,
                            nodes: alloc::vec![c, pin.nid],
                            pin_kind: name,
                        });
                    }
                    if w.kind == W_MIXER || w.kind == W_SELECTOR {
                        for &c2 in &w.connections {
                            if by(c2).is_some_and(|x| x.kind == W_OUTPUT) {
                                return Some(Path {
                                    cad,
                                    vendor,
                                    nodes: alloc::vec![c2, c, pin.nid],
                                    pin_kind: name,
                                });
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// Powers the path's widgets, selects each hop, unmutes amplifiers at
    /// 0 dB and enables the pin's output.
    fn power_path(&self) {
        let cad = self.path.cad;
        let nodes = &self.path.nodes;
        for (i, &nid) in nodes.iter().enumerate() {
            let _ = self.verb(cad, nid, SET_POWER, 0);
            let caps = self.param(cad, nid, PAR_WIDGET);
            if i > 0 {
                // Select the previous hop where the widget has a choice.
                let from = nodes[i - 1];
                let list = self.connections(cad, nid);
                let index = list.iter().position(|&c| c == from).unwrap_or(0) as u32;
                let kind = (caps >> 20) & 0xF;
                if list.len() > 1 && kind != W_MIXER {
                    let _ = self.verb(cad, nid, SET_SELECT, index);
                }
                if caps & (1 << 1) != 0 {
                    // Input amplifier on that connection: unmute at 0 dB.
                    let gain = self.param(cad, nid, PAR_IN_AMP) & 0x7F;
                    let _ = self.verb4(cad, nid, SET_AMP4, 0x7000 | (index << 8) | gain);
                }
            }
            if caps & (1 << 2) != 0 {
                let gain = self.param(cad, nid, PAR_OUT_AMP) & 0x7F;
                let _ = self.verb4(cad, nid, SET_AMP4, 0xB000 | gain);
            }
        }
        if let Some(&pin) = nodes.last() {
            let headphones = self.path.pin_kind == "headphones";
            let _ = self.verb(cad, pin, SET_PIN, if headphones { 0xC0 } else { 0x40 });
            if self.param(cad, pin, PAR_PIN) & (1 << 16) != 0 {
                let _ = self.verb(cad, pin, SET_EAPD, 0x02);
            }
        }
    }

    fn describe(&self) -> String {
        let (v, d) = self.vendor_device;
        let nodes: Vec<String> = self.path.nodes.iter().map(|n| format!("{n}")).collect();
        format!(
            "controller {v:04x}:{d:04x}, codec {} ({:04x}:{:04x}), {} through nodes {}",
            self.path.cad,
            self.path.vendor >> 16,
            self.path.vendor & 0xFFFF,
            self.path.pin_kind,
            nodes.join(" -> ")
        )
    }

    fn sd_read(&self, at: usize) -> u32 {
        self.r32(self.sd + at)
    }

    /// Stops the stream and resets its descriptor.
    fn stop(&mut self) {
        let ctl = self.sd_read(SD_CTL);
        self.regs.write::<u32>(self.sd + SD_CTL, ctl & !CTL_RUN);
        let _ = wait_for(10, || self.sd_read(SD_CTL) & CTL_RUN == 0);
        self.regs.write::<u32>(self.sd + SD_CTL, CTL_RESET);
        let _ = wait_for(10, || self.sd_read(SD_CTL) & CTL_RESET != 0);
        self.regs.write::<u32>(self.sd + SD_CTL, 0);
        let _ = wait_for(10, || self.sd_read(SD_CTL) & CTL_RESET == 0);
        let _ = self.verb(self.path.cad, self.path.nodes[0], SET_STREAM, 0);
        self.running = false;
    }

    /// Sets up (or keeps) the shared buffer for `period_frames` x `periods`.
    fn open(&mut self, period_frames: u32, periods: u32) -> Result<Info, Error> {
        let period_bytes = period_frames as usize * FRAME_BYTES;
        if !PERIODS.contains(&periods)
            || !PERIOD_FRAMES.contains(&period_frames)
            || !period_bytes.is_multiple_of(128)
        {
            return Err(Error::InvalidArgument);
        }
        if self.running {
            self.stop();
        }
        if let Some(b) = &self.buffer
            && b.info.period_frames == period_frames
            && b.info.periods == periods
        {
            return Ok(b.info);
        }
        let ring = period_bytes * periods as usize;
        let position_at = ring.next_multiple_of(128);
        let map = (position_at + 128).next_multiple_of(4096);
        let (mo, iova) = sys::dma_buffer_create(self.domain, map)?;
        let mem = Registers::from_mapping(sys::vm_map(mo, 0, map, perm::READ | perm::WRITE)?);
        let info = Info {
            period_frames,
            periods,
            ring_bytes: ring as u32,
            position_at: (position_at + 8 * self.sd_index) as u32,
            map_bytes: map as u32,
        };
        // Buffer descriptor list: one entry per period.
        for p in 0..periods as usize {
            let at = p * 16;
            self.bdl.write::<u64>(at, iova + (p * period_bytes) as u64);
            self.bdl.write::<u32>(at + 8, period_bytes as u32);
            self.bdl.write::<u32>(at + 12, 0);
        }
        if let Some(old) = self.buffer.take() {
            // Its device addresses stay in the domain until the driver ends.
            let _ = old.mem.unmap();
            let _ = sys::handle_close(old.mo);
        }
        self.buffer = Some(Buffer {
            mo,
            mem,
            iova,
            info,
        });
        Ok(info)
    }

    fn start(&mut self) -> Result<(), Error> {
        let b = self.buffer.as_ref().ok_or(Error::InvalidArgument)?;
        let info = b.info;
        let pos_base = b.iova + info.position_at as u64 - 8 * self.sd_index as u64;
        b.mem.write::<u32>(info.position_at as usize, 0);
        if self.running {
            self.stop();
        }
        let sd = self.sd;
        self.regs.write::<u32>(sd + SD_CBL, info.ring_bytes);
        self.regs
            .write::<u16>(sd + SD_LVI, (info.periods - 1) as u16);
        self.regs.write::<u16>(sd + SD_FMT, FORMAT);
        self.regs.write::<u32>(sd + SD_BDPL, self.bdl_iova as u32);
        self.regs
            .write::<u32>(sd + SD_BDPU, (self.bdl_iova >> 32) as u32);
        self.regs.write::<u32>(DPLBASE, pos_base as u32 | 1);
        self.regs.write::<u32>(DPUBASE, (pos_base >> 32) as u32);
        let cad = self.path.cad;
        let dac = self.path.nodes[0];
        let _ = self.verb4(cad, dac, SET_FORMAT4, u32::from(FORMAT));
        let _ = self.verb(cad, dac, SET_STREAM, TAG << 4);
        self.regs.write::<u32>(sd + SD_CTL, (TAG << 20) | CTL_RUN);
        if !wait_for(10, || self.sd_read(SD_CTL) & CTL_RUN != 0) {
            return Err(Error::TimedOut);
        }
        self.running = true;
        Ok(())
    }

    fn status(&self) -> String {
        let mut s = self.describe();
        match &self.buffer {
            Some(b) => s.push_str(&format!(
                "\nstream: {} periods of {} frames, {}, read position {} bytes",
                b.info.periods,
                b.info.period_frames,
                if self.running { "running" } else { "stopped" },
                self.sd_read(SD_LPIB)
            )),
            None => s.push_str("\nstream: not set up"),
        }
        s
    }

    /// A new client from `devmgr` replaces the current one.
    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            self.drop_client();
            let _ = sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                KEY_CHANNEL,
            );
            self.client = Some(handles[0]);
        }
    }

    fn drop_client(&mut self) {
        if let Some(c) = self.client.take() {
            let _ = sys::waitset_remove(self.waitset, KEY_CHANNEL);
            let _ = sys::handle_close(c);
            if self.running {
                self.stop();
            }
        }
    }

    /// A call from the client, or its channel closed.
    fn call(&mut self) {
        let Some(channel) = self.client else {
            return;
        };
        let mut buf = [0u8; 64];
        let got = match sys::channel_recv(channel, &mut buf, &mut [], 1) {
            Ok(got) => got,
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => return self.drop_client(),
        };
        let mut reply: Vec<u8> = Vec::from(0i32.to_le_bytes());
        let mut give: Vec<Handle> = Vec::new();
        let result = match Request::decode(&buf[..got.bytes]) {
            Some(r) if r.op == op::OPEN => self.open(r.period_frames, r.periods).and_then(|info| {
                let b = self.buffer.as_ref().ok_or(Error::NotFound)?;
                let (_, rights_held) = sys::handle_info(b.mo)?;
                give.push(sys::handle_duplicate(b.mo, rights_held & !rights::EXECUTE)?);
                let mut out = [0u8; Info::SIZE];
                info.encode(&mut out);
                reply.extend_from_slice(&out);
                Ok(())
            }),
            Some(r) if r.op == op::START => self.start(),
            Some(r) if r.op == op::STOP => {
                if self.running {
                    self.stop();
                }
                Ok(())
            }
            Some(r) if r.op == op::STATUS => {
                reply.extend_from_slice(self.status().as_bytes());
                Ok(())
            }
            _ => Err(Error::InvalidArgument),
        };
        if let Err(e) = result {
            reply.clear();
            reply.extend_from_slice(&e.code().to_le_bytes());
        }
        if sys::channel_reply(channel, got.call_id, &reply, &give).is_err() {
            for h in give {
                let _ = sys::handle_close(h);
            }
        }
    }
}
