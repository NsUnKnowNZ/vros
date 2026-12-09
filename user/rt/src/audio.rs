//! Client of the `audio` service (`vros_abi::audioproto::stream`), through
//! a channel to it (the `connect:audio` capability).

use crate::audioproto::FRAME_BYTES;
use crate::audioproto::stream::{self, Head, Opened, op};
use crate::sys::{self, Handle, Registers};
use crate::{Error, fsproto, perm, signal};

/// Sends a request; the reply body's length in `buf` after the status
/// (moved to the front) and the handles it carried.
fn call(
    channel: Handle,
    head: Head,
    data: &[u8],
    buf: &mut [u8],
    handles: &mut [Handle],
) -> Result<(usize, usize), Error> {
    let len = Head::SIZE + data.len();
    if buf.len() < len.max(Head::SIZE + 4) {
        return Err(Error::InvalidArgument);
    }
    head.encode(buf);
    buf[Head::SIZE..len].copy_from_slice(data);
    let got = sys::channel_call(channel, buf, len, handles, 0, 0)?;
    let body = fsproto::reply_status(&buf[..got.bytes]);
    let body_len = match body {
        Ok(b) => b.len(),
        Err(e) => {
            for &h in &handles[..got.handles] {
                let _ = sys::handle_close(h);
            }
            return Err(e);
        }
    };
    buf.copy_within(4..4 + body_len, 0);
    Ok((body_len, got.handles))
}

/// A stream being played.
#[derive(Debug)]
pub struct Stream {
    channel: Handle,
    id: u32,
    mem: Registers,
    event: Handle,
    capacity: u32,
    period: u32,
    written: u64,
}

impl Stream {
    /// Opens a stream named `name` on `channel`.
    pub fn open(channel: Handle, name: &str) -> Result<Self, Error> {
        let mut buf = [0u8; 64];
        let mut handles = [0 as Handle; 2];
        let head = Head {
            op: op::OPEN,
            len: name.len() as u32,
            ..Head::default()
        };
        let (n, got) = call(channel, head, name.as_bytes(), &mut buf, &mut handles)?;
        let opened = Opened::decode(&buf[..n]);
        let (Some(o), 2) = (opened, got) else {
            for &h in &handles[..got] {
                let _ = sys::handle_close(h);
            }
            return Err(Error::InvalidArgument);
        };
        let mapped = sys::vm_map(
            handles[0],
            0,
            o.map_bytes as usize,
            perm::READ | perm::WRITE,
        );
        let _ = sys::handle_close(handles[0]);
        let mem = match mapped {
            Ok(m) => Registers::from_mapping(m),
            Err(e) => {
                let _ = sys::handle_close(handles[1]);
                return Err(e);
            }
        };
        Ok(Self {
            channel,
            id: o.stream,
            mem,
            event: handles[1],
            capacity: o.capacity,
            period: o.period_frames,
            written: 0,
        })
    }

    /// Frames `audio` takes each period.
    pub fn period_frames(&self) -> u32 {
        self.period
    }

    /// Frames `audio` has taken (played or about to be).
    pub fn taken(&self) -> u64 {
        self.mem.read::<u64>(stream::TAKEN).unwrap_or(0)
    }

    /// Frames written so far.
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Times `audio` found less than a period to take.
    pub fn underruns(&self) -> u64 {
        self.mem.read::<u64>(stream::UNDERRUNS).unwrap_or(0)
    }

    /// The stream's volume, percent.
    pub fn volume(&self) -> u32 {
        self.mem.read::<u32>(stream::VOLUME).unwrap_or(0)
    }

    /// Frames that fit now.
    pub fn room(&self) -> usize {
        let queued = self.written.saturating_sub(self.taken());
        (u64::from(self.capacity).saturating_sub(queued)) as usize
    }

    /// Writes as many of `frames` (left in the low 16 bits, right in the
    /// high) as fit; returns how many.
    pub fn write(&mut self, frames: &[u32]) -> usize {
        let n = frames.len().min(self.room());
        for (i, &f) in frames[..n].iter().enumerate() {
            let index = ((self.written + i as u64) % u64::from(self.capacity)) as usize;
            self.mem
                .write::<u32>(stream::HEADER + index * FRAME_BYTES, f);
        }
        self.written += n as u64;
        self.mem.write::<u64>(stream::WRITTEN, self.written);
        n
    }

    /// Waits until `audio` takes frames (or `deadline`, 0: none).
    pub fn wait(&self, deadline: u64) -> Result<(), Error> {
        sys::object_wait_one(self.event, signal::SIGNALED, deadline)?;
        sys::object_signal(self.event, signal::SIGNALED, 0)
    }

    /// Sets this stream's volume, percent (0-100).
    pub fn set_volume(&self, percent: u32) -> Result<(), Error> {
        let mut buf = [0u8; 64];
        let head = Head {
            op: op::VOLUME,
            stream: self.id,
            value: percent,
            len: 0,
        };
        call(self.channel, head, &[], &mut buf, &mut []).map(|_| ())
    }

    /// Lets the frames written so far play out, waits until they are all
    /// taken, and ends the stream.
    pub fn close(self) -> Result<(), Error> {
        let mut buf = [0u8; 64];
        let head = Head {
            op: op::CLOSE,
            stream: self.id,
            ..Head::default()
        };
        call(self.channel, head, &[], &mut buf, &mut [])?;
        while self.taken() < self.written {
            let _ = self.wait(crate::clock_ns() + 100_000_000);
        }
        let _ = sys::handle_close(self.event);
        self.mem.unmap()
    }
}

/// Sets the volume (percent) of the stream named `target` (`client/name`
/// or `name`), or `master` (only for the client named `shell`).
pub fn set_volume(channel: Handle, target: &str, percent: u32) -> Result<(), Error> {
    let mut buf = [0u8; 64];
    let head = Head {
        op: op::VOLUME,
        stream: 0,
        value: percent,
        len: target.len() as u32,
    };
    call(channel, head, target.as_bytes(), &mut buf, &mut []).map(|_| ())
}

/// The audio panel as text into `out`; its length.
pub fn status(channel: Handle, out: &mut [u8]) -> Result<usize, Error> {
    let mut buf = [0u8; 4096];
    let head = Head {
        op: op::STATUS,
        ..Head::default()
    };
    let (n, _) = call(channel, head, &[], &mut buf, &mut [])?;
    let n = n.min(out.len());
    out[..n].copy_from_slice(&buf[..n]);
    Ok(n)
}
