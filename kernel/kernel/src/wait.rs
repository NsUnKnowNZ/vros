//! Signals and waiting: every waitable object carries a set of signal bits
//! and the threads waiting for some of them (ARCHITECTURE.md §6.1, `WAIT`).

use crate::sched::{self, Thread};
use crate::waitset::WaitSet;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use vros_keel::sync::SpinLock;

/// Signal bits (shared meaning across object types, `vros_abi::signal`).
pub use vros_abi::signal;

/// A thread waiting for any of `mask`, or a wait set to notify. Wait sets
/// are held weakly: a member object must not keep its wait set alive.
enum Waiter {
    Thread {
        thread: Arc<Thread>,
        mask: u32,
    },
    Set {
        set: Weak<WaitSet>,
        key: u64,
        mask: u32,
    },
}

/// Signal state of one object.
pub struct Signals {
    bits: AtomicU32,
    waiters: SpinLock<Vec<Waiter>>,
}

/// Why a wait ended without the signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitError {
    /// The deadline passed.
    TimedOut,
    /// The waiting thread's process is being killed.
    Stopped,
}

impl Signals {
    /// No bits set, nobody waiting.
    pub const fn new() -> Self {
        Self {
            bits: AtomicU32::new(0),
            waiters: SpinLock::new(Vec::new()),
        }
    }

    /// Current bits.
    pub fn get(&self) -> u32 {
        self.bits.load(Ordering::Acquire)
    }

    /// Sets `bits` and wakes every waiter interested in any of them.
    pub fn set(&self, bits: u32) {
        self.set_with(bits, false);
    }

    /// Like [`Signals::set`], but a thread woken by it runs next on this CPU
    /// (synchronous IPC: the setter is about to wait for that thread).
    pub fn set_handoff(&self, bits: u32) {
        self.set_with(bits, true);
    }

    fn set_with(&self, bits: u32, handoff: bool) {
        // Waiters are taken out in batches into a buffer on the stack, so
        // setting a signal allocates nothing (and the list keeps its
        // capacity for the next waiter). Wakes happen outside the lock.
        const BATCH: usize = 8;
        let mut now = None;
        loop {
            let mut woken: [Option<Waiter>; BATCH] = Default::default();
            let mut n = 0;
            {
                let mut waiters = self.waiters.lock();
                let now =
                    *now.get_or_insert_with(|| self.bits.fetch_or(bits, Ordering::AcqRel) | bits);
                let mut i = 0;
                while i < waiters.len() && n < BATCH {
                    let mask = match &waiters[i] {
                        Waiter::Thread { mask, .. } | Waiter::Set { mask, .. } => *mask,
                    };
                    if now & mask != 0 {
                        woken[n] = Some(waiters.swap_remove(i));
                        n += 1;
                    } else {
                        i += 1;
                    }
                }
            }
            if n == 0 {
                return;
            }
            for w in woken.into_iter().flatten() {
                match w {
                    Waiter::Thread { thread, .. } => {
                        if handoff {
                            sched::wake_handoff(&thread);
                        } else {
                            sched::wake(&thread);
                        }
                    }
                    Waiter::Set { set, key, mask } => {
                        if let Some(set) = set.upgrade() {
                            set.notify(key, self.get() & mask);
                        }
                    }
                }
            }
            if n < BATCH {
                return;
            }
        }
    }

    /// Clears `bits`.
    pub fn clear(&self, bits: u32) {
        self.bits.fetch_and(!bits, Ordering::AcqRel);
    }

    /// Sets and clears in one step (`set` wins where both name a bit).
    pub fn update(&self, clear: u32, set: u32) {
        self.bits.fetch_and(!clear, Ordering::AcqRel);
        if set != 0 {
            self.set(set);
        }
    }

    /// Blocks the current thread until any bit of `mask` is set or the TSC
    /// `deadline` passes. Returns the bits seen.
    pub fn wait(&self, mask: u32, deadline: Option<u64>) -> Result<u32, WaitError> {
        loop {
            if sched::stop_requested(&sched::current()) {
                return Err(WaitError::Stopped);
            }
            {
                let _p = crate::prof::span(11);
                let mut waiters = self.waiters.lock();
                let bits = self.get();
                if bits & mask != 0 {
                    return Ok(bits);
                }
                if deadline.is_some_and(|d| vros_keel::clock::raw_tsc() >= d) {
                    return Err(WaitError::TimedOut);
                }
                waiters.push(Waiter::Thread {
                    thread: sched::current(),
                    mask,
                });
                sched::prepare_to_block();
            }
            let timed_out = sched::block_until(deadline, sched::ns_to_tsc(sched::DEFAULT_SLACK_NS));
            let _p = crate::prof::span(12);
            let me = sched::current();
            self.waiters.lock().retain(|w| match w {
                Waiter::Thread { thread, .. } => !Arc::ptr_eq(thread, &me),
                Waiter::Set { .. } => true,
            });
            if timed_out && self.get() & mask == 0 {
                return Err(WaitError::TimedOut);
            }
        }
    }

    /// Registers a wait set to be told (with `key`) when any of `mask` is
    /// set; tells it at once if one already is.
    pub fn add_set_waiter(&self, set: &Arc<WaitSet>, key: u64, mask: u32) {
        let pending = {
            let mut waiters = self.waiters.lock();
            // Forget wait sets that no longer exist.
            waiters.retain(|w| match w {
                Waiter::Set { set, .. } => set.strong_count() > 0,
                Waiter::Thread { .. } => true,
            });
            let bits = self.get() & mask;
            if bits == 0 {
                waiters.push(Waiter::Set {
                    set: Arc::downgrade(set),
                    key,
                    mask,
                });
            }
            bits
        };
        if pending != 0 {
            set.notify(key, pending);
        }
    }

    /// Removes a wait set's registration.
    pub fn remove_set_waiter(&self, set: &Arc<WaitSet>, key: u64) {
        self.waiters.lock().retain(|w| match w {
            Waiter::Set { set: s, key: k, .. } => {
                !(core::ptr::eq(s.as_ptr(), Arc::as_ptr(set)) && *k == key)
            }
            Waiter::Thread { .. } => true,
        });
    }
}

impl Default for Signals {
    fn default() -> Self {
        Self::new()
    }
}

/// The system call error for a failed wait. A stopped thread never sees it:
/// it ends on its way back to user mode.
pub fn to_error(e: WaitError) -> vros_abi::Error {
    match e {
        WaitError::TimedOut | WaitError::Stopped => vros_abi::Error::TimedOut,
    }
}
