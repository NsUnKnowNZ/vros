//! stdin, stdout and stderr: channels named in the start-up block, each
//! message a chunk of bytes; end of input is the writer closing its end.
//! Without a channel, stdout and stderr go to the kernel console and stdin
//! is empty; with [`block::NULL`] output is discarded and stdin is empty.

use crate::lock::Lock;
use crate::{Error, MESSAGE_BYTES_MAX, block, env, log_write, signal, sys};

/// An output stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// stdout.
    Stdout,
    /// stderr.
    Stderr,
}

/// Writes some of `data`; returns how much. `PeerClosed` means the reader
/// has gone (a broken pipe).
pub fn write(stream: Output, data: &[u8]) -> Result<usize, Error> {
    let h = env::handles();
    let channel = match stream {
        Output::Stdout => h.stdout,
        Output::Stderr => h.stderr,
    };
    if channel == 0 {
        console(data);
        return Ok(data.len());
    }
    if channel == block::NULL {
        return Ok(data.len());
    }
    let n = data.len().min(MESSAGE_BYTES_MAX);
    loop {
        match sys::channel_send(channel, &data[..n], &[]) {
            // The reader is behind: wait for room (or for it to go away).
            Err(Error::ShouldWait) => {
                sys::object_wait_one(channel, signal::WRITABLE | signal::PEER_CLOSED, 0)?;
            }
            r => return r.map(|()| n),
        }
    }
}

/// Writes bytes to the console, replacing invalid UTF-8 with U+FFFD.
fn console(data: &[u8]) {
    for chunk in data.utf8_chunks() {
        let mut text = chunk.valid();
        while !text.is_empty() {
            let mut cut = text.len().min(4096);
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            let _ = log_write(&text[..cut]);
            text = &text[cut..];
        }
        if !chunk.invalid().is_empty() {
            let _ = log_write("\u{FFFD}");
        }
    }
}

struct Pending {
    buf: [u8; MESSAGE_BYTES_MAX],
    start: usize,
    end: usize,
}

static STDIN: Lock<Pending> = Lock::new(Pending {
    buf: [0; MESSAGE_BYTES_MAX],
    start: 0,
    end: 0,
});

/// Reads stdin into `buf`; 0 means end of input.
pub fn read(buf: &mut [u8]) -> Result<usize, Error> {
    let channel = env::handles().stdin;
    if channel == 0 || channel == block::NULL || buf.is_empty() {
        return Ok(0);
    }
    let mut p = STDIN.lock();
    while p.start == p.end {
        let got = sys::channel_recv(channel, &mut p.buf, &mut [], 0);
        match got {
            Ok(r) => (p.start, p.end) = (0, r.bytes),
            Err(Error::PeerClosed) => return Ok(0),
            Err(e) => return Err(e),
        }
    }
    let n = buf.len().min(p.end - p.start);
    buf[..n].copy_from_slice(&p.buf[p.start..p.start + n]);
    p.start += n;
    Ok(n)
}
