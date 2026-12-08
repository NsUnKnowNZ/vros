//! The VROS system call ABI (ARCHITECTURE.md §6.2).
//!
//! Calling convention: `syscall` with the number in `rax` and arguments in
//! `rdi, rsi, rdx, r10, r8, r9`. The result comes back in `rax`: values
//! `0..=isize::MAX` are success, and `-1..=-4095` encode an [`Error`].
//!
//! Process entry: execution starts at the ELF entry point with all general
//! registers zero and `rsp ≡ 8 (mod 16)`, as if `_start` had been called.
//!
//! Handles are `u32` values from a per-process table; every call that takes
//! one checks the handle's object type and [`rights`]. `PROCESS_LIST` is
//! temporary and is replaced by `object_inspect` during Milestone 2.
#![no_std]
#![forbid(unsafe_code)]

/// ABI version checked by `vros-rt` (bumped on any incompatible change).
pub const ABI_VERSION: u32 = 1;

/// System call numbers.
pub mod nr {
    /// `log_write(ptr, len) -> len`: write UTF-8 text to the kernel log and console.
    pub const LOG_WRITE: usize = 0;
    /// `clock_get() -> ns`: monotonic nanoseconds since the kernel started.
    pub const CLOCK_GET: usize = 1;
    /// `process_list(buf, cap) -> count`: fill `buf` with up to `cap` [`ProcessRecord`]s.
    ///
    /// [`ProcessRecord`]: super::ProcessRecord
    pub const PROCESS_LIST: usize = 2;
    /// `process_exit(code) -> !`: end the calling process.
    pub const PROCESS_EXIT: usize = 3;

    /// `handle_close(h)`.
    pub const HANDLE_CLOSE: usize = 10;
    /// `handle_duplicate(h, rights) -> h2`: a new handle with a subset of the rights.
    pub const HANDLE_DUPLICATE: usize = 11;
    /// `handle_info(h) -> (type << 32) | rights`.
    pub const HANDLE_INFO: usize = 12;

    /// `object_wait_one(h, mask, deadline_ns) -> bits` (deadline 0 = none).
    pub const OBJECT_WAIT_ONE: usize = 20;
    /// `object_signal(h, clear, set)`: change user-settable signal bits.
    pub const OBJECT_SIGNAL: usize = 21;
    /// `waitset_create() -> h`.
    pub const WAITSET_CREATE: usize = 22;
    /// `waitset_add(ws, h, mask, key)`.
    pub const WAITSET_ADD: usize = 23;
    /// `waitset_remove(ws, key)`.
    pub const WAITSET_REMOVE: usize = 24;
    /// `waitset_wait(ws, buf, cap, deadline_ns) -> n`: fills `buf` with
    /// [`WaitResult`](super::WaitResult)s.
    pub const WAITSET_WAIT: usize = 25;

    /// `futex_wait(addr, expected, deadline_ns)`: sleep while `*addr == expected`.
    pub const FUTEX_WAIT: usize = 30;
    /// `futex_wake(addr, count) -> woken`.
    pub const FUTEX_WAKE: usize = 31;

    /// `process_spawn(args) -> h`: start a process from an executable memory
    /// object; `args` points to a [`SpawnArgs`](super::SpawnArgs) encoding.
    pub const PROCESS_SPAWN: usize = 40;
    /// `process_kill(h)`.
    pub const PROCESS_KILL: usize = 41;
    /// `thread_create(entry, stack, arg) -> h` in the calling process.
    pub const THREAD_CREATE: usize = 42;
    /// `thread_start(h)`.
    pub const THREAD_START: usize = 43;
    /// `thread_exit(code) -> !`.
    pub const THREAD_EXIT: usize = 44;
    /// `thread_set_affinity(h, mask)`.
    pub const THREAD_SET_AFFINITY: usize = 45;
    /// `thread_yield()`.
    pub const THREAD_YIELD: usize = 46;

