//! `blk-virtio`: the virtio-blk driver (virtio 1.x over PCI, modern only).
//! Started by `devmgr` with its `device`, `domain` and `accept`
//! capabilities. One request queue in a DMA buffer, completions by MSI-X.
//! Each client connection gets the block protocol's shared ring, a 1 MiB
//! data area in the driver's IOMMU domain (the device moves data straight
//! between it and the disk) and two doorbell events
//! (`vros_abi::blkproto`).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use vros_block::{Completion, Request, Ring};
use vros_rt::blkproto::{INFO, IO_ERROR, Info, RING_BYTES, op};
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, WaitResult, env, pci, perm, println, rights, signal};
use vros_virtio::{Part, Queue, Transport};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// virtio-blk feature bits.
const F_RO: u64 = 1 << 5;
const F_FLUSH: u64 = 1 << 9;
/// virtio-blk request types.
const T_IN: u32 = 0;
const T_OUT: u32 = 1;
const T_FLUSH: u32 = 4;

const SECTOR: u64 = 512;
const QUEUE_SIZE: u16 = 128;
/// Requests in flight (three descriptors each).
const SLOTS: usize = QUEUE_SIZE as usize / 3;
const MAX_TRANSFER: u32 = 256 << 10;
const DATA_BYTES: usize = 1 << 20;
const CONNECTIONS_MAX: usize = 16;

const KEY_ACCEPT: u64 = 0;
const KEY_IRQ: u64 = 1;

fn key_channel(i: usize) -> u64 {
    2 + 2 * i as u64
}
fn key_submit(i: usize) -> u64 {
    3 + 2 * i as u64
}

/// One client.
struct Conn {
    channel: Handle,
    generation: u64,
    /// Set up on `info`.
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
    conn: usize,
    generation: u64,
    id: u32,
    bytes: u32,
    desc: u16,
}

struct Driver {
    transport: Transport,
    queue: Queue,
    irq: Handle,
    domain: Handle,
    waitset: Handle,
    /// Request headers and status bytes, 32 bytes per slot.
    headers: Registers,
    headers_iova: u64,
    slots: [Slot; SLOTS],
    conns: Vec<Option<Conn>>,
    generation: u64,
    info: Info,
    flush: bool,
}

