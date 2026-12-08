//! Accounts: the tree of resource containers that own processes, carry
//! limits and collect statistics (ARCHITECTURE.md §7.1).

use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use vros_abi::Error;
use vros_keel::sync::SpinLock;

/// Limits an account can carry. `0` means "no limit" for the counts.
#[derive(Clone, Copy, Debug)]
#[expect(dead_code, reason = "set through account syscalls (M2 step 7)")]
pub struct Limits {
    /// Scheduling weight of the account's threads (`sched::NICE0` = default).
    pub cpu_weight: u64,
    /// CPU quota: at most `budget_ns` of CPU time per `period_ns`, summed over
    /// all CPUs (0 = unlimited).
    pub cpu_budget_ns: u64,
    /// Quota period.
    pub cpu_period_ns: u64,
    /// CPUs the account's threads may run on (bit `i` = CPU `i`).
    pub affinity: u64,
    /// Most memory that may be committed, in bytes (0 = unlimited).
    pub memory_commit: u64,
    /// Most handles held by the account's processes (0 = unlimited).
    pub handles: u64,
    /// Most live threads (0 = unlimited).
    pub threads: u64,
    /// Most live processes (0 = unlimited).
    pub processes: u64,
}

impl Limits {
    /// No limits, default weight, all CPUs.
    pub const NONE: Self = Self {
        cpu_weight: crate::sched::NICE0,
        cpu_budget_ns: 0,
        cpu_period_ns: 100_000_000,
        affinity: u64::MAX,
        memory_commit: 0,
        handles: 0,
        threads: 0,
        processes: 0,
    };
}

struct Quota {
    period_start: u64,
    used_tsc: u64,
}

/// A resource container.
#[expect(dead_code, reason = "read by inspection (M2 step 7)")]
pub struct Account {
    /// Account id, never reused within a boot.
    pub id: u64,
    /// Name for inspection (e.g. the service or app it stands for).
    pub name: String,
    /// Parent account (`None` only for the root).
    pub parent: Option<Arc<Account>>,
    limits: SpinLock<Limits>,
    quota: SpinLock<Quota>,
    /// CPU time of the account's threads (including children's), ns.
    pub cpu_ns: AtomicU64,
    /// Times one of the account's threads was woken from sleep.
    pub wakeups: AtomicU64,
    /// Memory committed by the account and its children, bytes.
    pub committed: AtomicU64,
    /// Live threads, processes, handles (own only).
    pub threads: AtomicU64,
    /// Live processes.
    pub processes: AtomicU64,
    /// Handles held.
    pub handles: AtomicU64,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[expect(dead_code, reason = "commit and limits arrive in M2 steps 6-7")]
impl Account {
    /// The root account (created on first use, at boot).
    pub fn root() -> Arc<Self> {
        static ROOT: SpinLock<Option<Arc<Account>>> = SpinLock::new(None);
        ROOT.lock()
            .get_or_insert_with(|| Self::new_child(None, "root", Limits::NONE))
            .clone()
    }

