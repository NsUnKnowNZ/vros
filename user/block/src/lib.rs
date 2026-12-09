//! The block protocol ([`vros_rt::blkproto`]): [`Client`] for programs
//! that read and write a block device, [`Ring`] for the driver's side of
//! the shared ring. Both access the shared memory with volatile loads and
//! stores ([`Registers`]), as the other side changes it concurrently.
//!
//! The frame protocol of network drivers
//! ([`vros_rt::netproto::frame`]) uses the same ring: a
//! `Client<netproto::frame::Info>` speaks it.
#![no_std]
#![forbid(unsafe_code)]

use vros_rt::blkproto::{CQ, CQ_ENTRY, ENTRIES, INFO, Info, RING_BYTES, SQ, SQ_ENTRY};
use vros_rt::netproto::frame;
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::{Error, WaitResult, fsproto, perm, signal};

const SQ_TAIL: usize = 0;
const SQ_HEAD: usize = 4;
const CQ_TAIL: usize = 8;
const CQ_HEAD: usize = 12;

/// One request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// [`blkproto::op`].
    pub op: u8,
    /// Chosen by the client; echoed in the completion.
    pub id: u32,
    /// First sector.
    pub lba: u64,
    /// Sector count.
    pub sectors: u32,
    /// Byte offset in the data area.
    pub offset: u64,
}

/// One completion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Completion {
    /// The request's id.
    pub id: u32,
    /// 0, an `Error` code, or [`blkproto::IO_ERROR`].
    pub status: i32,
    /// Bytes moved.
    pub bytes: u32,
}

/// The shared ring, as either side sees it.
#[derive(Debug)]
pub struct Ring {
    regs: Registers,
}

impl Ring {
    /// Maps a ring memory object.
    pub fn map(mo: Handle) -> Result<Self, Error> {
        Ok(Self {
            regs: Registers::from_mapping(sys::vm_map(
                mo,
                0,
                RING_BYTES,
                perm::READ | perm::WRITE,
            )?),
        })
    }

    fn get(&self, at: usize) -> u32 {
        self.regs.read::<u32>(at).unwrap_or(0)
    }

    fn set(&self, at: usize, v: u32) {
        self.regs.write::<u32>(at, v);
    }

    /// Driver: the next request, if the client added one (advances the
    /// submission head).
    pub fn take_request(&self) -> Option<Request> {
        let head = self.get(SQ_HEAD);
        if head == self.get(SQ_TAIL) {
            return None;
        }
        let at = SQ + (head % ENTRIES) as usize * SQ_ENTRY;
        let r = &self.regs;
        let request = Request {
            op: r.read::<u8>(at).unwrap_or(0),
            id: r.read::<u32>(at + 4).unwrap_or(0),
            lba: r.read::<u64>(at + 8).unwrap_or(0),
            sectors: r.read::<u32>(at + 16).unwrap_or(0),
            offset: r.read::<u64>(at + 24).unwrap_or(0),
        };
        self.set(SQ_HEAD, head.wrapping_add(1));
        Some(request)
    }

    /// Driver: adds a completion; false if the client let the completion
    /// queue fill up (it broke the protocol).
    pub fn complete(&self, c: Completion) -> bool {
        let tail = self.get(CQ_TAIL);
        if tail.wrapping_sub(self.get(CQ_HEAD)) >= ENTRIES {
            return false;
        }
        let at = CQ + (tail % ENTRIES) as usize * CQ_ENTRY;
        self.regs.write::<u32>(at, c.id);
        self.regs.write::<u32>(at + 4, c.status as u32);
        self.regs.write::<u32>(at + 8, c.bytes);
        self.set(CQ_TAIL, tail.wrapping_add(1));
        true
    }

    /// Unmaps the ring.
    pub fn unmap(self) {
        let _ = self.regs.unmap();
    }
}

/// What a driver describes itself with in its `info` reply.
pub trait Description: Sized + Copy {
    /// Encoded size in bytes (at most 64).
    const SIZE: usize;
    /// Decodes the reply body after the status.
    fn decode(body: &[u8]) -> Option<Self>;
    /// Bytes in the data area.
    fn data_bytes(&self) -> u64;
}

impl Description for Info {
    const SIZE: usize = Info::SIZE;
    fn decode(body: &[u8]) -> Option<Self> {
        body.first_chunk::<{ Info::SIZE }>().map(Info::decode)
    }
    fn data_bytes(&self) -> u64 {
        self.data_bytes
    }
}

impl Description for frame::Info {
    const SIZE: usize = frame::Info::SIZE;
    fn decode(body: &[u8]) -> Option<Self> {
        body.first_chunk::<{ frame::Info::SIZE }>()
            .map(frame::Info::decode)
    }
    fn data_bytes(&self) -> u64 {
        self.data_bytes
    }
}

/// A connection to a block driver (or, as `Client<frame::Info>`, a
/// network driver).
#[derive(Debug)]
pub struct Client<I: Description = Info> {
    channel: Handle,
    ring: Registers,
    data: Registers,
    submit: Handle,
    complete: Handle,
    waitset: Handle,
    handles: [Handle; 4],
    /// The device.
    pub info: I,
}

