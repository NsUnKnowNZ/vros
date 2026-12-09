//! Client of the `fs` service through the process's namespace (the
//! start-up block's `namespace` channel; see `vros_abi::fsproto`).

use crate::fsproto::{PATH_MAX, Stat, normalize, op, reply_status};
use crate::sys::{self, Handle};
use crate::{Error, env};

/// A namespace set at run time ([`set_namespace`]); 0: none.
static NAMESPACE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The namespace channel; `AccessDenied` if the spawner gave none (a
/// process given no directories has no filesystem).
pub fn namespace() -> Result<Handle, Error> {
    match NAMESPACE.load(core::sync::atomic::Ordering::Relaxed) {
        0 => {}
        h => return Ok(h),
    }
    match env::handles().namespace {
        0 => Err(Error::AccessDenied),
        h => Ok(h),
    }
}

/// Uses `channel` as this process's namespace from now on (0: back to the
/// one it was given), for a process that connects to `fs` itself (the
/// supervisor, which starts it). Returns the one set before.
pub fn set_namespace(channel: Handle) -> Handle {
    NAMESPACE.swap(channel, core::sync::atomic::Ordering::Relaxed)
}

/// Sends request `op` for `path` with `buf` as request and reply buffer;
/// returns the reply body (after a 0 status) and the handle count.
fn request<'b>(
    op: u8,
    path: &[u8],
    buf: &'b mut [u8],
    handles: &mut [Handle],
) -> Result<(&'b [u8], usize), Error> {
    let ns = namespace()?;
    let (head, tail) = buf.split_first_mut().ok_or(Error::BufferTooSmall)?;
    *head = op;
    let room = tail.len().min(PATH_MAX);
    let len = normalize(path, &mut tail[..room]).ok_or(Error::InvalidArgument)?;
    let got = sys::channel_call(ns, buf, 1 + len, handles, 0, 0)?;
    let body = reply_status(&buf[..got.bytes]);
    if body.is_err() {
        for &h in &handles[..got.handles] {
            let _ = sys::handle_close(h);
        }
    }
    Ok((body?, got.handles))
}

fn stat_from(body: &[u8]) -> Result<Stat, Error> {
    body.first_chunk::<{ Stat::SIZE }>()
        .map(Stat::decode)
        .ok_or(Error::InvalidArgument)
}

/// Opens `path`: its metadata and, for a file, a read-only memory object
/// with its bytes (the caller closes it).
pub fn open(path: &[u8]) -> Result<(Stat, Option<Handle>), Error> {
    let mut buf = [0u8; PATH_MAX + 1];
    let mut handles = [0; 1];
    let (body, n) = request(op::OPEN, path, &mut buf, &mut handles)?;
    let stat = stat_from(body)?;
    Ok((stat, (n == 1).then_some(handles[0])))
}

/// Metadata of `path`.
pub fn stat(path: &[u8]) -> Result<Stat, Error> {
    let mut buf = [0u8; PATH_MAX + 1];
    let (body, _) = request(op::STAT, path, &mut buf, &mut [])?;
    stat_from(body)
}

/// Lists directory `path` into `buf`; returns the reply body, to read with
/// `vros_abi::fsproto::dir_entries`.
pub fn read_dir<'b>(path: &[u8], buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
    request(op::READ_DIR, path, buf, &mut []).map(|(body, _)| body)
}

/// A new channel to this process's namespace (to give a child).
pub fn connect() -> Result<Handle, Error> {
    let mut buf = [0u8; 8];
    let mut handles = [0; 1];
    match request(op::CONNECT, b"", &mut buf, &mut handles)? {
        (_, 1) => Ok(handles[0]),
        _ => Err(Error::InvalidArgument),
    }
}

