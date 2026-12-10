//! Threads and the scheduler policy (ARCHITECTURE.md §5): per-CPU run queues,
//! the Fair class (weighted, virtual deadlines), tickless one-shot timers
//! with slack, blocking and waking. The context switch itself is
//! `vros_keel::task`.
//!
//! The kernel is not preemptible: a thread switches only when it blocks or
//! exits, or on the way back to user mode (timer or wake interrupt taken in
//! user mode, or the end of a system call).

use crate::account::{Account, Count};
use crate::process::Process;
use crate::reserve::Reservation;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};
use vros_keel::layout::MAX_CPUS;
use vros_keel::sync::SpinLock;
use vros_keel::task::{self, Context};
use vros_keel::{clock, cpu, interrupts};

/// Weight of a thread with default priority.
pub const NICE0: u64 = 1024;
/// Time a thread runs before another runnable thread on its CPU gets a turn.
pub const SLICE_NS: u64 = 3_000_000;
/// Default timer slack for Fair threads (ARCHITECTURE.md §5.3).
pub const DEFAULT_SLACK_NS: u64 = 1_000_000;

const RUNNABLE: u8 = 0; // on a run queue, or picked and about to run
const RUNNING: u8 = 1;
const BLOCKING: u8 = 2; // going to sleep; a wake before the switch cancels it
const BLOCKED: u8 = 3;
const DEAD: u8 = 4;

/// What a new thread does when it first runs.
pub enum Start {
    /// Run `f` in the kernel, then exit.
    Kernel(Box<dyn FnOnce() + Send>),
    /// Drop to user mode at `entry` with stack `stack` and `rdi` = `arg`.
    User { entry: u64, stack: u64, arg: u64 },
}

struct SchedInfo {
    vruntime: u64,
    weight: u64,
    last_cpu: usize,
    affinity: u64,
    ran_since: u64,
    /// The CPU reservation it runs in (Reserved class), if any.
    reservation: Option<Arc<Reservation>>,
    /// Whether it is running on its reservation's budget now.
    as_reserved: bool,
}

/// A schedulable thread.
#[expect(dead_code, reason = "id and name are read by inspection (M2 step 7)")]
pub struct Thread {
    /// Thread id, never reused within a boot.
    pub id: u64,
    /// Name for logs and inspection.
    pub name: String,
    ctx: Arc<Context>,
    state: AtomicU8,
    sched: SpinLock<SchedInfo>,
    start: SpinLock<Option<Start>>,
    /// Owning process (`None` for kernel threads).
    pub process: Option<Arc<Process>>,
    /// The thread's own account (changes when its process moves).
    account: SpinLock<Arc<Account>>,
    /// While serving a `channel_call`: the caller's account, billed for this
    /// thread's CPU time and bound by its quota (ARCHITECTURE.md §6.3).
    donated: SpinLock<Option<Arc<Account>>>,
    /// While working for a client through its charge (`thread_bill_to`):
    /// that client's account, billed for this thread's CPU time.
    billed: SpinLock<Option<Arc<Account>>>,
    /// CPU time used, in nanoseconds.
    pub cpu_ns: AtomicU64,
    started: AtomicBool,
    /// Set by a timer that ended this thread's last wait.
    timed_out: AtomicBool,
    /// Exit code once dead.
    pub exit_code: AtomicI64,
    /// Signalled (`signal::TERMINATED`) when the thread exits.
    pub signals: crate::wait::Signals,
    idle: bool,
}

impl Thread {
    /// Whether the thread has exited.
    pub fn is_dead(&self) -> bool {
        self.state.load(Ordering::Acquire) == DEAD
    }

    /// Sets the CPUs this thread may run on (bit `i` = CPU `i`); takes effect
    /// the next time it is queued.
    pub fn set_affinity(&self, mask: u64) {
        self.sched.lock().affinity = mask;
    }

    /// The account billed for this thread now: the caller's while it serves
    /// a call, else its own.
    pub fn account(&self) -> Arc<Account> {
        if let Some(a) = self.donated.lock().as_ref() {
            return a.clone();
        }
        if let Some(a) = self.billed.lock().as_ref() {
            return a.clone();
        }
        self.account.lock().clone()
    }

    /// The account whose limits and class govern this thread now: the
    /// caller's while it serves a call, else its own. A charge
    /// (`thread_bill_to`) bills the client but does not govern the thread:
    /// a shared service (the compositor) is never held because one client
    /// used up its quota; the time still counts against that quota, and
    /// what goes over is carried into the client's next periods.
    pub fn governing(&self) -> Arc<Account> {
        if let Some(a) = self.donated.lock().as_ref() {
            return a.clone();
        }
        self.account.lock().clone()
    }

    /// Runs `f` on [`Thread::account`]'s account without taking a
    /// reference to it.
    fn with_account<R>(&self, f: impl FnOnce(&Account) -> R) -> R {
        {
            let donated = self.donated.lock();
            if let Some(a) = donated.as_ref() {
                return f(a);
            }
        }
        {
            let billed = self.billed.lock();
            if let Some(a) = billed.as_ref() {
                return f(a);
            }
        }
        f(&self.account.lock())
    }

    /// Runs `f` on [`Thread::governing`]'s account without taking a
    /// reference to it (the scheduler's checks on every wake and switch).
    fn with_governing<R>(&self, f: impl FnOnce(&Account) -> R) -> R {
        {
            let donated = self.donated.lock();
            if let Some(a) = donated.as_ref() {
                return f(a);
            }
        }
        f(&self.account.lock())
    }

    /// Bills the running thread's CPU time to `to` (a client's account)
    /// from now on, or again to its own account (`None`).
    pub fn bill_to(&self, to: Option<Arc<Account>>) {
        let c = this_cpu().lock();
        if c.current
            .as_ref()
            .is_some_and(|t| core::ptr::eq(&**t, self))
        {
            charge(self, clock::raw_tsc());
        }
        *self.billed.lock() = to;
        drop(c);
    }

