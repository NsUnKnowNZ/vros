//! `net-virtio`: the virtio-net driver (virtio 1.x over PCI, modern only).
//! Started by `devmgr` with its `device`, `domain` and `accept`
//! capabilities. One receive and one transmit queue, completions by MSI-X
//! (both queues on entry 0). Its client (`net`) gets the frame protocol's
//! shared ring, a data area of frame slots in the driver's IOMMU domain
//! (the device moves frames straight between it and the wire) and two
//! doorbell events (`vros_abi::netproto::frame`). The 12-byte virtio-net
//! header of each frame lives in the driver's own buffer, so a slot holds
//! exactly an Ethernet frame. One client at a time: a new connection
//! replaces the old one (as when `net` restarts).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::collections::VecDeque;
use vros_block::{Completion, Request, Ring};
use vros_rt::blkproto::{ENTRIES, RING_BYTES};
use vros_rt::netproto::frame::{FRAME_MAX, INFO, Info, SLOT, op};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, WaitResult, env, pci, perm, println, rights, signal};
use vros_virtio::{Part, Queue, Transport};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// virtio-net feature bits.
const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;
/// Configuration: `mac` at 0, `status` at 6 (bit 0: link up).
const CFG_STATUS: usize = 6;
/// The virtio-net header (with `num_buffers`, always there in virtio 1.x).
const HEADER: u32 = 12;

const RX: u16 = 0;
const TX: u16 = 1;
const QUEUE_SIZE: u16 = 256;
/// Frames in flight per queue (two descriptors each).
const SLOTS: usize = QUEUE_SIZE as usize / 2;
const DATA_BYTES: usize = ENTRIES as usize * SLOT;

const KEY_ACCEPT: u64 = 0;
const KEY_IRQ: u64 = 1;
const KEY_CHANNEL: u64 = 2;
const KEY_SUBMIT: u64 = 3;

struct Conn {
    channel: Handle,
    generation: u64,
    shared: Option<Shared>,
}

struct Shared {
    ring: Ring,
    ring_mo: Handle,
    data_mo: Handle,
    data_iova: u64,
    submit: Handle,
    complete: Handle,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    busy: bool,
    generation: u64,
    id: u32,
    desc: u16,
}

struct Driver {
    transport: Transport,
    queues: [Queue; 2],
    slots: [[Slot; SLOTS]; 2],
    irq: Handle,
    domain: Handle,
    waitset: Handle,
    /// Receive headers (16 bytes per slot), then the shared, all-zero
    /// transmit header at [`TX_HEADER`]. Only the device uses them.
    _headers: Registers,
    headers_iova: u64,
    conn: Option<Conn>,
    generation: u64,
    /// Requests taken from the ring that did not fit in their queue yet.
    pending: VecDeque<(u64, Request)>,
    info: Info,
}

const TX_HEADER: usize = SLOTS * 16;

fn main() -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("net-virtio: missing device, domain or accept capability");
        return 1;
    };
    let mut d = match setup(device, domain) {
        Ok(d) => d,
        Err((what, e)) => {
            println!("net-virtio: {what}: {e:?}");
            return 1;
        }
    };
    if sys::waitset_add(d.waitset, accept, signal::READABLE, KEY_ACCEPT).is_err()
        || sys::waitset_add(d.waitset, d.irq, signal::SIGNALED, KEY_IRQ).is_err()
    {
        println!("net-virtio: cannot wait");
        return 1;
    }
    let m = d.info.mac;
    println!(
        "net-virtio: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link {}, queues of {QUEUE_SIZE}",
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5],
        if d.info.link_up { "up" } else { "down" }
    );
    let mut results = [WaitResult::default(); 8];
    loop {
        let n = match sys::waitset_wait(d.waitset, &mut results, 0) {
            Ok(n) => n,
            Err(e) => {
                println!("net-virtio: waitset_wait: {e:?}");
                return 1;
            }
        };
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => d.accept(accept),
                KEY_IRQ => d.completions(),
                KEY_CHANNEL => d.channel(),
                _ => {
                    if let Some(s) = d.shared() {
                        let _ = sys::object_signal(s.submit, signal::SIGNALED, 0);
                    }
                }
            }
        }
        d.pump();
    }
}