/// Sends request bytes `buf[..len]` (already encoded, op first) on the
/// namespace; returns the reply body after a 0 status and the handle
/// count. `buf` must be large enough for the reply.
pub fn call<'b>(
    buf: &'b mut [u8],
    len: usize,
    handles: &mut [Handle],
) -> Result<(&'b [u8], usize), Error> {
    let ns = namespace()?;
    let got = sys::channel_call(ns, buf, len, handles, 0, 0)?;
    let body = reply_status(&buf[..got.bytes]);
    if body.is_err() {
        for &h in &handles[..got.handles] {
            let _ = sys::handle_close(h);
        }
    }
    Ok((body?, got.handles))
}

/// What [`open_file`] gives: a session on the `fs` side, or (for a boot
/// archive file opened read-only) a memory object with its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opened {
    Session(u32),
    Object(Handle),
}

/// Opens `path` with [`crate::fsproto::open`] flags.
pub fn open_file(path: &[u8], flags: u8) -> Result<(Stat, Opened), Error> {
    let mut buf = [0u8; PATH_MAX + 2];
    buf[0] = op::OPEN_FILE;
    buf[1] = flags;
    let len = normalize(path, &mut buf[2..]).ok_or(Error::InvalidArgument)?;
    let mut handles = [0; 1];
    let (body, n) = call(&mut buf, 2 + len, &mut handles)?;
    let stat = stat_from(body)?;
    let session = body
        .get(Stat::SIZE..Stat::SIZE + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(Error::InvalidArgument)?;
    match (n, session) {
        (1, _) => Ok((stat, Opened::Object(handles[0]))),
        (0, s) if s != crate::fsproto::NO_SESSION => Ok((stat, Opened::Session(s))),
        _ if stat.kind == crate::fsproto::kind::DIR => Err(Error::IsADirectory),
        _ => Err(Error::InvalidArgument),
    }
}

/// A request on a session with no data back (close, sync, truncate).
fn session_op(code: u8, session: u32, arg: Option<u64>) -> Result<(), Error> {
    let mut buf = [0u8; 16];
    buf[0] = code;
    buf[1..5].copy_from_slice(&session.to_le_bytes());
    let mut len = 5;
    if let Some(a) = arg {
        buf[5..13].copy_from_slice(&a.to_le_bytes());
        len = 13;
    }
    call(&mut buf, len, &mut []).map(|_| ())
}

/// Ends a session.
pub fn close(session: u32) -> Result<(), Error> {
    session_op(op::CLOSE, session, None)
}

/// Makes the file durable (with everything written before; `NO_SESSION`:
/// the whole volume).
pub fn sync(session: u32) -> Result<(), Error> {
    session_op(op::SYNC, session, None)
}

/// Sets the file's size.
pub fn truncate(session: u32, size: u64) -> Result<(), Error> {
    session_op(op::TRUNCATE, session, Some(size))
}

/// The file's metadata now.
pub fn file_stat(session: u32) -> Result<Stat, Error> {
    let mut buf = [0u8; 32];
    buf[0] = op::FILE_STAT;
    buf[1..5].copy_from_slice(&session.to_le_bytes());
    let (body, _) = call(&mut buf, 5, &mut [])?;
    stat_from(body)
}

/// Reads at `offset` into `buf` (at most `fsproto::DATA_MAX` bytes per
/// call; fewer at the end of the file). `buf` is also the message buffer,
/// so it should have room for 4 bytes more than it asks for.
pub fn read_at(session: u32, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
    if buf.len() < 32 {
        let mut tmp = [0u8; 36];
        let n = read_at(session, offset, &mut tmp)?.min(buf.len());
        buf[..n].copy_from_slice(&tmp[..n]);
        return Ok(n);
    }
    let want = (buf.len() - 4).min(crate::fsproto::DATA_MAX);
    buf[0] = op::READ;
    buf[1..5].copy_from_slice(&session.to_le_bytes());
    buf[5..13].copy_from_slice(&offset.to_le_bytes());
    buf[13..17].copy_from_slice(&(want as u32).to_le_bytes());
    let n = call(buf, 17, &mut [])?.0.len();
    buf.copy_within(4..4 + n, 0);
    Ok(n)
}

/// Writes a request built in `buf`: `buf[13..13 + n]` must already hold
/// the `n` bytes to write (at most `fsproto::DATA_MAX`); the header is
/// filled in here. Returns the bytes written.
pub fn write_at(session: u32, offset: u64, buf: &mut [u8], n: usize) -> Result<usize, Error> {
    buf[0] = op::WRITE;
    buf[1..5].copy_from_slice(&session.to_le_bytes());
    buf[5..13].copy_from_slice(&offset.to_le_bytes());
    let (body, _) = call(buf, 13 + n, &mut [])?;
    body.first_chunk::<4>()
        .map(|b| u32::from_le_bytes(*b) as usize)
        .ok_or(Error::InvalidArgument)
}

/// A request naming one path after `head`.
fn path_op(head: &[u8], path: &[u8]) -> Result<(), Error> {
    let mut buf = [0u8; PATH_MAX + 8];
    buf[..head.len()].copy_from_slice(head);
    let len = normalize(path, &mut buf[head.len()..head.len() + PATH_MAX])
        .ok_or(Error::InvalidArgument)?;
    call(&mut buf, head.len() + len, &mut []).map(|_| ())
}

/// Makes directory `path`.
pub fn mkdir(path: &[u8]) -> Result<(), Error> {
    path_op(&[op::MKDIR], path)
}

/// Removes file `path` (or, if `dir`, the empty directory).
pub fn remove(path: &[u8], dir: bool) -> Result<(), Error> {
    path_op(&[op::REMOVE, u8::from(dir)], path)
}

/// Renames `from` to `to`, replacing a file called `to`.
pub fn rename(from: &[u8], to: &[u8]) -> Result<(), Error> {
    let mut buf = [0u8; 2 * PATH_MAX + 8];
    buf[0] = op::RENAME;
    let a = normalize(from, &mut buf[3..3 + PATH_MAX]).ok_or(Error::InvalidArgument)?;
    buf[1..3].copy_from_slice(&(a as u16).to_le_bytes());
    let b = normalize(to, &mut buf[3 + a..3 + a + PATH_MAX]).ok_or(Error::InvalidArgument)?;
    call(&mut buf, 3 + a + b, &mut []).map(|_| ())
}

/// A channel whose root is directory `path` of this namespace.
pub fn connect_at(path: &[u8]) -> Result<Handle, Error> {
    let mut buf = [0u8; PATH_MAX + 1];
    let mut handles = [0; 1];
    match request(op::CONNECT, path, &mut buf, &mut handles)? {
        (_, 1) => Ok(handles[0]),
        _ => Err(Error::InvalidArgument),
    }
}

/// Lists directory `path` from entry `start` into `buf` (which should
/// hold `MESSAGE_BYTES_MAX` bytes): the entries (to read with
/// `vros_abi::fsproto::dir_entries`) and the index to ask for next (0:
/// none left).
pub fn list<'b>(path: &[u8], start: u32, buf: &'b mut [u8]) -> Result<(&'b [u8], u32), Error> {
    if buf.len() < PATH_MAX + 5 {
        return Err(Error::BufferTooSmall);
    }
    buf[0] = op::LIST;
    buf[1..5].copy_from_slice(&start.to_le_bytes());
    let len = normalize(path, &mut buf[5..5 + PATH_MAX]).ok_or(Error::InvalidArgument)?;
    let (body, _) = call(buf, 5 + len, &mut [])?;
    let (next, entries) = body
        .split_first_chunk::<4>()
        .ok_or(Error::InvalidArgument)?;
    Ok((entries, u32::from_le_bytes(*next)))
}

/// Runs the volume's check; the text report.
pub fn check(buf: &mut [u8]) -> Result<&[u8], Error> {
    buf[0] = op::CHECK;
    call(buf, 1, &mut []).map(|(body, _)| body)
}