    /// Bills the running thread to `caller` from now on (it started serving
    /// a call); its time so far goes to the account it was billed to.
    pub fn take_donation(&self, caller: Arc<Account>) {
        self.rebill(Some(caller));
    }

    /// Stops billing the running thread to a caller (it replied).
    pub fn end_donation(&self) {
        self.rebill(None);
    }

    fn rebill(&self, to: Option<Arc<Account>>) {
        let c = this_cpu().lock();
        if c.current
            .as_ref()
            .is_some_and(|t| core::ptr::eq(&**t, self))
        {
            charge(self, clock::raw_tsc());
        }
        *self.donated.lock() = to;
        drop(c);
    }

    /// Bills the thread to `to` from now on (with that account's weight and
    /// CPUs). If it is live, its thread count moves from `from` (which the
    /// caller has checked is its account) to `to`, which must have reserved
    /// it; returns whether it did.
    pub fn move_account(&self, from: &Account, to: &Arc<Account>) -> bool {
        {
            let mut s = self.sched.lock();
            s.weight = to.cpu_weight();
            // A reserved thread stays on its reservation's CPU.
            if s.reservation.is_none() {
                s.affinity = to.affinity();
            }
        }
        let mut account = self.account.lock();
        let live = self.is_started() && !self.is_dead();
        if live {
            from.remove(Count::Threads, 1);
        }
        *account = to.clone();
        live
    }

    /// Whether the thread has been started.
    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    /// CPU time used so far, in nanoseconds (up to its last switch or
    /// timer interrupt).
    pub fn cpu_time_ns(&self) -> u64 {
        self.cpu_ns.load(Ordering::Relaxed)
    }
}

/// What a pending timer does when it expires.
enum Expiry {
    /// Wake a sleeping thread.
    Wake(Arc<Thread>),
    /// Fire a timer object.
    Fire(Arc<crate::object::Timer>),
}

struct TimerEntry {
    deadline: u64,
    latest: u64,
    what: Expiry,
}

struct Cpu {
    online: bool,
    apic_id: u32,
    current: Option<Arc<Thread>>,
    idle: Option<Arc<Thread>>,
    queue: Vec<Arc<Thread>>,
    zombie: Option<Arc<Thread>>,
    need_resched: bool,
    /// A thread woken by a synchronous hand-off (`channel_call` and its
    /// reply): runnable, on no queue, and the thread this CPU switches to
    /// next, without choosing (the direct call path). If it may not run
    /// then, the switch queues it like any woken thread.
    direct: Option<Arc<Thread>>,
    slice_end: u64,
    timers: Vec<TimerEntry>,
    /// Interrupts (timer and wake IPIs) taken, for the wake-up statistics.
    interrupts: u64,
    /// When the timer interrupt is armed for (`u64::MAX`: not armed).
    armed: u64,
}

impl Cpu {
    const fn new() -> Self {
        Self {
            online: false,
            apic_id: 0,
            current: None,
            idle: None,
            queue: Vec::new(),
            zombie: None,
            need_resched: false,
            direct: None,
            slice_end: 0,
            timers: Vec::new(),
            interrupts: 0,
            armed: u64::MAX,
        }
    }
}

static CPUS: [SpinLock<Cpu>; MAX_CPUS] = [const { SpinLock::new(Cpu::new()) }; MAX_CPUS];
static NEXT_TID: AtomicU64 = AtomicU64::new(1);

fn this_cpu() -> &'static SpinLock<Cpu> {
    &CPUS[cpu::index()]
}

pub fn tsc_to_ns(tsc: u64) -> u64 {
    clock::interval_ns(tsc)
}

/// Converts nanoseconds to TSC ticks.
pub fn ns_to_tsc(ns: u64) -> u64 {
    clock::interval_ticks(ns)
}

/// The thread running on this CPU.
pub fn current() -> Arc<Thread> {
    this_cpu()
        .lock()
        .current
        .clone()
        .expect("scheduler not started on this CPU")
}

/// Creates and starts a kernel thread running `f`.
pub fn spawn_kernel(
    name: &str,
    f: impl FnOnce() + Send + 'static,
) -> Result<Arc<Thread>, task::OutOfMemory> {
    spawn_kernel_on(name, None, f)
}

/// [`spawn_kernel`], on the CPUs in `mask` (bit `i` = CPU `i`) if given.
pub fn spawn_kernel_on(
    name: &str,
    mask: Option<u64>,
    f: impl FnOnce() + Send + 'static,
) -> Result<Arc<Thread>, task::OutOfMemory> {
    let account = current().account();
    let t = create(name, Start::Kernel(Box::new(f)), None, account.clone())?;
    if let Some(mask) = mask {
        t.set_affinity(mask);
    }
    account.add(Count::Threads, 1);
    start(&t);
    Ok(t)
}

/// Creates a thread (not yet runnable; see [`start`]).
pub fn create(
    name: &str,
    start_with: Start,
    process: Option<Arc<Process>>,
    account: Arc<Account>,
) -> Result<Arc<Thread>, task::OutOfMemory> {
    let ctx = Arc::new(Context::new(thread_entry, 0)?);
    let weight = account.cpu_weight();
    let affinity = account.affinity();
    Ok(Arc::new(Thread {
        id: NEXT_TID.fetch_add(1, Ordering::Relaxed),
        name: String::from(name),
        ctx,
        state: AtomicU8::new(BLOCKED),
        sched: SpinLock::new(SchedInfo {
            vruntime: 0,
            weight,
            last_cpu: cpu::index(),
            affinity,
            ran_since: 0,
            reservation: None,
            as_reserved: false,
        }),
        start: SpinLock::new(Some(start_with)),
        started: AtomicBool::new(false),
        process,
        account: SpinLock::new(account),
        donated: SpinLock::new(None),
        billed: SpinLock::new(None),
        cpu_ns: AtomicU64::new(0),
        timed_out: AtomicBool::new(false),
        exit_code: AtomicI64::new(0),
        signals: crate::wait::Signals::new(),
        idle: false,
    }))
}

