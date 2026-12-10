//! Accounts: the tree of resource containers that own processes, carry
//! limits and collect statistics (ARCHITECTURE.md §7.1).

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vros_abi::Error;
use vros_keel::sync::SpinLock;

/// Limits an account can carry; the ABI form is [`vros_abi::AccountLimits`].
/// `0` means "no limit" for the budget and the sizes. Every limit applies to
/// the account's whole subtree, and an account is bound by its ancestors'
/// limits too.
pub type Limits = vros_abi::AccountLimits;

/// The defaults: no limits, default weight, all CPUs.
pub const NO_LIMITS: Limits = Limits {
    cpu_weight: crate::sched::NICE0,
    cpu_budget_ns: 0,
    cpu_period_ns: 100_000_000,
    affinity: u64::MAX,
    memory_commit: 0,
    handles: 0,
    threads: 0,
    processes: 0,
    class: vros_abi::class::FAIR,
};

/// Checks limits before they are set.
pub fn valid(l: &Limits) -> bool {
    (1..=1 << 20).contains(&l.cpu_weight)
        && (1_000_000..=10_000_000_000).contains(&l.cpu_period_ns)
        && l.cpu_budget_ns <= l.cpu_period_ns * vros_keel::layout::MAX_CPUS as u64
        && l.affinity != 0
        && l.class <= vros_abi::class::BACKGROUND
}

/// A charge: the right to bill CPU time to an account (ARCHITECTURE.md
/// §7.3). A client gives one to a service; the service's worker calls
/// `thread_bill_to` with it while it works for that client.
pub struct Charge(pub Arc<Account>);

/// Counted objects with a per-account limit.
#[derive(Clone, Copy, Debug)]
pub enum Count {
    /// Live (started, not yet exited) threads.
    Threads,
    /// Processes that have not exited.
    Processes,
    /// Handles held by the account's processes.
    Handles,
}

struct Quota {
    period_start: u64,
    used_tsc: u64,
}

/// A resource container.
pub struct Account {
    /// Account id, never reused within a boot.
    pub id: u64,
    /// Name for inspection (e.g. the service or app it stands for).
    pub name: [u8; 32],
    /// Parent account (`None` only for the root).
    pub parent: Option<Arc<Account>>,
    limits: SpinLock<Limits>,
    /// `limits.cpu_budget_ns`, readable without the lock: accounts without
    /// a quota skip the quota bookkeeping on every switch.
    budget_ns: AtomicU64,
    quota: SpinLock<Quota>,
    /// CPU time of the subtree's threads, ns.
    pub cpu_ns: AtomicU64,
    /// Times one of the subtree's threads was woken from sleep.
    pub wakeups: AtomicU64,
    /// Memory committed by the subtree, bytes.
    pub committed: AtomicU64,
    threads: AtomicU64,
    processes: AtomicU64,
    handles: AtomicU64,
    /// Paused by `account_suspend` (applies to the subtree).
    suspended: AtomicBool,
    /// `limits.class == BACKGROUND`, readable without the lock.
    background: AtomicBool,
    /// CPU time services spent for this subtree (through its charges).
    pub billed_ns: AtomicU64,
    /// CPU time this subtree's threads spent for others.
    pub for_others_ns: AtomicU64,
    /// Network bytes received and sent for this subtree (`charge_report`).
    pub net_rx: AtomicU64,
    pub net_tx: AtomicU64,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How many refusals are remembered.
const REFUSALS_KEPT: usize = 16;

/// The last things a limit refused (`topic::REFUSALS`): a fixed ring, so
/// noting one allocates nothing (memory may be what ran out).
struct Refusals {
    ring: [vros_abi::Refusal; REFUSALS_KEPT],
    /// For each entry: its account's id and its ancestors' (0 where there
    /// are fewer), so a view of part of the tree is shown only its own.
    chains: [[u64; CHAIN_KEPT]; REFUSALS_KEPT],
    /// Entries ever added; the newest is at `(added - 1) % REFUSALS_KEPT`.
    added: usize,
}

/// How deep an account may be for a view above it to see its refusals
/// (root, system, a service, a task, an app: five today).
const CHAIN_KEPT: usize = 8;

const NO_REFUSAL: vros_abi::Refusal = vros_abi::Refusal {
    time_ns: 0,
    account: 0,
    kind: 0,
    count: 0,
    limit: 0,
    wanted: 0,
    name: [0; 32],
};

static REFUSALS: SpinLock<Refusals> = SpinLock::new(Refusals {
    ring: [NO_REFUSAL; REFUSALS_KEPT],
    chains: [[0; CHAIN_KEPT]; REFUSALS_KEPT],
    added: 0,
});

/// The remembered refusals by limits of `within` and the accounts below
/// it, oldest first.
pub fn refusals(within: &Account) -> alloc::vec::Vec<vros_abi::Refusal> {
    let r = REFUSALS.lock();
    let n = r.added.min(REFUSALS_KEPT);
    (r.added - n..r.added)
        .map(|i| i % REFUSALS_KEPT)
        .filter(|&i| r.chains[i].contains(&within.id))
        .map(|i| r.ring[i])
        .collect()
}

impl Account {
    /// The root account (created on first use, at boot).
    pub fn root() -> Arc<Self> {
        static ROOT: SpinLock<Option<Arc<Account>>> = SpinLock::new(None);
        ROOT.lock()
            .get_or_insert_with(|| Self::new_child(None, "root"))
            .clone()
    }

