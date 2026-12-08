//! TEMPORARY profiling counters (branch m2-prof only, never merged).

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vros_keel::clock::raw_tsc;

pub static ON: AtomicBool = AtomicBool::new(false);
pub const NAMES: [&str; 20] = [
    "sched_pre",
    "switch",
    "sched_post",
    "build_message",
    "deliver",
    "ep_send",
    "reply",
    "try_recv",
    "read_args",
    "cx_channel",
    "preempt_point",
    "wait_register",
    "wait_after",
    "call_pre",
    "call_after",
    "wake_handoff",
    "dispatch_head",
    "block_timer",
    "cancel_timers",
    "clock_syscall",
];
const N: usize = NAMES.len();
#[allow(clippy::declare_interior_mutable_const)]
const Z: AtomicU64 = AtomicU64::new(0);
static SUM: [AtomicU64; N] = [Z; N];
static CNT: [AtomicU64; N] = [Z; N];
pub static SWITCH_AT: [AtomicU64; 64] = [Z; 64];

pub struct Span(usize, u64);
pub fn span(i: usize) -> Span {
    Span(i, raw_tsc())
}
impl Drop for Span {
    fn drop(&mut self) {
        add(self.0, raw_tsc().wrapping_sub(self.1));
    }
}
pub fn add(i: usize, tsc: u64) {
    if ON.load(Ordering::Relaxed) && tsc < 1 << 40 {
        SUM[i].fetch_add(tsc, Ordering::Relaxed);
        CNT[i].fetch_add(1, Ordering::Relaxed);
    }
}
pub fn control(on: bool, rounds: u64) {
    if on {
        for i in 0..N {
            SUM[i].store(0, Ordering::Relaxed);
            CNT[i].store(0, Ordering::Relaxed);
        }
        ON.store(true, Ordering::SeqCst);
        return;
    }
    ON.store(false, Ordering::SeqCst);
    let rounds = rounds.max(1);
    for i in 0..N {
        let s = crate::sched::tsc_to_ns(SUM[i].load(Ordering::Relaxed));
        let c = CNT[i].load(Ordering::Relaxed);
        crate::kprintln!(
            "measure: prof::{} avg_ns {} count {} per_round_ns {}",
            NAMES[i],
            s / c.max(1),
            c,
            s / rounds
        );
    }
}