/// Makes a new thread runnable. Returns `false` if it was already started.
/// The caller has counted it in its account ([`Count::Threads`]).
pub fn start(thread: &Arc<Thread>) -> bool {
    if thread.start.lock().is_none() || thread.started.swap(true, Ordering::AcqRel) {
        return false;
    }
    wake(thread)
}

extern "C" fn thread_entry(_: usize) -> ! {
    reap();
    let start_with = {
        let me = current();
        // Edition 2024: the guard drops before `me`.
        me.start.lock().take()
    };
    match start_with {
        Some(Start::Kernel(f)) => {
            interrupts::enable();
            f();
            exit_current(0)
        }
        Some(Start::User { .. }) if stop_requested(&current()) => {
            let code = current().process.as_ref().map_or(-1, |p| p.exit_code());
            exit_current(code)
        }
        Some(Start::User { entry, stack, arg }) => vros_keel::user::enter(entry, stack, arg),
        None => exit_current(-1),
    }
}

/// Registers this CPU with the scheduler: the code calling this becomes the
/// CPU's first thread (`name`), and an idle thread is created. Interrupts
/// must be masked.
pub fn init_cpu(name: &str, account: Arc<Account>) -> Result<(), task::OutOfMemory> {
    let boot_ctx = Arc::new(Context::current());
    task::adopt(boot_ctx.clone());
    let me = Arc::new(Thread {
        id: NEXT_TID.fetch_add(1, Ordering::Relaxed),
        name: String::from(name),
        ctx: boot_ctx,
        state: AtomicU8::new(RUNNING),
        sched: SpinLock::new(SchedInfo {
            vruntime: 0,
            weight: NICE0,
            last_cpu: cpu::index(),
            affinity: u64::MAX,
            ran_since: clock::raw_tsc(),
            reservation: None,
            as_reserved: false,
        }),
        start: SpinLock::new(None),
        started: AtomicBool::new(true),
        process: None,
        account: SpinLock::new(account.clone()),
        donated: SpinLock::new(None),
        billed: SpinLock::new(None),
        cpu_ns: AtomicU64::new(0),
        timed_out: AtomicBool::new(false),
        exit_code: AtomicI64::new(0),
        signals: crate::wait::Signals::new(),
        idle: false,
    });
    account.add(Count::Threads, 1);
    let idle = Arc::new(Thread {
        id: NEXT_TID.fetch_add(1, Ordering::Relaxed),
        name: alloc::format!("idle{}", cpu::index()),
        ctx: Arc::new(Context::new(idle_entry, 0)?),
        state: AtomicU8::new(RUNNABLE),
        sched: SpinLock::new(SchedInfo {
            vruntime: 0,
            weight: 1,
            last_cpu: cpu::index(),
            affinity: 1 << cpu::index(),
            ran_since: 0,
            reservation: None,
            as_reserved: false,
        }),
        start: SpinLock::new(None),
        started: AtomicBool::new(true),
        process: None,
        account: SpinLock::new(account),
        donated: SpinLock::new(None),
        billed: SpinLock::new(None),
        cpu_ns: AtomicU64::new(0),
        timed_out: AtomicBool::new(false),
        exit_code: AtomicI64::new(0),
        signals: crate::wait::Signals::new(),
        idle: true,
    });
    let mut c = this_cpu().lock();
    c.online = true;
    c.apic_id = interrupts::lapic_id();
    c.current = Some(me);
    c.idle = Some(idle);
    Ok(())
}

/// Installs the timer and wake hooks and switches this CPU's timer to
/// one-shot (tickless) mode.
pub fn start_ticking() {
    interrupts::set_timer_hook(on_timer);
    interrupts::set_wake_hook(on_wake);
    interrupts::oneshot_mode();
}

extern "C" fn idle_entry(_: usize) -> ! {
    reap();
    loop {
        cpu::disable_interrupts();
        let mut work = {
            let c = this_cpu().lock();
            c.need_resched || c.queue.iter().any(|t| runnable_here(t))
        };
        if !work && let Some(t) = steal() {
            this_cpu().lock().queue.push(t);
            work = true;
        }
        if work {
            schedule();
        } else {
            cpu::wait_for_interrupt();
        }
    }
}

/// Drops the thread that exited on this CPU (its context has finished
/// switching away by the time anything else runs here).
fn reap() {
    let zombie = this_cpu().lock().zombie.take();
    drop(zombie);
}

fn runnable_here(t: &Thread) -> bool {
    !held(t, clock::raw_tsc())
}

/// Whether `t` may not run now: its account (or an ancestor) used up its
/// quota, or is paused (a thread being killed still runs, to exit).
fn held(t: &Thread, now: u64) -> bool {
    t.with_governing(|a| a.throttled(now) || (a.is_suspended() && !stop_requested(t)))
}

/// Whether `t` runs in the Background class.
fn background(t: &Thread) -> bool {
    t.with_governing(Account::is_background)
}

/// Whether a Fair (not Background) thread queued on `c` may run now.
fn fair_waiting(c: &Cpu, now: u64) -> bool {
    c.queue
        .iter()
        .any(|t| runnable_class(t, now) == Some(false))
}

/// Makes every CPU look at what it runs again soon (after a pause or a
/// class change): an interrupt to the others, a reschedule here.
pub fn kick_all() {
    let me = cpu::index();
    for (i, c) in CPUS.iter().enumerate() {
        let mut c = c.lock();
        if !c.online {
            continue;
        }
        if i == me {
            c.need_resched = true;
        } else {
            interrupts::send_wake(c.apic_id);
        }
    }
}

