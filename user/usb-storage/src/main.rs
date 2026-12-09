//! `usb-storage`: the USB mass storage class driver (docs/plans/M11.md
//! step 4): bulk-only transport with SCSI commands (`INQUIRY`, `TEST UNIT
//! READY`, `REQUEST SENSE`, `READ CAPACITY(10)`, `MODE SENSE(6)`,
//! `READ(10)`, `WRITE(10)`, `SYNCHRONIZE CACHE(10)`), logical unit 0.
//! `devmgr` starts one per mass storage interface a USB controller
//! announces, with `usb` and `accept`. It serves the block protocol
//! (`vros_abi::blkproto`, class `block`), as `blk-virtio` does: each
//! client's data area is a DMA buffer from the controller, so data moves
//! between the device and the client's memory without copies. Requests
//! run one at a time, in order. It ends when the device leaves.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use vros_block::{Completion, Request, Ring};
use vros_rt::blkproto::{INFO, IO_ERROR, Info, RING_BYTES, op};
use vros_rt::sys::{self, Handle};
use vros_rt::usbproto::{kind, status};
use vros_rt::{Error, WaitResult, env, println, rights, signal};
use vros_usb::{Buffer, Session, setup};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const KEY_ACCEPT: u64 = 0;
const KEY_USB: u64 = 1;
fn key_channel(i: usize) -> u64 {
    2 + 2 * i as u64
}
fn key_submit(i: usize) -> u64 {
    3 + 2 * i as u64
}

const DATA_BYTES: usize = 256 << 10;
const MAX_TRANSFER: u32 = 128 << 10;
/// Clients at once (each takes a controller buffer; one is ours).
const CONNECTIONS_MAX: usize = 4;
/// Where the command block wrapper and status wrapper sit in our buffer.
const CBW_AT: u32 = 0;
const CSW_AT: u32 = 512;
const SCRATCH_AT: u32 = 1024;
const CBW_SIGNATURE: u32 = 0x4342_5355;
const CSW_SIGNATURE: u32 = 0x5342_5355;
/// Bulk-only mass storage reset (class request).
const BOMS_RESET: u8 = 0xFF;

/// Why a command did not succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fail {
    /// The device said the command failed (sense data explains).
    Check,
    /// The transport failed (the device was reset).
    Transport,
    /// The device left.
    Gone,
}

struct Conn {
    channel: Handle,
    shared: Option<Shared>,
}

struct Shared {
    ring: Ring,
    ring_mo: Handle,
    data: Buffer,
    submit: Handle,
    complete: Handle,
}

struct Storage {
    usb: Session,
    name: String,
    interface: u8,
    bulk_in: u8,
    bulk_out: u8,
    /// Our buffer: CBW, CSW, small command data.
    cmd: Buffer,
    tag: u32,
    info: Info,
    waitset: Handle,
    conns: Vec<Option<Conn>>,
}

fn main() -> i32 {
    let Some(accept) = env::capability("accept") else {
        println!("usb-storage: no accept capability");
        return 1;
    };
    let name =
        String::from_utf8_lossy(env::var(b"VROS_INSTANCE").unwrap_or(b"usb-storage")).into_owned();
    match run(&name, accept) {
        Ok(()) => 0,
        Err((what, e)) => {
            if e == Error::PeerClosed {
                println!("{name}: the device left");
            } else {
                println!("{name}: {what}: {e:?}");
            }
            if e == Error::PeerClosed { 0 } else { 1 }
        }
    }
}

