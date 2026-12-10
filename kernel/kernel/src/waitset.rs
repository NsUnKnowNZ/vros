//! Wait sets: wait for any of many objects at once (ARCHITECTURE.md §6.1).
//!
//! Each member registers with its object's [`Signals`]; a registration fires
//! once, so every `wait` re-arms the members (which reports at once any whose
//! signals are still set: waits are level-triggered).

use crate::object::Object;
use crate::wait::{Signals, signal};
use alloc::sync::Arc;
use alloc::vec::Vec;
use vros_abi::{Error, WaitResult};
use vros_keel::sync::SpinLock;

/// Most members one wait set may have.
pub const MAX_MEMBERS: usize = 1024;

struct Member {
    key: u64,
    object: Object,
    mask: u32,
}

/// A wait set.
pub struct WaitSet {
    members: SpinLock<Vec<Member>>,
    ready: SpinLock<Vec<WaitResult>>,
    /// `SIGNALED` while some member is ready.
    pub signals: Signals,
}

impl WaitSet {
    /// An empty wait set.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            members: SpinLock::new(Vec::new()),
            ready: SpinLock::new(Vec::new()),
            signals: Signals::new(),
        })
    }

    /// Adds `object` under `key`, watching for any of `mask`.
    pub fn add(self: &Arc<Self>, object: Object, mask: u32, key: u64) -> Result<(), Error> {
        let Some(signals) = object.signals() else {
            return Err(Error::WrongType);
        };
        if let Object::WaitSet(w) = &object
            && Arc::ptr_eq(w, self)
        {
            return Err(Error::InvalidArgument);
        }
        {
            let mut members = self.members.lock();
            if members.iter().any(|m| m.key == key) {
                return Err(Error::InvalidArgument);
            }
            if members.len() >= MAX_MEMBERS {
                return Err(Error::LimitReached);
            }
            members.push(Member {
                key,
                object: object.clone(),
                mask,
            });
        }
        signals.add_set_waiter(self, key, mask);
        Ok(())
    }

    /// Removes the member with `key`.
    pub fn remove(self: &Arc<Self>, key: u64) -> Result<(), Error> {
        let member = {
            let mut members = self.members.lock();
            let i = members
                .iter()
                .position(|m| m.key == key)
                .ok_or(Error::NotFound)?;
            members.swap_remove(i)
        };
        if let Some(s) = member.object.signals() {
            s.remove_set_waiter(self, key);
        }
        self.ready.lock().retain(|r| r.key != key);
        Ok(())
    }

    /// Called by a member's signals: `bits` of member `key` are set. With
    /// `handoff`, a thread waiting on the set runs next on this CPU (a
    /// server that waits for its clients in a wait set is called as
    /// directly as one that waits on a single channel).
    pub fn notify(&self, key: u64, bits: u32, handoff: bool) {
        {
            let mut ready = self.ready.lock();
            match ready.iter_mut().find(|r| r.key == key) {
                Some(r) => r.bits |= bits,
                None => ready.push(WaitResult { key, bits }),
            }
        }
        if handoff {
            self.signals.set_handoff(signal::SIGNALED);
        } else {
            self.signals.set(signal::SIGNALED);
        }
    }

    /// Waits until a member is ready or the TSC `deadline` passes, and
    /// returns up to `max` ready members.
    pub fn wait(
        self: &Arc<Self>,
        max: usize,
        deadline: Option<u64>,
    ) -> Result<Vec<WaitResult>, Error> {
        self.rearm();
        loop {
            self.signals
                .wait(signal::SIGNALED, deadline)
                .map_err(crate::wait::to_error)?;
            let taken: Vec<WaitResult> = {
                let mut ready = self.ready.lock();
                let n = ready.len().min(max);
                let taken = ready.drain(..n).collect();
                if ready.is_empty() {
                    self.signals.clear(signal::SIGNALED);
                }
                taken
            };
            if !taken.is_empty() {
                return Ok(taken);
            }
        }
    }

    /// Re-registers every member that is not already waiting to be reported.
    fn rearm(self: &Arc<Self>) {
        let members: Vec<(u64, Object, u32)> = self
            .members
            .lock()
            .iter()
            .map(|m| (m.key, m.object.clone(), m.mask))
            .collect();
        for (key, object, mask) in members {
            if let Some(s) = object.signals() {
                s.remove_set_waiter(self, key);
                s.add_set_waiter(self, key, mask);
            }
        }
    }
}
