//! Client of the `net` service (`vros_abi::netproto::sock`) through the
//! network capability: the start-up block's `network` channel.

use crate::netproto::sock::{HEAD, Head};
use crate::sys::{self, Handle};
use crate::{Error, env, fsproto};

/// A network channel set at run time ([`set_network`]); 0: none.
static NETWORK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// The network channel; `AccessDenied` if the spawner gave none.
pub fn network() -> Result<Handle, Error> {
    match NETWORK.load(core::sync::atomic::Ordering::Relaxed) {
        0 => {}
        h => return Ok(h),
    }
    match env::handles().network {
        0 => Err(Error::AccessDenied),
        h => Ok(h),
    }
}

/// Uses `channel` as this process's network capability from now on (0:
/// back to the one it was given). Returns the one set before.
pub fn set_network(channel: Handle) -> Handle {
    NETWORK.swap(channel, core::sync::atomic::Ordering::Relaxed)
}

/// Sends `head` with the `data_len` data bytes already at `buf[HEAD..]`;
/// `buf` also receives the reply. Returns the reply body's range in `buf`
/// (after a 0 status).
pub fn call(buf: &mut [u8], head: &Head, data_len: usize) -> Result<core::ops::Range<usize>, Error> {
    let channel = network()?;
    let len = HEAD + data_len;
    if buf.len() < len || buf.len() < 4 {
        return Err(Error::BufferTooSmall);
    }
    let h: &mut [u8; HEAD] = (&mut buf[..HEAD])
        .try_into()
        .map_err(|_| Error::BufferTooSmall)?;
    head.encode(h);
    let got = sys::channel_call(channel, buf, len, &mut [], 0, 0)?;
    let body = fsproto::reply_status(&buf[..got.bytes])?;
    Ok(4..4 + body.len())
}
