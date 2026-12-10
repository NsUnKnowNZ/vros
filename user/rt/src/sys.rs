//! Wrappers for the Milestone 2 system calls (ARCHITECTURE.md §6.2). Handles
//! are plain `u32` values; deadlines are `clock_ns` values, 0 for none.

use super::{
    AccountLimits, AccountStats, Denial, Error, MessageArgs, ProcessRecord, ProvenanceRecord,
    Refusal, SpawnArgs, SystemStats, WaitResult, call, nr, topic,
};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

/// A handle value.
pub type Handle = u32;

fn h(value: usize) -> Handle {
    value as Handle
}

/// Closes a handle.
pub fn handle_close(handle: Handle) -> Result<(), Error> {
    call(nr::HANDLE_CLOSE, [handle as usize, 0, 0, 0, 0]).map(|_| ())
}

/// A new handle to the same object with `rights` (a subset of the original's).
pub fn handle_duplicate(handle: Handle, rights: u32) -> Result<Handle, Error> {
    call(
        nr::HANDLE_DUPLICATE,
        [handle as usize, rights as usize, 0, 0, 0],
    )
    .map(h)
}

/// `(object type, rights)` of a handle.
pub fn handle_info(handle: Handle) -> Result<(u32, u32), Error> {
    call(nr::HANDLE_INFO, [handle as usize, 0, 0, 0, 0]).map(|v| ((v >> 32) as u32, v as u32))
}

/// Waits until any signal in `mask` is set; returns the object's signals.
pub fn object_wait_one(handle: Handle, mask: u32, deadline: u64) -> Result<u32, Error> {
    call(
        nr::OBJECT_WAIT_ONE,
        [handle as usize, mask as usize, deadline as usize, 0, 0],
    )
    .map(|v| v as u32)
}

/// Clears then sets user signal bits on an event.
pub fn object_signal(handle: Handle, clear: u32, set: u32) -> Result<(), Error> {
    call(
        nr::OBJECT_SIGNAL,
        [handle as usize, clear as usize, set as usize, 0, 0],
    )
    .map(|_| ())
}

/// Creates an event.
pub fn event_create() -> Result<Handle, Error> {
    call(nr::EVENT_CREATE, [0; 5]).map(h)
}

/// Creates a wait set.
pub fn waitset_create() -> Result<Handle, Error> {
    call(nr::WAITSET_CREATE, [0; 5]).map(h)
}

/// Adds `member` to a wait set under `key`, watching `mask`.
pub fn waitset_add(set: Handle, member: Handle, mask: u32, key: u64) -> Result<(), Error> {
    call(
        nr::WAITSET_ADD,
        [
            set as usize,
            member as usize,
            mask as usize,
            key as usize,
            0,
        ],
    )
    .map(|_| ())
}

/// Removes the member with `key`.
pub fn waitset_remove(set: Handle, key: u64) -> Result<(), Error> {
    call(nr::WAITSET_REMOVE, [set as usize, key as usize, 0, 0, 0]).map(|_| ())
}

/// Waits for members to be ready; fills `out` and returns how many.
pub fn waitset_wait(set: Handle, out: &mut [WaitResult], deadline: u64) -> Result<usize, Error> {
    let mut buf = [0u8; 64 * WaitResult::SIZE];
    let cap = out.len().min(64);
    let n = call(
        nr::WAITSET_WAIT,
        [
            set as usize,
            buf.as_mut_ptr() as usize,
            cap,
            deadline as usize,
            0,
        ],
    )?;
    for (r, bytes) in out
        .iter_mut()
        .zip(buf.as_chunks::<{ WaitResult::SIZE }>().0)
        .take(n)
    {
        *r = WaitResult::decode(bytes);
    }
    Ok(n)
}

/// Memory for one thread's stack, handed out once.
#[repr(C, align(16))]
pub struct ThreadStack<const N: usize> {
    memory: UnsafeCell<[u8; N]>,
    taken: AtomicBool,
}

// SAFETY: the memory is only ever reached through the raw stack pointer
// `take` hands out at most once, so no two threads share it, and Rust code
// never forms a reference to it.
unsafe impl<const N: usize> Sync for ThreadStack<N> {}

impl<const N: usize> ThreadStack<N> {
    /// An unused stack.
    pub const fn new() -> Self {
        Self {
            memory: UnsafeCell::new([0; N]),
            taken: AtomicBool::new(false),
        }
    }

    /// The initial stack pointer for a new thread (`rsp ≡ 8 mod 16`, as if
    /// its entry had been called), the first time only.
    pub fn take(&'static self) -> Option<usize> {
        let first = !self.taken.swap(true, Ordering::AcqRel);
        first.then(|| self.memory.get() as usize + N - 8)
    }
}

impl<const N: usize> Default for ThreadStack<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Entry point of a new thread: runs with `arg` and must end with
/// [`thread_exit`].
pub type ThreadEntry = extern "C" fn(usize) -> !;

