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

/// Whether this process's charge went to `net` (see `sock::op::CHARGE`).
static CHARGED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Gives `net` a charge on this process's account, once, so the bytes
/// and work it does for us count against us.
fn send_charge(channel: Handle) {
    use core::sync::atomic::Ordering;
    if CHARGED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Ok(charge) = sys::charge_create(crate::startup::ACCOUNT) else {
        return;
    };
    let mut buf = [0u8; HEAD];
    let head = Head {
        op: crate::netproto::sock::op::CHARGE,
        ..Head::default()
    };
    head.encode(&mut buf);
    let mut handles = [charge];
    if sys::channel_call(channel, &mut buf, HEAD, &mut handles, 1, 0).is_err() {
        let _ = sys::handle_close(charge);
    }
}

/// Sends `head` with the `data_len` data bytes already at `buf[HEAD..]`;
/// `buf` also receives the reply. Returns the reply body's range in `buf`
/// (after a 0 status).
pub fn call(
    buf: &mut [u8],
    head: &Head,
    data_len: usize,
) -> Result<core::ops::Range<usize>, Error> {
    // Without the capability the call is still made, on the reserved
    // value: the kernel refuses it and records the attempt.
    let channel = match network() {
        Ok(c) => {
            send_charge(c);
            c
        }
        Err(_) => crate::absent::NETWORK,
    };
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

/// A new network capability for a program this process starts, named
/// `name` in `net`'s panel (needs this process's own capability).
pub fn open_for(name: &[u8]) -> Result<Handle, Error> {
    use crate::netproto::sock::op;
    let channel = network()?;
    let mut buf = [0u8; HEAD + 64];
    let n = name.len().min(64);
    buf[HEAD..HEAD + n].copy_from_slice(&name[..n]);
    let head = Head {
        op: op::OPEN,
        ..Head::default()
    };
    let h: &mut [u8; HEAD] = (&mut buf[..HEAD])
        .try_into()
        .map_err(|_| Error::BufferTooSmall)?;
    head.encode(h);
    let mut handles = [0; 1];
    let got = sys::channel_call(channel, &mut buf, HEAD + n, &mut handles, 0, 0)?;
    fsproto::reply_status(&buf[..got.bytes])?;
    if got.handles == 1 {
        Ok(handles[0])
    } else {
        Err(Error::InvalidArgument)
    }
}