fn run(name: &str, accept: Handle) -> Result<(), (&'static str, Error)> {
    let at = |what| move |e| (what, e);
    let mut usb = Session::open().map_err(at("session"))?;
    let eps = usb.endpoints();
    let bulk = |input: bool| {
        eps.iter()
            .find(|e| e.kind == kind::BULK && (e.address & 0x80 != 0) == input)
            .map(|e| e.address)
    };
    let (Some(bulk_in), Some(bulk_out)) = (bulk(true), bulk(false)) else {
        return Err(("no bulk endpoints", Error::NotFound));
    };
    let cmd = usb.buffer(4096).map_err(at("buffer"))?;
    let waitset = sys::waitset_create().map_err(at("waitset"))?;
    let mut s = Storage {
        interface: usb.info.attach.interface,
        usb,
        name: String::from(name),
        bulk_in,
        bulk_out,
        cmd,
        tag: 0,
        info: Info::default(),
        waitset,
        conns: Vec::new(),
    };
    s.start().map_err(at("start"))?;
    sys::waitset_add(waitset, accept, signal::READABLE, KEY_ACCEPT).map_err(at("wait"))?;
    sys::waitset_add(waitset, s.usb.channel(), signal::PEER_CLOSED, KEY_USB).map_err(at("wait"))?;
    let mut results = [WaitResult::default(); 16];
    loop {
        let n = sys::waitset_wait(waitset, &mut results, 0).map_err(at("waitset_wait"))?;
        for r in &results[..n] {
            match r.key {
                KEY_ACCEPT => s.accept(accept),
                KEY_USB => return Err(("the device", Error::PeerClosed)),
                k if k % 2 == 0 => s.channel(((k - 2) / 2) as usize),
                k => s.serve(((k - 3) / 2) as usize).map_err(at("the device"))?,
            }
        }
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// A printable SCSI string (space padded ASCII).
fn text(b: &[u8]) -> String {
    let s: String = b
        .iter()
        .map(|&c| {
            if (0x20..0x7F).contains(&c) {
                c as char
            } else {
                ' '
            }
        })
        .collect();
    String::from(s.trim())
}

/// A copy of `h` with the same rights, to give away.
fn copy(h: Handle) -> Result<Handle, Error> {
    let (_, r) = sys::handle_info(h)?;
    sys::handle_duplicate(h, r & !rights::EXECUTE)
}

impl Storage {
    /// Finds the medium: identity, readiness, size, write protection.
    fn start(&mut self) -> Result<(), Error> {
        let mut inquiry = [0u8; 36];
        self.read_small(&[0x12, 0, 0, 0, 36, 0], &mut inquiry)
            .map_err(fail_error)?;
        let mut ready = false;
        for _ in 0..20 {
            match self.command(&[0; 6], None) {
                Ok(_) => {
                    ready = true;
                    break;
                }
                Err(Fail::Gone) => return Err(Error::PeerClosed),
                Err(_) => {
                    let mut sense = [0u8; 18];
                    let _ = self.read_small(&[0x03, 0, 0, 0, 18, 0], &mut sense);
                    vros_rt::thread::sleep_until(vros_rt::clock_ns() + 100_000_000);
                }
            }
        }
        if !ready {
            return Err(Error::TimedOut);
        }
        let mut capacity = [0u8; 8];
        self.read_small(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &mut capacity)
            .map_err(fail_error)?;
        let sectors = u64::from(be32(&capacity[0..4])) + 1;
        let sector_size = be32(&capacity[4..8]);
        if sector_size == 0 || sector_size > 4096 {
            return Err(Error::InvalidArgument);
        }
        let mut mode = [0u8; 4];
        let read_only = self
            .read_small(&[0x1A, 0, 0x3F, 0, 4, 0], &mut mode)
            .is_ok_and(|()| mode[2] & 0x80 != 0);
        self.info = Info {
            sectors,
            sector_size,
            max_transfer: MAX_TRANSFER,
            data_bytes: DATA_BYTES as u64,
            read_only,
        };
        println!(
            "{}: {} {} ({:04x}:{:04x}): {} sectors of {} bytes ({} MiB){}",
            self.name,
            text(&inquiry[8..16]),
            text(&inquiry[16..32]),
            self.usb.info.attach.vendor,
            self.usb.info.attach.product,
            sectors,
            sector_size,
            (sectors * u64::from(sector_size)) >> 20,
            if read_only { ", write-protected" } else { "" }
        );
        Ok(())
    }

    /// A command reading at most 512 bytes into `out` through our buffer.
    fn read_small(&mut self, cdb: &[u8], out: &mut [u8]) -> Result<(), Fail> {
        let len = out.len() as u32;
        let number = self.cmd.number;
        self.command(cdb, Some((number, SCRATCH_AT, len, true)))?;
        self.cmd.mem.copy_out(SCRATCH_AT as usize, out);
        Ok(())
    }

    /// One bulk-only command: CBW, data, CSW. The residue.
    fn command(&mut self, cdb: &[u8], data: Option<(u8, u32, u32, bool)>) -> Result<u32, Fail> {
        self.tag = self.tag.wrapping_add(1);
        let (len, input) = data.map_or((0, false), |d| (d.2, d.3));
        let mut cbw = [0u8; 31];
        cbw[0..4].copy_from_slice(&CBW_SIGNATURE.to_le_bytes());
        cbw[4..8].copy_from_slice(&self.tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&len.to_le_bytes());
        cbw[12] = if input { 0x80 } else { 0 };
        cbw[14] = cdb.len() as u8;
        cbw[15..15 + cdb.len()].copy_from_slice(cdb);
        self.cmd.mem.copy_in(CBW_AT as usize, &cbw);
        let number = self.cmd.number;
        match self.usb.transfer(self.bulk_out, number, CBW_AT, 31) {
            Ok(_) => {}
            Err(status::GONE) => return Err(Fail::Gone),
            Err(_) => {
                self.reset();
                return Err(Fail::Transport);
            }
        }
        if let Some((buffer, offset, len, input)) = data {
            let ep = if input { self.bulk_in } else { self.bulk_out };
            match self.usb.transfer(ep, buffer, offset, len) {
                Ok(_) => {}
                Err(status::STALL) => {
                    // The device ends the data early: the CSW follows.
                    let _ = self.usb.clear_halt(ep);
                }
                Err(status::GONE) => return Err(Fail::Gone),
                Err(_) => {
                    self.reset();
                    return Err(Fail::Transport);
                }
            }
        }
        let mut csw = [0u8; 13];
        let mut got = false;
        for _ in 0..2 {
            match self.usb.transfer(self.bulk_in, number, CSW_AT, 13) {
                Ok(13) => {
                    got = true;
                    break;
                }
                Err(status::STALL) => {
                    let _ = self.usb.clear_halt(self.bulk_in);
                }
                Err(status::GONE) => return Err(Fail::Gone),
                _ => break,
            }
        }
        self.cmd.mem.copy_out(CSW_AT as usize, &mut csw);
        let sig = u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]);
        let tag = u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]);
        if !got || sig != CSW_SIGNATURE || tag != self.tag || csw[12] >= 2 {
            self.reset();
            return Err(Fail::Transport);
        }
        let residue = u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]);
        if csw[12] == 1 {
            return Err(Fail::Check);
        }
        Ok(residue)
    }

    /// Reset recovery: the class reset, then both endpoints cleared.
    fn reset(&mut self) {
        println!("{}: transport error: resetting", self.name);
        let _ = self.usb.control(
            setup(0x21, BOMS_RESET, 0, u16::from(self.interface), 0),
            &mut [],
        );
        let _ = self.usb.clear_halt(self.bulk_in);
        let _ = self.usb.clear_halt(self.bulk_out);
    }

    fn shared(&self, i: usize) -> Option<&Shared> {
        self.conns.get(i)?.as_ref()?.shared.as_ref()
    }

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
            let _ = sys::waitset_add(
                self.waitset,
                handles[0],
                signal::READABLE | signal::PEER_CLOSED,
                key_channel(slot),
            );
            self.conns[slot] = Some(Conn {
                channel: handles[0],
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

    fn share(&mut self, i: usize) -> Result<Vec<Handle>, Error> {
        if self.shared(i).is_none() {
            let ring_mo = sys::mo_create(RING_BYTES as u64)?;
            let data = self.usb.buffer(DATA_BYTES)?;
            let submit = sys::event_create()?;
            let complete = sys::event_create()?;
            let ring = Ring::map(ring_mo)?;
            sys::waitset_add(self.waitset, submit, signal::SIGNALED, key_submit(i))?;
            if let Some(Some(c)) = self.conns.get_mut(i) {
                c.shared = Some(Shared {
                    ring,
                    ring_mo,
                    data,
                    submit,
                    complete,
                });
            }
        }
        let s = self.shared(i).ok_or(Error::NotFound)?;
        Ok(alloc::vec![
            copy(s.ring_mo)?,
            copy(s.data.mo)?,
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
            for h in [s.ring_mo, s.submit, s.complete] {
                let _ = sys::handle_close(h);
            }
        }
    }

    /// Runs client `i`'s requests. `PeerClosed` once the device left.
    fn serve(&mut self, i: usize) -> Result<(), Error> {
        loop {
            let Some(s) = self.shared(i) else {
                return Ok(());
            };
            let _ = sys::object_signal(s.submit, signal::SIGNALED, 0);
            let Some(r) = s.ring.take_request() else {
                return Ok(());
            };
            let number = s.data.number;
            let (status, bytes) = match self.request(&r, number) {
                Ok(b) => (0, b),
                Err(Fail::Gone) => return Err(Error::PeerClosed),
                Err(Fail::Check | Fail::Transport) => (IO_ERROR, 0),
            };
            let Some(s) = self.shared(i) else {
                return Ok(());
            };
            if s.ring.complete(Completion {
                id: r.id,
                status,
                bytes,
            }) {
                let _ = sys::object_signal(s.complete, 0, signal::SIGNALED);
            } else {
                println!(
                    "{}: client {i} let its completion queue fill; disconnecting",
                    self.name
                );
                self.drop_conn(i);
                return Ok(());
            }
        }
    }

    /// One block request; bytes moved.
    fn request(&mut self, r: &Request, buffer: u8) -> Result<u32, Fail> {
        let bytes = u64::from(r.sectors) * u64::from(self.info.sector_size);
        let fits = r
            .lba
            .checked_add(u64::from(r.sectors))
            .is_some_and(|e| e <= self.info.sectors)
            && bytes <= u64::from(MAX_TRANSFER)
            && r.offset
                .checked_add(bytes)
                .is_some_and(|e| e <= DATA_BYTES as u64)
            && r.lba <= u64::from(u32::MAX);
        let rw = |code: u8| {
            let lba = (r.lba as u32).to_be_bytes();
            let n = (r.sectors as u16).to_be_bytes();
            [code, 0, lba[0], lba[1], lba[2], lba[3], 0, n[0], n[1], 0]
        };
        match r.op {
            op::READ | op::WRITE if !fits || r.sectors == 0 || r.sectors > 0xFFFF => {
                Err(Fail::Check)
            }
            op::WRITE if self.info.read_only => Err(Fail::Check),
            op::READ => self
                .command(
                    &rw(0x28),
                    Some((buffer, r.offset as u32, bytes as u32, true)),
                )
                .map(|residue| bytes as u32 - residue.min(bytes as u32)),
            op::WRITE => self
                .command(
                    &rw(0x2A),
                    Some((buffer, r.offset as u32, bytes as u32, false)),
                )
                .map(|residue| bytes as u32 - residue.min(bytes as u32)),
            op::FLUSH => {
                // Not every device has a cache to synchronize: a refusal is
                // not a failure.
                match self.command(&[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], None) {
                    Ok(_) | Err(Fail::Check) => Ok(0),
                    Err(f) => Err(f),
                }
            }
            _ => Err(Fail::Check),
        }
    }
}

fn fail_error(f: Fail) -> Error {
    match f {
        Fail::Gone => Error::PeerClosed,
        _ => Error::IoError,
    }
}