type Setup<T> = Result<T, (&'static str, Error)>;

fn setup(device: Handle, domain: Handle) -> Setup<Driver> {
    let at = |what| move |e| (what, e);
    let command = sys::pci_config_read(device, pci::COMMAND, 2).map_err(at("config read"))?;
    sys::pci_config_write(
        device,
        pci::COMMAND,
        2,
        command | u32::from(pci::COMMAND_MEMORY | pci::COMMAND_BUS_MASTER),
    )
    .map_err(at("enable decoding and bus mastering"))?;
    let transport = Transport::new(device).map_err(at("virtio transport"))?;
    let features = transport
        .negotiate(F_MAC | F_STATUS)
        .map_err(at("feature negotiation"))?;
    let queue = |q: u16| Queue::new(domain, transport.queue_max(q).min(QUEUE_SIZE));
    let mut queues = [queue(RX).map_err(at("rx queue"))?, queue(TX).map_err(at("tx queue"))?];
    let irq = sys::interrupt_bind(device, 0).map_err(at("MSI-X entry 0"))?;
    for (i, q) in queues.iter_mut().enumerate() {
        if usize::from(q.size()) < 2 * ENTRIES as usize {
            return Err(("queue too small", Error::NotFound));
        }
        transport
            .queue_enable(i as u16, q, 0)
            .map_err(at("queue enable"))?;
    }
    transport.driver_ok();
    let (headers_mo, headers_iova) =
        sys::dma_buffer_create(domain, 4096).map_err(at("header buffer"))?;
    let headers = Registers::from_mapping(
        sys::vm_map(headers_mo, 0, 4096, perm::READ | perm::WRITE).map_err(at("map headers"))?,
    );
    let _ = sys::handle_close(headers_mo);
    let mut mac = [0u8; 6];
    if features & F_MAC != 0 {
        for (i, b) in mac.iter_mut().enumerate() {
            *b = transport.config::<u8>(i);
        }
    } else {
        // No address from the device: a fixed, locally administered one.
        mac = [0x02, 0x56, 0x52, 0x4f, 0x53, 0x01];
    }
    let link_up = features & F_STATUS == 0 || transport.config::<u16>(CFG_STATUS) & 1 != 0;
    Ok(Driver {
        transport,
        queues,
        slots: [[Slot::default(); SLOTS]; 2],
        irq,
        domain,
        waitset: sys::waitset_create().map_err(at("waitset"))?,
        _headers: headers,
        headers_iova,
        conn: None,
        generation: 0,
        pending: VecDeque::new(),
        info: Info {
            mac,
            mtu: 1500,
            link_up,
            data_bytes: DATA_BYTES as u64,
        },
    })
}

/// A copy of `h` with the same rights, to give away.
fn copy(h: Handle) -> Result<Handle, Error> {
    let (_, r) = sys::handle_info(h)?;
    sys::handle_duplicate(h, r & !rights::EXECUTE)
}

impl Driver {
    fn shared(&self) -> Option<&Shared> {
        self.conn.as_ref()?.shared.as_ref()
    }

    /// A new client from `devmgr` replaces the current one.
    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            self.drop_conn();
            self.generation += 1;
            let _ = sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                KEY_CHANNEL,
            );
            self.conn = Some(Conn {
                channel: handles[0],
                generation: self.generation,
                shared: None,
            });
        }
    }

    /// A call from the client, or its channel closed.
    fn channel(&mut self) {
        let Some(channel) = self.conn.as_ref().map(|c| c.channel) else {
            return;
        };
        let mut buf = [0u8; 64];
        let got = match sys::channel_recv(channel, &mut buf, &mut [], 1) {
            Ok(got) => got,
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => return self.drop_conn(),
        };
        let mut reply = [0u8; 4 + Info::SIZE];
        let mut give = alloc::vec::Vec::new();
        let status = if &buf[..got.bytes] == INFO {
            match self.share() {
                Ok(handles) => {
                    let mut info = [0u8; Info::SIZE];
                    self.info.link_up = self.transport.config::<u16>(CFG_STATUS) & 1 != 0
                        || self.info.link_up;
                    self.info.encode(&mut info);
                    reply[4..].copy_from_slice(&info);
                    give = handles;
                    0
                }
                Err(e) => e.code(),
            }
        } else {
            Error::InvalidArgument.code()
        };
        reply[..4].copy_from_slice(&status.to_le_bytes());
        let len = if status == 0 { reply.len() } else { 4 };
        if sys::channel_reply(channel, got.call_id, &reply[..len], &give).is_err() {
            for h in give {
                let _ = sys::handle_close(h);
            }
        }
    }

    /// Sets up the client's shared objects (once); returns copies to give.
    fn share(&mut self) -> Result<alloc::vec::Vec<Handle>, Error> {
        if self.shared().is_none() {
            let ring_mo = sys::mo_create(RING_BYTES as u64)?;
            let (data_mo, data_iova) = sys::dma_buffer_create(self.domain, DATA_BYTES)?;
            let submit = sys::event_create()?;
            let complete = sys::event_create()?;
            let ring = Ring::map(ring_mo)?;
            sys::waitset_add(self.waitset, submit, signal::SIGNALED, KEY_SUBMIT)?;
            if let Some(c) = self.conn.as_mut() {
                c.shared = Some(Shared {
                    ring,
                    ring_mo,
                    data_mo,
                    data_iova,
                    submit,
                    complete,
                });
            }
        }
        let s = self.shared().ok_or(Error::NotFound)?;
        Ok(alloc::vec![
            copy(s.ring_mo)?,
            copy(s.data_mo)?,
            copy(s.submit)?,
            copy(s.complete)?,
        ])
    }

    fn drop_conn(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        let _ = sys::waitset_remove(self.waitset, KEY_CHANNEL);
        let _ = sys::waitset_remove(self.waitset, KEY_SUBMIT);
        let _ = sys::handle_close(conn.channel);
        self.pending.clear();
        if let Some(s) = conn.shared {
            s.ring.unmap();
            // The data area stays mapped in the domain: receive buffers
            // posted by this client are still in the device's queue until
            // frames fill them (their completions are then dropped).
            for h in [s.ring_mo, s.data_mo, s.submit, s.complete] {
                let _ = sys::handle_close(h);
            }
        }
    }

    /// Moves requests from the client's ring to the device while the
    /// queues have room.
    fn pump(&mut self) {
        let mut notify = [false; 2];
        loop {
            let next = match self.pending.pop_front() {
                Some(p) => Some(p),
                None => self
                    .shared()
                    .and_then(|s| s.ring.take_request())
                    .map(|r| (self.generation, r)),
            };
            let Some((generation, r)) = next else {
                break;
            };
            if Some(generation) != self.conn.as_ref().map(|c| c.generation) {
                continue;
            }
            match self.start(r) {
                Ok(Some(q)) => notify[usize::from(q)] = true,
                Ok(None) => {
                    self.pending.push_front((generation, r));
                    break;
                }
                Err(e) => self.finish(r.id, e.code(), 0),
            }
        }
        for q in [RX, TX] {
            if notify[usize::from(q)] {
                self.transport.notify(&self.queues[usize::from(q)]);
            }
        }
    }

    /// Checks request `r` and gives it to the device. `Ok(None)` when its
    /// queue is full.
    fn start(&mut self, r: Request) -> Result<Option<u16>, Error> {
        let s = self.shared().ok_or(Error::NotFound)?;
        let len = r.sectors as usize;
        let q = match r.op {
            op::RECEIVE => RX,
            op::TRANSMIT => TX,
            _ => return Err(Error::InvalidArgument),
        };
        let max = if q == RX { SLOT } else { FRAME_MAX };
        if len == 0
            || len > max
            || r.offset
                .checked_add(len as u64)
                .is_none_or(|e| e > DATA_BYTES as u64)
        {
            return Err(Error::InvalidArgument);
        }
        let data = s.data_iova + r.offset;
        let qi = usize::from(q);
        let Some(k) = self.slots[qi].iter().position(|s| !s.busy) else {
            return Ok(None);
        };
        let header = if q == RX {
            self.headers_iova + (k * 16) as u64
        } else {
            self.headers_iova + TX_HEADER as u64
        };
        let parts = [
            Part {
                addr: header,
                len: HEADER,
                device_writes: q == RX,
            },
            Part {
                addr: data,
                len: len as u32,
                device_writes: q == RX,
            },
        ];
        let Some(desc) = self.queues[qi].submit(&parts) else {
            return Ok(None);
        };
        self.slots[qi][k] = Slot {
            busy: true,
            generation: self.generation,
            id: r.id,
            desc,
        };
        Ok(Some(q))
    }

    /// Posts a completion to the client and rings its doorbell.
    fn finish(&mut self, id: u32, status: i32, bytes: u32) {
        let Some(s) = self.shared() else {
            return;
        };
        if s.ring.complete(Completion { id, status, bytes }) {
            let _ = sys::object_signal(s.complete, 0, signal::SIGNALED);
        } else {
            println!("net-virtio: the client let its completion queue fill; disconnecting");
            self.drop_conn();
        }
    }

    /// The interrupt fired: hand finished frames back.
    fn completions(&mut self) {
        for q in [RX, TX] {
            let qi = usize::from(q);
            while let Some((desc, len)) = self.queues[qi].take_used() {
                let Some(k) = self.slots[qi]
                    .iter()
                    .position(|s| s.busy && s.desc == desc)
                else {
                    continue;
                };
                let slot = core::mem::take(&mut self.slots[qi][k]);
                if self.conn.as_ref().map(|c| c.generation) == Some(slot.generation) {
                    let bytes = if q == RX {
                        len.saturating_sub(HEADER)
                    } else {
                        0
                    };
                    self.finish(slot.id, 0, bytes);
                }
            }
        }
        // A completion after the last look but before this sets the
        // masked entry's pending bit, so the interrupt fires again.
        let _ = sys::interrupt_ack(self.irq);
    }
}