    /// A new account below `parent`.
    pub fn new_child(parent: Option<Arc<Account>>, name: &str, limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: String::from(name),
            parent,
            limits: SpinLock::new(limits),
            quota: SpinLock::new(Quota {
                period_start: 0,
                used_tsc: 0,
            }),
            cpu_ns: AtomicU64::new(0),
            wakeups: AtomicU64::new(0),
            committed: AtomicU64::new(0),
            threads: AtomicU64::new(0),
            processes: AtomicU64::new(0),
            handles: AtomicU64::new(0),
        })
    }

    /// Current limits.
    pub fn limits(&self) -> Limits {
        *self.limits.lock()
    }

    /// Replaces the limits.
    pub fn set_limits(&self, limits: Limits) {
        *self.limits.lock() = limits;
    }

    /// This account and its ancestors, nearest first.
    pub fn chain(&self) -> impl Iterator<Item = &Account> {
        core::iter::successors(Some(self), |a| a.parent.as_deref())
    }

    /// Scheduling weight for new threads.
    pub fn cpu_weight(&self) -> u64 {
        self.limits.lock().cpu_weight
    }

    /// Allowed CPUs for new threads (intersection with every ancestor's).
    pub fn affinity(&self) -> u64 {
        self.chain()
            .fold(u64::MAX, |m, a| m & a.limits.lock().affinity)
    }

    /// Bills `ns` of CPU time, ending at TSC `now`, to this account and its
    /// ancestors, and to their quota periods.
    pub fn charge_cpu(&self, ns: u64, now: u64) {
        let tsc = crate::sched::ns_to_tsc(ns);
        for a in self.chain() {
            a.cpu_ns.fetch_add(ns, Ordering::Relaxed);
            let period = crate::sched::ns_to_tsc(a.limits.lock().cpu_period_ns).max(1);
            let mut q = a.quota.lock();
            a.roll_period(&mut q, period, now);
            q.used_tsc += tsc;
        }
    }

    fn roll_period(&self, q: &mut Quota, period: u64, now: u64) {
        if now >= q.period_start + period {
            q.period_start = now - (now - q.period_start) % period;
            q.used_tsc = 0;
        }
    }

    /// Quota state of this account alone: `(budget, period, used, start)` in
    /// TSC ticks, if it has a quota.
    fn quota_state(&self, now: u64) -> Option<(u64, u64, u64, u64)> {
        let limits = *self.limits.lock();
        if limits.cpu_budget_ns == 0 {
            return None;
        }
        let budget = crate::sched::ns_to_tsc(limits.cpu_budget_ns);
        let period = crate::sched::ns_to_tsc(limits.cpu_period_ns).max(1);
        let mut q = self.quota.lock();
        self.roll_period(&mut q, period, now);
        Some((budget, period, q.used_tsc, q.period_start))
    }

    /// Whether this account or an ancestor has used up its CPU quota for the
    /// current period.
    pub fn throttled(&self, now: u64) -> bool {
        self.chain()
            .filter_map(|a| a.quota_state(now))
            .any(|(budget, _, used, _)| used >= budget)
    }

    /// When the throttling ends (the end of the latest exhausted period), if
    /// throttled.
    pub fn throttled_until(&self, now: u64) -> Option<u64> {
        self.chain()
            .filter_map(|a| a.quota_state(now))
            .filter(|&(budget, _, used, _)| used >= budget)
            .map(|(_, period, _, start)| start + period)
            .max()
    }

    /// When the quota would run out if one thread of this account kept
    /// running from `now`.
    pub fn quota_exhausted_at(&self, now: u64) -> Option<u64> {
        self.chain()
            .filter_map(|a| a.quota_state(now))
            .map(|(budget, _, used, _)| now + budget.saturating_sub(used))
            .min()
    }

    /// Records a wake-up of one of the account's threads.
    pub fn count_wakeup(&self) {
        self.wakeups.fetch_add(1, Ordering::Relaxed);
    }

    /// A thread of this account started.
    pub fn thread_started(&self) {
        self.threads.fetch_add(1, Ordering::Relaxed);
    }

    /// A thread of this account exited.
    pub fn thread_exited(&self) {
        self.threads.fetch_sub(1, Ordering::Relaxed);
    }

    /// Reserves `bytes` of commit against this account and every ancestor's
    /// limit (ARCHITECTURE.md §4.4). Fails without reserving anything if any
    /// limit would be exceeded.
    pub fn commit(&self, bytes: u64) -> Result<(), Error> {
        let chain: alloc::vec::Vec<&Account> = self.chain().collect();
        for (i, a) in chain.iter().enumerate() {
            let limit = a.limits.lock().memory_commit;
            let after = a.committed.fetch_add(bytes, Ordering::AcqRel) + bytes;
            if limit != 0 && after > limit {
                for b in &chain[..=i] {
                    b.committed.fetch_sub(bytes, Ordering::AcqRel);
                }
                return Err(Error::OutOfMemory);
            }
        }
        Ok(())
    }

    /// Returns `bytes` of commit to this account and its ancestors.
    pub fn uncommit(&self, bytes: u64) {
        for a in self.chain() {
            a.committed.fetch_sub(bytes, Ordering::AcqRel);
        }
    }
}