    /// A new account below `parent`, with no limits of its own.
    pub fn new_child(parent: Option<Arc<Account>>, name: &str) -> Arc<Self> {
        let mut padded = [0; 32];
        let n = name.len().min(32);
        padded[..n].copy_from_slice(&name.as_bytes()[..n]);
        Arc::new(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            name: padded,
            parent,
            limits: SpinLock::new(NO_LIMITS),
            budget_ns: AtomicU64::new(NO_LIMITS.cpu_budget_ns),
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
            suspended: AtomicBool::new(false),
            background: AtomicBool::new(false),
            billed_ns: AtomicU64::new(0),
            for_others_ns: AtomicU64::new(0),
            net_rx: AtomicU64::new(0),
            net_tx: AtomicU64::new(0),
        })
    }

    /// Current limits.
    pub fn limits(&self) -> Limits {
        *self.limits.lock()
    }

    /// Replaces the limits (checked with [`valid`]).
    pub fn set_limits(&self, limits: Limits) {
        let mut l = self.limits.lock();
        *l = limits;
        self.budget_ns
            .store(limits.cpu_budget_ns, Ordering::Relaxed);
        self.background.store(
            limits.class == vros_abi::class::BACKGROUND,
            Ordering::Relaxed,
        );
    }

    /// Pauses (`true`) or resumes the subtree's threads.
    pub fn set_suspended(&self, on: bool) {
        self.suspended.store(on, Ordering::SeqCst);
    }

    /// Whether this account or an ancestor is paused.
    pub fn is_suspended(&self) -> bool {
        self.chain().any(|a| a.suspended.load(Ordering::Relaxed))
    }

    /// Records `ns` of CPU time a service spent for this account, done by a
    /// thread of `worker`.
    pub fn record_billed(&self, worker: &Account, ns: u64) {
        for a in self.chain() {
            a.billed_ns.fetch_add(ns, Ordering::Relaxed);
        }
        for a in worker.chain() {
            a.for_others_ns.fetch_add(ns, Ordering::Relaxed);
        }
    }

    /// Records network bytes a service moved for this account.
    pub fn record_traffic(&self, rx: u64, tx: u64) {
        for a in self.chain() {
            a.net_rx.fetch_add(rx, Ordering::Relaxed);
            a.net_tx.fetch_add(tx, Ordering::Relaxed);
        }
    }

    /// Whether this account or an ancestor is in the Background class.
    pub fn is_background(&self) -> bool {
        self.chain().any(|a| a.background.load(Ordering::Relaxed))
    }