    /// `mo_create(size) -> h`: a demand-zero memory object, committed in full.
    pub const MO_CREATE: usize = 50;
    /// `mo_resize(h, size)`.
    pub const MO_RESIZE: usize = 51;
    /// `mo_read(h, offset, buf, len)`.
    pub const MO_READ: usize = 52;
    /// `mo_write(h, offset, buf, len)`.
    pub const MO_WRITE: usize = 53;
    /// `vm_map(h, offset, len, perms) -> addr`.
    pub const VM_MAP: usize = 54;
    /// `vm_unmap(addr, len)`.
    pub const VM_UNMAP: usize = 55;
    /// `vm_protect(addr, len, perms)`.
    pub const VM_PROTECT: usize = 56;

    /// `channel_create(out) -> 0`: writes two endpoint handles (`u32` each) to `out`.
    pub const CHANNEL_CREATE: usize = 60;
    /// `channel_send(h, msg)`: `msg` points to a [`MessageArgs`](super::MessageArgs).
    pub const CHANNEL_SEND: usize = 61;
    /// `channel_recv(h, msg) -> bytes`: fills the buffers `msg` describes.
    pub const CHANNEL_RECV: usize = 62;
    /// `channel_call(h, msg, deadline_ns) -> bytes`: send, then wait for the reply.
    pub const CHANNEL_CALL: usize = 63;
    /// `event_create() -> h`.
    pub const EVENT_CREATE: usize = 64;

    /// `timer_create() -> h`.
    pub const TIMER_CREATE: usize = 70;
    /// `timer_set(h, deadline_ns, slack_ns)` (deadline 0 cancels).
    pub const TIMER_SET: usize = 71;

    /// `account_create(parent, name_ptr, name_len) -> h`.
    pub const ACCOUNT_CREATE: usize = 80;
    /// `account_set_limits(h, limits)`: `limits` points to a
    /// [`AccountLimits`](super::AccountLimits) encoding.
    pub const ACCOUNT_SET_LIMITS: usize = 81;
    /// `account_move(account, process)`.
    pub const ACCOUNT_MOVE: usize = 82;
    /// `object_inspect(h, topic, buf, cap) -> len`: needs `INSPECT`.
    pub const OBJECT_INSPECT: usize = 83;
}

/// Handle rights (ARCHITECTURE.md §6.1).
pub mod rights {
    /// Read state or data.
    pub const READ: u32 = 1 << 0;
    /// Change state or data.
    pub const WRITE: u32 = 1 << 1;
    /// Map into an address space.
    pub const MAP: u32 = 1 << 2;
    /// Map executable.
    pub const EXECUTE: u32 = 1 << 3;
    /// Duplicate the handle.
    pub const DUPLICATE: u32 = 1 << 4;
    /// Send the handle over a channel.
    pub const TRANSFER: u32 = 1 << 5;
    /// Wait on the object's signals.
    pub const WAIT: u32 = 1 << 6;
    /// Set the object's user signals.
    pub const SIGNAL: u32 = 1 << 7;
    /// Manage (limits, kill, create children).
    pub const MANAGE: u32 = 1 << 8;
    /// Read statistics and provenance.
    pub const INSPECT: u32 = 1 << 9;
    /// Every right.
    pub const ALL: u32 = (1 << 10) - 1;
}

/// Signal bits.
pub mod signal {
    /// Event or timer fired (events: user-settable).
    pub const SIGNALED: u32 = 1 << 0;
    /// A channel has a message.
    pub const READABLE: u32 = 1 << 1;
    /// A channel has room for a message.
    pub const WRITABLE: u32 = 1 << 2;
    /// The other end of a channel is closed.
    pub const PEER_CLOSED: u32 = 1 << 3;
    /// A thread or process has exited.
    pub const TERMINATED: u32 = 1 << 4;
    /// Bits `object_signal` may change on events and channels.
    pub const USER: u32 = SIGNALED | (0xFF << 24);
}