/// Charges the running thread for the time since it last started running.
fn charge(t: &Thread, now: u64) {
    if t.idle {
        t.sched.lock().ran_since = now;
        return;
    }
    let (ns, reserved) = {
        let mut s = t.sched.lock();
        let ticks = now.saturating_sub(s.ran_since);
        let ns = tsc_to_ns(ticks);
        s.ran_since = now;
        // Time on a reservation's budget does not count against the
        // thread's Fair share.
        let reserved = if s.as_reserved {
            s.reservation.clone().map(|r| (r, ticks))
        } else {
            s.vruntime += ns * NICE0 / s.weight;
            None
        };
        (ns, reserved)
    };
    if let Some((r, ticks)) = reserved {
        r.charge(ticks);
    }
    t.cpu_ns.fetch_add(ns, Ordering::Relaxed);
    if let Some(p) = &t.process {
        p.cpu_ns.fetch_add(ns, Ordering::Relaxed);
    }
    t.with_account(|a| a.charge_cpu(ns, now));
    if t.donated.lock().is_none()
        && let Some(client) = t.billed.lock().as_ref()
    {
        client.record_billed(&t.account.lock(), ns);
    }
}

/// Bills every running thread for its time up to now, so statistics read
/// next include it (a thread alone on a tickless CPU is otherwise charged
/// only when it next switches).
pub fn charge_running() {
    let now = clock::raw_tsc();
    for c in CPUS.iter() {
        let c = c.lock();
        if let Some(cur) = c.current.as_ref().filter(|t| !t.idle) {
            charge(cur, now);
        }
    }
}

/// The queued thread with budget left in its reservation whose period ends
/// first (EDF), with that period's end.
fn earliest_reserved(c: &Cpu, now: u64) -> Option<(usize, u64)> {
    c.queue
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            // The reservation first: most threads have none, and `held`
            // walks the account chain.
            let r = t.sched.lock().reservation.clone()?;
            if held(t, now) {
                return None;
            }
            let (left, deadline) = r.refresh(now);
            (left > 0).then_some((i, deadline))
        })
        .min_by_key(|&(_, d)| d)
}

/// Whether a queued reserved thread should take this CPU from what runs now
/// (a Fair thread, idle, or a reserved one whose period ends later).
fn reserved_preempts(c: &Cpu, now: u64) -> bool {
    let Some((_, deadline)) = earliest_reserved(c, now) else {
        return false;
    };
    match c.current.as_ref().filter(|t| !t.idle) {
        None => true,
        Some(cur) => {
            let s = cur.sched.lock();
            match (&s.reservation, s.as_reserved) {
                (Some(r), true) => deadline < r.refresh(now).1,
                _ => true,
            }
        }
    }
}

/// Picks the next thread from `c`'s queue: among threads whose account is not
/// throttled, those with `vruntime` at or below the queue average are
/// eligible, and the one with the earliest virtual deadline wins.
fn pick(c: &mut Cpu, now: u64) -> Option<Arc<Thread>> {
    // Background threads run only when no Fair thread may. Without a heap
    // allocation (this runs on every switch that has no hand-off): the
    // runnable threads' class first, then two passes over them.
    let mut fair = false;
    let mut any = false;
    for t in &c.queue {
        if let Some(background) = runnable_class(t, now) {
            any = true;
            fair |= !background;
        }
    }
    if !any {
        return None;
    }
    let candidates = || {
        c.queue.iter().enumerate().filter_map(move |(i, t)| {
            let background = runnable_class(t, now)?;
            if fair && background {
                return None;
            }
            let s = t.sched.lock();
            Some((i, s.vruntime, s.vruntime + SLICE_NS * NICE0 / s.weight))
        })
    };
    let (sum, n) = candidates().fold((0u64, 0u64), |(sum, n), (_, v, _)| (sum + v, n + 1));
    let avg = sum / n.max(1);
    let best = candidates()
        .filter(|&(_, v, _)| v <= avg)
        .min_by_key(|&(_, _, d)| d)
        .or_else(|| candidates().min_by_key(|&(_, _, d)| d))?;
    Some(c.queue.swap_remove(best.0))
}

/// `None` if `t` may not run now (see [`held`]), else whether it is in the
/// Background class: one look at its account for both.
fn runnable_class(t: &Thread, now: u64) -> Option<bool> {
    t.with_governing(|a| {
        let held = a.throttled(now) || (a.is_suspended() && !stop_requested(t));
        (!held).then(|| a.is_background())
    })
}

/// Whether the hand-off thread `t` may run on this CPU now: its affinity
/// still allows it, its account is neither out of quota nor paused, and no
/// Fair thread waits while it is in the Background class.
fn direct_may_run(c: &Cpu, t: &Thread, now: u64) -> bool {
    if t.sched.lock().affinity & (1 << cpu::index()) == 0 {
        return false;
    }
    match runnable_class(t, now) {
        None => false,
        Some(true) => !fair_waiting(c, now),
        Some(false) => true,
    }
}

/// A woken thread starts no further back than one slice behind the
/// least-advanced thread here (see [`enqueue_on`]): the same for a thread
/// that arrives by hand-off, measured against the queue and the thread it
/// takes over from.
fn floor_direct(c: &Cpu, prev: &Thread, t: &Thread) {
    let floor = c
        .queue
        .iter()
        .map(|q| q.sched.lock().vruntime)
        .chain((!prev.idle).then(|| prev.sched.lock().vruntime))
        .min();
    if let Some(floor) = floor {
        let mut s = t.sched.lock();
        s.vruntime = s.vruntime.max(floor.saturating_sub(SLICE_NS));
    }
}

