//! `usb-xhci`: the xHCI (USB host controller) driver (docs/plans/M11.md).
//! Started by `devmgr` with `device`, `domain`, `accept` and `bus`.
//!
//! It resets the controller and gives it a device context array, a command
//! ring and one event ring on interrupter 0 (MSI-X entry 0). Every
//! connected port is reset and its device enumerated: a slot enabled, the
//! device addressed, its device and configuration descriptors read, every
//! endpoint of its first configuration configured and the configuration
//! set. Hubs are handled here (their ports powered, reset and watched
//! through the hub's status-change endpoint), so a device behind a hub is
//! enumerated like any other, with a route string. Each interface of a
//! device that is not a hub is announced to `devmgr` on `bus`
//! (`vros_abi::usbproto::Attach`) with an opener channel; `devmgr` sends
//! sessions on it, which class drivers use to read the descriptors, get
//! DMA buffers and run control, bulk and interrupt transfers. Port status
//! changes (root and hub ports) are hot-plug: a device that leaves has its
//! transfers failed (`status::GONE`), its sessions and opener closed and
//! its slot disabled.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{Ordering, compiler_fence};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::usbproto::{
    self, Attach, Endpoint, Head, Info, SESSION, kind, op, speed, status, std_request,
};
use vros_rt::{Error, WaitResult, clock_ns, env, pci, perm, println, signal, thread};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

// Capability registers.
const CAPLENGTH: usize = 0x00;
const HCSPARAMS1: usize = 0x04;
const HCSPARAMS2: usize = 0x08;
const HCCPARAMS1: usize = 0x10;
const DBOFF: usize = 0x14;
const RTSOFF: usize = 0x18;
// Operational registers (from CAPLENGTH).
const USBCMD: usize = 0x00;
const USBSTS: usize = 0x04;
const CRCR: usize = 0x18;
const DCBAAP: usize = 0x30;
const CONFIG: usize = 0x38;
const PORTS: usize = 0x400;
const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const CMD_INTE: u32 = 1 << 2;
const STS_HALTED: u32 = 1 << 0;
const STS_EINT: u32 = 1 << 3;
const STS_CNR: u32 = 1 << 11;
// Interrupter 0 (from RTSOFF).
const IMAN: usize = 0x20;
const IMOD: usize = 0x24;
const ERSTSZ: usize = 0x28;
const ERSTBA: usize = 0x30;
const ERDP: usize = 0x38;
// PORTSC bits.
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_CHANGES: u32 = 0x7F << 17;
const PORT_PRC: u32 = 1 << 21;
/// Bits kept when writing PORTSC: port power and the wake enables.
const PORT_KEEP: u32 = PORT_PP | (7 << 25);

// TRB types.
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_EVALUATE_CONTEXT: u32 = 13;
const TRB_RESET_ENDPOINT: u32 = 14;
const TRB_STOP_ENDPOINT: u32 = 15;
const TRB_SET_DEQUEUE: u32 = 16;
const EV_TRANSFER: u32 = 32;
const EV_COMMAND: u32 = 33;
const EV_PORT: u32 = 34;
// TRB control bits.
const C_CYCLE: u32 = 1 << 0;
const C_TOGGLE: u32 = 1 << 1;
const C_ISP: u32 = 1 << 2;
const C_CHAIN: u32 = 1 << 4;
const C_IOC: u32 = 1 << 5;
const C_IDT: u32 = 1 << 6;
const C_DIR_IN: u32 = 1 << 16;
// Completion codes.
const CC_SUCCESS: u32 = 1;
const CC_STALL: u32 = 6;
const CC_SHORT: u32 = 13;

/// TRBs per ring (the last is the link back).
const RING_TRBS: usize = 256;
const PAGE: usize = 4096;
/// How long a command or a control transfer may take.
const COMMAND_NS: u64 = 2_000_000_000;
/// Hub class requests and features.
const HUB_PORT_RESET: u16 = 4;
const HUB_PORT_POWER: u16 = 8;
const HUB_C_PORT_CONNECTION: u16 = 16;
const HUB_C_PORT_RESET: u16 = 20;
const CLASS_HUB: u8 = 9;

const KEY_IRQ: u64 = 0;
const KEY_OPENER: u64 = 1 << 32;
const KEY_SESSION: u64 = 2 << 32;
const KEY_ACCEPT: u64 = 3 << 32;

type Trb = [u32; 4];

/// A page-aligned DMA buffer the controller reaches at `iova`.
struct Dma {
    mem: Registers,
    iova: u64,
}

impl Dma {
    fn new(domain: Handle, size: usize) -> Result<Self, Error> {
        let size = size.div_ceil(PAGE) * PAGE;
        let (mo, iova) = sys::dma_buffer_create(domain, size)?;
        let map = sys::vm_map(mo, 0, size, perm::READ | perm::WRITE);
        let _ = sys::handle_close(mo);
        Ok(Self {
            mem: Registers::from_mapping(map?),
            iova,
        })
    }

    fn w32(&self, at: usize, v: u32) {
        self.mem.write::<u32>(at, v);
    }

    fn r32(&self, at: usize) -> u32 {
        self.mem.read::<u32>(at).unwrap_or(0)
    }

    fn w64(&self, at: usize, v: u64) {
        self.w32(at, v as u32);
        self.w32(at + 4, (v >> 32) as u32);
    }

    fn zero(&self) {
        let mut at = 0;
        while at < self.mem.len() {
            self.mem.write::<u64>(at, 0);
            at += 8;
        }
    }
}

/// Free pages for contexts and rings, reused after a device leaves (only
/// this driver and the controller ever see them).
struct Pages {
    domain: Handle,
    free: Vec<Dma>,
}

impl Pages {
    fn take(&mut self) -> Result<Dma, Error> {
        let page = match self.free.pop() {
            Some(p) => p,
            None => Dma::new(self.domain, PAGE)?,
        };
        page.zero();
        Ok(page)
    }

    fn give(&mut self, page: Dma) {
        self.free.push(page);
    }
}

/// A command or transfer ring: one page of TRBs, the last a link back.
struct Ring {
    page: Dma,
    enqueue: usize,
    cycle: bool,
    /// TRBs given to the controller and not yet completed.
    used: usize,
}

impl Ring {
    fn new(pages: &mut Pages) -> Result<Self, Error> {
        let page = pages.take()?;
        let link = (RING_TRBS - 1) * 16;
        page.w64(link, page.iova);
        page.w32(link + 8, 0);
        page.w32(link + 12, (TRB_LINK << 10) | C_TOGGLE);
        Ok(Self {
            page,
            enqueue: 0,
            cycle: true,
            used: 0,
        })
    }

    /// Room for `n` more TRBs.
    fn room(&self, n: usize) -> bool {
        self.used + n < RING_TRBS - 2
    }