/// Object types reported by `handle_info`.
pub mod object_type {
    /// Process.
    pub const PROCESS: u32 = 1;
    /// Thread.
    pub const THREAD: u32 = 2;
    /// Account.
    pub const ACCOUNT: u32 = 3;
    /// Memory object.
    pub const MEMORY: u32 = 4;
    /// Channel endpoint.
    pub const CHANNEL: u32 = 5;
    /// Event.
    pub const EVENT: u32 = 6;
    /// Wait set.
    pub const WAITSET: u32 = 7;
    /// Timer.
    pub const TIMER: u32 = 8;
}

/// Handles every process starts with (all rights on its own process and
/// account for `init`; spawned processes get what their parent grants).
pub mod startup {
    /// The process itself.
    pub const PROCESS: u32 = 1;
    /// The account the process runs in.
    pub const ACCOUNT: u32 = 2;
}

/// Mapping permissions for `vm_map` / `vm_protect`.
pub mod perm {
    /// Readable.
    pub const READ: u64 = 1;
    /// Writable.
    pub const WRITE: u64 = 2;
    /// Executable.
    pub const EXECUTE: u64 = 4;
}

/// Topics for `object_inspect`.
pub mod topic {
    /// Account statistics: [`AccountStats`](super::AccountStats).
    pub const ACCOUNT_STATS: u32 = 1;
    /// A process's recent denials: [`Denial`](super::Denial) records.
    pub const DENIALS: u32 = 2;
    /// A process's provenance: [`ProvenanceRecord`](super::ProvenanceRecord).
    pub const PROVENANCE: u32 = 3;
    /// Processes in an account's subtree: [`ProcessRecord`](super::ProcessRecord)s.
    pub const PROCESSES: u32 = 4;
    /// Whole-system counters (root account only): [`SystemStats`](super::SystemStats).
    pub const SYSTEM: u32 = 5;
    /// A thread's CPU time in ns (8 bytes).
    pub const THREAD_CPU: u32 = 6;
}

/// Errors a system call can return.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The call number does not exist.
    UnknownCall = 1,
    /// A pointer argument is not a valid, mapped user address range.
    BadAddress = 2,
    /// An argument is out of range.
    InvalidArgument = 3,
    /// Text passed to `log_write` is not UTF-8.
    NotUtf8 = 4,
    /// The handle does not exist in the caller's table.
    BadHandle = 5,
    /// The handle lacks a right the call needs.
    AccessDenied = 6,
    /// A memory commit limit (account or system) would be exceeded.
    OutOfMemory = 7,
    /// The deadline passed.
    TimedOut = 8,
    /// The handle refers to the wrong kind of object.
    WrongType = 9,
    /// A count limit (handles, threads, processes, queue) was reached.
    LimitReached = 10,
    /// Nothing to receive yet.
    ShouldWait = 11,
    /// The other end of the channel is closed.
    PeerClosed = 12,
    /// A buffer is too small for the result.
    BufferTooSmall = 13,
    /// The object or entry does not exist.
    NotFound = 14,
}

impl Error {
    const ALL: [Error; 14] = [
        Error::UnknownCall,
        Error::BadAddress,
        Error::InvalidArgument,
        Error::NotUtf8,
        Error::BadHandle,
        Error::AccessDenied,
        Error::OutOfMemory,
        Error::TimedOut,
        Error::WrongType,
        Error::LimitReached,
        Error::ShouldWait,
        Error::PeerClosed,
        Error::BufferTooSmall,
        Error::NotFound,
    ];

    /// Encodes the error as a raw `rax` value.
    pub fn to_raw(self) -> usize {
        (self as usize).wrapping_neg()
    }

    /// Decodes a raw `rax` value.
    pub fn decode(raw: usize) -> Result<usize, Error> {
        if raw as isize >= 0 {
            return Ok(raw);
        }
        let neg = raw.wrapping_neg();
        Err(Self::ALL
            .iter()
            .copied()
            .find(|e| *e as usize == neg)
            .unwrap_or(Error::InvalidArgument))
    }
}

