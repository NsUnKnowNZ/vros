//! A USB class driver's side of its session with the controller
//! (`vros_abi::usbproto`, docs/plans/M11.md): the interface's descriptors,
//! DMA buffers, control transfers, and bulk or interrupt transfers that
//! can be waited for alone ([`Session::transfer`]) or alongside other work
//! ([`Session::submit`] and [`Session::answer`] when the channel is
//! readable).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use vros_rt::sys::{self, Handle, Registers};
use vros_rt::usbproto::{self, Endpoint, Head, Info, op, status};
use vros_rt::{Error, perm, signal};

/// An answer: its head, and data or a handle.
pub struct Answer {
    pub head: Head,
    pub data: Vec<u8>,
    pub handle: Option<Handle>,
}

/// A DMA buffer from the controller, mapped here.
pub struct Buffer {
    pub number: u8,
    pub mo: Handle,
    pub mem: Registers,
    pub size: usize,
}

pub struct Session {
    channel: Handle,
    next_tag: u32,
    /// Answers read while waiting for another.
    early: VecDeque<Answer>,
    pub info: Info,
    pub device: [u8; 18],
    pub config: Vec<u8>,
}

impl Session {
    /// The session in capability `usb`, with the interface's descriptors.
    pub fn open() -> Result<Self, Error> {
        let channel = vros_rt::env::capability("usb").ok_or(Error::NotFound)?;
        let mut s = Self {
            channel,
            next_tag: 1,
            early: VecDeque::new(),
            info: Info::default(),
            device: [0; 18],
            config: Vec::new(),
        };
        let a = s.call(
            Head {
                op: op::INFO,
                ..Head::default()
            },
            &[],
        )?;
        check(a.head.status())?;
        s.info = Info::decode(&a.data).ok_or(Error::InvalidArgument)?;
        let rest = a.data.get(Info::SIZE..).ok_or(Error::InvalidArgument)?;
        if rest.len() < Info::DEVICE_DESCRIPTOR {
            return Err(Error::InvalidArgument);
        }
        s.device.copy_from_slice(&rest[..Info::DEVICE_DESCRIPTOR]);
        s.config = rest[Info::DEVICE_DESCRIPTOR..].to_vec();
        Ok(s)
    }

    /// The channel, to wait for answers alongside other things.
    pub fn channel(&self) -> Handle {
        self.channel
    }

    /// The interface's endpoints.
    pub fn endpoints(&self) -> Vec<Endpoint> {
        usbproto::endpoints(&self.config, self.info.attach.interface).collect()
    }

    /// Sends a request; its tag.
    pub fn send(&mut self, mut head: Head, extra: &[u8]) -> Result<u32, Error> {
        head.tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        let mut b = [0u8; Head::SIZE];
        head.encode(&mut b);
        let mut msg = Vec::with_capacity(Head::SIZE + extra.len());
        msg.extend_from_slice(&b);
        msg.extend_from_slice(extra);
        sys::channel_send(self.channel, &msg, &[])?;
        Ok(head.tag)
    }

    /// The next answer, waiting until `deadline` (0: forever, 1: not at
    /// all). `PeerClosed` once the device has gone.
    pub fn answer(&mut self, deadline: u64) -> Result<Answer, Error> {
        if let Some(a) = self.early.pop_front() {
            return Ok(a);
        }
        let mut buf = alloc::vec![0u8; Head::SIZE + usbproto::CONTROL_MAX + 4096];
        let mut h = [0; 1];
        let got = loop {
            match sys::channel_recv(self.channel, &mut buf, &mut h, 1) {
                Ok(got) => break got,
                Err(Error::ShouldWait) if deadline != 1 => {
                    let bits = sys::object_wait_one(
                        self.channel,
                        signal::READABLE | signal::PEER_CLOSED,
                        deadline,
                    )?;
                    if bits & signal::READABLE == 0 {
                        return Err(Error::PeerClosed);
                    }
                }
                Err(e) => return Err(e),
            }
        };
        let head = Head::decode(&buf[..got.bytes]).ok_or(Error::InvalidArgument)?;
        Ok(Answer {
            head,
            data: buf[Head::SIZE..got.bytes].to_vec(),
            handle: (got.handles == 1).then_some(h[0]),
        })
    }