/// Creates a thread in this process (not started).
pub fn thread_create(entry: ThreadEntry, stack_top: usize, arg: usize) -> Result<Handle, Error> {
    call(nr::THREAD_CREATE, [entry as usize, stack_top, arg, 0, 0]).map(h)
}

/// Starts a created thread.
pub fn thread_start(thread: Handle) -> Result<(), Error> {
    call(nr::THREAD_START, [thread as usize, 0, 0, 0, 0]).map(|_| ())
}

/// Sets the calling thread's thread pointer (FS base); see [`crate::tls`].
pub fn thread_set_pointer(addr: usize) -> Result<(), Error> {
    call(nr::THREAD_SET_POINTER, [addr, 0, 0, 0, 0]).map(|_| ())
}

/// Ends the calling thread.
pub fn thread_exit(code: i32) -> ! {
    let _ = call(nr::THREAD_EXIT, [code as usize, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

/// Restricts a thread to the CPUs in `mask`.
pub fn thread_set_affinity(thread: Handle, mask: u64) -> Result<(), Error> {
    call(
        nr::THREAD_SET_AFFINITY,
        [thread as usize, mask as usize, 0, 0, 0],
    )
    .map(|_| ())
}

/// Lets other threads run.
pub fn thread_yield() {
    let _ = call(nr::THREAD_YIELD, [0; 5]);
}

/// Creates a timer.
pub fn timer_create() -> Result<Handle, Error> {
    call(nr::TIMER_CREATE, [0; 5]).map(h)
}

/// Arms a timer for `deadline` with `slack_ns` of allowed lateness (0
/// deadline disarms).
pub fn timer_set(timer: Handle, deadline: u64, slack_ns: u64) -> Result<(), Error> {
    call(
        nr::TIMER_SET,
        [timer as usize, deadline as usize, slack_ns as usize, 0, 0],
    )
    .map(|_| ())
}

/// Reads `topic` of an object into `buf`; returns the full size.
pub fn object_inspect(handle: Handle, which: u32, buf: &mut [u8]) -> Result<usize, Error> {
    call(
        nr::OBJECT_INSPECT,
        [
            handle as usize,
            which as usize,
            buf.as_mut_ptr() as usize,
            buf.len(),
            0,
        ],
    )
}

/// A thread's CPU time in nanoseconds.
pub fn thread_cpu_ns(thread: Handle) -> Result<u64, Error> {
    let mut b = [0u8; 8];
    object_inspect(thread, topic::THREAD_CPU, &mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// Creates a demand-zero memory object of `size` bytes.
pub fn mo_create(size: u64) -> Result<Handle, Error> {
    call(nr::MO_CREATE, [size as usize, 0, 0, 0, 0]).map(h)
}

/// Resizes a memory object.
pub fn mo_resize(mo: Handle, size: u64) -> Result<(), Error> {
    call(nr::MO_RESIZE, [mo as usize, size as usize, 0, 0, 0]).map(|_| ())
}

/// Copies bytes out of a memory object.
pub fn mo_read(mo: Handle, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
    call(
        nr::MO_READ,
        [
            mo as usize,
            offset as usize,
            buf.as_mut_ptr() as usize,
            buf.len(),
            0,
        ],
    )
    .map(|_| ())
}

/// Copies bytes into a memory object.
pub fn mo_write(mo: Handle, offset: u64, data: &[u8]) -> Result<(), Error> {
    call(
        nr::MO_WRITE,
        [
            mo as usize,
            offset as usize,
            data.as_ptr() as usize,
            data.len(),
            0,
        ],
    )
    .map(|_| ())
}

/// A new memory object holding `len` bytes of `mo` from `offset`;
/// executable (and read-only) if `mo` is executable.
pub fn mo_copy(mo: Handle, offset: u64, len: u64) -> Result<Handle, Error> {
    call(
        nr::MO_COPY,
        [mo as usize, offset as usize, len as usize, 0, 0],
    )
    .map(h)
}

/// A mapping of (part of) a memory object; unmapped by [`Mapping::unmap`].
#[derive(Debug)]
pub struct Mapping {
    addr: usize,
    len: usize,
}

/// Maps `len` bytes of `mo` from `offset` with `perms` (`vros_abi::perm`).
pub fn vm_map(mo: Handle, offset: u64, len: usize, perms: u64) -> Result<Mapping, Error> {
    let addr = call(
        nr::VM_MAP,
        [mo as usize, offset as usize, len, perms as usize, 0],
    )?;
    Ok(Mapping { addr, len })
}

impl Mapping {
    /// Start address.
    pub fn addr(&self) -> usize {
        self.addr
    }

    /// The mapped bytes. Reading a page the mapping does not allow ends the
    /// thread (a page fault), which is not undefined behaviour.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the kernel mapped `len` bytes at `addr` for this process,
        // and they stay mapped until `unmap` consumes `self`, which cannot
        // happen while this borrow lives. Memory objects are plain bytes.
        unsafe { core::slice::from_raw_parts(self.addr as *const u8, self.len) }
    }

    /// The mapped bytes, for writing (the mapping must be writable, or the
    /// first write ends the thread).
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `bytes`; `&mut self` makes this the only borrow.
        unsafe { core::slice::from_raw_parts_mut(self.addr as *mut u8, self.len) }
    }

    /// The mapping as 32-bit words (pixels), read-only. Another process may
    /// write a shared object at the same time; a read then sees some value
    /// it wrote (every bit pattern is a valid `u32`), possibly a mix of old
    /// and new words, which for pixels is a torn frame, never unsafety.
    pub fn words(&self) -> &[u32] {
        // SAFETY: as in `bytes`: `len / 4` words lie in the mapping, whose
        // address is page-aligned, so suitably aligned for `u32`; any bit
        // pattern is a valid `u32`.
        unsafe { core::slice::from_raw_parts(self.addr as *const u32, self.len / 4) }
    }

    /// The mapping as 32-bit words, for writing (pixels to draw into).
    pub fn words_mut(&mut self) -> &mut [u32] {
        // SAFETY: as in `words`; `&mut self` makes this the only borrow in
        // this process.
        unsafe { core::slice::from_raw_parts_mut(self.addr as *mut u32, self.len / 4) }
    }

    /// Changes the mapping's permissions.
    pub fn protect(&mut self, perms: u64) -> Result<(), Error> {
        call(nr::VM_PROTECT, [self.addr, self.len, perms as usize, 0, 0]).map(|_| ())
    }

    /// Removes the mapping.
    pub fn unmap(self) -> Result<(), Error> {
        call(nr::VM_UNMAP, [self.addr, self.len, 0, 0, 0]).map(|_| ())
    }

    /// Forgets the mapping without removing it, returning its address (for
    /// tests that touch it after unmapping through another route).
    pub fn into_raw(self) -> (usize, usize) {
        (self.addr, self.len)
    }

    /// Keeps the mapping for the rest of the process and returns its bytes.
    /// (If some code unmaps the range anyway with [`vm_unmap`], reading it
    /// ends the thread, as in [`Mapping::bytes`].)
    pub fn leak(self) -> &'static [u8] {
        // SAFETY: as in `bytes`; `self` is consumed, so `unmap` can no longer
        // be called on this mapping and the range stays mapped.
        unsafe { core::slice::from_raw_parts(self.addr as *const u8, self.len) }
    }
}

impl AsRef<[u8]> for Mapping {
    fn as_ref(&self) -> &[u8] {
        self.bytes()
    }
}

/// Changes the permissions of part of a mapping (page-aligned).
pub fn vm_protect(addr: usize, len: usize, perms: u64) -> Result<(), Error> {
    call(nr::VM_PROTECT, [addr, len, perms as usize, 0, 0]).map(|_| ())
}

/// Removes a mapping by address (see [`Mapping::into_raw`]).
pub fn vm_unmap(addr: usize, len: usize) -> Result<(), Error> {
    call(nr::VM_UNMAP, [addr, len, 0, 0, 0]).map(|_| ())
}

/// Reads one fixed-size record of `topic`.
fn inspect_one<const N: usize>(handle: Handle, which: u32) -> Result<[u8; N], Error> {
    let mut b = [0u8; N];
    let len = object_inspect(handle, which, &mut b)?;
    if len != N {
        return Err(Error::InvalidArgument);
    }
    Ok(b)
}

/// An account's statistics and limits.
pub fn account_stats(account: Handle) -> Result<AccountStats, Error> {
    inspect_one(account, topic::ACCOUNT_STATS).map(|b| AccountStats::decode(&b))
}

/// Whole-system counters (needs `INSPECT` on the root account).
pub fn system_stats(root: Handle) -> Result<SystemStats, Error> {
    inspect_one(root, topic::SYSTEM).map(|b| SystemStats::decode(&b))
}

/// A process's provenance record.
pub fn provenance(process: Handle) -> Result<ProvenanceRecord, Error> {
    inspect_one(process, topic::PROVENANCE).map(|b| ProvenanceRecord::decode(&b))
}

/// A process's row of the process table (state, exit code, account).
pub fn process_record(process: Handle) -> Result<ProcessRecord, Error> {
    inspect_one(process, topic::PROCESS).map(|b| ProcessRecord::decode(&b))
}

/// The provenance of each process in an account's subtree, as many as
/// fit in `buf` (`ProvenanceRecord::SIZE` bytes each).
pub fn account_provenances(
    account: Handle,
    buf: &mut [u8],
) -> Result<impl Iterator<Item = ProvenanceRecord> + '_, Error> {
    let len = object_inspect(account, topic::PROVENANCES, buf)?;
    Ok(buf[..len.min(buf.len())]
        .as_chunks::<{ ProvenanceRecord::SIZE }>()
        .0
        .iter()
        .map(ProvenanceRecord::decode))
}

/// Fills `out` with the processes in an account's subtree; returns how many
/// there are (which may be more than fit).
pub fn account_processes(account: Handle, out: &mut [ProcessRecord]) -> Result<usize, Error> {
    const MAX: usize = 48;
    let mut buf = [0u8; MAX * ProcessRecord::SIZE];
    let len = object_inspect(account, topic::PROCESSES, &mut buf)?;
    let total = len / ProcessRecord::SIZE;
    for (record, bytes) in out
        .iter_mut()
        .zip(buf.as_chunks::<{ ProcessRecord::SIZE }>().0)
        .take(total.min(MAX))
    {
        *record = ProcessRecord::decode(bytes);
    }
    Ok(total)
}

/// The last things a limit of `account` or of an account below it
/// refused, oldest first (the system keeps 16 in all).
pub fn account_refusals(account: Handle, out: &mut [Refusal]) -> Result<usize, Error> {
    const MAX: usize = 16;
    let mut buf = [0u8; MAX * Refusal::SIZE];
    let len = object_inspect(account, topic::REFUSALS, &mut buf)?;
    let total = (len / Refusal::SIZE).min(MAX);
    for (record, bytes) in out
        .iter_mut()
        .zip(buf.as_chunks::<{ Refusal::SIZE }>().0)
        .take(total)
    {
        *record = Refusal::decode(bytes);
    }
    Ok(total.min(out.len()))
}

/// Fills `out` with the accounts between an account and its live
/// processes (parents first); returns how many there are (which may be
/// more than fit).
pub fn account_list(account: Handle, out: &mut [AccountStats]) -> Result<usize, Error> {
    const MAX: usize = 64;
    let mut buf = [0u8; MAX * AccountStats::SIZE];
    let len = object_inspect(account, topic::ACCOUNTS, &mut buf)?;
    let total = len / AccountStats::SIZE;
    for (record, bytes) in out
        .iter_mut()
        .zip(buf.as_chunks::<{ AccountStats::SIZE }>().0)
        .take(total.min(MAX))
    {
        *record = AccountStats::decode(bytes);
    }
    Ok(total)
}

/// Starts a process; returns a handle to it with every right.
pub fn process_spawn(args: &SpawnArgs) -> Result<Handle, Error> {
    let mut b = [0u8; SpawnArgs::SIZE];
    args.encode(&mut b);
    call(nr::PROCESS_SPAWN, [b.as_ptr() as usize, b.len(), 0, 0, 0]).map(h)
}

/// Ends every thread of a process (needs `MANAGE`).
pub fn process_kill(process: Handle, code: i64) -> Result<(), Error> {
    call(nr::PROCESS_KILL, [process as usize, code as usize, 0, 0, 0]).map(|_| ())
}

/// Creates an account below `parent` (needs `MANAGE` on it).
pub fn account_create(parent: Handle, name: &str) -> Result<Handle, Error> {
    call(
        nr::ACCOUNT_CREATE,
        [parent as usize, name.as_ptr() as usize, name.len(), 0, 0],
    )
    .map(h)
}

/// Replaces an account's limits (needs `MANAGE`).
pub fn account_set_limits(account: Handle, limits: &AccountLimits) -> Result<(), Error> {
    let mut b = [0u8; AccountLimits::SIZE];
    limits.encode(&mut b);
    call(
        nr::ACCOUNT_SET_LIMITS,
        [account as usize, b.as_ptr() as usize, b.len(), 0, 0],
    )
    .map(|_| ())
}

/// Pauses (`on`) or resumes every thread below an account (needs
/// `MANAGE`).
pub fn account_suspend(account: Handle, on: bool) -> Result<(), Error> {
    call(
        nr::ACCOUNT_SUSPEND,
        [account as usize, usize::from(on), 0, 0, 0],
    )
    .map(|_| ())
}

/// Ends every process below an account with exit `code` (needs `MANAGE`;
/// the caller is spared); how many it ended.
pub fn account_kill(account: Handle, code: i64) -> Result<usize, Error> {
    call(nr::ACCOUNT_KILL, [account as usize, code as usize, 0, 0, 0])
}

/// A charge for `account` (needs `READ` on it): pass it to a service so
/// it can bill the work it does for you (`thread_bill_to`).
pub fn charge_create(account: Handle) -> Result<Handle, Error> {
    call(nr::CHARGE_CREATE, [account as usize, 0, 0, 0, 0]).map(h)
}

/// Reports network bytes received (`rx`) and sent (`tx`) for `charge`'s
/// account (a service that moves them, such as `net`).
pub fn charge_report(charge: Handle, rx: u64, tx: u64) -> Result<(), Error> {
    call(
        nr::CHARGE_REPORT,
        [charge as usize, rx as usize, tx as usize, 0, 0],
    )
    .map(|_| ())
}

/// Bills the calling thread's CPU time to `charge`'s account from now on
/// (0: back to its own).
pub fn thread_bill_to(charge: Handle) -> Result<(), Error> {
    call(nr::THREAD_BILL_TO, [charge as usize, 0, 0, 0, 0]).map(|_| ())
}

/// Moves a process into an account (needs `MANAGE` on both).
pub fn account_move(account: Handle, process: Handle) -> Result<(), Error> {
    call(
        nr::ACCOUNT_MOVE,
        [account as usize, process as usize, 0, 0, 0],
    )
    .map(|_| ())
}

/// A process's recent denials (the kernel keeps the last 64).
#[derive(Clone, Copy, Debug)]
pub struct Denials {
    items: [Denial; 64],
    len: usize,
}

impl Denials {
    /// The denials, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Denial> {
        self.items[..self.len].iter()
    }
}