    /// This account and its ancestors, nearest first.
    pub fn chain(&self) -> impl Iterator<Item = &Account> {
        core::iter::successors(Some(self), |a| a.parent.as_deref())
    }

    /// Whether this account is `other` or below it.
    pub fn is_within(&self, other: &Account) -> bool {
        self.chain().any(|a| a.id == other.id)
    }

    /// Scheduling weight for new threads.
    pub fn cpu_weight(&self) -> u64 {
        self.limits.lock().cpu_weight
    }

    /// Allowed CPUs (intersection with every ancestor's).
    pub fn affinity(&self) -> u64 {
        self.chain()
            .fold(u64::MAX, |m, a| m & a.limits.lock().affinity)
    }

    /// The statistics as an ABI record.
    pub fn stats(&self) -> vros_abi::AccountStats {
        vros_abi::AccountStats {
            id: self.id,
            parent: self.parent.as_ref().map_or(0, |p| p.id),
            name: self.name,
            cpu_ns: self.cpu_ns.load(Ordering::Relaxed),
            wakeups: self.wakeups.load(Ordering::Relaxed),
            committed: self.committed.load(Ordering::Relaxed),
            threads: self.threads.load(Ordering::Relaxed),
            processes: self.processes.load(Ordering::Relaxed),
            handles: self.handles.load(Ordering::Relaxed),
            limits: self.limits(),
            suspended: u64::from(self.is_suspended()),
            billed_cpu_ns: self.billed_ns.load(Ordering::Relaxed),
            cpu_for_others_ns: self.for_others_ns.load(Ordering::Relaxed),
            net_rx_bytes: self.net_rx.load(Ordering::Relaxed),
            net_tx_bytes: self.net_tx.load(Ordering::Relaxed),
        }
    }

    /// Bills `ns` of CPU time, ending at TSC `now`, to this account and its
    /// ancestors, and to their quota periods.
    pub fn charge_cpu(&self, ns: u64, now: u64) {
        let tsc = crate::sched::ns_to_tsc(ns);
        for a in self.chain() {
            a.cpu_ns.fetch_add(ns, Ordering::Relaxed);
            if a.budget_ns.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let limits = *a.limits.lock();
            let mut q = a.quota.lock();
            a.roll_period(&mut q, &limits, now);
            q.used_tsc += tsc;
        }
    }

    /// Starts a new quota period if the current one is over. Time used beyond
    /// the budget in the period just ended is carried into the next one, so
    /// over many periods the account gets its share exactly, however late
    /// the timer stopped its threads.
    fn roll_period(&self, q: &mut Quota, limits: &Limits, now: u64) {
        let period = crate::sched::ns_to_tsc(limits.cpu_period_ns).max(1);
        if now < q.period_start + period {
            return;
        }
        let periods = (now - q.period_start) / period;
        let budget = crate::sched::ns_to_tsc(limits.cpu_budget_ns);
        q.used_tsc = if periods == 1 {
            q.used_tsc.saturating_sub(budget)
        } else {
            0
        };
        q.period_start += periods * period;
    }

