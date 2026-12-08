//! Futex calls in the shape std's `sys::sync` expects (as on Linux and
//! Motor OS): `futex_wait` returns `false` only on timeout.

use crate::{Error, clock_ns, sys};
use core::sync::atomic::AtomicU32;
use core::time::Duration;

/// The futex word std's primitives use.
pub type Futex = AtomicU32;
/// Its value type.
pub type Primitive = u32;
/// std's small futex (same as [`Futex`] here).
pub type SmallFutex = AtomicU32;
/// Its value type.
pub type SmallPrimitive = u32;

/// Sleeps while `futex` holds `expected`, at most `timeout`. Returns `false`
/// if the timeout passed (a wake-up, a spurious return or a changed value
/// all return `true`).
pub fn futex_wait(futex: &AtomicU32, expected: u32, timeout: Option<Duration>) -> bool {
    let deadline = match timeout {
        None => 0,
        Some(t) => {
            let ns = u64::try_from(t.as_nanos()).unwrap_or(u64::MAX);
            // Never 0, which would mean "no deadline".
            clock_ns().saturating_add(ns).max(1)
        }
    };
    !matches!(
        sys::futex_wait(futex, expected, deadline),
        Err(Error::TimedOut)
    )
}

/// Wakes one waiter; returns whether one was woken.
pub fn futex_wake(futex: &AtomicU32) -> bool {
    sys::futex_wake(futex, 1).is_ok_and(|n| n > 0)
}

/// Wakes every waiter.
pub fn futex_wake_all(futex: &AtomicU32) {
    let _ = sys::futex_wake(futex, usize::MAX);
}
