//! CPU reservations: the Reserved scheduling class (ARCHITECTURE.md §5.2).
//!
//! A `Reservation` grants a budget of CPU time every period on one CPU.
//! Threads bound to it run before Fair threads on that CPU while budget is
//! left, earliest period end first (EDF); once the budget is used up they
//! run as Fair threads until the next period refills it. Admission control
//! keeps the reservations on each CPU at or below 70% of it, so Fair
//! threads always keep 30%.
//!
//! Only holders of the `SchedControl` (given to `init`, passed on as the
//! `sched-control` capability) can create reservations: a reservation is a
//! grant the user makes.

use crate::sched::{ns_to_tsc, tsc_to_ns};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use vros_abi::{Error, ReservationStats};
use vros_keel::layout::MAX_CPUS;
use vros_keel::sync::SpinLock;

/// Most of a CPU that reservations may take, in parts per million.
pub const ADMIT_PPM: u64 = 700_000;
/// Shortest and longest period accepted.
const MIN_PERIOD_NS: u64 = 1_000_000;
const MAX_PERIOD_NS: u64 = 1_000_000_000;

/// The right to create reservations (one exists; `init` holds it).
pub struct SchedControl;

/// Reserved parts per million of each CPU.
static RESERVED_PPM: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

struct State {
    /// TSC time the current period ends (0: no period started yet).
    deadline: u64,
    /// Budget left in the current period, in TSC ticks.
    remaining: u64,
    /// Whether a thread ran in it during the current period.
    active: bool,
    periods: u64,
    overruns: u64,
    used: u64,
    threads: u32,
}

/// A CPU reservation.
pub struct Reservation {
    cpu: usize,
    budget_ns: u64,
    period_ns: u64,
    budget: u64,
    period: u64,
    ppm: u64,
    state: SpinLock<State>,
}

impl Reservation {
    /// Admits a reservation of `budget_ns` every `period_ns` on `cpu`.
    pub fn create(cpu: usize, budget_ns: u64, period_ns: u64) -> Result<Arc<Self>, Error> {
        if cpu >= MAX_CPUS
            || !crate::sched::cpu_online(cpu)
            || budget_ns == 0
            || budget_ns > period_ns
            || !(MIN_PERIOD_NS..=MAX_PERIOD_NS).contains(&period_ns)
        {
            return Err(Error::InvalidArgument);
        }
        let ppm = (budget_ns * 1_000_000).div_ceil(period_ns);
        RESERVED_PPM[cpu]
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used + ppm <= ADMIT_PPM).then_some(used + ppm)
            })
            .map_err(|_| Error::LimitReached)?;
        Ok(Arc::new(Reservation {
            cpu,
            budget_ns,
            period_ns,
            budget: ns_to_tsc(budget_ns),
            period: ns_to_tsc(period_ns),
            ppm,
            state: SpinLock::new(State {
                deadline: 0,
                remaining: 0,
                active: false,
                periods: 0,
                overruns: 0,
                used: 0,
                threads: 0,
            }),
        }))
    }

    /// The CPU it reserves time on.
    pub fn cpu(&self) -> usize {
        self.cpu
    }

    /// Starts a new period if the current one has ended; returns the budget
    /// left (TSC ticks) and the period's end.
    pub fn refresh(&self, now: u64) -> (u64, u64) {
        let mut s = self.state.lock();
        if now >= s.deadline {
            if s.active {
                s.periods += 1;
            }
            // Periods follow on from each other while the reservation is in
            // use; after an idle stretch the next one starts now.
            s.deadline = if s.deadline != 0 && now - s.deadline < self.period {
                s.deadline + self.period
            } else {
                now + self.period
            };
            s.remaining = self.budget;
            s.active = false;
        }
        (s.remaining, s.deadline)
    }

    /// Takes `ticks` of CPU time from the current period's budget.
    pub fn charge(&self, ticks: u64) {
        let mut s = self.state.lock();
        let used = ticks.min(s.remaining);
        s.used += used;
        s.active = true;
        if s.remaining > 0 && ticks >= s.remaining {
            s.overruns += 1;
        }
        s.remaining -= used;
    }

    /// A thread joined (`true`) or left it.
    pub fn bind(&self, joined: bool) {
        let mut s = self.state.lock();
        if joined {
            s.threads += 1;
        } else {
            s.threads = s.threads.saturating_sub(1);
        }
    }

    /// Settings and record for `topic::RESERVATION`.
    pub fn stats(&self) -> ReservationStats {
        let s = self.state.lock();
        ReservationStats {
            budget_ns: self.budget_ns,
            period_ns: self.period_ns,
            cpu: self.cpu as u32,
            threads: s.threads,
            periods: s.periods + u64::from(s.active),
            overruns: s.overruns,
            used_ns: tsc_to_ns(s.used),
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        RESERVED_PPM[self.cpu].fetch_sub(self.ppm, Ordering::AcqRel);
    }
}