fn main() -> i32 {
    let (Some(device), Some(domain), Some(accept)) = (
        env::capability("device"),
        env::capability("domain"),
        env::capability("accept"),
    ) else {
        println!("blk-virtio: missing device, domain or accept capability");
        return 1;
    };
    let mut d = match setup(device, domain) {
        Ok(d) => d,
        Err((what, e)) => {
            println!("blk-virtio: {what}: {e:?}");
            return 1;
        }
    };
    if sys::waitset_add(d.waitset, accept, signal::READABLE, KEY_ACCEPT).is_err()
        || sys::waitset_add(d.waitset, d.irq, signal::SIGNALED, KEY_IRQ).is_err()
    {
        println!("blk-virtio: cannot wait");
        return 1;
    }
    println!(
        "blk-virtio: {} sectors ({} MiB){}, queue of {QUEUE_SIZE}",
        d.info.sectors,
        (d.info.sectors * SECTOR) >> 20,
        if d.info.read_only { ", read-only" } else { "" }
    );
    let mut results = [WaitResult::default(); 16];
    loop {
        let n = match sys::waitset_wait(d.waitset, &mut results, 0) {
            Ok(n) => n,
            Err(e) => {
                println!("blk-virtio: waitset_wait: {e:?}");
                return 1;
            }
        };
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => d.accept(accept),
                KEY_IRQ => d.completions(),
                k if k % 2 == 0 => d.channel(((k - 2) / 2) as usize),
                k => {
                    let i = ((k - 3) / 2) as usize;
                    if let Some(s) = d.shared(i) {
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
        .negotiate(F_RO | F_FLUSH)
        .map_err(at("feature negotiation"))?;
    let size = transport.queue_max(0).min(QUEUE_SIZE);
    if usize::from(size) < 3 * SLOTS {
        return Err(("queue too small", Error::NotFound));
    }
    let mut queue = Queue::new(domain, size).map_err(at("queue"))?;
    let irq = sys::interrupt_bind(device, 0).map_err(at("MSI-X entry 0"))?;
    transport
        .queue_enable(0, &mut queue, 0)
        .map_err(at("queue enable"))?;
    transport.driver_ok();
    let (headers_mo, headers_iova) =
        sys::dma_buffer_create(domain, 4096).map_err(at("header buffer"))?;
    let headers = Registers::from_mapping(
        sys::vm_map(headers_mo, 0, 4096, perm::READ | perm::WRITE).map_err(at("map headers"))?,
    );
    let _ = sys::handle_close(headers_mo);
    let info = Info {
        sectors: transport.config::<u64>(0),
        sector_size: SECTOR as u32,
        max_transfer: MAX_TRANSFER,
        data_bytes: DATA_BYTES as u64,
        read_only: features & F_RO != 0,
    };
    Ok(Driver {
        transport,
        queue,
        irq,
        domain,
        waitset: sys::waitset_create().map_err(at("waitset"))?,
        headers,
        headers_iova,
        slots: [Slot::default(); SLOTS],
        conns: Vec::new(),
        generation: 0,
        info,
        flush: features & F_FLUSH != 0,
    })
}

/// A copy of `h` with the same rights, to give away.
fn copy(h: Handle) -> Result<Handle, Error> {
    let (_, r) = sys::handle_info(h)?;
    sys::handle_duplicate(h, r & !rights::EXECUTE)
}

impl Driver {
    fn shared(&self, i: usize) -> Option<&Shared> {
        self.conns.get(i)?.as_ref()?.shared.as_ref()
    }

    /// New clients from `devmgr`.
    fn accept(&mut self, accept: Handle) {
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        while let Ok(got) = sys::channel_recv(accept, &mut name, &mut handles, 1) {
            if got.handles != 1 {
                continue;
            }
            let slot = match self.conns.iter().position(Option::is_none) {
                Some(s) => s,
                None if self.conns.len() < CONNECTIONS_MAX => {
                    self.conns.push(None);
                    self.conns.len() - 1
                }
                None => {
                    let _ = sys::handle_close(handles[0]);
                    continue;
                }
            };
            self.generation += 1;
            let _ = sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                key_channel(slot),
            );
            self.conns[slot] = Some(Conn {
                channel: handles[0],
                generation: self.generation,
                shared: None,
            });
        }
    }

    /// A call from client `i`, or its channel closed.
    fn channel(&mut self, i: usize) {
        let Some(channel) = self
            .conns
            .get(i)
            .and_then(Option::as_ref)
            .map(|c| c.channel)
        else {
            return;
        };
        let mut buf = [0u8; 64];
        let got = match sys::channel_recv(channel, &mut buf, &mut [], 1) {
            Ok(got) => got,
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => return self.drop_conn(i),
        };
        let mut reply = [0u8; 4 + Info::SIZE];
        let mut give = Vec::new();
        let status = if &buf[..got.bytes] == INFO {
            match self.share(i) {
                Ok(handles) => {
                    let mut info = [0u8; Info::SIZE];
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

    /// Sets up client `i`'s shared objects (once); returns copies to give.
    fn share(&mut self, i: usize) -> Result<Vec<Handle>, Error> {
        if self.shared(i).is_none() {
            let ring_mo = sys::mo_create(RING_BYTES as u64)?;
            let (data_mo, data_iova) = sys::dma_buffer_create(self.domain, DATA_BYTES)?;
            let submit = sys::event_create()?;
            let complete = sys::event_create()?;
            let ring = Ring::map(ring_mo)?;
            sys::waitset_add(self.waitset, submit, signal::SIGNALED, key_submit(i))?;
            if let Some(Some(c)) = self.conns.get_mut(i) {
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
        let s = self.shared(i).ok_or(Error::NotFound)?;
        Ok(alloc::vec![
            copy(s.ring_mo)?,
            copy(s.data_mo)?,
            copy(s.submit)?,
            copy(s.complete)?,
        ])
    }

    fn drop_conn(&mut self, i: usize) {
        let Some(conn) = self.conns.get_mut(i).and_then(Option::take) else {
            return;
        };
        let _ = sys::waitset_remove(self.waitset, key_channel(i));
        let _ = sys::waitset_remove(self.waitset, key_submit(i));
        let _ = sys::handle_close(conn.channel);
        if let Some(s) = conn.shared {
            s.ring.unmap();
            // The data area stays mapped in the domain (requests may still
            // be in flight); its pages are freed with the domain.
            for h in [s.ring_mo, s.data_mo, s.submit, s.complete] {
                let _ = sys::handle_close(h);
            }
        }
    }

    /// Moves requests from every client's ring to the device while slots
    /// are free.
    fn pump(&mut self) {
        let mut queued = false;
        for i in 0..self.conns.len() {
            while let Some(free) = self.slots.iter().position(|s| !s.busy) {
                let Some(s) = self.shared(i) else {
                    break;
                };
                let Some(r) = s.ring.take_request() else {
                    break;
                };
                match self.start(i, free, r) {
                    Ok(()) => queued = true,
                    Err(e) => self.finish(i, r.id, e.code(), 0),
                }
            }
        }
        if queued {
            self.transport.notify(&self.queue);
        }
    }

    /// Checks request `r` of client `i` and gives it to the device in
    /// `slot`.
    fn start(&mut self, i: usize, slot: usize, r: Request) -> Result<(), Error> {
        let s = self.shared(i).ok_or(Error::NotFound)?;
        let generation = self.conns[i].as_ref().map_or(0, |c| c.generation);
        let bytes = u64::from(r.sectors) * SECTOR;
        let (kind, data) = match r.op {
            op::READ | op::WRITE => {
                if r.sectors == 0
                    || bytes > u64::from(MAX_TRANSFER)
                    || r.lba
                        .checked_add(u64::from(r.sectors))
                        .is_none_or(|e| e > self.info.sectors)
                    || r.offset
                        .checked_add(bytes)
                        .is_none_or(|e| e > DATA_BYTES as u64)
                {
                    return Err(Error::InvalidArgument);
                }
                if r.op == op::WRITE && self.info.read_only {
                    return Err(Error::AccessDenied);
                }
                let kind = if r.op == op::READ { T_IN } else { T_OUT };
                (kind, Some((s.data_iova + r.offset, r.op == op::READ)))
            }
            op::FLUSH if self.flush => (T_FLUSH, None),
            op::FLUSH => {
                // No write cache to flush.
                self.finish(i, r.id, 0, 0);
                return Ok(());
            }
            _ => return Err(Error::InvalidArgument),
        };
        let at = slot * 32;
        self.headers.write::<u32>(at, kind);
        self.headers.write::<u32>(at + 4, 0);
        self.headers.write::<u64>(at + 8, r.lba);
        self.headers.write::<u8>(at + 16, 0xFF);
        let header = Part {
            addr: self.headers_iova + at as u64,
            len: 16,
            device_writes: false,
        };
        let status = Part {
            addr: self.headers_iova + at as u64 + 16,
            len: 1,
            device_writes: true,
        };
        let desc = match data {
            Some((addr, device_writes)) => {
                let data = Part {
                    addr,
                    len: bytes as u32,
                    device_writes,
                };
                self.queue.submit(&[header, data, status])
            }
            None => self.queue.submit(&[header, status]),
        }
        .ok_or(Error::LimitReached)?;
        self.slots[slot] = Slot {
            busy: true,
            conn: i,
            generation,
            id: r.id,
            bytes: if data.is_some() { bytes as u32 } else { 0 },
            desc,
        };
        Ok(())
    }

    /// Posts a completion to client `i` and rings its doorbell.
    fn finish(&mut self, i: usize, id: u32, status: i32, bytes: u32) {
        let Some(s) = self.shared(i) else {
            return;
        };
        if s.ring.complete(Completion { id, status, bytes }) {
            let _ = sys::object_signal(s.complete, 0, signal::SIGNALED);
        } else {
            println!("blk-virtio: client {i} let its completion queue fill; disconnecting");
            self.drop_conn(i);
        }
    }

    /// The interrupt fired: hand finished requests back.
    fn completions(&mut self) {
        while let Some((desc, _)) = self.queue.take_used() {
            let Some(k) = self.slots.iter().position(|s| s.busy && s.desc == desc) else {
                continue;
            };
            let slot = core::mem::take(&mut self.slots[k]);
            let ok = self.headers.read::<u8>(k * 32 + 16) == Some(0);
            let current = self
                .conns
                .get(slot.conn)
                .and_then(Option::as_ref)
                .map(|c| c.generation);
            if current == Some(slot.generation) {
                let (status, bytes) = if ok { (0, slot.bytes) } else { (IO_ERROR, 0) };
                self.finish(slot.conn, slot.id, status, bytes);
            }
        }
        // A completion after the last look but before this sets the
        // masked entry's pending bit, so the interrupt fires again.
        let _ = sys::interrupt_ack(self.irq);
    }
}