/// Programs this CPU's timer for the next thing that needs it, or turns it
/// off: the end of the running thread's slice if others wait, the moment its
/// account's quota runs out, the end of a throttled account's period, or the
/// latest acceptable expiry of the earliest-expiring sleeping timer.
fn program_timer(c: &mut Cpu, now: u64) {
    let mut next = u64::MAX;
    // Once a switch is due, the running thread's slice and quota need no
    // timer: the switch happens at the next preemption point. (Re-arming for
    // a time already past would interrupt a busy kernel thread endlessly; in
    // TSC-deadline mode that is an interrupt storm.)
    let running = c.current.as_ref().filter(|t| !t.idle && !c.need_resched);
    let current_reserved = c
        .current
        .as_ref()
        .is_some_and(|t| t.sched.lock().as_reserved);
    if (!c.queue.is_empty() || c.direct.is_some() || current_reserved) && running.is_some() {
        next = next.min(c.slice_end);
    }
    if let Some(at) = running.and_then(|t| t.with_governing(|a| a.quota_check_at(now))) {
        next = next.min(at);
    }
    for t in &c.queue {
        // A queued reserved thread out of budget preempts when it refills.
        if let Some(r) = t.sched.lock().reservation.as_ref() {
            let (left, deadline) = r.refresh(now);
            if left == 0 {
                next = next.min(deadline);
            }
        }
        if let Some(at) = t.with_governing(|a| a.throttled_until(now)) {
            next = next.min(at);
        }
    }
    if let Some(latest) = c.timers.iter().map(|t| t.latest).min() {
        next = next.min(latest);
    }
    // Re-arm only to fire earlier. A timer left armed for an earlier time
    // than needed costs one spurious interrupt, after which `on_timer`
    // programs the right time; writing the deadline on every switch would
    // cost a VM exit each under KVM (synchronous IPC switches twice per
    // round trip).
    if next < c.armed {
        interrupts::arm(next);
        c.armed = next;
    }
}

/// Where a switch's time goes, for the kernel's measurements (one CPU):
/// TSC ticks summed over switches while [`profile`] is on: choosing the
/// next thread, the context switch itself, after it, and waking threads.
static PROFILING: AtomicBool = AtomicBool::new(false);
static PROFILE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static SWITCH_AT: AtomicU64 = AtomicU64::new(0);

/// Turns the switch profile on (zeroed) or off; off returns the sums in
/// nanoseconds: `[choose, switch, after, wake, switches]`.
pub fn profile(on: bool) -> [u64; 5] {
    PROFILING.store(on, Ordering::Release);
    let mut out = [0; 5];
    for (i, p) in PROFILE.iter().enumerate() {
        let v = p.swap(0, Ordering::AcqRel);
        out[i] = if i == 4 { v } else { tsc_to_ns(v) };
    }
    out
}

/// Switches to the best runnable thread on this CPU (possibly the current
/// one). The current thread must already be marked if it is blocking or
/// exiting. Returns when this thread runs again.
pub fn schedule() {
    let irq = cpu::interrupts_enabled();
    cpu::disable_interrupts();
    let profiling = PROFILING.load(Ordering::Relaxed);
    let entered = if profiling { clock::raw_tsc() } else { 0 };
    let next_ctx = {
        let now = clock::raw_tsc();
        let mut c = this_cpu().lock();
        c.need_resched = false;
        let prev = c.current.take().expect("scheduler not started on this CPU");
        charge(&prev, now);
        let mut keep_prev = false;
        match prev.state.load(Ordering::Acquire) {
            RUNNING if !prev.idle => keep_prev = true,
            BLOCKING => {
                if prev
                    .state
                    .compare_exchange(BLOCKING, BLOCKED, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    keep_prev = true; // woken before it got to sleep
                }
            }
            DEAD => c.zombie = Some(prev.clone()),
            _ => {}
        }
        let mut migrate = None;
        if keep_prev {
            prev.state.store(RUNNABLE, Ordering::Release);
            if prev.sched.lock().affinity & (1 << cpu::index()) != 0 {
                c.queue.push(prev.clone());
            } else {
                // Its affinity changed: queue it elsewhere once this lock is
                // released (the other CPU waits for the switch to finish).
                migrate = Some(prev.clone());
            }
        }
        // Reserved threads with budget left first (EDF), then the
        // hand-off, then Fair.
        let reserved = earliest_reserved(&c, now).map(|(i, _)| c.queue.swap_remove(i));
        let as_reserved = reserved.is_some();
        let mut direct = c.direct.take();
        let handed = if reserved.is_none() {
            direct.take_if(|d| direct_may_run(&c, d, now))
        } else {
            None
        };
        // A hand-off thread that may not run now is queued like any woken
        // thread, once this lock is released.
        let requeue = direct;
        // The direct call path: the caller sleeps and the server takes over
        // the rest of its slice (and the reply hands it back), so nothing
        // about the timer changes unless the new thread's account has a
        // quota to watch.
        let in_slice = handed.is_some() && !keep_prev && now < c.slice_end;
        if let Some(d) = &handed {
            floor_direct(&c, &prev, d);
        }
        let next = reserved
            .or(handed)
            .or_else(|| pick(&mut c, now))
            .or_else(|| c.idle.clone())
            .expect("no idle thread");
        next.state.store(RUNNING, Ordering::Release);
        let budget_end = {
            let mut s = next.sched.lock();
            s.last_cpu = cpu::index();
            s.ran_since = now;
            s.as_reserved = as_reserved;
            s.reservation
                .as_ref()
                .filter(|_| as_reserved)
                .map(|r| now + r.refresh(now).0)
        };
        // A reserved thread runs until its budget ends (or a reserved one
        // with an earlier deadline wakes), not for a Fair slice.
        let same_timer = in_slice && next.with_governing(|a| a.quota_check_at(now)).is_none();
        if !in_slice {
            c.slice_end = budget_end.unwrap_or(now + ns_to_tsc(SLICE_NS));
        }
        c.current = Some(next.clone());
        if !same_timer {
            program_timer(&mut c, now);
        }
        // A CPU has loaded either the kernel's space or the space of the
        // process whose thread it runs, so a dead process's page tables are
        // released once its last thread has switched away.
        match &next.process {
            Some(p) => {
                let same = prev.process.as_ref().is_some_and(|q| Arc::ptr_eq(p, q));
                if !same {
                    p.activate();
                }
            }
            None => {
                if prev.process.is_some() {
                    vros_keel::user::activate_kernel();
                }
            }
        }
        let switch = if Arc::ptr_eq(&prev, &next) {
            None
        } else {
            Some(next.ctx.clone())
        };
        drop(c);
        if let Some(t) = migrate {
            enqueue(&t);
        }
        if let Some(t) = requeue {
            enqueue(&t);
        }
        switch
    };
    if let Some(ctx) = next_ctx {
        if profiling {
            let t = clock::raw_tsc();
            PROFILE[0].fetch_add(t - entered, Ordering::Relaxed);
            PROFILE[4].fetch_add(1, Ordering::Relaxed);
            SWITCH_AT.store(t, Ordering::Relaxed);
        }
        // No `Arc<Thread>` is held here: an exiting thread never comes back.
        task::switch_to(ctx).expect("CPU has no current context");
        let resumed = PROFILING.load(Ordering::Relaxed).then(clock::raw_tsc);
        if let Some(t) = resumed {
            let at = SWITCH_AT.swap(0, Ordering::Relaxed);
            if at != 0 {
                PROFILE[1].fetch_add(t - at, Ordering::Relaxed);
            }
        }
        reap();
        if let Some(t) = resumed {
            PROFILE[2].fetch_add(clock::raw_tsc() - t, Ordering::Relaxed);
        }
    }
    if irq {
        interrupts::enable();
    }
}

