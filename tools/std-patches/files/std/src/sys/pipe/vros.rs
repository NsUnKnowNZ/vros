//! Pipes are channels: each write is one message of at most
//! `MESSAGE_BYTES_MAX` bytes, the writer waits while the reader's inbox is
//! full, and end of input is the writer's end closing (`PeerClosed` after
//! the queued messages).

use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut};
use crate::sync::Mutex;
use crate::sys::map_vros_error;
use crate::{cmp, fmt};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, MESSAGE_BYTES_MAX, signal};

pub struct Pipe {
    channel: Handle,
    /// Bytes of a received message not yet handed out.
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    buf: Vec<u8>,
    start: usize,
}

/// A new pipe: (read end, write end).
pub fn pipe() -> io::Result<(Pipe, Pipe)> {
    let (r, w) = sys::channel_create().map_err(map_vros_error)?;
    Ok((Pipe::from_handle(r), Pipe::from_handle(w)))
}

impl Pipe {
    pub(crate) fn from_handle(channel: Handle) -> Pipe {
        Pipe { channel, pending: Mutex::new(Pending::default()) }
    }

    /// The channel end (still owned by the pipe).
    pub(crate) fn handle(&self) -> Handle {
        self.channel
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        let (_, rights) = sys::handle_info(self.channel).map_err(map_vros_error)?;
        let h = sys::handle_duplicate(self.channel, rights).map_err(map_vros_error)?;
        Ok(Pipe::from_handle(h))
    }

    /// Receives one message into `buf` (which has room for any message);
    /// 0 bytes means end of input.
    fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match sys::channel_recv(self.channel, buf, &mut [], 0) {
                // An empty message carries nothing; it is not the end.
                Ok(r) if r.bytes == 0 => continue,
                Ok(r) => return Ok(r.bytes),
                Err(Error::PeerClosed) => return Ok(0),
                Err(e) => return Err(map_vros_error(e)),
            }
        }
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if p.start == p.buf.len() {
            if buf.len() >= MESSAGE_BYTES_MAX {
                return self.recv(buf);
            }
            p.buf.resize(MESSAGE_BYTES_MAX, 0);
            p.start = 0;
            let n = self.recv(&mut p.buf);
            p.buf.truncate(*n.as_ref().unwrap_or(&0));
            n?;
        }
        let n = cmp::min(buf.len(), p.buf.len() - p.start);
        buf[..n].copy_from_slice(&p.buf[p.start..p.start + n]);
        p.start += n;
        Ok(n)
    }

    pub fn read_buf(&self, cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        io::default_read_buf(|b| self.read(b), cursor)
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        io::default_read_vectored(|b| self.read(b), bufs)
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn read_to_end(&self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let start = buf.len();
        {
            let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let s = p.start;
            buf.extend_from_slice(&p.buf[s..]);
            p.start = p.buf.len();
        }
        loop {
            let len = buf.len();
            buf.try_reserve(MESSAGE_BYTES_MAX).map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
            buf.resize(len + MESSAGE_BYTES_MAX, 0);
            let got = self.recv(&mut buf[len..]);
            buf.truncate(len + *got.as_ref().unwrap_or(&0));
            if got? == 0 {
                return Ok(buf.len() - start);
            }
        }
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        let n = cmp::min(buf.len(), MESSAGE_BYTES_MAX);
        if n == 0 {
            return Ok(0);
        }
        loop {
            match sys::channel_send(self.channel, &buf[..n], &[]) {
                Ok(()) => return Ok(n),
                // The reader is behind: wait for room (or for it to go).
                Err(Error::ShouldWait) => {
                    sys::object_wait_one(self.channel, signal::WRITABLE | signal::PEER_CLOSED, 0)
                        .map_err(map_vros_error)?;
                }
                Err(e) => return Err(map_vros_error(e)),
            }
        }
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        io::default_write_vectored(|b| self.write(b), bufs)
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        let _ = sys::handle_close(self.channel);
    }
}

impl fmt::Debug for Pipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pipe").field("channel", &self.channel).finish()
    }
}