/// Reads a process's recent-denials ring (needs `INSPECT`).
pub fn denials(process: Handle) -> Result<Denials, Error> {
    let mut buf = [0u8; 64 * Denial::SIZE];
    let len = object_inspect(process, topic::DENIALS, &mut buf)?;
    let mut d = Denials {
        items: [Denial::default(); 64],
        len: (len / Denial::SIZE).min(64),
    };
    for (slot, bytes) in d
        .items
        .iter_mut()
        .zip(buf.as_chunks::<{ Denial::SIZE }>().0)
    {
        *slot = Denial::decode(bytes);
    }
    Ok(d)
}

/// Creates a channel; returns its two endpoints.
pub fn channel_create() -> Result<(Handle, Handle), Error> {
    let mut out = [0u8; 8];
    call(nr::CHANNEL_CREATE, [out.as_mut_ptr() as usize, 0, 0, 0, 0])?;
    Ok((
        u32::from_le_bytes([out[0], out[1], out[2], out[3]]),
        u32::from_le_bytes([out[4], out[5], out[6], out[7]]),
    ))
}

/// What arrived with a received message.
#[derive(Clone, Copy, Debug, Default)]
pub struct Received {
    /// Bytes written to the buffer.
    pub bytes: usize,
    /// Handles written to the handle buffer.
    pub handles: usize,
    /// Non-zero for a call: answer with [`channel_reply`].
    pub call_id: u64,
    /// Sender's process id (stamped by the kernel).
    pub sender_pid: u64,
    /// Sender's account id (stamped by the kernel).
    pub sender_account: u64,
}