/// Switches if the scheduler asked for it (end of slice, quota, a wake-up
/// that should preempt). Called on the way back to user mode.
pub fn preempt_point() {
    let due = this_cpu().lock().need_resched;
    if due {
        schedule();
    }
    let me = current();
    if stop_requested(&me) {
        let code = me.process.as_ref().map_or(-1, |p| p.exit_code());
        drop(me);
        exit_current(code);
    }
}

/// Whether `t`'s process is being killed, so `t` must not go back to user
/// mode or to sleep.
pub fn stop_requested(t: &Thread) -> bool {
    t.process.as_ref().is_some_and(|p| p.killed())
}

/// Makes `t` notice a kill soon: wakes it if it sleeps, or interrupts the
/// CPU it runs on so it passes through [`preempt_point`].
pub fn kick(t: &Arc<Thread>) {
    if wake(t) {
        return;
    }
    if t.state.load(Ordering::Acquire) == RUNNING {
        let cpu = t.sched.lock().last_cpu;
        if cpu != cpu::index() {
            let apic = CPUS[cpu].lock().apic_id;
            interrupts::send_wake(apic);
        }
    }
}

/// Marks the current thread as going to sleep. Call before releasing the
/// lock that makes it findable by a waker, then call [`schedule`]; a wake in
/// between turns the sleep into a no-op.
pub fn prepare_to_block() {
    current().state.store(BLOCKING, Ordering::Release);
}

/// Undoes [`prepare_to_block`] when the caller decides not to sleep.
pub fn cancel_block() {
    current().state.store(RUNNING, Ordering::Release);
}

/// Makes `t` runnable if it is asleep. Returns whether it was woken.
pub fn wake(t: &Arc<Thread>) -> bool {
    wake_with(t, false)
}

/// Like [`wake`], but `t` runs on this CPU at its next switch (when the
/// caller is about to block, or finishes what it is doing): the direct
/// switch that makes synchronous IPC cheap.
pub fn wake_handoff(t: &Arc<Thread>) -> bool {
    wake_with(t, true)
}

fn wake_with(t: &Arc<Thread>, handoff: bool) -> bool {
    if PROFILING.load(Ordering::Relaxed) {
        let start = clock::raw_tsc();
        let woke = wake_inner(t, handoff);
        PROFILE[3].fetch_add(clock::raw_tsc() - start, Ordering::Relaxed);
        return woke;
    }
    wake_inner(t, handoff)
}

fn wake_inner(t: &Arc<Thread>, handoff: bool) -> bool {
    loop {
        match t.state.load(Ordering::Acquire) {
            BLOCKING => {
                if t.state
                    .compare_exchange(BLOCKING, RUNNING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    return true;
                }
            }
            BLOCKED => {
                if t.state
                    .compare_exchange(BLOCKED, RUNNABLE, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    t.with_governing(Account::count_wakeup);
                    if let Some(p) = &t.process {
                        p.wakeups.fetch_add(1, Ordering::Relaxed);
                    }
                    enqueue_on(t, handoff);
                    return true;
                }
            }
            _ => return false,
        }
    }
}

/// Threads running or waiting on a CPU (its idle thread not counted).
fn load(c: &Cpu) -> usize {
    c.queue.len()
        + usize::from(c.direct.is_some())
        + usize::from(c.current.as_ref().is_some_and(|t| !t.idle))
}

/// Puts a runnable thread on a CPU's queue: the CPU it last ran on if that
/// one is free, else the least loaded CPU its affinity allows (the last one
/// on a tie, for its warm caches).
fn enqueue(t: &Arc<Thread>) {
    enqueue_on(t, false);
}