/// States a process can be in.
pub mod state {
    /// Running or ready to run.
    pub const RUNNING: u32 = 1;
    /// Exited; the record is kept until reaped.
    pub const EXITED: u32 = 2;
}

/// One row of the process table as returned by `process_list`.
///
/// Transferred as [`ProcessRecord::SIZE`] little-endian bytes so neither side
/// needs to reinterpret raw memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessRecord {
    /// Process id, never reused within a boot.
    pub pid: u64,
    /// Parent process id (0 for processes created by the kernel).
    pub parent: u64,
    /// One of the [`state`] constants.
    pub state: u32,
    /// Privilege level the process runs at (3 for every user process).
    pub cpl: u32,
    /// Process name, UTF-8, zero padded.
    pub name: [u8; 16],
}

impl ProcessRecord {
    /// Encoded size in bytes.
    pub const SIZE: usize = 40;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.pid.to_le_bytes());
        out[8..16].copy_from_slice(&self.parent.to_le_bytes());
        out[16..20].copy_from_slice(&self.state.to_le_bytes());
        out[20..24].copy_from_slice(&self.cpl.to_le_bytes());
        out[24..40].copy_from_slice(&self.name);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        let u64_at = |i: usize| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8]));
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap_or([0; 4]));
        let mut name = [0; 16];
        name.copy_from_slice(&bytes[24..40]);
        Self {
            pid: u64_at(0),
            parent: u64_at(8),
            state: u32_at(16),
            cpl: u32_at(20),
            name,
        }
    }

    /// The name as text, without padding.
    pub fn name_str(&self) -> &str {
        let len = self
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}

fn u64_at(bytes: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap_or([0; 8]))
}

fn u32_at(bytes: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap_or([0; 4]))
}

/// One entry of `waitset_wait`'s output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitResult {
    /// The key given to `waitset_add`.
    pub key: u64,
    /// Signal bits that were set (within the registered mask).
    pub bits: u32,
}

impl WaitResult {
    /// Encoded size in bytes.
    pub const SIZE: usize = 16;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.key.to_le_bytes());
        out[8..12].copy_from_slice(&self.bits.to_le_bytes());
        out[12..16].fill(0);
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            key: u64_at(bytes, 0),
            bits: u32_at(bytes, 8),
        }
    }
}

/// One entry of a process's recent-denials ring (`topic::DENIALS`): a call
/// refused because of a handle (missing, wrong type, or missing rights).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Denial {
    /// When, in nanoseconds since the kernel started.
    pub time_ns: u64,
    /// System call number.
    pub call: u32,
    /// Handle value passed.
    pub handle: u32,
    /// Rights the call needed.
    pub needed: u32,
    /// Rights the handle had (0 if there was no such handle).
    pub held: u32,
    /// The [`Error`] returned, as its positive code.
    pub error: u32,
    /// Object type of the handle (0 if there was no such handle).
    pub object_type: u32,
}

impl Denial {
    /// Encoded size in bytes.
    pub const SIZE: usize = 32;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.time_ns.to_le_bytes());
        for (i, v) in [
            self.call,
            self.handle,
            self.needed,
            self.held,
            self.error,
            self.object_type,
        ]
        .iter()
        .enumerate()
        {
            out[8 + 4 * i..12 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// Decodes from `bytes`.
    pub fn decode(bytes: &[u8; Self::SIZE]) -> Self {
        Self {
            time_ns: u64_at(bytes, 0),
            call: u32_at(bytes, 8),
            handle: u32_at(bytes, 12),
            needed: u32_at(bytes, 16),
            held: u32_at(bytes, 20),
            error: u32_at(bytes, 24),
            object_type: u32_at(bytes, 28),
        }
    }
}
