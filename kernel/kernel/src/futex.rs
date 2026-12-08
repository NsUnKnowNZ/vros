//! Futexes: sleeping on a `u32` in user memory (ARCHITECTURE.md §6.2), as
//! std's `Mutex`, `Condvar`, `RwLock` and `Once` need.
//!
//! A futex is named by the memory object and offset behind the address, so
//! processes sharing a memory object share its futexes. Waiters are kept in
//! one table; the value is read and the waiter added under its lock, and
//! `futex_wake` takes the same lock, so a wake between the check and the
//! sleep is never lost.

use crate::process::Process;
use crate::sched::{self, Thread};
use alloc::sync::Arc;
use alloc::vec::Vec;
use vros_abi::Error;
use vros_keel::sync::SpinLock;

/// (memory object address, byte offset in it).
type Key = (usize, u64);

static WAITERS: SpinLock<Vec<(Key, Arc<Thread>)>> = SpinLock::new(Vec::new());

/// Sleeps while the `u32` at `addr` equals `expected`, until woken or
/// `deadline` (TSC). Returns `TimedOut` if the deadline passed first.
pub fn wait(p: &Process, addr: u64, expected: u32, deadline: Option<u64>) -> Result<(), Error> {
    if !addr.is_multiple_of(4) {
        return Err(Error::InvalidArgument);
    }
    let me = sched::current();
    {
        let mut waiters = WAITERS.lock();
        let (key, value) = {
            let mut vm = p.vm();
            let key = vm.futex_key(addr)?;
            let mut b = [0u8; 4];
            vm.read(addr, &mut b)?;
            (key, u32::from_le_bytes(b))
        };
        if value != expected {
            return Ok(());
        }
        waiters.push((key, me.clone()));
        sched::prepare_to_block();
    }
    let timed_out = sched::block_until(deadline, sched::ns_to_tsc(sched::DEFAULT_SLACK_NS));
    // Still listed if the deadline (or a kill) ended the sleep.
    let removed = {
        let mut waiters = WAITERS.lock();
        let before = waiters.len();
        waiters.retain(|(_, t)| !Arc::ptr_eq(t, &me));
        before != waiters.len()
    };
    if timed_out && removed {
        Err(Error::TimedOut)
    } else {
        Ok(())
    }
}

/// Wakes up to `count` threads sleeping on the futex at `addr`; returns how
/// many were woken.
pub fn wake(p: &Process, addr: u64, count: usize) -> Result<usize, Error> {
    let key = p.vm().futex_key(addr)?;
    let woken: Vec<Arc<Thread>> = {
        let mut waiters = WAITERS.lock();
        let mut woken = Vec::new();
        waiters.retain(|(k, t)| {
            if *k == key && woken.len() < count {
                woken.push(t.clone());
                false
            } else {
                true
            }
        });
        woken
    };
    for t in &woken {
        sched::wake(t);
    }
    Ok(woken.len())
}