    /// Sends a request and waits for its answer (others are kept).
    pub fn call(&mut self, head: Head, extra: &[u8]) -> Result<Answer, Error> {
        let tag = self.send(head, extra)?;
        if let Some(i) = self.early.iter().position(|a| a.head.tag == tag) {
            return self.early.remove(i).ok_or(Error::NotFound);
        }
        loop {
            let mut buf = alloc::vec![0u8; Head::SIZE + usbproto::CONTROL_MAX + 4096];
            let mut h = [0; 1];
            let bits =
                sys::object_wait_one(self.channel, signal::READABLE | signal::PEER_CLOSED, 0)?;
            if bits & signal::READABLE == 0 {
                return Err(Error::PeerClosed);
            }
            let got = match sys::channel_recv(self.channel, &mut buf, &mut h, 1) {
                Ok(g) => g,
                Err(Error::ShouldWait) => continue,
                Err(e) => return Err(e),
            };
            let Some(head) = Head::decode(&buf[..got.bytes]) else {
                continue;
            };
            let a = Answer {
                head,
                data: buf[Head::SIZE..got.bytes].to_vec(),
                handle: (got.handles == 1).then_some(h[0]),
            };
            if head.tag == tag {
                return Ok(a);
            }
            self.early.push_back(a);
        }
    }

    /// A DMA buffer of at least `size` bytes.
    pub fn buffer(&mut self, size: usize) -> Result<Buffer, Error> {
        let a = self.call(
            Head {
                op: op::BUFFER,
                len: size as u32,
                ..Head::default()
            },
            &[],
        )?;
        check(a.head.status())?;
        let mo = a.handle.ok_or(Error::InvalidArgument)?;
        let size = a.head.len as usize;
        let map = sys::vm_map(mo, 0, size, perm::READ | perm::WRITE)?;
        Ok(Buffer {
            number: a.head.buffer,
            mo,
            mem: Registers::from_mapping(map),
            size,
        })
    }

    /// A control transfer: `setup`, then `data` sent (OUT) or filled (IN).
    /// Bytes moved, or the USB status.
    pub fn control(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, i32> {
        let input = setup[0] & 0x80 != 0;
        let mut extra = setup.to_vec();
        if !input {
            extra.extend_from_slice(data);
        }
        let a = self
            .call(
                Head {
                    op: op::CONTROL,
                    ..Head::default()
                },
                &extra,
            )
            .map_err(|_| status::GONE)?;
        match a.head.status() {
            status::OK => {
                let n = (a.head.len as usize).min(data.len());
                if input {
                    let m = n.min(a.data.len());
                    data[..m].copy_from_slice(&a.data[..m]);
                }
                Ok(n)
            }
            s => Err(s),
        }
    }

    /// Starts a bulk or interrupt transfer; its tag.
    pub fn submit(
        &mut self,
        endpoint: u8,
        buffer: u8,
        offset: u32,
        len: u32,
    ) -> Result<u32, Error> {
        self.send(
            Head {
                op: op::TRANSFER,
                endpoint,
                buffer,
                offset,
                len,
                ..Head::default()
            },
            &[],
        )
    }

    /// A bulk or interrupt transfer, waited for: bytes moved, or the USB
    /// status.
    pub fn transfer(
        &mut self,
        endpoint: u8,
        buffer: u8,
        offset: u32,
        len: u32,
    ) -> Result<usize, i32> {
        let a = self
            .call(
                Head {
                    op: op::TRANSFER,
                    endpoint,
                    buffer,
                    offset,
                    len,
                    ..Head::default()
                },
                &[],
            )
            .map_err(|_| status::GONE)?;
        match a.head.status() {
            status::OK => Ok(a.head.len as usize),
            s => Err(s),
        }
    }

    /// Clears a halted endpoint.
    pub fn clear_halt(&mut self, endpoint: u8) -> Result<(), i32> {
        let a = self
            .call(
                Head {
                    op: op::CLEAR_HALT,
                    endpoint,
                    ..Head::default()
                },
                &[],
            )
            .map_err(|_| status::GONE)?;
        match a.head.status() {
            status::OK => Ok(()),
            s => Err(s),
        }
    }
}

/// `Ok` for status 0, else the error for a USB status.
pub fn check(s: i32) -> Result<(), Error> {
    match s {
        status::OK => Ok(()),
        status::GONE => Err(Error::PeerClosed),
        status::INVALID => Err(Error::InvalidArgument),
        _ => Err(Error::IoError),
    }
}

/// A setup packet.
pub fn setup(request_type: u8, request: u8, value: u16, index: u16, len: u16) -> [u8; 8] {
    let mut s = [0u8; 8];
    s[0] = request_type;
    s[1] = request;
    s[2..4].copy_from_slice(&value.to_le_bytes());
    s[4..6].copy_from_slice(&index.to_le_bytes());
    s[6..8].copy_from_slice(&len.to_le_bytes());
    s
}
