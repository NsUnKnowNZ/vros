//! Client of the `fs` service through the process's namespace (the
//! start-up block's `namespace` channel; see `vros_abi::fsproto`).

use crate::fsproto::{PATH_MAX, Stat, normalize, op, reply_status};
use crate::sys::{self, Handle};
use crate::{Error, env};

/// The namespace channel; `AccessDenied` if the spawner gave none (a
/// process given no directories has no filesystem).
pub fn namespace() -> Result<Handle, Error> {
    match env::handles().namespace {
        0 => Err(Error::AccessDenied),
        h => Ok(h),
    }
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
