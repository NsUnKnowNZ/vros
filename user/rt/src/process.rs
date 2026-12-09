//! Starting programs with a start-up block (`vros_abi::block`): the shared
//! path for `std::process::Command` and for no_std spawners such as the
//! test runner.

use crate::block::{self, Handles};
use crate::sys::{self, Handle};
use crate::{Error, REASON_MAX, SPAWN_HANDLES_MAX, SpawnArgs, perm, rights, startup};

/// Where one of a child's stdio streams goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stdio {
    /// Output to the kernel console; empty input.
    #[default]
    Console,
    /// Discarded output; empty input.
    Null,
    /// A channel (passed with the rights it is held with).
    Channel(Handle),
}

/// What to start.
#[derive(Clone, Copy, Debug)]
pub struct Spawn<'a> {
    /// Executable memory object (`READ | EXECUTE`).
    pub image: Handle,
    /// Bytes of it that form the ELF file.
    pub image_len: u64,
    /// Account to run in (`MANAGE`).
    pub account: Handle,
    /// Process name (first 16 bytes kept).
    pub name: &'a [u8],
    /// Why, in the spawner's words (first `REASON_MAX` bytes kept).
    pub reason: &'a [u8],
    /// Arguments, the program's name or path first by convention.
    pub args: &'a [&'a [u8]],
    /// Environment variables.
    pub env: &'a [(&'a [u8], &'a [u8])],
    /// stdin, stdout and stderr.
    pub stdio: [Stdio; 3],
    /// Namespace channel (`None`: no filesystem).
    pub namespace: Option<Handle>,
    /// Account the child may start programs in (needs `MANAGE`; `None`:
    /// it may not start programs).
    pub spawn_account: Option<Handle>,
    /// Channel to `net` (`None`: no network).
    pub network: Option<Handle>,
    /// Further handles to pass as they are.
    pub extra: &'a [Handle],
    /// An `Intent` proving a real input event led to this spawn (used up;
    /// `None`: the cause is `Spawned`).
    pub intent: Option<Handle>,
}

impl Spawn<'_> {
    /// The number the child will see for `extra[i]`.
    pub fn extra_number(&self, i: usize) -> u32 {
        let mut channels = self
            .stdio
            .iter()
            .filter(|s| matches!(s, Stdio::Channel(_)))
            .count();
        if let (Stdio::Channel(a), Stdio::Channel(b)) = (self.stdio[1], self.stdio[2])
            && a == b
        {
            channels -= 1;
        }
        let named = channels
            + [self.namespace, self.spawn_account, self.network]
                .iter()
                .flatten()
                .count();
        startup::FIRST_PASSED + 1 + (named + i) as u32
    }
}

/// The rights `h` is held with (to pass it on unchanged).
fn held(h: Handle) -> Result<u32, Error> {
    sys::handle_info(h).map(|(_, r)| r)
}

/// Most capabilities [`spawn_with_caps`] passes.
pub const CAPS_MAX: usize = 8;