impl<I: Description> Client<I> {
    /// Connects over `channel` (from `devmgr`, class `block`), which the
    /// client now owns.
    pub fn connect(channel: Handle) -> Result<Self, Error> {
        let mut buf = [0u8; 64];
        buf[..INFO.len()].copy_from_slice(INFO);
        let mut handles = [0; 4];
        let got = sys::channel_call(channel, &mut buf, INFO.len(), &mut handles, 0, 0)?;
        let close = |hs: &[Handle]| {
            for &h in hs {
                let _ = sys::handle_close(h);
            }
        };
        let body = match fsproto::reply_status(&buf[..got.bytes]) {
            Ok(b) if got.handles == 4 => b,
            Ok(_) => {
                close(&handles[..got.handles]);
                return Err(Error::InvalidArgument);
            }
            Err(e) => {
                close(&handles[..got.handles]);
                return Err(e);
            }
        };
        let info = I::decode(body).ok_or(Error::InvalidArgument);
        let made = info.and_then(|info| {
            let ring = Registers::from_mapping(sys::vm_map(
                handles[0],
                0,
                RING_BYTES,
                perm::READ | perm::WRITE,
            )?);
            let data = sys::vm_map(
                handles[1],
                0,
                info.data_bytes() as usize,
                perm::READ | perm::WRITE,
            )
            .map(Registers::from_mapping);
            let data = match data {
                Ok(d) => d,
                Err(e) => {
                    let _ = ring.unmap();
                    return Err(e);
                }
            };
            let waitset = sys::waitset_create()?;
            sys::waitset_add(waitset, handles[3], signal::SIGNALED, 0)?;
            sys::waitset_add(waitset, channel, signal::PEER_CLOSED, 1)?;
            Ok((info, ring, data, waitset))
        });
        match made {
            Ok((info, ring, data, waitset)) => Ok(Self {
                channel,
                ring,
                data,
                submit: handles[2],
                complete: handles[3],
                waitset,
                handles,
                info,
            }),
            Err(e) => {
                close(&handles);
                Err(e)
            }
        }
    }

    /// The data area requests read into and write from.
    pub fn data(&self) -> &Registers {
        &self.data
    }

    fn get(&self, at: usize) -> u32 {
        self.ring.read::<u32>(at).unwrap_or(0)
    }

    /// Requests submitted and not yet completed.
    pub fn outstanding(&self) -> u32 {
        self.get(SQ_TAIL).wrapping_sub(self.get(CQ_HEAD))
    }

    /// Adds a request and rings the doorbell. `LimitReached` if
    /// [`ENTRIES`] are outstanding.
    pub fn submit(&mut self, r: Request) -> Result<(), Error> {
        self.push(r)?;
        self.kick()
    }

    /// Adds a request without ringing the doorbell (see [`Client::kick`]).
    /// `LimitReached` if [`ENTRIES`] are outstanding.
    pub fn push(&mut self, r: Request) -> Result<(), Error> {
        if self.outstanding() >= ENTRIES {
            return Err(Error::LimitReached);
        }
        let tail = self.get(SQ_TAIL);
        let at = SQ + (tail % ENTRIES) as usize * SQ_ENTRY;
        let g = &self.ring;
        g.write::<u8>(at, r.op);
        g.write::<u32>(at + 4, r.id);
        g.write::<u64>(at + 8, r.lba);
        g.write::<u32>(at + 16, r.sectors);
        g.write::<u64>(at + 24, r.offset);
        g.write::<u32>(SQ_TAIL, tail.wrapping_add(1));
        Ok(())
    }

    /// Rings the doorbell: the driver looks at the requests pushed.
    pub fn kick(&self) -> Result<(), Error> {
        sys::object_signal(self.submit, 0, signal::SIGNALED)
    }

    /// The next completion if there is one, without waiting. When there
    /// is none the complete event is cleared, so a waitset watching
    /// [`Client::complete_event`] wakes for the next one.
    pub fn poll(&mut self) -> Option<Completion> {
        loop {
            let head = self.get(CQ_HEAD);
            if head != self.get(CQ_TAIL) {
                let at = CQ + (head % ENTRIES) as usize * CQ_ENTRY;
                let c = Completion {
                    id: self.ring.read::<u32>(at).unwrap_or(0),
                    status: self.ring.read::<u32>(at + 4).unwrap_or(0) as i32,
                    bytes: self.ring.read::<u32>(at + 8).unwrap_or(0),
                };
                self.ring.write::<u32>(CQ_HEAD, head.wrapping_add(1));
                return Some(c);
            }
            // Clear, then look again, so a completion added in between is
            // not missed.
            let _ = sys::object_signal(self.complete, signal::SIGNALED, 0);
            if self.get(CQ_HEAD) == self.get(CQ_TAIL) {
                return None;
            }
        }
    }

    /// The event the driver signals after adding completions.
    pub fn complete_event(&self) -> Handle {
        self.complete
    }

    /// The channel to the driver (its peer closes when the driver ends).
    pub fn channel(&self) -> Handle {
        self.channel
    }

    /// The next completion, waiting until `deadline` (0: none) for one.
    /// `PeerClosed` once the driver has ended.
    pub fn wait(&mut self, deadline: u64) -> Result<Completion, Error> {
        loop {
            if let Some(c) = self.poll() {
                return Ok(c);
            }
            let mut r = [WaitResult::default(); 2];
            let n = sys::waitset_wait(self.waitset, &mut r, deadline)?;
            if r[..n].iter().any(|r| r.key == 1) && self.get(CQ_HEAD) == self.get(CQ_TAIL) {
                return Err(Error::PeerClosed);
            }
        }
    }

    /// Closes the connection and unmaps the shared memory.
    pub fn close(self) {
        let _ = self.ring.unmap();
        let _ = self.data.unmap();
        for h in self.handles.into_iter().chain([self.waitset, self.channel]) {
            let _ = sys::handle_close(h);
        }
    }
}
