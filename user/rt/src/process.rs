//! Starting programs with a start-up block (`vros_abi::block`): the shared
//! path for `std::process::Command` and for no_std spawners such as the
//! test runner.

use crate::block::{self, Handles};
use crate::sys::{self, Handle};
use crate::{Error, REASON_MAX, SPAWN_HANDLES_MAX, SpawnArgs, perm, rights, startup};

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
    /// Channels for stdin, stdout and stderr (`None`: empty / console).
    pub stdio: [Option<Handle>; 3],
    /// Namespace channel (`None`: no filesystem).
    pub namespace: Option<Handle>,
    /// Further handles to pass as they are.
    pub extra: &'a [Handle],
}

impl Spawn<'_> {
    /// The number the child will see for `extra[i]`.
    pub fn extra_number(&self, i: usize) -> u32 {
        let named = self.stdio.iter().chain([&self.namespace]).flatten().count();
        startup::FIRST_PASSED + 1 + (named + i) as u32
    }
}

/// The rights `h` is held with (to pass it on unchanged).
fn held(h: Handle) -> Result<u32, Error> {
    sys::handle_info(h).map(|(_, r)| r)
}

/// Starts the program; returns a handle to the process. The caller keeps
/// its own handles.
pub fn spawn(s: &Spawn<'_>) -> Result<Handle, Error> {
    if 1 + 4 + s.extra.len() > SPAWN_HANDLES_MAX {
        return Err(Error::InvalidArgument);
    }
    let mut passed = [(0u32, 0u32); SPAWN_HANDLES_MAX];
    let mut count = 1; // slot 0: the block
    let mut numbered = |h: Option<Handle>| -> Result<u32, Error> {
        match h {
            None => Ok(0),
            Some(h) => {
                passed[count] = (h, held(h)?);
                count += 1;
                Ok(startup::FIRST_PASSED + count as u32 - 1)
            }
        }
    };
    let handles = Handles {
        stdin: numbered(s.stdio[0])?,
        stdout: numbered(s.stdio[1])?,
        stderr: numbered(s.stdio[2])?,
        namespace: numbered(s.namespace)?,
        account: 0,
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