fn message_call(
    number: usize,
    channel: Handle,
    args: &mut MessageArgs,
    deadline: u64,
) -> Result<Received, Error> {
    let mut b = [0u8; MessageArgs::SIZE];
    args.encode(&mut b);
    let r = call(
        number,
        [
            channel as usize,
            b.as_mut_ptr() as usize,
            b.len(),
            deadline as usize,
            0,
        ],
    );
    *args = MessageArgs::decode(&b);
    r?;
    Ok(Received {
        bytes: args.actual_bytes as usize,
        handles: args.actual_handles as usize,
        call_id: args.call_id,
        sender_pid: args.sender_pid,
        sender_account: args.sender_account,
    })
}

fn send_args(data: &[u8], handles: &[Handle], reply_to: u64) -> MessageArgs {
    MessageArgs {
        bytes: data.as_ptr() as u64,
        bytes_len: data.len() as u32,
        handles: handles.as_ptr() as u64,
        handles_len: handles.len() as u32,
        reply_to,
        ..MessageArgs::default()
    }
}

/// Sends `data` and moves `handles` (each needs `TRANSFER`) to the peer.
pub fn channel_send(channel: Handle, data: &[u8], handles: &[Handle]) -> Result<(), Error> {
    message_call(
        nr::CHANNEL_SEND,
        channel,
        &mut send_args(data, handles, 0),
        0,
    )
    .map(|_| ())
}