/// Starts `s` with `caps` passed as its extra handles, each named to the
/// child by an environment variable `VROS_CAP_<name>` (as the supervisor
/// does). `s.extra` and `s.env` are replaced.
pub fn spawn_with_caps(s: &Spawn<'_>, caps: &[(&str, Handle)]) -> Result<Handle, Error> {
    if caps.len() > CAPS_MAX {
        return Err(Error::InvalidArgument);
    }
    let mut handles = [0 as Handle; CAPS_MAX];
    for (slot, (_, h)) in handles.iter_mut().zip(caps) {
        *slot = *h;
    }
    let mut s = *s;
    s.extra = &handles[..caps.len()];
    let mut keys = [[0u8; 48]; CAPS_MAX];
    let mut values = [[0u8; 10]; CAPS_MAX];
    let mut lens = [(0usize, 0usize); CAPS_MAX];
    for (i, (name, _)) in caps.iter().enumerate() {
        let key = [b"VROS_CAP_".as_slice(), name.as_bytes()];
        let len = key[0].len() + key[1].len();
        if len > keys[i].len() {
            return Err(Error::InvalidArgument);
        }
        keys[i][..9].copy_from_slice(key[0]);
        keys[i][9..len].copy_from_slice(key[1]);
        // The number, in decimal.
        let mut n = s.extra_number(i);
        let mut digits = [0u8; 10];
        let mut d = 0;
        loop {
            digits[d] = b'0' + (n % 10) as u8;
            d += 1;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        for (j, b) in digits[..d].iter().rev().enumerate() {
            values[i][j] = *b;
        }
        lens[i] = (len, d);
    }
    let mut env: [(&[u8], &[u8]); CAPS_MAX] = [(&[], &[]); CAPS_MAX];
    for i in 0..caps.len() {
        env[i] = (&keys[i][..lens[i].0], &values[i][..lens[i].1]);
    }
    s.env = &env[..caps.len()];
    spawn(&s)
}

/// Starts the program; returns a handle to the process. The caller keeps
/// its own handles.
pub fn spawn(s: &Spawn<'_>) -> Result<Handle, Error> {
    let mut passed = [(0u32, 0u32); SPAWN_HANDLES_MAX];
    let mut count = 1; // slot 0: the block
    let mut numbered = |h: Option<Handle>| -> Result<u32, Error> {
        match h {
            None => Ok(0),
            Some(_) if count >= SPAWN_HANDLES_MAX => Err(Error::InvalidArgument),
            Some(h) => {
                passed[count] = (h, held(h)?);
                count += 1;
                Ok(startup::FIRST_PASSED + count as u32 - 1)
            }
        }
    };
    let mut stdio = |s: Stdio| match s {
        Stdio::Console => Ok(0),
        Stdio::Null => Ok(block::NULL),
        Stdio::Channel(h) => numbered(Some(h)),
    };
    let stdin = stdio(s.stdio[0])?;
    let stdout = stdio(s.stdio[1])?;
    // stdout and stderr on the same channel share one passed handle.
    let stderr = match (s.stdio[1], s.stdio[2]) {
        (Stdio::Channel(a), Stdio::Channel(b)) if a == b => stdout,
        (_, e) => stdio(e)?,
    };
    let handles = Handles {
        stdin,
        stdout,
        stderr,
        namespace: numbered(s.namespace)?,
        account: numbered(s.spawn_account)?,
        network: numbered(s.network)?,
    };
    for &h in s.extra {
        numbered(Some(h))?;
    }

    let len = block::encoded_len(s.args, s.env);
    let mo = sys::mo_create(len as u64)?;
    let result = write_block(mo, len, handles, s).and_then(|()| {
        passed[0] = (mo, rights::READ | rights::MAP | rights::INSPECT);
        let mut a = SpawnArgs {
            image: s.image,
            account: s.account,
            image_len: s.image_len,
            arg: block::ARG_FLAG | u64::from(startup::FIRST_PASSED),
            name: [0; 16],
            reason_len: 0,
            handle_count: count as u32,
            reason: [0; REASON_MAX],
            handles: passed,
            intent: s.intent.unwrap_or(0),
        };
        let n = s.name.len().min(16);
        a.name[..n].copy_from_slice(&s.name[..n]);
        let r = s.reason.len().min(REASON_MAX);
        a.reason[..r].copy_from_slice(&s.reason[..r]);
        a.reason_len = r as u32;
        sys::process_spawn(&a)
    });
    let _ = sys::handle_close(mo);
    result
}

fn write_block(mo: Handle, len: usize, handles: Handles, s: &Spawn<'_>) -> Result<(), Error> {
    let mut m = sys::vm_map(mo, 0, len, perm::READ | perm::WRITE)?;
    let written = block::encode(handles, s.args, s.env, m.bytes_mut());
    let _ = m.unmap();
    written.map(|_| ()).ok_or(Error::InvalidArgument)
}

/// Waits for a process to end; returns its exit code.
pub fn wait(process: Handle) -> Result<i64, Error> {
    sys::object_wait_one(process, crate::signal::TERMINATED, 0)?;
    sys::process_record(process).map(|r| r.exit_code)
}

/// The exit code if the process has ended, without waiting.
pub fn try_wait(process: Handle) -> Result<Option<i64>, Error> {
    let r = sys::process_record(process)?;
    Ok((r.state == crate::state::EXITED).then_some(r.exit_code))
}

/// Exit code of a process ended by [`kill`].
pub const KILLED: i64 = 137;

/// Ends a process (needs `MANAGE` on it); its exit code becomes [`KILLED`].
pub fn kill(process: Handle) -> Result<(), Error> {
    sys::process_kill(process, KILLED)
}

/// A process's id.
pub fn id(process: Handle) -> Result<u64, Error> {
    sys::process_record(process).map(|r| r.pid)
}

/// The account this process may start programs in (named in its start-up
/// block); `AccessDenied` if its spawner gave none.
pub fn spawn_account() -> Result<Handle, Error> {
    match crate::env::handles().account {
        0 => Err(Error::AccessDenied),
        h => Ok(h),
    }
}

/// The instance names of the drivers of `class` (or of one driver), one
/// per line, written to `out`; the number of bytes written (cut at
/// `out.len()`).
pub fn list_devices(channel: Handle, class: &str, out: &mut [u8]) -> Result<usize, Error> {
    let mut buf = [0u8; 1024];
    let request = crate::devproto::LIST;
    let len = request.len() + class.len();
    if len > 64 {
        return Err(Error::InvalidArgument);
    }
    buf[..request.len()].copy_from_slice(request);
    buf[request.len()..len].copy_from_slice(class.as_bytes());
    let got = sys::channel_call(channel, &mut buf, len, &mut [], 0, 0)?;
    let body = crate::fsproto::reply_status(&buf[..got.bytes])?;
    let n = body.len().min(out.len());
    out[..n].copy_from_slice(&body[..n]);
    Ok(n)
}

/// Asks `devmgr` (through `channel`, a `connect:devmgr` capability) for a
/// channel on which it says when drivers come or go (`devproto::WATCH`).
pub fn watch_devices(channel: Handle) -> Result<Handle, Error> {
    let mut buf = [0u8; 64];
    let request = crate::devproto::WATCH;
    buf[..request.len()].copy_from_slice(request);
    let mut handles = [0; 1];
    let got = sys::channel_call(channel, &mut buf, request.len(), &mut handles, 0, 0)?;
    crate::fsproto::reply_status(&buf[..got.bytes])?;
    match got.handles {
        1 => Ok(handles[0]),
        _ => Err(Error::InvalidArgument),
    }
}

/// Asks `devmgr` (through `channel`, a `connect:devmgr` capability) for a
/// channel to a driver offering `class` (`vros_abi::devproto`).
pub fn open_device(channel: Handle, class: &str) -> Result<Handle, Error> {
    let mut buf = [0u8; 64];
    let request = crate::devproto::OPEN;
    let len = request.len() + class.len();
    if len > buf.len() {
        return Err(Error::InvalidArgument);
    }
    buf[..request.len()].copy_from_slice(request);
    buf[request.len()..len].copy_from_slice(class.as_bytes());
    let mut handles = [0; 1];
    let got = sys::channel_call(channel, &mut buf, len, &mut handles, 0, 0)?;
    crate::fsproto::reply_status(&buf[..got.bytes])?;
    match got.handles {
        1 => Ok(handles[0]),
        _ => Err(Error::InvalidArgument),
    }
}
