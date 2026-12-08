//! Wrappers for the Milestone 2 system calls (ARCHITECTURE.md §6.2). Handles
//! are plain `u32` values; deadlines are `clock_ns` values, 0 for none.

use super::{Error, WaitResult, call, nr, topic};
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