/// Answers call `call_id` received on `channel`.
pub fn channel_reply(
    channel: Handle,
    call_id: u64,
    data: &[u8],
    handles: &[Handle],
) -> Result<(), Error> {
    message_call(
        nr::CHANNEL_SEND,
        channel,
        &mut send_args(data, handles, call_id),
        0,
    )
    .map(|_| ())
}

/// Waits for a message (deadline 0 = none; a past deadline polls).
pub fn channel_recv(
    channel: Handle,
    buf: &mut [u8],
    handles: &mut [Handle],
    deadline: u64,
) -> Result<Received, Error> {
    let mut args = MessageArgs {
        bytes: buf.as_mut_ptr() as u64,
        bytes_cap: buf.len() as u32,
        handles: handles.as_mut_ptr() as u64,
        handles_cap: handles.len() as u32,
        ..MessageArgs::default()
    };
    message_call(nr::CHANNEL_RECV, channel, &mut args, deadline)
}

/// Answers call `call_id` with `buf[..len]` and `handles[..count]`, then
/// waits for the next message like [`channel_recv`], into the same buffers
/// (a server's loop in one system call per request). If the reply fails,
/// its error is returned and nothing is received.
pub fn channel_reply_recv(
    channel: Handle,
    call_id: u64,
    buf: &mut [u8],
    len: usize,
    handles: &mut [Handle],
    count: usize,
    deadline: u64,
) -> Result<Received, Error> {
    if len > buf.len() || count > handles.len() {
        return Err(Error::InvalidArgument);
    }
    let mut args = MessageArgs {
        bytes: buf.as_mut_ptr() as u64,
        bytes_len: len as u32,
        bytes_cap: buf.len() as u32,
        handles: handles.as_mut_ptr() as u64,
        handles_len: count as u32,
        handles_cap: handles.len() as u32,
        reply_to: call_id,
        ..MessageArgs::default()
    };
    message_call(nr::CHANNEL_RECV, channel, &mut args, deadline)
}