/// Queues `t`; with `handoff`, it becomes this CPU's hand-off thread
/// instead (if its affinity allows, it has no reservation and the slot is
/// free): the thread this CPU switches to next.
fn enqueue_on(t: &Arc<Thread>, handoff: bool) {
    let (last, affinity, reserved) = {
        let s = t.sched.lock();
        (s.last_cpu, s.affinity, s.reservation.is_some())
    };
    let here = cpu::index();
    if handoff && !reserved && affinity & (1 << here) != 0 {
        let mut c = CPUS[here].lock();
        if c.direct.is_none() && c.current.as_ref().is_some_and(|cur| !cur.idle) {
            c.direct = Some(t.clone());
            // The waker is expected to sleep at once (a call, or a reply
            // followed by the next receive). If it does not, the end of its
            // slice switches to `t`: the slice timer must be armed for it,
            // which costs a timer write at most once per slice.
            let now = clock::raw_tsc();
            if now >= c.slice_end {
                c.slice_end = now + ns_to_tsc(SLICE_NS);
            }
            if c.slice_end < c.armed {
                interrupts::arm(c.slice_end);
                c.armed = c.slice_end;
            }
            return;
        }
    }
    let mut best: Option<(usize, usize)> = None;
    for i in (0..MAX_CPUS).filter(|&i| affinity & (1 << i) != 0) {
        let c = CPUS[i].lock();
        if !c.online {
            continue;
        }
        let l = load(&c);
        let better = match best {
            None => true,
            Some((bl, bi)) => l < bl || (l == bl && i == last && bi != last),
        };
        if better {
            best = Some((l, i));
        }
        if l == 0 && i == last {
            break;
        }
    }
    let target = best.map_or(last, |(_, i)| i);
    let now = clock::raw_tsc();
    let (kick, apic) = {
        let mut c = CPUS[target].lock();
        // A sleeper does not keep credit from long ago: start no further back
        // than one slice behind the least-advanced thread on this CPU. The
        // running thread's vruntime counts up to now: it is only charged at
        // switches and timer interrupts, and a long stretch with interrupts
        // masked would otherwise hand the new thread that much extra credit.
        let floor = c
            .queue
            .iter()
            .map(|q| q.sched.lock().vruntime)
            .chain(c.current.iter().filter(|cur| !cur.idle).map(|cur| {
                let s = cur.sched.lock();
                s.vruntime + tsc_to_ns(now.saturating_sub(s.ran_since)) * NICE0 / s.weight
            }))
            .min();
        if let Some(floor) = floor {
            let mut s = t.sched.lock();
            s.vruntime = s.vruntime.max(floor.saturating_sub(SLICE_NS));
        }
        let was_empty = c.queue.is_empty();
        c.queue.push(t.clone());
        let idle = c.current.as_ref().is_none_or(|cur| cur.idle);
        let preempt = reserved_preempts(&c, now);
        if idle || preempt {
            c.need_resched = true;
        }
        if target == here {
            // The slice timer may now be needed.
            program_timer(&mut c, now);
        }
        (target != here && (idle || was_empty || preempt), c.apic_id)
    };
    if kick {
        interrupts::send_wake(apic);
    }
}

/// Takes a queued thread that may run here from another CPU that is busy
/// running something else, for this idle CPU.
fn steal() -> Option<Arc<Thread>> {
    let here = cpu::index();
    let now = clock::raw_tsc();
    for i in (0..MAX_CPUS).filter(|&i| i != here) {
        let mut c = CPUS[i].lock();
        if !c.online || c.current.as_ref().is_none_or(|t| t.idle) {
            continue;
        }
        let pos = c.queue.iter().position(|t| {
            !t.governing().throttled(now) && t.sched.lock().affinity & (1 << here) != 0
        });
        if let Some(pos) = pos {
            return Some(c.queue.swap_remove(pos));
        }
    }
    None
}

/// Ends the current thread with `code`. Never returns.
pub fn exit_current(code: i64) -> ! {
    {
        let me = current();
        me.exit_code.store(code, Ordering::Relaxed);
        if let Some(r) = me.sched.lock().reservation.take() {
            r.bind(false);
        }
        {
            // Under the account lock, so `move_account` sees either a live
            // thread still counted here or a dead one.
            let account = me.account.lock();
            me.state.store(DEAD, Ordering::Release);
            account.remove(Count::Threads, 1);
        }
        me.signals.set(crate::wait::signal::TERMINATED);
        if let Some(p) = &me.process {
            p.thread_exited(&me);
        }
    }
    schedule();
    unreachable!("a dead thread was resumed");
}

/// Blocks the current thread until `deadline` (TSC) or a wake, whichever is
/// first; returns `true` if the deadline passed. The wake-up may be delayed
/// by up to `slack` TSC ticks so it can share an interrupt with others.
/// The caller registers the thread wherever wakers look first, then calls
/// [`prepare_to_block`], then this.
pub fn block_until(deadline: Option<u64>, slack: u64) -> bool {
    let me = current();
    me.timed_out.store(false, Ordering::Relaxed);
    // A thread whose process is being killed does not go to sleep (the
    // killer sets the flag before waking threads, and the state was set to
    // BLOCKING before this check, so one of the two sides sees the other).
    if stop_requested(&me) {
        me.state.store(RUNNING, Ordering::Release);
        return false;
    }
    // Reserved threads wake on time: no slack (ARCHITECTURE.md §5.3).
    let slack = if me.sched.lock().reservation.is_some() {
        0
    } else {
        slack
    };
    if let Some(deadline) = deadline {
        let mut c = this_cpu().lock();
        c.timers.push(TimerEntry {
            deadline,
            latest: deadline.saturating_add(slack),
            what: Expiry::Wake(me.clone()),
        });
        let now = clock::raw_tsc();
        program_timer(&mut c, now);
    }
    // The wake-up entry lives on this CPU's list, wherever the thread
    // resumes.
    let timer_cpu = cpu::index();
    drop(me);
    schedule();
    let me = current();
    if deadline.is_some() {
        cancel_timers(&me, timer_cpu);
    }
    me.timed_out.load(Ordering::Relaxed)
}

fn cancel_timers(t: &Arc<Thread>, cpu: usize) {
    CPUS[cpu]
        .lock()
        .timers
        .retain(|e| !matches!(&e.what, Expiry::Wake(w) if Arc::ptr_eq(w, t)));
}

