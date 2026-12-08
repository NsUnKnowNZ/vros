//! Threads with a stack and TLS block of their own, as std's
//! `thread::spawn` needs, plus sleeping and the CPU count.

use crate::lock::Lock;
use crate::sys::{self, Handle};
use crate::{Error, perm, signal, startup, tls, topic};
use core::mem::{align_of, size_of};
use core::ptr;
use core::sync::atomic::AtomicU32;

const PAGE: usize = 4096;

/// Stack size when the caller has no opinion (Rust's usual 2 MiB).
pub const DEFAULT_STACK: usize = 2 << 20;
/// Smallest stack handed out.
pub const MIN_STACK: usize = 64 << 10;

/// What a new thread runs, written at the top of its stack region.
#[repr(C)]
struct Start {
    entry: fn(usize),
    arg: usize,
    block: usize,
}

/// A running (or finished) thread. Dropping it without [`Thread::join`]
/// detaches it: the thread runs on, and its stack region is freed once it
/// has ended, by a later `spawn` or detach (a thread cannot unmap the
/// stack it runs on).
#[derive(Debug, Clone, Copy)]
pub struct Thread {
    handle: Handle,
    region: usize,
    len: usize,
}

/// Detached threads whose regions wait to be freed. When the list is full
/// a detached thread's region stays mapped until the process exits.
const DETACHED_MAX: usize = 1024;

static DETACHED: Lock<[Option<Thread>; DETACHED_MAX]> = Lock::new([None; DETACHED_MAX]);

/// Frees the regions of detached threads that have ended.
fn reap(list: &mut [Option<Thread>; DETACHED_MAX]) {
    for slot in list.iter_mut() {
        if let Some(t) = slot
            // A deadline in the past only polls.
            && sys::object_wait_one(t.handle, signal::TERMINATED, 1).is_ok()
        {
            let _ = sys::handle_close(t.handle);
            // The thread has ended, so nothing runs on this stack any more.
            let _ = sys::vm_unmap(t.region, t.len);
            *slot = None;
        }
    }
}

/// Starts a thread that runs `entry(arg)` on a stack of at least
/// `stack_size` bytes, then runs its TLS destructors and exits.
///
/// The region is, from low to high: the stack, the start record and the
/// thread's TLS [`tls::Block`]. The kernel leaves an unmapped page below
/// every mapping, so a stack overflow faults instead of running into
/// other memory.
pub fn spawn(stack_size: usize, entry: fn(usize), arg: usize) -> Result<Thread, Error> {
    reap(&mut DETACHED.lock());
    let stack = stack_size.max(MIN_STACK).next_multiple_of(PAGE);
    let top = (size_of::<tls::Block>() + size_of::<Start>() + 64).next_multiple_of(PAGE);
    let len = stack + top;
    let mo = sys::mo_create(len as u64)?;
    let mapped = sys::vm_map(mo, 0, len, perm::READ | perm::WRITE);
    let _ = sys::handle_close(mo);
    let (base, len) = mapped?.into_raw();

    let block = (base + len - size_of::<tls::Block>()) & !(align_of::<tls::Block>() - 1);
    let start = (block - size_of::<Start>()) & !15;
    // SAFETY: `block` lies in the fresh, writable mapping just made (inside
    // its top part), suitably aligned, and nothing else refers to it yet.
    unsafe { ptr::write(ptr::with_exposed_provenance_mut(block), tls::Block::new()) };
    let record = Start { entry, arg, block };
    // SAFETY: as above, for `start` (16-aligned, below the block).
    unsafe { ptr::write(ptr::with_exposed_provenance_mut(start), record) };

    let handle = match sys::thread_create(trampoline, start - 8, start) {
        Ok(h) => h,
        Err(e) => {
            let _ = sys::vm_unmap(base, len);
            return Err(e);
        }
    };
    if let Err(e) = sys::thread_start(handle) {
        let _ = sys::handle_close(handle);
        let _ = sys::vm_unmap(base, len);
        return Err(e);
    }
    Ok(Thread {
        handle,
        region: base,
        len,
    })
}

extern "C" fn trampoline(start: usize) -> ! {
    // SAFETY: `spawn` wrote a `Start` at this address before starting the
    // thread, and the region stays mapped until `join` sees the thread end.
    let Start { entry, arg, block } = unsafe { ptr::read(ptr::with_exposed_provenance(start)) };
    // SAFETY: the block is this thread's alone (`spawn` made it for this
    // thread) and lives in its region, which outlives the thread.
    if unsafe { tls::install(ptr::with_exposed_provenance(block)) }.is_err() {
        sys::thread_exit(126);
    }
    entry(arg);
    tls::run_destructors();
    sys::thread_exit(0)
}

impl Thread {
    /// Waits for the thread to end, then frees its stack.
    pub fn join(self) -> Result<(), Error> {
        sys::object_wait_one(self.handle, signal::TERMINATED, 0)?;
        let _ = sys::handle_close(self.handle);
        // The thread has ended, so nothing runs on this stack any more.
        sys::vm_unmap(self.region, self.len)
    }

    /// The kernel handle of the thread.
    pub fn handle(&self) -> Handle {
        self.handle
    }
}

impl Thread {
    /// Lets the thread run on without a joiner; its region is freed after
    /// it ends.
    pub fn detach(self) {
        let mut list = DETACHED.lock();
        reap(&mut list);
        match list.iter_mut().find(|s| s.is_none()) {
            Some(slot) => *slot = Some(self),
            None => {
                let _ = sys::handle_close(self.handle);
            }
        }
    }
}

/// Sleeps until `clock_ns()` reaches `deadline_ns`.
pub fn sleep_until(deadline_ns: u64) {
    let word = AtomicU32::new(0);
    while crate::clock_ns() < deadline_ns {
        // Nobody wakes this word: the call returns at the deadline.
        let _ = sys::futex_wait(&word, 0, deadline_ns);
    }
}

/// Lets other threads run.
pub fn yield_now() {
    sys::thread_yield();
}

/// CPUs online (1 if the kernel will not say).
pub fn cpus() -> usize {
    let mut b = [0u8; 8];
    match sys::object_inspect(startup::PROCESS, topic::CPUS, &mut b) {
        Ok(8) => (u64::from_le_bytes(b) as usize).max(1),
        _ => 1,
    }
}