/// Sends `buf[..len]` and `handles[..count]` as a call and waits for the
/// reply, which the kernel writes back into `buf` and `handles` (the
/// request is copied out first, so one buffer serves both).
pub fn channel_call(
    channel: Handle,
    buf: &mut [u8],
    len: usize,
    handles: &mut [Handle],
    count: usize,
    deadline: u64,
) -> Result<Received, Error> {
    if len > buf.len() || count > handles.len() {
        return Err(Error::InvalidArgument);
    }
    let mut args = MessageArgs {
        bytes: buf.as_mut_ptr() as u64,
        bytes_len: len as u32,
        bytes_cap: buf.len() as u32,
        handles: handles.as_mut_ptr() as u64,
        handles_len: count as u32,
        handles_cap: handles.len() as u32,
        ..MessageArgs::default()
    };
    message_call(nr::CHANNEL_CALL, channel, &mut args, deadline)
}

/// The calls made from the peer of `channel` that wait for a reply
/// although their request was taken: whoever received them ended before
/// answering. Fills `out` with their ids and returns how many there are
/// (which may be more than fit). A restarted server answers each with
/// [`channel_reply`] (M19, docs/plans/M19.md §4).
pub fn channel_orphans(channel: Handle, out: &mut [u64]) -> Result<usize, Error> {
    const MAX: usize = 256;
    let mut buf = [0u8; 8 * MAX];
    let cap = out.len().min(MAX);
    let total = call(
        nr::CHANNEL_ORPHANS,
        [channel as usize, buf.as_mut_ptr() as usize, cap, 0, 0],
    )?;
    for (id, bytes) in out.iter_mut().zip(buf.as_chunks::<8>().0).take(total) {
        *id = u64::from_le_bytes(*bytes);
    }
    Ok(total)
}

/// Fills `buf` with cryptographically secure random bytes from the kernel.
pub fn random_get(buf: &mut [u8]) -> Result<(), Error> {
    for chunk in buf.chunks_mut(vros_abi::RANDOM_MAX) {
        call(
            nr::RANDOM_GET,
            [chunk.as_mut_ptr() as usize, chunk.len(), 0, 0, 0],
        )?;
    }
    Ok(())
}

/// Sleeps while the `u32` at `word` equals `expected` (deadline 0 = none).
pub fn futex_wait(
    word: &core::sync::atomic::AtomicU32,
    expected: u32,
    deadline: u64,
) -> Result<(), Error> {
    call(
        nr::FUTEX_WAIT,
        [
            word.as_ptr() as usize,
            expected as usize,
            deadline as usize,
            0,
            0,
        ],
    )
    .map(|_| ())
}

/// Wakes up to `count` threads sleeping on `word`; returns how many woke.
pub fn futex_wake(word: &core::sync::atomic::AtomicU32, count: usize) -> Result<usize, Error> {
    call(nr::FUTEX_WAKE, [word.as_ptr() as usize, count, 0, 0, 0])
}

/// The PCI function at `address` (`vros_abi::pci::address`); needs
/// `MANAGE` on the `PciRoot`.
pub fn pci_device_get(root: Handle, address: u32) -> Result<Handle, Error> {
    call(
        nr::PCI_DEVICE_GET,
        [root as usize, address as usize, 0, 0, 0],
    )
    .map(h)
}

/// Reads `width` (1, 2 or 4) bytes of a function's configuration space.
pub fn pci_config_read(device: Handle, offset: u32, width: u32) -> Result<u32, Error> {
    call(
        nr::PCI_CONFIG_READ,
        [device as usize, offset as usize, width as usize, 0, 0],
    )
    .map(|v| v as u32)
}

/// Writes `width` (1, 2 or 4) bytes of a function's configuration space.
pub fn pci_config_write(device: Handle, offset: u32, width: u32, value: u32) -> Result<(), Error> {
    call(
        nr::PCI_CONFIG_WRITE,
        [
            device as usize,
            offset as usize,
            width as usize,
            value as usize,
            0,
        ],
    )
    .map(|_| ())
}

/// Base address register `bar` (0-5) of a PCI function, as an
/// `MmioRegion` or `IoPortRange` handle.
pub fn pci_bar_get(device: Handle, bar: u32) -> Result<Handle, Error> {
    call(nr::PCI_BAR_GET, [device as usize, bar as usize, 0, 0, 0]).map(h)
}

