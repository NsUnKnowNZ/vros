//! Monotonic time from the TSC, calibrated against the PIT at boot.

use crate::arch::rdtsc;
use core::sync::atomic::{AtomicU64, Ordering};

static TSC_HZ: AtomicU64 = AtomicU64::new(0);
static TSC_AT_START: AtomicU64 = AtomicU64::new(0);
/// Nanoseconds per TSC tick and TSC ticks per nanosecond, in 32.32 fixed
/// point, for the interval conversions below.
static NS_PER_TICK: AtomicU64 = AtomicU64::new(0);
static TICKS_PER_NS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn init(tsc_hz: u64) {
    TSC_AT_START.store(rdtsc(), Ordering::Relaxed);
    TSC_HZ.store(tsc_hz, Ordering::Relaxed);
    let hz = u128::from(tsc_hz.max(1));
    NS_PER_TICK.store(((1_000_000_000u128 << 32) / hz) as u64, Ordering::Relaxed);
    TICKS_PER_NS.store(((hz << 32) / 1_000_000_000) as u64, Ordering::Relaxed);
}

/// Converts a TSC interval to nanoseconds with a multiply and a shift
/// (relative error below 1e-9), for the scheduler's hot paths; a 128-bit
/// division costs tens of nanoseconds. 0 before calibration.
pub fn interval_ns(ticks: u64) -> u64 {
    let ns = (u128::from(ticks) * u128::from(NS_PER_TICK.load(Ordering::Relaxed))) >> 32;
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// Converts a nanosecond interval to TSC ticks, like [`interval_ns`].
pub fn interval_ticks(ns: u64) -> u64 {
    let ticks = (u128::from(ns) * u128::from(TICKS_PER_NS.load(Ordering::Relaxed))) >> 32;
    u64::try_from(ticks).unwrap_or(u64::MAX)
}

fn tsc_to_ns(delta: u64) -> u64 {
    let hz = TSC_HZ.load(Ordering::Relaxed).max(1);
    (u128::from(delta) * 1_000_000_000 / u128::from(hz)) as u64
}

/// Nanoseconds since the clock was initialised.
pub fn now_ns() -> u64 {
    tsc_to_ns(rdtsc().saturating_sub(TSC_AT_START.load(Ordering::Relaxed)))
}

/// Nanoseconds since a TSC value recorded earlier (e.g. by the bootloader).
pub fn ns_since_tsc(tsc: u64) -> u64 {
    tsc_to_ns(rdtsc().saturating_sub(tsc))
}

/// The TSC value at `ns` nanoseconds since the clock was initialised (the
/// inverse of [`now_ns`]), saturating.
pub fn tsc_at_ns(ns: u64) -> u64 {
    let hz = TSC_HZ.load(Ordering::Relaxed);
    let ticks = u128::from(ns) * u128::from(hz) / 1_000_000_000;
    TSC_AT_START
        .load(Ordering::Relaxed)
        .saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX))
}

/// Calibrated TSC frequency.
pub fn tsc_hz() -> u64 {
    TSC_HZ.load(Ordering::Relaxed)
}

/// Raw TSC value, for timestamps taken before calibration.
pub fn raw_tsc() -> u64 {
    rdtsc()
}

/// Converts a TSC interval to milliseconds (after calibration).
pub fn tsc_interval_ms(from: u64, to: u64) -> u64 {
    tsc_to_ns(to.saturating_sub(from)) / 1_000_000
}

/// Microseconds between two raw TSC readings (boot phases).
pub fn tsc_interval_us(from: u64, to: u64) -> u64 {
    tsc_to_ns(to.saturating_sub(from)) / 1000
}