    /// Quota state of this account alone: `(budget, period, used, start)` in
    /// TSC ticks, if it has a quota.
    fn quota_state(&self, now: u64) -> Option<(u64, u64, u64, u64)> {
        if self.budget_ns.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let limits = *self.limits.lock();
        if limits.cpu_budget_ns == 0 {
            return None;
        }
        let budget = crate::sched::ns_to_tsc(limits.cpu_budget_ns);
        let period = crate::sched::ns_to_tsc(limits.cpu_period_ns).max(1);
        let mut q = self.quota.lock();
        self.roll_period(&mut q, &limits, now);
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

    /// When a running thread of this account should next be checked against
    /// the quota: when the quota would run out if only this thread ran, but
    /// at least every millisecond, since threads on other CPUs use it too.
    pub fn quota_check_at(&self, now: u64) -> Option<u64> {
        self.chain()
            .filter_map(|a| a.quota_state(now))
            .map(|(budget, _, used, _)| {
                now + budget
                    .saturating_sub(used)
                    .min(crate::sched::ns_to_tsc(1_000_000))
            })
            .min()
    }

    /// Records a wake-up of one of the account's threads.
    pub fn count_wakeup(&self) {
        for a in self.chain() {
            a.wakeups.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn counter(&self, kind: Count) -> &AtomicU64 {
        match kind {
            Count::Threads => &self.threads,
            Count::Processes => &self.processes,
            Count::Handles => &self.handles,
        }
    }

    /// Notes that this account's limit of `kind` (a `vros_abi::refused`
    /// constant) refused a request that would have made its use `wanted`.
    /// The same thing again is counted in the entry it made.
    fn refused(&self, kind: u32, limit: u64, wanted: u64) {
        let now = vros_keel::clock::now_ns();
        let mut r = REFUSALS.lock();
        if r.added > 0 {
            let last = (r.added - 1) % REFUSALS_KEPT;
            let e = &mut r.ring[last];
            if e.account == self.id && e.kind == kind {
                e.time_ns = now;
                e.count = e.count.saturating_add(1);
                e.limit = limit;
                e.wanted = wanted;
                return;
            }
        }
        let at = r.added % REFUSALS_KEPT;
        let mut chain = [0; CHAIN_KEPT];
        for (slot, a) in chain.iter_mut().zip(self.chain()) {
            *slot = a.id;
        }
        r.chains[at] = chain;
        r.ring[at] = vros_abi::Refusal {
            time_ns: now,
            account: self.id,
            kind,
            count: 1,
            limit,
            wanted,
            name: self.name,
        };
        r.added += 1;
    }

    fn limit(&self, kind: Count) -> u64 {
        let l = self.limits.lock();
        match kind {
            Count::Threads => l.threads,
            Count::Processes => l.processes,
            Count::Handles => l.handles,
        }
    }

    /// Adds `n` to a count here and in every ancestor, unless that would
    /// pass one of their limits (then nothing changes).
    pub fn try_add(&self, kind: Count, n: u64) -> Result<(), Error> {
        for (i, a) in self.chain().enumerate() {
            let limit = a.limit(kind);
            let after = a.counter(kind).fetch_add(n, Ordering::AcqRel) + n;
            if limit != 0 && after > limit {
                for b in self.chain().take(i + 1) {
                    b.counter(kind).fetch_sub(n, Ordering::AcqRel);
                }
                let what = match kind {
                    Count::Threads => vros_abi::refused::THREADS,
                    Count::Processes => vros_abi::refused::PROCESSES,
                    Count::Handles => vros_abi::refused::HANDLES,
                };
                a.refused(what, limit, after);
                return Err(Error::LimitReached);
            }
        }
        Ok(())
    }

    /// Adds `n` to a count without checking limits (kernel threads).
    pub fn add(&self, kind: Count, n: u64) {
        for a in self.chain() {
            a.counter(kind).fetch_add(n, Ordering::AcqRel);
        }
    }

    /// Takes `n` off a count here and in every ancestor.
    pub fn remove(&self, kind: Count, n: u64) {
        for a in self.chain() {
            a.counter(kind).fetch_sub(n, Ordering::AcqRel);
        }
    }

    /// Reserves `bytes` of commit against this account and every ancestor's
    /// limit (ARCHITECTURE.md §4.4). Fails without reserving anything if any
    /// limit would be exceeded.
    pub fn commit(&self, bytes: u64) -> Result<(), Error> {
        for (i, a) in self.chain().enumerate() {
            let limit = a.limits.lock().memory_commit;
            let after = a.committed.fetch_add(bytes, Ordering::AcqRel) + bytes;
            if limit != 0 && after > limit {
                for b in self.chain().take(i + 1) {
                    b.committed.fetch_sub(bytes, Ordering::AcqRel);
                }
                a.refused(vros_abi::refused::MEMORY, limit, after);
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