/// What an `MmioRegion` or `IoPortRange` covers.
pub fn region_info(region: Handle) -> Result<vros_abi::RegionInfo, Error> {
    let mut buf = [0u8; vros_abi::RegionInfo::SIZE];
    object_inspect(region, vros_abi::topic::REGION, &mut buf)?;
    Ok(vros_abi::RegionInfo::decode(&buf))
}

/// Integer types a register access may use.
pub trait Register: Copy + register::Sealed {}
impl Register for u8 {}
impl Register for u16 {}
impl Register for u32 {}
impl Register for u64 {}

mod register {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
}

/// A mapped `MmioRegion`: device registers, accessed only with volatile
/// loads and stores of naturally aligned integers.
#[derive(Debug)]
pub struct Registers {
    addr: usize,
    len: usize,
}

/// Maps a whole `MmioRegion` (`perms`: `perm::READ`, optionally
/// `perm::WRITE`).
pub fn mmio_map(region: Handle, perms: u64) -> Result<Registers, Error> {
    let len = region_info(region)?.len as usize;
    let addr = call(nr::MMIO_MAP, [region as usize, perms as usize, 0, 0, 0])?;
    Ok(Registers { addr, len })
}

impl Registers {
    /// Start address.
    pub fn addr(&self) -> usize {
        self.addr
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Always false: regions are never empty.
    pub fn is_empty(&self) -> bool {
        false
    }

    fn ptr<T>(&self, offset: usize) -> Option<*mut T> {
        let size = core::mem::size_of::<T>();
        (offset.is_multiple_of(size) && offset.checked_add(size)? <= self.len)
            .then_some((self.addr + offset) as *mut T)
    }

    /// Reads the register at `offset`; `None` if out of range or unaligned.
    pub fn read<T: Register>(&self, offset: usize) -> Option<T> {
        let p = self.ptr::<T>(offset)?;
        // SAFETY: `p` is aligned and inside the mapping, which stays until
        // `unmap` consumes `self`. It is device memory, never a Rust value;
        // `T` is a plain integer, valid for any bits.
        Some(unsafe { p.read_volatile() })
    }

    /// Writes the register at `offset`; false if out of range or unaligned.
    /// (On a read-only mapping the write ends the thread: a page fault, not
    /// undefined behaviour.)
    pub fn write<T: Register>(&self, offset: usize, value: T) -> bool {
        let Some(p) = self.ptr::<T>(offset) else {
            return false;
        };
        // SAFETY: as in `read`; the store reaches only the device.
        unsafe { p.write_volatile(value) };
        true
    }

    /// Removes the mapping.
    pub fn unmap(self) -> Result<(), Error> {
        call(nr::VM_UNMAP, [self.addr, self.len, 0, 0, 0]).map(|_| ())
    }
}

/// A legacy port range (the i8042's 0x60 or 0x64); needs `MANAGE` on the
/// `PciRoot`.
pub fn ioport_range_create(root: Handle, base: u16, len: u16) -> Result<Handle, Error> {
    call(
        nr::IOPORT_RANGE_CREATE,
        [root as usize, base as usize, len as usize, 0, 0],
    )
    .map(h)
}

/// Reads `width` (1, 2 or 4) bytes at `offset` in a port range.
pub fn ioport_read(range: Handle, offset: u16, width: u16) -> Result<u32, Error> {
    call(
        nr::IOPORT_READ,
        [range as usize, offset as usize, width as usize, 0, 0],
    )
    .map(|v| v as u32)
}

/// Writes `width` (1, 2 or 4) bytes at `offset` in a port range.
pub fn ioport_write(range: Handle, offset: u16, width: u16, value: u32) -> Result<(), Error> {
    call(
        nr::IOPORT_WRITE,
        [
            range as usize,
            offset as usize,
            width as usize,
            value as usize,
            0,
        ],
    )
    .map(|_| ())
}

/// Binds an interrupt: MSI-X entry `index` of a `PciDevice`, or ISA IRQ
/// `index` through the `PciRoot` (only the i8042's 1 and 12).
pub fn interrupt_bind(source: Handle, index: u32) -> Result<Handle, Error> {
    call(
        nr::INTERRUPT_BIND,
        [source as usize, index as usize, 0, 0, 0],
    )
    .map(h)
}

/// Acknowledges an interrupt: clears `SIGNALED` and unmasks its source.
pub fn interrupt_ack(interrupt: Handle) -> Result<(), Error> {
    call(nr::INTERRUPT_ACK, [interrupt as usize, 0, 0, 0, 0]).map(|_| ())
}

/// An empty DMA address space (needs `MANAGE` on the `PciRoot`).
pub fn iommu_domain_create(root: Handle) -> Result<Handle, Error> {
    call(nr::IOMMU_DOMAIN_CREATE, [root as usize, 0, 0, 0, 0]).map(h)
}

/// Sends a PCI function's DMA through `domain` (and lets it master the bus).
pub fn iommu_attach(domain: Handle, device: Handle) -> Result<(), Error> {
    call(
        nr::IOMMU_ATTACH,
        [domain as usize, device as usize, 0, 0, 0],
    )
    .map(|_| ())
}

/// A DMA buffer of `size` bytes in `domain`: its memory object and its
/// device address.
pub fn dma_buffer_create(domain: Handle, size: usize) -> Result<(Handle, u64), Error> {
    let mut addr = [0u8; 8];
    let mo = call(
        nr::DMA_BUFFER_CREATE,
        [domain as usize, size, addr.as_mut_ptr() as usize, 0, 0],
    )?;
    Ok((h(mo), u64::from_le_bytes(addr)))
}

impl Registers {
    /// Volatile access to an ordinary mapping, such as a DMA buffer that a
    /// device reads and writes while this process does.
    pub fn from_mapping(mapping: Mapping) -> Self {
        let (addr, len) = mapping.into_raw();
        Self { addr, len }
    }