/// Arms timer object `timer` on this CPU to fire at TSC `deadline`, up to
/// `slack` ticks late. Cancel any earlier arming first.
pub fn arm_timer(timer: &Arc<crate::object::Timer>, deadline: u64, slack: u64) {
    let mut c = this_cpu().lock();
    c.timers.push(TimerEntry {
        deadline,
        latest: deadline.saturating_add(slack),
        what: Expiry::Fire(timer.clone()),
    });
    let now = clock::raw_tsc();
    program_timer(&mut c, now);
}

/// Removes every pending arming of `timer`.
pub fn cancel_timer(timer: &Arc<crate::object::Timer>) {
    for c in CPUS.iter() {
        let mut c = c.lock();
        if c.online {
            c.timers
                .retain(|e| !matches!(&e.what, Expiry::Fire(f) if Arc::ptr_eq(f, timer)));
        }
    }
}

/// Sleeps the current thread until TSC `deadline` (with default slack).
pub fn sleep_until(deadline: u64) {
    prepare_to_block();
    block_until(Some(deadline), ns_to_tsc(DEFAULT_SLACK_NS));
}

fn on_timer(from_user: bool) {
    let now = clock::raw_tsc();
    let mut expired = Vec::new();
    {
        let mut c = this_cpu().lock();
        c.interrupts += 1;
        // One-shot: nothing is armed once it has fired.
        c.armed = u64::MAX;
        let mut i = 0;
        while i < c.timers.len() {
            if c.timers[i].deadline <= now {
                expired.push(c.timers.swap_remove(i).what);
            } else {
                i += 1;
            }
        }
        if let Some(cur) = c.current.clone()
            && !cur.idle
        {
            charge(&cur, now);
            let others = !c.queue.is_empty() || c.direct.is_some();
            let reserved = cur.sched.lock().as_reserved;
            if ((others || reserved) && now >= c.slice_end)
                || held(&cur, now)
                || (background(&cur) && fair_waiting(&c, now))
            {
                c.need_resched = true;
            }
        }
        if reserved_preempts(&c, now) {
            c.need_resched = true;
        }
        if c.queue.iter().any(|t| !held(t, now)) && c.current.as_ref().is_none_or(|t| t.idle) {
            c.need_resched = true;
        }
        program_timer(&mut c, now);
    }
    for e in &expired {
        match e {
            Expiry::Wake(t) => {
                t.timed_out.store(true, Ordering::Relaxed);
                wake(t);
            }
            Expiry::Fire(timer) => timer.fire(),
        }
    }
    drop(expired);
    if from_user {
        preempt_point();
    }
}

fn on_wake(from_user: bool) {
    let now = clock::raw_tsc();
    {
        let mut c = this_cpu().lock();
        c.interrupts += 1;
        // Another CPU queued a thread here: run it if idle, else make sure
        // the slice timer is armed.
        if (c.current.as_ref().is_none_or(|t| t.idle) && !c.queue.is_empty())
            || reserved_preempts(&c, now)
        {
            c.need_resched = true;
        }
        // A pause, or a Fair thread queued behind a Background one.
        if let Some(cur) = c.current.clone().filter(|t| !t.idle)
            && (held(&cur, now) || (background(&cur) && fair_waiting(&c, now)))
        {
            c.need_resched = true;
        }
        program_timer(&mut c, now);
    }
    if from_user {
        preempt_point();
    }
}

/// After a device interrupt woke a thread: as after a wake IPI.
pub fn after_device_interrupt(from_user: bool) {
    on_wake(from_user);
}

/// Timer and wake interrupts taken by all CPUs so far.
pub fn interrupt_count() -> u64 {
    CPUS.iter().map(|c| c.lock().interrupts).sum()
}

/// For the kernel's measurements: nanoseconds per timer programming on
/// this CPU (`n` writes of the deadline already armed, so nothing changes).
pub fn arm_cost_ns(n: u64) -> u64 {
    let irq = cpu::interrupts_enabled();
    cpu::disable_interrupts();
    let c = this_cpu().lock();
    let start = clock::raw_tsc();
    for _ in 0..n {
        interrupts::arm(c.armed);
    }
    let ns = clock::ns_since_tsc(start) / n.max(1);
    drop(c);
    if irq {
        interrupts::enable();
    }
    ns
}

/// Gives other runnable threads on this CPU a turn.
pub fn yield_now() {
    this_cpu().lock().need_resched = true;
    schedule();
}

/// Bit mask of the CPUs registered with the scheduler.
pub fn online_mask() -> u64 {
    CPUS.iter()
        .enumerate()
        .filter(|(_, c)| c.lock().online)
        .fold(0, |m, (i, _)| m | 1 << i)
}

/// Number of CPUs registered with the scheduler.
pub fn online_count() -> usize {
    CPUS.iter().filter(|c| c.lock().online).count()
}

/// Whether CPU `i` is online.
pub fn cpu_online(i: usize) -> bool {
    i < MAX_CPUS && CPUS[i].lock().online
}

/// Runs `t` in `reservation` (pinned to its CPU), or back in the Fair
/// class with all CPUs its account allows (`None`). For the calling thread
/// it takes effect at once (it moves CPU if it has to).
pub fn reserve(t: &Arc<Thread>, reservation: Option<Arc<Reservation>>) {
    {
        let mut s = t.sched.lock();
        if let Some(old) = s.reservation.take() {
            old.bind(false);
        }
        s.as_reserved = false;
        match reservation {
            Some(r) => {
                r.bind(true);
                s.affinity = 1 << r.cpu();
                s.reservation = Some(r);
            }
            None => s.affinity = t.governing().affinity(),
        }
    }
    if Arc::ptr_eq(t, &current()) {
        schedule();
    }
}

/// The reservation `t` runs in, if any.
pub fn reservation_of(t: &Thread) -> Option<Arc<Reservation>> {
    t.sched.lock().reservation.clone()
}