    /// Writes one TRB (the cycle bit last); its address.
    fn push(&mut self, trb: Trb) -> u64 {
        let at = self.enqueue * 16;
        let iova = self.page.iova + at as u64;
        self.page.w32(at, trb[0]);
        self.page.w32(at + 4, trb[1]);
        self.page.w32(at + 8, trb[2]);
        compiler_fence(Ordering::SeqCst);
        self.page
            .w32(at + 12, (trb[3] & !C_CYCLE) | u32::from(self.cycle));
        self.used += 1;
        self.enqueue += 1;
        if self.enqueue == RING_TRBS - 1 {
            // Hand the link over and wrap.
            let link = self.enqueue * 16;
            let ctl = self.page.r32(link + 12);
            compiler_fence(Ordering::SeqCst);
            self.page
                .w32(link + 12, (ctl & !C_CYCLE) | u32::from(self.cycle));
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        iova
    }

    /// Where the next TRB goes, with the cycle state (for Set TR Dequeue).
    fn dequeue_pointer(&self) -> u64 {
        (self.page.iova + self.enqueue as u64 * 16) | u64::from(self.cycle)
    }
}

/// A hub's state.
struct Hub {
    ports: u8,
    /// Depth below the root (a hub on a root port is 1).
    tier: u8,
    /// The status-change endpoint's DCI and whether a transfer is out.
    dci: usize,
    polling: bool,
    /// Its status-change bitmap buffer.
    page: Dma,
}

/// One device on the bus.
struct Device {
    slot: u8,
    speed: u8,
    /// Root port, then hub ports, `.` between.
    path: String,
    root_port: u8,
    route: u32,
    /// The hub (slot, port) it is plugged into, if not a root port.
    parent: Option<(u8, u8)>,
    out_ctx: Dma,
    in_ctx: Dma,
    rings: Vec<Option<Ring>>,
    endpoints: Vec<(u8, Endpoint)>,
    device_desc: [u8; 18],
    config: Vec<u8>,
    hub: Option<Hub>,
}

/// A transfer the controller has not finished.
struct Pending {
    slot: u8,
    dci: usize,
    /// Its TRBs: address and length.
    trbs: Vec<(u64, u32)>,
    owner: Owner,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// A session's request: answered with its head.
    Session(usize, Head),
    /// A hub's status-change transfer.
    Hub(u8),
}

struct Opener {
    channel: Handle,
    slot: u8,
    interface: u8,
}

struct Session {
    channel: Handle,
    slot: u8,
    interface: u8,
    /// Its DMA buffers: address and size.
    buffers: Vec<(u64, usize)>,
}

struct Xhci {
    regs: Registers,
    op: usize,
    rt: usize,
    db: usize,
    ctx: usize,
    max_slots: u8,
    ports: u8,
    domain: Handle,
    pages: Pages,
    dcbaa: Dma,
    cmd: Ring,
    events: Dma,
    ev_dequeue: usize,
    ev_cycle: bool,
    /// Control transfer data.
    scratch: Dma,
    irq: Handle,
    waitset: Handle,
    bus: Handle,
    devices: Vec<Option<Device>>,
    /// Which slot each root port's device has.
    root: Vec<Option<u8>>,
    /// Events read while waiting for something else.
    deferred: VecDeque<Trb>,
    pending: Vec<Pending>,
    openers: Vec<Option<Opener>>,
    sessions: Vec<Option<Session>>,
}

fn main() -> i32 {
    let (Some(device), Some(domain), Some(bus)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("bus"),
    ) else {
        println!("usb-xhci: missing device, domain or bus capability");
        return 1;
    };
    let accept = env::capability("accept");
    let mut x = match Xhci::start(device, domain, bus) {
        Ok(x) => x,
        Err((what, e)) => {
            println!("usb-xhci: {what}: {e:?}");
            return 1;
        }
    };
    if let Some(a) = accept {
        let _ = sys::waitset_add(x.waitset, a, signal::READABLE, KEY_ACCEPT);
    }
    for port in 1..=x.ports {
        x.port_changed(port);
    }
    x.run(accept)
}

/// The bytes of a setup packet.
fn setup(request_type: u8, request: u8, value: u16, index: u16, len: u16) -> [u8; 8] {
    let mut s = [0u8; 8];
    s[0] = request_type;
    s[1] = request;
    s[2..4].copy_from_slice(&value.to_le_bytes());
    s[4..6].copy_from_slice(&index.to_le_bytes());
    s[6..8].copy_from_slice(&len.to_le_bytes());
    s
}

/// The device context index of endpoint `address`.
fn dci(address: u8) -> usize {
    let n = usize::from(address & 0x0F);
    if n == 0 {
        1
    } else {
        n * 2 + usize::from(address >> 7)
    }
}

/// A USB status for a completion code.
fn status_of(code: u32) -> i32 {
    match code {
        CC_SUCCESS | CC_SHORT => status::OK,
        CC_STALL => status::STALL,
        _ => status::IO,
    }
}

impl Xhci {
    fn start(device: Handle, domain: Handle, bus: Handle) -> Result<Self, (&'static str, Error)> {
        let at = |what| move |e| (what, e);
        let command = sys::pci_config_read(device, pci::COMMAND, 2).map_err(at("config read"))?;
        sys::pci_config_write(
            device,
            pci::COMMAND,
            2,
            command | u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER),
        )
        .map_err(at("enable decoding and bus mastering"))?;
        let bar = sys::pci_bar_get(device, 0).map_err(at("BAR 0"))?;
        let regs = sys::mmio_map(bar, perm::READ | perm::WRITE).map_err(at("map BAR 0"))?;
        let r32 = |at: usize| regs.read::<u32>(at).unwrap_or(0);
        let op = usize::from(regs.read::<u8>(CAPLENGTH).unwrap_or(0));
        let hcs1 = r32(HCSPARAMS1);
        let hcs2 = r32(HCSPARAMS2);
        let hcc1 = r32(HCCPARAMS1);
        let max_slots = (hcs1 & 0xFF).min(64) as u8;
        let ports = (hcs1 >> 24) as u8;
        let ctx = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };
        let db = (r32(DBOFF) & !3) as usize;
        let rt = (r32(RTSOFF) & !0x1F) as usize;
        let scratchpads = (((hcs2 >> 21) & 0x1F) << 5) | ((hcs2 >> 27) & 0x1F);
        legacy_handoff(&regs, hcc1);
        // Stop and reset.
        let w_op = |at: usize, v: u32| regs.write::<u32>(op + at, v);
        let r_op = |at: usize| r32(op + at);
        w_op(USBCMD, r_op(USBCMD) & !CMD_RUN);
        wait_for(|| r_op(USBSTS) & STS_HALTED != 0, 100).ok_or(("halt", Error::TimedOut))?;
        w_op(USBCMD, CMD_RESET);
        wait_for(
            || r_op(USBCMD) & CMD_RESET == 0 && r_op(USBSTS) & STS_CNR == 0,
            1000,
        )
        .ok_or(("reset", Error::TimedOut))?;
        let mut pages = Pages {
            domain,
            free: Vec::new(),
        };
        w_op(CONFIG, u32::from(max_slots));
        let dcbaa = pages.take().map_err(at("device context array"))?;
        if scratchpads > 0 {
            let array = pages.take().map_err(at("scratchpad array"))?;
            for i in 0..scratchpads as usize {
                let page = pages.take().map_err(at("scratchpad"))?;
                // Kept by the controller until it stops: a Dma page is
                // mapped until the domain goes, so it needs no keeping here.
                array.w64(i * 8, page.iova);
            }
            dcbaa.w64(0, array.iova);
        }
        regs.write::<u32>(op + DCBAAP, dcbaa.iova as u32);
        regs.write::<u32>(op + DCBAAP + 4, (dcbaa.iova >> 32) as u32);
        let cmd = Ring::new(&mut pages).map_err(at("command ring"))?;
        let crcr = cmd.page.iova | 1;
        regs.write::<u32>(op + CRCR, crcr as u32);
        regs.write::<u32>(op + CRCR + 4, (crcr >> 32) as u32);
        // One event ring segment of a page, described by a one-entry table.
        let events = pages.take().map_err(at("event ring"))?;
        let erst = pages.take().map_err(at("event ring table"))?;
        erst.w64(0, events.iova);
        erst.w32(8, (PAGE / 16) as u32);
        let ir = rt;
        regs.write::<u32>(ir + ERSTSZ, 1);
        regs.write::<u32>(ir + ERDP, events.iova as u32);
        regs.write::<u32>(ir + ERDP + 4, (events.iova >> 32) as u32);
        regs.write::<u32>(ir + ERSTBA, erst.iova as u32);
        regs.write::<u32>(ir + ERSTBA + 4, (erst.iova >> 32) as u32);
        // At most one interrupt per 100 µs (units of 250 ns).
        regs.write::<u32>(ir + IMOD, 400);
        regs.write::<u32>(ir + IMAN, 0b11);
        let irq = sys::interrupt_bind(device, 0).map_err(at("MSI-X entry 0"))?;
        let scratch = pages.take().map_err(at("control buffer"))?;
        let waitset = sys::waitset_create().map_err(at("waitset"))?;
        sys::waitset_add(waitset, irq, signal::SIGNALED, KEY_IRQ).map_err(at("wait"))?;
        w_op(USBCMD, CMD_RUN | CMD_INTE);
        wait_for(|| r_op(USBSTS) & STS_HALTED == 0, 100).ok_or(("run", Error::TimedOut))?;
        let name =
            String::from_utf8_lossy(env::var(b"VROS_INSTANCE").unwrap_or_default()).into_owned();
        println!(
            "usb-xhci: controller {}ready: {ports} ports, {max_slots} slots, {ctx}-byte contexts{}",
            if name.is_empty() {
                String::new()
            } else {
                format!("{name} ")
            },
            if scratchpads > 0 {
                format!(", {scratchpads} scratchpad pages")
            } else {
                String::new()
            }
        );
        Ok(Self {
            regs,
            op,
            rt,
            db,
            ctx,
            max_slots,
            ports,
            domain,
            pages,
            dcbaa,
            cmd,
            events,
            ev_dequeue: 0,
            ev_cycle: true,
            scratch,
            irq,
            waitset,
            bus,
            devices: (0..=max_slots).map(|_| None).collect(),
            root: (0..=ports).map(|_| None).collect(),
            deferred: VecDeque::new(),
            pending: Vec::new(),
            openers: Vec::new(),
            sessions: Vec::new(),
        })
    }

    fn portsc(&self, port: u8) -> u32 {
        self.regs
            .read::<u32>(self.op + PORTS + 0x10 * (usize::from(port) - 1))
            .unwrap_or(0)
    }

    fn set_portsc(&self, port: u8, v: u32) {
        self.regs
            .write::<u32>(self.op + PORTS + 0x10 * (usize::from(port) - 1), v);
    }

    fn ring_doorbell(&self, slot: u8, target: u32) {
        compiler_fence(Ordering::SeqCst);
        self.regs
            .write::<u32>(self.db + usize::from(slot) * 4, target);
    }

    // ---- Events ----

    /// The next event on the ring, if the controller has written one.
    fn read_event(&mut self) -> Option<Trb> {
        let at = self.ev_dequeue * 16;
        let ctl = self.events.r32(at + 12);
        if (ctl & C_CYCLE != 0) != self.ev_cycle {
            return None;
        }
        compiler_fence(Ordering::SeqCst);
        let trb = [
            self.events.r32(at),
            self.events.r32(at + 4),
            self.events.r32(at + 8),
            ctl,
        ];
        self.ev_dequeue += 1;
        if self.ev_dequeue == PAGE / 16 {
            self.ev_dequeue = 0;
            self.ev_cycle = !self.ev_cycle;
        }
        Some(trb)
    }

    /// Tells the controller how far events were read, and clears the
    /// interrupt.
    fn events_done(&self) {
        let p = self.events.iova + self.ev_dequeue as u64 * 16;
        let ir = self.rt;
        self.regs.write::<u32>(ir + ERDP, (p as u32) | (1 << 3));
        self.regs.write::<u32>(ir + ERDP + 4, (p >> 32) as u32);
        self.regs.write::<u32>(ir + IMAN, 0b11);
        self.regs.write::<u32>(self.op + USBSTS, STS_EINT);
    }

    /// Reads events until one `matches` (others are kept for the main
    /// loop), waiting at most [`COMMAND_NS`].
    fn wait_event(&mut self, matches: &dyn Fn(&Trb) -> bool) -> Option<Trb> {
        let deadline = clock_ns() + COMMAND_NS;
        loop {
            let _ = sys::interrupt_ack(self.irq);
            while let Some(e) = self.read_event() {
                if matches(&e) {
                    self.events_done();
                    return Some(e);
                }
                self.deferred.push_back(e);
            }
            self.events_done();
            if clock_ns() >= deadline {
                return None;
            }
            let _ = sys::object_wait_one(self.irq, signal::SIGNALED, deadline);
        }
    }

    /// Runs a command; its completion code and slot id.
    fn command(&mut self, trb: Trb) -> Result<(u32, u8), Error> {
        if !self.cmd.room(1) {
            return Err(Error::ShouldWait);
        }
        let at = self.cmd.push(trb);
        self.cmd.used -= 1;
        self.ring_doorbell(0, 0);
        let e = self
            .wait_event(&|e| {
                (e[3] >> 10) & 0x3F == EV_COMMAND && u64::from(e[0]) | (u64::from(e[1]) << 32) == at
            })
            .ok_or(Error::TimedOut)?;
        Ok((e[2] >> 24, (e[3] >> 24) as u8))
    }

    /// A command that must succeed.
    fn command_ok(&mut self, trb: Trb, what: &str) -> Result<u8, Error> {
        match self.command(trb)? {
            (CC_SUCCESS, slot) => Ok(slot),
            (code, _) => {
                println!("usb-xhci: {what} failed (completion code {code})");
                Err(Error::IoError)
            }
        }
    }

    // ---- Contexts ----

    fn in_slot(&self, d: &Device) -> usize {
        let _ = d;
        self.ctx
    }

    fn in_ep(&self, dci: usize) -> usize {
        self.ctx * (dci + 1)
    }

    /// Fills endpoint `dci`'s input context.
    fn write_ep(&self, d: &Device, dci: usize, ep: &Endpoint, ring: &Ring) {
        let c = self.in_ep(dci);
        let ep_type = match (ep.kind, ep.address & 0x80 != 0) {
            (kind::CONTROL, _) => 4,
            (kind::ISOCHRONOUS, false) => 1,
            (kind::BULK, false) => 2,
            (kind::INTERRUPT, false) => 3,
            (kind::ISOCHRONOUS, true) => 5,
            (kind::BULK, true) => 6,
            _ => 7,
        };
        // Interval as 2^n units of 125 µs.
        let interval = match (ep.kind, d.speed) {
            (kind::INTERRUPT | kind::ISOCHRONOUS, speed::FULL | speed::LOW)
                if ep.kind == kind::INTERRUPT =>
            {
                // bInterval in ms: the largest 2^n * 125 µs within it.
                let units = u32::from(ep.interval.max(1)) * 8;
                31 - units.leading_zeros()
            }
            (kind::INTERRUPT | kind::ISOCHRONOUS, _) => u32::from(ep.interval.clamp(1, 16)) - 1,
            _ => 0,
        }
        .min(15);
        let mps = u32::from(ep.max_packet.max(8));
        let burst = u32::from(ep.max_burst);
        let esit = if ep.kind == kind::INTERRUPT {
            mps * (burst + 1)
        } else {
            0
        };
        let avg = if ep.kind == kind::CONTROL {
            8
        } else if ep.kind == kind::INTERRUPT {
            mps.min(1024)
        } else {
            3072
        };
        d.in_ctx.w32(c, interval << 16);
        d.in_ctx.w32(
            c + 4,
            (3 << 1) | (ep_type << 3) | (burst << 8) | (mps << 16),
        );
        d.in_ctx.w64(c + 8, ring.dequeue_pointer());
        d.in_ctx.w32(c + 16, avg | ((esit & 0xFFFF) << 16));
    }

    /// Fills the slot context: `entries` context entries.
    fn write_slot(&self, d: &Device, entries: usize) {
        let c = self.in_slot(d);
        let mut dw0 = (d.route & 0xF_FFFF) | (u32::from(d.speed) << 20) | ((entries as u32) << 27);
        let mut dw1 = u32::from(d.root_port) << 16;
        if let Some(h) = &d.hub {
            dw0 |= 1 << 26;
            dw1 |= u32::from(h.ports) << 24;
        }
        d.in_ctx.w32(c, dw0);
        d.in_ctx.w32(c + 4, dw1);
        d.in_ctx.w32(c + 8, 0);
    }

    fn set_adds(&self, d: &Device, adds: u32) {
        d.in_ctx.w32(0, 0);
        d.in_ctx.w32(4, adds);
    }

    // ---- Control transfers ----

    /// A control transfer on `slot`'s endpoint 0: setup, then `data` (IN
    /// fills it; OUT sends it). Bytes moved, or the USB status.
    fn control(&mut self, slot: u8, setup_packet: [u8; 8], data: &mut [u8]) -> Result<usize, i32> {
        let len = data.len().min(PAGE);
        let input = setup_packet[0] & 0x80 != 0;
        if !input {
            self.scratch.mem.copy_in(0, &data[..len]);
        }
        let Some(ring) = self
            .devices
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
            .and_then(|d| d.rings.get_mut(1))
            .and_then(Option::as_mut)
        else {
            return Err(status::GONE);
        };
        if !ring.room(3) {
            return Err(status::IO);
        }
        let trt = match (len, input) {
            (0, _) => 0,
            (_, false) => 2,
            (_, true) => 3,
        };
        let setup_lo = u32::from_le_bytes([
            setup_packet[0],
            setup_packet[1],
            setup_packet[2],
            setup_packet[3],
        ]);
        let setup_hi = u32::from_le_bytes([
            setup_packet[4],
            setup_packet[5],
            setup_packet[6],
            setup_packet[7],
        ]);
        ring.push([
            setup_lo,
            setup_hi,
            8,
            (TRB_SETUP << 10) | C_IDT | (trt << 16),
        ]);
        let mut data_trb = None;
        if len > 0 {
            let dir = if input { C_DIR_IN } else { 0 };
            data_trb = Some(ring.push([
                self.scratch.iova as u32,
                (self.scratch.iova >> 32) as u32,
                len as u32,
                (TRB_DATA << 10) | dir | C_ISP | C_IOC,
            ]));
        }
        let status_dir = if len > 0 && input { 0 } else { C_DIR_IN };
        let status_trb = ring.push([0, 0, 0, (TRB_STATUS << 10) | status_dir | C_IOC]);
        ring.used -= if len > 0 { 3 } else { 2 };
        self.ring_doorbell(slot, 1);
        let mut moved = len;
        loop {
            let Some(e) = self.wait_event(&|e| {
                (e[3] >> 10) & 0x3F == EV_TRANSFER
                    && (e[3] >> 24) as u8 == slot
                    && (e[3] >> 16) & 0x1F == 1
            }) else {
                return Err(status::IO);
            };
            let at = u64::from(e[0]) | (u64::from(e[1]) << 32);
            let code = e[2] >> 24;
            if Some(at) == data_trb {
                moved = len - (e[2] & 0xFF_FFFF) as usize;
            }
            if code != CC_SUCCESS && code != CC_SHORT {
                self.recover(slot, 1);
                return Err(status_of(code));
            }
            if at == status_trb {
                break;
            }
        }
        if input {
            self.scratch.mem.copy_out(0, &mut data[..moved]);
        }
        Ok(moved)
    }

    /// GET_DESCRIPTOR into `buf`; bytes read.
    fn descriptor(
        &mut self,
        slot: u8,
        request_type: u8,
        kind: u8,
        index: u16,
        buf: &mut [u8],
    ) -> Result<usize, i32> {
        let s = setup(
            request_type,
            std_request::GET_DESCRIPTOR,
            u16::from(kind) << 8,
            index,
            buf.len() as u16,
        );
        self.control(slot, s, buf)
    }

    /// After an endpoint halted or must be emptied: resets or stops it and
    /// moves its dequeue pointer past everything given to it, failing
    /// what was pending there.
    fn recover(&mut self, slot: u8, dci: usize) {
        let Some(d) = self.devices.get(usize::from(slot)).and_then(Option::as_ref) else {
            return;
        };
        let state = d.out_ctx.r32(self.ctx * dci) & 7;
        let target = (u32::from(slot) << 24) | ((dci as u32) << 16);
        match state {
            2 => {
                let _ = self.command([0, 0, 0, (TRB_RESET_ENDPOINT << 10) | target]);
            }
            1 => {
                let _ = self.command([0, 0, 0, (TRB_STOP_ENDPOINT << 10) | target]);
            }
            _ => {}
        }
        let Some(p) = self
            .devices
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .and_then(|d| d.rings.get(dci))
            .and_then(Option::as_ref)
            .map(Ring::dequeue_pointer)
        else {
            return;
        };
        let _ = self.command([
            p as u32,
            (p >> 32) as u32,
            0,
            (TRB_SET_DEQUEUE << 10) | target,
        ]);
        let gone: Vec<usize> = (0..self.pending.len())
            .rev()
            .filter(|&i| self.pending[i].slot == slot && self.pending[i].dci == dci)
            .collect();
        for i in gone {
            let p = self.pending.remove(i);
            self.finish(p, status::IO, 0);
        }
    }

    // ---- Ports and enumeration ----

    /// A root port's state may have changed: enumerate a new device,
    /// forget a gone one.
    fn port_changed(&mut self, port: u8) {
        let sc = self.portsc(port);
        // Clear the change bits.
        self.set_portsc(port, (sc & PORT_KEEP) | (sc & PORT_CHANGES));
        let present = sc & PORT_CCS != 0;
        match (present, self.root[usize::from(port)]) {
            (true, None) => {
                if let Err(e) = self.attach_root(port) {
                    println!("usb-xhci: port {port}: device not usable: {e:?}");
                }
            }
            (false, Some(slot)) => self.detach(slot),
            (true, Some(slot)) if sc & PORT_PED == 0 => {
                // Disabled under us (a new device in the same moment).
                self.detach(slot);
                if let Err(e) = self.attach_root(port) {
                    println!("usb-xhci: port {port}: device not usable: {e:?}");
                }
            }
            _ => {}
        }
    }

    fn attach_root(&mut self, port: u8) -> Result<(), Error> {
        let sc = self.portsc(port);
        if sc & PORT_PED == 0 {
            // USB 2 ports need a reset to enable; USB 3 ports train alone.
            self.set_portsc(port, (sc & PORT_KEEP) | PORT_PR);
            if wait_for(|| self.portsc(port) & PORT_PRC != 0, 500).is_none() {
                return Err(Error::TimedOut);
            }
            let sc = self.portsc(port);
            self.set_portsc(port, (sc & PORT_KEEP) | PORT_PRC);
        }
        let sc = self.portsc(port);
        if sc & PORT_PED == 0 || sc & PORT_CCS == 0 {
            return Err(Error::NotFound);
        }
        let speed = ((sc >> 10) & 0xF) as u8;
        let slot = self.enumerate(port, 0, format!("{port}"), speed, None)?;
        self.root[usize::from(port)] = Some(slot);
        Ok(())
    }

    /// Enumerates a device: slot, address, descriptors, configuration.
    fn enumerate(
        &mut self,
        root_port: u8,
        route: u32,
        path: String,
        speed: u8,
        parent: Option<(u8, u8)>,
    ) -> Result<u8, Error> {
        let slot = self.command_ok([0, 0, 0, TRB_ENABLE_SLOT << 10], "enable slot")?;
        if slot == 0 || slot > self.max_slots {
            return Err(Error::IoError);
        }
        let out_ctx = self.pages.take()?;
        let in_ctx = self.pages.take()?;
        let ep0 = Ring::new(&mut self.pages)?;
        self.dcbaa.w64(usize::from(slot) * 8, out_ctx.iova);
        let mut rings: Vec<Option<Ring>> = (0..32).map(|_| None).collect();
        let mps0 = match speed {
            speed::HIGH => 64,
            speed::SUPER => 512,
            _ => 8,
        };
        let control = Endpoint {
            address: 0,
            kind: kind::CONTROL,
            max_packet: mps0,
            interval: 0,
            max_burst: 0,
        };
        let d = Device {
            slot,
            speed,
            path,
            root_port,
            route,
            parent,
            out_ctx,
            in_ctx,
            rings: Vec::new(),
            endpoints: Vec::new(),
            device_desc: [0; 18],
            config: Vec::new(),
            hub: None,
        };
        self.set_adds(&d, 0b11);
        self.write_slot(&d, 1);
        self.write_ep(&d, 1, &control, &ep0);
        let in_iova = d.in_ctx.iova;
        rings[1] = Some(ep0);
        let d = Device { rings, ..d };
        self.devices[usize::from(slot)] = Some(d);
        let addressed = self.command_ok(
            [
                in_iova as u32,
                (in_iova >> 32) as u32,
                0,
                (TRB_ADDRESS_DEVICE << 10) | (u32::from(slot) << 24),
            ],
            "address device",
        );
        if let Err(e) = addressed.and_then(|_| self.configure(slot)) {
            self.forget(slot);
            return Err(e);
        }
        Ok(slot)
    }

    /// Reads the descriptors and configures every endpoint.
    fn configure(&mut self, slot: u8) -> Result<(), Error> {
        let io = |_| Error::IoError;
        let mut head = [0u8; 8];
        self.descriptor(slot, 0x80, std_request::DESC_DEVICE, 0, &mut head)
            .map_err(io)?;
        let speed = self.device(slot).map_or(0, |d| d.speed);
        let mps = if speed == speed::SUPER {
            1u16 << head[7].min(9)
        } else {
            u16::from(head[7])
        };
        let current = self
            .device(slot)
            .map_or(0, |d| d.in_ctx.r32(self.in_ep(1) + 4) >> 16) as u16;
        if mps >= 8 && mps != current {
            if let Some(d) = self.device(slot) {
                let c = self.in_ep(1);
                let dw1 = d.in_ctx.r32(c + 4);
                d.in_ctx.w32(c + 4, (dw1 & 0xFFFF) | (u32::from(mps) << 16));
                self.set_adds(d, 0b10);
            }
            let in_iova = self.device(slot).map_or(0, |d| d.in_ctx.iova);
            self.command_ok(
                [
                    in_iova as u32,
                    (in_iova >> 32) as u32,
                    0,
                    (TRB_EVALUATE_CONTEXT << 10) | (u32::from(slot) << 24),
                ],
                "evaluate context",
            )?;
        }
        let mut desc = [0u8; 18];
        self.descriptor(slot, 0x80, std_request::DESC_DEVICE, 0, &mut desc)
            .map_err(io)?;
        let mut c9 = [0u8; 9];
        self.descriptor(slot, 0x80, std_request::DESC_CONFIGURATION, 0, &mut c9)
            .map_err(io)?;
        let total = usize::from(u16::from_le_bytes([c9[2], c9[3]])).clamp(9, PAGE);
        let mut config = alloc::vec![0u8; total];
        let n = self
            .descriptor(slot, 0x80, std_request::DESC_CONFIGURATION, 0, &mut config)
            .map_err(io)?;
        config.truncate(n);
        let value = config.get(5).copied().unwrap_or(1);
        let is_hub = desc[4] == CLASS_HUB;
        // Every endpoint of every interface (alternate setting 0).
        let interfaces: Vec<u8> = usbproto::descriptors(&config)
            .filter(|(t, d)| *t == std_request::DESC_INTERFACE && d.len() >= 9 && d[3] == 0)
            .map(|(_, d)| d[2])
            .collect();
        let endpoints: Vec<(u8, Endpoint)> = interfaces
            .iter()
            .flat_map(|&i| usbproto::endpoints(&config, i).map(move |e| (i, e)))
            .filter(|(_, e)| e.kind != kind::ISOCHRONOUS)
            .collect();
        let mut hub = None;
        if is_hub {
            let mut hd = [0u8; 9];
            self.descriptor(slot, 0xA0, std_request::DESC_HUB, 0, &mut hd)
                .map_err(io)?;
            let ports = hd[2].min(15);
            let tier = self
                .device(slot)
                .and_then(|d| d.parent)
                .and_then(|(p, _)| self.device(p))
                .and_then(|p| p.hub.as_ref())
                .map_or(1, |h| h.tier + 1);
            let dci = endpoints
                .iter()
                .find(|(_, e)| e.kind == kind::INTERRUPT && e.address & 0x80 != 0)
                .map_or(0, |(_, e)| dci(e.address));
            hub = Some(Hub {
                ports,
                tier,
                dci,
                polling: false,
                page: self.pages.take()?,
            });
        }
        // Rings and contexts for the endpoints.
        let mut adds = 1u32;
        let mut max_dci = 1;
        let mut rings = Vec::new();
        for (_, e) in &endpoints {
            rings.push((dci(e.address), *e, Ring::new(&mut self.pages)?));
        }
        let Some(mut d) = self.devices[usize::from(slot)].take() else {
            return Err(Error::NotFound);
        };
        d.device_desc = desc;
        d.config = config;
        d.endpoints = endpoints;
        d.hub = hub;
        for (i, e, ring) in &rings {
            self.write_ep(&d, *i, e, ring);
            adds |= 1 << i;
            max_dci = max_dci.max(*i);
        }
        self.set_adds(&d, adds);
        self.write_slot(&d, max_dci);
        for (i, _, ring) in rings {
            d.rings[i] = Some(ring);
        }
        let in_iova = d.in_ctx.iova;
        self.devices[usize::from(slot)] = Some(d);
        self.command_ok(
            [
                in_iova as u32,
                (in_iova >> 32) as u32,
                0,
                (TRB_CONFIGURE_ENDPOINT << 10) | (u32::from(slot) << 24),
            ],
            "configure endpoint",
        )?;
        self.control(
            slot,
            setup(0, std_request::SET_CONFIGURATION, u16::from(value), 0, 0),
            &mut [],
        )
        .map_err(io)?;
        let d = self.device(slot).ok_or(Error::NotFound)?;
        let vendor = u16::from_le_bytes([desc[8], desc[9]]);
        let product = u16::from_le_bytes([desc[10], desc[11]]);
        println!(
            "usb-xhci: {} (slot {slot}): {vendor:04x}:{product:04x}, {}, {} interface(s){}",
            d.path,
            speed::name(d.speed),
            interfaces.len(),
            if is_hub {
                format!(", hub with {} ports", d.hub.as_ref().map_or(0, |h| h.ports))
            } else {
                String::new()
            }
        );
        if is_hub {
            self.hub_start(slot);
        } else {
            for i in interfaces {
                self.announce(slot, i);
            }
        }
        Ok(())
    }

    fn device(&self, slot: u8) -> Option<&Device> {
        self.devices.get(usize::from(slot)).and_then(Option::as_ref)
    }

    /// Announces interface `interface` of `slot` to `devmgr`.
    fn announce(&mut self, slot: u8, interface: u8) {
        let Some(d) = self.device(slot) else {
            return;
        };
        let Some((_, desc)) = usbproto::descriptors(&d.config).find(|(t, x)| {
            *t == std_request::DESC_INTERFACE && x.len() >= 9 && x[2] == interface && x[3] == 0
        }) else {
            return;
        };
        let mut a = Attach {
            vendor: u16::from_le_bytes([d.device_desc[8], d.device_desc[9]]),
            product: u16::from_le_bytes([d.device_desc[10], d.device_desc[11]]),
            class: desc[5],
            subclass: desc[6],
            protocol: desc[7],
            interface,
            speed: d.speed,
            ..Attach::default()
        };
        a.set_path(format!("{}:{interface}", d.path).as_bytes());
        let Ok((ours, theirs)) = sys::channel_create() else {
            return;
        };
        let mut b = [0u8; Attach::SIZE];
        a.encode(&mut b);
        if sys::channel_send(self.bus, &b, &[theirs]).is_err() {
            let _ = sys::handle_close(ours);
            let _ = sys::handle_close(theirs);
            println!("usb-xhci: devmgr does not take announcements");
            return;
        }
        let index = free_slot(&mut self.openers);
        let _ = sys::waitset_add(
            self.waitset,
            ours,
            signal::READABLE | signal::PEER_CLOSED,
            KEY_OPENER | index as u64,
        );
        self.openers[index] = Some(Opener {
            channel: ours,
            slot,
            interface,
        });
    }

    /// A device left: its children too, its transfers failed, its sessions
    /// and openers closed, its slot disabled.
    fn detach(&mut self, slot: u8) {
        let children: Vec<u8> = self
            .devices
            .iter()
            .flatten()
            .filter(|d| d.parent.is_some_and(|(p, _)| p == slot))
            .map(|d| d.slot)
            .collect();
        for c in children {
            self.detach(c);
        }
        if let Some(d) = self.device(slot) {
            println!("usb-xhci: {} (slot {slot}) left", d.path);
        }
        self.forget(slot);
    }

    /// Drops everything about `slot`.
    fn forget(&mut self, slot: u8) {
        let mine: Vec<usize> = (0..self.pending.len())
            .rev()
            .filter(|&i| self.pending[i].slot == slot)
            .collect();
        for i in mine {
            let p = self.pending.remove(i);
            self.finish(p, status::GONE, 0);
        }
        for i in 0..self.sessions.len() {
            if self.sessions[i].as_ref().is_some_and(|s| s.slot == slot) {
                self.close_session(i);
            }
        }
        for i in 0..self.openers.len() {
            if let Some(o) = self.openers[i].take_if(|o| o.slot == slot) {
                let _ = sys::waitset_remove(self.waitset, KEY_OPENER | i as u64);
                let _ = sys::handle_close(o.channel);
            }
        }
        let _ = self.command([0, 0, 0, (TRB_DISABLE_SLOT << 10) | (u32::from(slot) << 24)]);
        self.dcbaa.w64(usize::from(slot) * 8, 0);
        if let Some(r) = self.root.iter_mut().find(|r| **r == Some(slot)) {
            *r = None;
        }
        if let Some(d) = self
            .devices
            .get_mut(usize::from(slot))
            .and_then(Option::take)
        {
            self.pages.give(d.out_ctx);
            self.pages.give(d.in_ctx);
            for ring in d.rings.into_iter().flatten() {
                self.pages.give(ring.page);
            }
            if let Some(h) = d.hub {
                self.pages.give(h.page);
            }
        }
    }

    // ---- Hubs ----

    fn hub_request(
        &mut self,
        slot: u8,
        request_type: u8,
        request: u8,
        feature: u16,
        port: u8,
        data: &mut [u8],
    ) -> Result<usize, i32> {
        self.control(
            slot,
            setup(
                request_type,
                request,
                feature,
                u16::from(port),
                data.len() as u16,
            ),
            data,
        )
    }

    /// Powers a new hub's ports, enumerates what is connected and starts
    /// watching for changes.
    fn hub_start(&mut self, slot: u8) {
        let ports = self
            .device(slot)
            .and_then(|d| d.hub.as_ref())
            .map_or(0, |h| h.ports);
        for port in 1..=ports {
            let _ = self.hub_request(
                slot,
                0x23,
                std_request::SET_FEATURE,
                HUB_PORT_POWER,
                port,
                &mut [],
            );
        }
        // Power-on to power-good, generously.
        thread::sleep_until(clock_ns() + 100_000_000);
        for port in 1..=ports {
            self.hub_port_changed(slot, port);
        }
        self.hub_poll(slot);
    }

    /// Port `port` of hub `slot` may have changed.
    fn hub_port_changed(&mut self, slot: u8, port: u8) {
        let mut st = [0u8; 4];
        if self
            .hub_request(slot, 0xA3, std_request::GET_STATUS, 0, port, &mut st)
            .is_err()
        {
            return;
        }
        let status_bits = u16::from_le_bytes([st[0], st[1]]);
        let change = u16::from_le_bytes([st[2], st[3]]);
        for bit in 0..5u16 {
            if change & (1 << bit) != 0 {
                let _ = self.hub_request(
                    slot,
                    0x23,
                    std_request::CLEAR_FEATURE,
                    HUB_C_PORT_CONNECTION + bit,
                    port,
                    &mut [],
                );
            }
        }
        let connected = status_bits & 1 != 0;
        let child = self
            .devices
            .iter()
            .flatten()
            .find(|d| d.parent == Some((slot, port)))
            .map(|d| d.slot);
        match (connected, child) {
            (true, None) => {
                if let Err(e) = self.hub_attach(slot, port) {
                    let path = self.device(slot).map_or(String::new(), |d| d.path.clone());
                    println!("usb-xhci: {path}.{port}: device not usable: {e:?}");
                }
            }
            (false, Some(c)) => self.detach(c),
            (true, Some(c)) if change & 1 != 0 => {
                self.detach(c);
                let _ = self.hub_attach(slot, port);
            }
            _ => {}
        }
    }

    fn hub_attach(&mut self, slot: u8, port: u8) -> Result<(), Error> {
        let _ = self.hub_request(
            slot,
            0x23,
            std_request::SET_FEATURE,
            HUB_PORT_RESET,
            port,
            &mut [],
        );
        let deadline = clock_ns() + 500_000_000;
        let mut st = [0u8; 4];
        loop {
            thread::sleep_until(clock_ns() + 10_000_000);
            self.hub_request(slot, 0xA3, std_request::GET_STATUS, 0, port, &mut st)
                .map_err(|_| Error::IoError)?;
            if u16::from_le_bytes([st[2], st[3]]) & (1 << 4) != 0 {
                break;
            }
            if clock_ns() > deadline {
                return Err(Error::TimedOut);
            }
        }
        let _ = self.hub_request(
            slot,
            0x23,
            std_request::CLEAR_FEATURE,
            HUB_C_PORT_RESET,
            port,
            &mut [],
        );
        let bits = u16::from_le_bytes([st[0], st[1]]);
        if bits & 0b11 != 0b11 {
            return Err(Error::NotFound);
        }
        let speed = if bits & (1 << 9) != 0 {
            speed::LOW
        } else if bits & (1 << 10) != 0 {
            speed::HIGH
        } else {
            speed::FULL
        };
        let hub = self.device(slot).ok_or(Error::NotFound)?;
        let tier = hub.hub.as_ref().map_or(1, |h| h.tier);
        let route = hub.route | (u32::from(port.min(15)) << (4 * (u32::from(tier) - 1)));
        let path = format!("{}.{port}", hub.path);
        let root = hub.root_port;
        self.enumerate(root, route, path, speed, Some((slot, port)))?;
        Ok(())
    }

    /// Gives hub `slot`'s status-change endpoint a transfer.
    fn hub_poll(&mut self, slot: u8) {
        let Some(d) = self
            .devices
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return;
        };
        let Some(h) = d.hub.as_mut() else {
            return;
        };
        if h.polling || h.dci == 0 {
            return;
        }
        let len = (u32::from(h.ports) + 8) / 8;
        let iova = h.page.iova;
        let dci = h.dci;
        let Some(ring) = d.rings.get_mut(dci).and_then(Option::as_mut) else {
            return;
        };
        let at = ring.push([
            iova as u32,
            (iova >> 32) as u32,
            len,
            (TRB_NORMAL << 10) | C_ISP | C_IOC,
        ]);
        h.polling = true;
        self.pending.push(Pending {
            slot,
            dci,
            trbs: alloc::vec![(at, len)],
            owner: Owner::Hub(slot),
        });
        self.ring_doorbell(slot, dci as u32);
    }

    // ---- Main loop ----

    fn run(&mut self, accept: Option<Handle>) -> i32 {
        let mut results = [WaitResult::default(); 16];
        loop {
            self.drain();
            let n = match sys::waitset_wait(self.waitset, &mut results, 0) {
                Ok(n) => n,
                Err(e) => {
                    println!("usb-xhci: waitset_wait: {e:?}");
                    return 1;
                }
            };
            for r in &results[..n] {
                let index = (r.key & 0xFFFF_FFFF) as usize;
                match r.key & !0xFFFF_FFFF {
                    KEY_IRQ => {
                        let _ = sys::interrupt_ack(self.irq);
                        while let Some(e) = self.read_event() {
                            self.deferred.push_back(e);
                        }
                        self.events_done();
                    }
                    KEY_OPENER => self.opener(index),
                    KEY_SESSION => self.session(index),
                    _ => {
                        // Nobody uses class `usb` directly: refuse.
                        if let Some(a) = accept {
                            let mut b = [0u8; 64];
                            let mut h = [0; 1];
                            while let Ok(got) = sys::channel_recv(a, &mut b, &mut h, 1) {
                                for &x in &h[..got.handles] {
                                    let _ = sys::handle_close(x);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Handles the events read so far.
    fn drain(&mut self) {
        while let Some(e) = self.deferred.pop_front() {
            match (e[3] >> 10) & 0x3F {
                EV_PORT => {
                    let port = (e[0] >> 24) as u8;
                    if port >= 1 && port <= self.ports {
                        self.port_changed(port);
                    }
                }
                EV_TRANSFER => self.transfer_event(&e),
                _ => {}
            }
        }
    }

    fn transfer_event(&mut self, e: &Trb) {
        let at = u64::from(e[0]) | (u64::from(e[1]) << 32);
        let slot = (e[3] >> 24) as u8;
        let dci = ((e[3] >> 16) & 0x1F) as usize;
        let code = e[2] >> 24;
        let residual = e[2] & 0xFF_FFFF;
        let Some(i) = self
            .pending
            .iter()
            .position(|p| p.slot == slot && p.dci == dci && p.trbs.iter().any(|t| t.0 == at))
        else {
            return;
        };
        let p = self.pending.remove(i);
        let mut moved = 0u32;
        for &(a, len) in &p.trbs {
            if a == at {
                moved += len.saturating_sub(residual);
                break;
            }
            moved += len;
        }
        let status = status_of(code);
        // A short packet ends the transfer: later TRBs of it are skipped,
        // so if the event names a TRB other than the last, the
        // controller has moved past them.
        self.finish(p, status, moved);
        if status == status::STALL {
            // The endpoint halted; transfers queued behind are failed when
            // the class driver clears the halt.
        }
    }

    /// Answers a finished transfer.
    fn finish(&mut self, p: Pending, status: i32, moved: u32) {
        if let Some(ring) = self
            .devices
            .get_mut(usize::from(p.slot))
            .and_then(Option::as_mut)
            .and_then(|d| d.rings.get_mut(p.dci))
            .and_then(Option::as_mut)
        {
            ring.used = ring.used.saturating_sub(p.trbs.len());
        }
        match p.owner {
            Owner::Session(i, head) => {
                if let Some(s) = self.sessions.get(i).and_then(Option::as_ref) {
                    let mut b = [0u8; Head::SIZE];
                    head.answer(status, moved).encode(&mut b);
                    let _ = sys::channel_send(s.channel, &b, &[]);
                }
            }
            Owner::Hub(slot) => {
                let bitmap = match self
                    .devices
                    .get_mut(usize::from(slot))
                    .and_then(Option::as_mut)
                {
                    Some(d) => match d.hub.as_mut() {
                        Some(h) => {
                            h.polling = false;
                            h.page.r32(0)
                        }
                        None => return,
                    },
                    None => return,
                };
                if status == status::GONE {
                    return;
                }
                if status == status::OK {
                    let ports = self
                        .device(slot)
                        .and_then(|d| d.hub.as_ref())
                        .map_or(0, |h| h.ports);
                    for port in 1..=ports {
                        if bitmap & (1 << port) != 0 {
                            self.hub_port_changed(slot, port);
                        }
                    }
                } else {
                    thread::sleep_until(clock_ns() + 100_000_000);
                    let d = self
                        .device(slot)
                        .and_then(|d| d.hub.as_ref())
                        .map_or(0, |h| h.dci);
                    self.recover(slot, d);
                }
                self.hub_poll(slot);
            }
        }
    }

    // ---- Sessions ----

    /// `devmgr` sent a session on an opener, or closed it.
    fn opener(&mut self, index: usize) {
        let Some(o) = self.openers.get(index).and_then(Option::as_ref) else {
            return;
        };
        let (channel, slot, interface) = (o.channel, o.slot, o.interface);
        let mut b = [0u8; 16];
        let mut h = [0; 1];
        loop {
            match sys::channel_recv(channel, &mut b, &mut h, 1) {
                Ok(got) if got.handles == 1 && &b[..got.bytes] == SESSION => {
                    let i = free_slot(&mut self.sessions);
                    let _ = sys::waitset_add(
                        self.waitset,
                        h[0],
                        signal::READABLE | signal::PEER_CLOSED,
                        KEY_SESSION | i as u64,
                    );
                    self.sessions[i] = Some(Session {
                        channel: h[0],
                        slot,
                        interface,
                        buffers: Vec::new(),
                    });
                }
                Ok(got) => {
                    for &x in &h[..got.handles] {
                        let _ = sys::handle_close(x);
                    }
                }
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => {
                    // devmgr went away; the device stays.
                    let _ = sys::waitset_remove(self.waitset, KEY_OPENER | index as u64);
                    let _ = sys::handle_close(channel);
                    self.openers[index] = None;
                    return;
                }
            }
        }
    }

    fn close_session(&mut self, i: usize) {
        if let Some(s) = self.sessions.get_mut(i).and_then(Option::take) {
            let _ = sys::waitset_remove(self.waitset, KEY_SESSION | i as u64);
            let _ = sys::handle_close(s.channel);
        }
        for p in &mut self.pending {
            if let Owner::Session(j, _) = p.owner
                && j == i
            {
                // Its answer has nowhere to go; the transfer still ends.
                p.owner = Owner::Session(usize::MAX, Head::default());
            }
        }
    }

    /// Requests from a class driver.
    fn session(&mut self, i: usize) {
        let mut buf = alloc::vec![0u8; Head::SIZE + 8 + usbproto::CONTROL_MAX];
        loop {
            let Some(s) = self.sessions.get(i).and_then(Option::as_ref) else {
                return;
            };
            let channel = s.channel;
            let got = match sys::channel_recv(channel, &mut buf, &mut [], 1) {
                Ok(got) => got,
                Err(Error::ShouldWait | Error::TimedOut) => return,
                Err(_) => {
                    self.close_session(i);
                    return;
                }
            };
            let Some(head) = Head::decode(&buf[..got.bytes]) else {
                continue;
            };
            let body = &buf[Head::SIZE..got.bytes].to_vec();
            self.request(i, head, body);
        }
    }

    fn reply(&self, i: usize, head: Head, status: i32, len: u32, body: &[u8], handles: &[Handle]) {
        let Some(s) = self.sessions.get(i).and_then(Option::as_ref) else {
            return;
        };
        let mut b = [0u8; Head::SIZE];
        head.answer(status, len).encode(&mut b);
        let mut msg = b.to_vec();
        msg.extend_from_slice(body);
        if sys::channel_send(s.channel, &msg, handles).is_err() {
            for &h in handles {
                let _ = sys::handle_close(h);
            }
        }
    }

    fn request(&mut self, i: usize, head: Head, body: &[u8]) {
        let Some(s) = self.sessions.get(i).and_then(Option::as_ref) else {
            return;
        };
        let (slot, interface) = (s.slot, s.interface);
        match head.op {
            op::INFO => {
                let Some(d) = self.device(slot) else {
                    return self.reply(i, head, status::GONE, 0, &[], &[]);
                };
                let mut a = Attach {
                    vendor: u16::from_le_bytes([d.device_desc[8], d.device_desc[9]]),
                    product: u16::from_le_bytes([d.device_desc[10], d.device_desc[11]]),
                    interface,
                    speed: d.speed,
                    ..Attach::default()
                };
                if let Some((_, x)) = usbproto::descriptors(&d.config).find(|(t, x)| {
                    *t == std_request::DESC_INTERFACE
                        && x.len() >= 9
                        && x[2] == interface
                        && x[3] == 0
                }) {
                    a.class = x[5];
                    a.subclass = x[6];
                    a.protocol = x[7];
                }
                a.set_path(format!("{}:{interface}", d.path).as_bytes());
                let info = Info {
                    attach: a,
                    config_len: d.config.len() as u16,
                };
                let mut b = [0u8; Info::SIZE];
                info.encode(&mut b);
                let mut body = b.to_vec();
                body.extend_from_slice(&d.device_desc);
                body.extend_from_slice(&d.config);
                let n = body.len() as u32;
                self.reply(i, head, status::OK, n, &body, &[]);
            }
            op::BUFFER => {
                let size = (head.len as usize).clamp(PAGE, usbproto::TRANSFER_MAX as usize * 2);
                let size = size.div_ceil(PAGE) * PAGE;
                let full = self.sessions[i]
                    .as_ref()
                    .is_none_or(|s| s.buffers.len() >= usbproto::MAX_BUFFERS);
                if full {
                    return self.reply(i, head, status::INVALID, 0, &[], &[]);
                }
                match sys::dma_buffer_create(self.domain, size) {
                    Ok((mo, iova)) => {
                        let n = if let Some(s) = self.sessions[i].as_mut() {
                            s.buffers.push((iova, size));
                            s.buffers.len() - 1
                        } else {
                            0
                        };
                        let answer = Head {
                            offset: n as u32,
                            ..head
                        };
                        // The number goes in `buffer` of the answer.
                        let answer = Head {
                            buffer: n as u8,
                            ..answer
                        };
                        self.reply(i, answer, status::OK, size as u32, &[], &[mo]);
                    }
                    Err(_) => self.reply(i, head, status::IO, 0, &[], &[]),
                }
            }
            op::CONTROL => {
                let Some(s) = body.first_chunk::<8>() else {
                    return self.reply(i, head, status::INVALID, 0, &[], &[]);
                };
                let len = usize::from(u16::from_le_bytes([s[6], s[7]])).min(usbproto::CONTROL_MAX);
                let input = s[0] & 0x80 != 0;
                let mut data = alloc::vec![0u8; len];
                if !input {
                    let given = &body[8..];
                    let n = given.len().min(len);
                    data[..n].copy_from_slice(&given[..n]);
                    data.truncate(n);
                }
                let mut s8 = *s;
                s8[6..8].copy_from_slice(&(data.len() as u16).to_le_bytes());
                match self.control(slot, s8, &mut data) {
                    Ok(n) => {
                        let out: &[u8] = if input { &data[..n] } else { &[] };
                        self.reply(i, head, status::OK, n as u32, out, &[]);
                    }
                    Err(st) => self.reply(i, head, st, 0, &[], &[]),
                }
            }
            op::TRANSFER => {
                if let Err(st) = self.transfer(i, slot, interface, head) {
                    self.reply(i, head, st, 0, &[], &[]);
                }
            }
            op::CLEAR_HALT => {
                let ok = self.device(slot).is_some_and(|d| {
                    d.endpoints
                        .iter()
                        .any(|(n, e)| *n == interface && e.address == head.endpoint)
                });
                if !ok {
                    return self.reply(i, head, status::INVALID, 0, &[], &[]);
                }
                self.recover(slot, dci(head.endpoint));
                let r = self.control(
                    slot,
                    setup(
                        2,
                        std_request::CLEAR_FEATURE,
                        std_request::ENDPOINT_HALT,
                        u16::from(head.endpoint),
                        0,
                    ),
                    &mut [],
                );
                let st = r.err().unwrap_or(status::OK);
                self.reply(i, head, st, 0, &[], &[]);
            }
            _ => self.reply(i, head, status::INVALID, 0, &[], &[]),
        }
    }

    /// Queues a bulk or interrupt transfer.
    fn transfer(&mut self, i: usize, slot: u8, interface: u8, head: Head) -> Result<(), i32> {
        let (iova, size) = self
            .sessions
            .get(i)
            .and_then(Option::as_ref)
            .and_then(|s| s.buffers.get(usize::from(head.buffer)).copied())
            .ok_or(status::INVALID)?;
        let (offset, len) = (head.offset as usize, head.len as usize);
        if len == 0
            || len > usbproto::TRANSFER_MAX as usize
            || offset.checked_add(len).is_none_or(|e| e > size)
        {
            return Err(status::INVALID);
        }
        let d = self
            .devices
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
            .ok_or(status::GONE)?;
        let ep = d
            .endpoints
            .iter()
            .find(|(n, e)| *n == interface && e.address == head.endpoint && e.kind != kind::CONTROL)
            .map(|(_, e)| *e)
            .ok_or(status::INVALID)?;
        let index = dci(ep.address);
        let ring = d
            .rings
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(status::INVALID)?;
        // TRBs that never cross a 64 KiB boundary.
        let mut parts = Vec::new();
        let mut at = iova + offset as u64;
        let end = at + len as u64;
        while at < end {
            let next = ((at >> 16) + 1) << 16;
            let n = next.min(end) - at;
            parts.push((at, n as u32));
            at += n;
        }
        if !ring.room(parts.len()) {
            return Err(status::IO);
        }
        let mut trbs = Vec::with_capacity(parts.len());
        let count = parts.len();
        for (k, (a, n)) in parts.into_iter().enumerate() {
            let last = k + 1 == count;
            let td_size = ((count - k - 1) as u32).min(31);
            let ctl = (TRB_NORMAL << 10) | C_ISP | if last { C_IOC } else { C_CHAIN };
            let t = ring.push([a as u32, (a >> 32) as u32, n | (td_size << 17), ctl]);
            trbs.push((t, n));
        }
        self.pending.push(Pending {
            slot,
            dci: index,
            trbs,
            owner: Owner::Session(i, head),
        });
        self.ring_doorbell(slot, index as u32);
        Ok(())
    }
}

/// The index of a free entry in `v` (growing it).
fn free_slot<T>(v: &mut Vec<Option<T>>) -> usize {
    v.iter().position(Option::is_none).unwrap_or_else(|| {
        v.push(None);
        v.len() - 1
    })
}

/// Polls `done` every 1 ms for up to `ms` milliseconds.
fn wait_for(mut done: impl FnMut() -> bool, ms: u64) -> Option<()> {
    let deadline = clock_ns() + ms * 1_000_000;
    loop {
        if done() {
            return Some(());
        }
        if clock_ns() > deadline {
            return None;
        }
        thread::sleep_until(clock_ns() + 1_000_000);
    }
}

/// Takes the controller from firmware (USB legacy support capability).
fn legacy_handoff(regs: &Registers, hcc1: u32) {
    let mut at = ((hcc1 >> 16) as usize) * 4;
    while at != 0 {
        let cap = regs.read::<u32>(at).unwrap_or(0);
        if cap & 0xFF == 1 {
            regs.write::<u32>(at, cap | (1 << 24));
            let _ = wait_for(|| regs.read::<u32>(at).unwrap_or(0) & (1 << 16) == 0, 1000);
            // No SMIs.
            regs.write::<u32>(at + 4, 0);
            return;
        }
        let next = ((cap >> 8) & 0xFF) as usize;
        at = if next == 0 { 0 } else { at + next * 4 };
    }
}