    /// Copies bytes out with volatile loads (8 at a time where aligned).
    /// False if the range is outside the mapping.
    pub fn copy_out(&self, offset: usize, buf: &mut [u8]) -> bool {
        if offset
            .checked_add(buf.len())
            .is_none_or(|end| end > self.len)
        {
            return false;
        }
        let mut i = 0;
        while i < buf.len() {
            let at = offset + i;
            if at.is_multiple_of(8) && buf.len() - i >= 8 {
                let v = self.read::<u64>(at).unwrap_or(0);
                buf[i..i + 8].copy_from_slice(&v.to_le_bytes());
                i += 8;
            } else {
                buf[i] = self.read::<u8>(at).unwrap_or(0);
                i += 1;
            }
        }
        true
    }

    /// Copies bytes in with volatile stores. False if outside the mapping.
    pub fn copy_in(&self, offset: usize, data: &[u8]) -> bool {
        if offset
            .checked_add(data.len())
            .is_none_or(|end| end > self.len)
        {
            return false;
        }
        let mut i = 0;
        while i < data.len() {
            let at = offset + i;
            if at.is_multiple_of(8) && data.len() - i >= 8 {
                let mut word = [0u8; 8];
                word.copy_from_slice(&data[i..i + 8]);
                self.write::<u64>(at, u64::from_le_bytes(word));
                i += 8;
            } else {
                self.write::<u8>(at, data[i]);
                i += 1;
            }
        }
        true
    }
}

/// Function level reset of a PCI function (its BARs are restored);
/// `NotFound` if it has none.
pub fn pci_reset(device: Handle) -> Result<(), Error> {
    call(nr::PCI_RESET, [device as usize, 0, 0, 0, 0]).map(|_| ())
}

/// A CPU reservation of `budget_ns` every `period_ns` on CPU `cpu`
/// (Reserved class; needs `MANAGE` on the `SchedControl`). `LimitReached`
/// if that CPU's reservations would pass 70%.
pub fn reservation_create(
    control: Handle,
    cpu: u32,
    budget_ns: u64,
    period_ns: u64,
) -> Result<Handle, Error> {
    call(
        nr::RESERVATION_CREATE,
        [
            control as usize,
            cpu as usize,
            budget_ns as usize,
            period_ns as usize,
            0,
        ],
    )
    .map(|h| h as Handle)
}

/// A one-shot `Intent`, usable for [`INTENT_LIFETIME_NS`] (needs `MANAGE`
/// on the `IntentMint`).
///
/// [`INTENT_LIFETIME_NS`]: vros_abi::INTENT_LIFETIME_NS
pub fn intent_mint(mint: Handle) -> Result<Handle, Error> {
    call(nr::INTENT_MINT, [mint as usize, 0, 0, 0, 0]).map(|h| h as Handle)
}

/// Uses up `intent` (`READ`) without spawning: its id, or `AccessDenied`
/// if it was used before or has expired.
pub fn intent_use(intent: Handle) -> Result<u64, Error> {
    call(nr::INTENT_USE, [intent as usize, 0, 0, 0, 0]).map(|id| id as u64)
}

/// A new memory object holding `len` bytes of `mo` from `offset`, which may
/// be mapped executable and never written (needs `MANAGE` on the
/// `ExecGrant`; only the `store` service holds one).
pub fn exec_grant(grant: Handle, mo: Handle, offset: u64, len: u64) -> Result<Handle, Error> {
    call(
        nr::EXEC_GRANT,
        [
            grant as usize,
            mo as usize,
            offset as usize,
            len as usize,
            0,
        ],
    )
    .map(|h| h as Handle)
}

/// Runs `thread` (0: the calling thread) in `reservation` (pinned to its
/// CPU), or back in the Fair class with reservation 0.
pub fn thread_reserve(thread: Handle, reservation: Handle) -> Result<(), Error> {
    call(
        nr::THREAD_RESERVE,
        [thread as usize, reservation as usize, 0, 0, 0],
    )
    .map(|_| ())
}
