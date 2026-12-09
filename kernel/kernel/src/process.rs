//! Processes: an address space, a handle table, threads, an account, a
//! provenance record, and the record of recently denied calls
//! (ARCHITECTURE.md §5, §6.1, §7).

use crate::account::{Account, Count};
use crate::memory::{MemoryObject, Vm};
use crate::object::{Handle, HandleTable, Object};
use crate::sched::{self, Start, Thread};
use crate::wait::{Signals, signal};
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use vros_abi::{
    Denial, Error, ProcessRecord, ProvenanceRecord, REASON_MAX, cause, rights, startup, state,
};
use vros_bootinfo::BootInfo;
use vros_elf::{Elf, flags};
use vros_keel::sync::SpinLock;
use vros_keel::user::Perms;

const PAGE: u64 = 4096;
/// Where the first thread's user stack ends (exclusive) and how big it is:
/// 2 MiB, Rust's default thread stack, for std programs (demand-zero, so
/// only touched pages take RAM; the whole size is committed).
const USER_STACK_TOP: u64 = 0x0000_7FFF_FFFF_0000;
const USER_STACK_PAGES: u64 = 512;
/// The initial stack's top is up to 1 TiB below `USER_STACK_TOP` (28 bits of
/// page-granular randomness), still above every `vm_map` area.
const STACK_SLIDE_PAGES: u64 = 1 << 28;
/// Static PIEs load at a random page in this range (below `vm_map`'s), about
/// 32 bits of randomness.
const IMAGE_BASE: u64 = 0x0000_0010_0000_0000;
const IMAGE_END: u64 = 0x0000_1000_0000_0000;
/// Entries kept in each process's recent-denials ring.
pub const DENIALS_KEPT: usize = 64;
/// Largest executable `process_spawn` accepts.
pub const MAX_IMAGE: u64 = 64 << 20;
/// Rights a new process gets on its own account: it can see it, not change
/// its limits (the spawner passes `MANAGE` explicitly if it wants to).
const OWN_ACCOUNT_RIGHTS: u32 = rights::READ | rights::INSPECT | rights::WAIT | rights::DUPLICATE;
/// Rights a new process gets on its executable.
const IMAGE_RIGHTS: u32 = rights::READ
    | rights::EXECUTE
    | rights::MAP
    | rights::INSPECT
    | rights::DUPLICATE
    | rights::TRANSFER;

/// A process.
pub struct Process {
    /// Process id, never reused within a boot.
    pub pid: u64,
    /// Parent pid; 0 means "started by the kernel".
    pub parent: u64,
    /// Name, zero padded.
    pub name: [u8; 16],
    /// Kernel-stamped record of how the process came to be.
    pub provenance: ProvenanceRecord,
    image: Arc<MemoryObject>,
    /// The account; its lock also serialises the per-account counts of this
    /// process's handles and threads against `move_to`.
    account: SpinLock<Arc<Account>>,
    vm: SpinLock<Vm>,
    handles: SpinLock<HandleTable>,
    threads: SpinLock<Vec<Arc<Thread>>>,
    denials: SpinLock<VecDeque<Denial>>,
    /// Denials ever recorded (the ring keeps the last [`DENIALS_KEPT`]).
    pub denial_count: AtomicU64,
    state: AtomicU32,
    exit_code: AtomicI64,
    exit_requested: AtomicBool,
    killed: AtomicBool,
    live_threads: AtomicU64,
    /// `TERMINATED` once the last thread has exited.
    pub signals: Signals,
    /// CPU time of its threads, ns.
    pub cpu_ns: AtomicU64,
    /// Bytes of the memory objects it made that still exist.
    pub memory: Arc<AtomicU64>,
    /// Times one of its threads was woken from sleep.
    pub wakeups: AtomicU64,
}

/// The process table. A process stays listed while it runs or while
/// anyone holds a handle to it; once it has exited and the last handle is
/// closed (its parent has reaped it), it is gone.
static TABLE: SpinLock<Vec<Weak<Process>>> = SpinLock::new(Vec::new());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);

/// How a process is being started.
pub struct Origin<'a> {
    /// Parent pid (0: the kernel).
    pub parent: u64,
    /// One of the [`cause`] constants.
    pub cause: u32,
    /// The spawner's reason (a claim).
    pub reason: &'a [u8],
    /// With `cause::USER_INTENT`: the intent's id.
    pub intent: u64,
}

impl Process {
    /// The account the process belongs to.
    pub fn account(&self) -> Arc<Account> {
        self.account.lock().clone()
    }

    /// Makes the process's address space the active one on this CPU.
    pub fn activate(&self) {
        self.vm.lock().activate();
    }

    /// The process's address space, locked. Kernel copies to and from user
    /// memory go through it (the process must be the current one).
    pub fn vm(&self) -> vros_keel::sync::SpinGuard<'_, Vm> {
        self.vm.lock()
    }

    /// Whether the process has exited.
    pub fn exited(&self) -> bool {
        self.state.load(Ordering::Acquire) == state::EXITED
    }

    /// Whether the process is being killed (its threads end at their next
    /// return towards user mode).
    pub fn killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    /// The exit code (final once the process has exited).
    pub fn exit_code(&self) -> i64 {
        self.exit_code.load(Ordering::Relaxed)
    }

    /// Creates a thread in this process (not started).
    pub fn create_thread(
        self: &Arc<Self>,
        name: &str,
        entry: u64,
        stack: u64,
        arg: u64,
    ) -> Result<Arc<Thread>, Error> {
        if self.exited() || self.killed() {
            return Err(Error::InvalidArgument);
        }
        let t = sched::create(
            name,
            Start::User { entry, stack, arg },
            Some(self.clone()),
            self.account(),
        )
        .map_err(|_| Error::OutOfMemory)?;
        self.threads.lock().push(t.clone());
        Ok(t)
    }

    /// Starts a thread of this process, if the process is still running and
    /// the thread limits of its account and the account's ancestors allow.
    pub fn start_thread(&self, t: &Arc<Thread>) -> Result<(), Error> {
        let account = self.account.lock();
        account.try_add(Count::Threads, 1)?;
        // Counted before the exit check, so a concurrent last-thread exit
        // either sees this thread or has already marked the process exited.
        self.live_threads.fetch_add(1, Ordering::AcqRel);
        if self.exited() || self.killed() || !sched::start(t) {
            self.live_threads.fetch_sub(1, Ordering::AcqRel);
            account.remove(Count::Threads, 1);
            return Err(Error::InvalidArgument);
        }
        Ok(())
    }

    /// Called by the scheduler when one of the process's threads exits.
    pub fn thread_exited(&self, t: &Arc<Thread>) {
        self.threads.lock().retain(|x| !Arc::ptr_eq(x, t));
        if self.live_threads.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Without an exit request, the last thread's code is the
            // process's.
            self.request_exit(t.exit_code.load(Ordering::Relaxed));
            self.finish();
        }
    }

    fn finish(&self) {
        if self
            .state
            .compare_exchange(
                state::RUNNING,
                state::EXITED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let handles = {
            let account = self.account.lock();
            let handles = self.handles.lock().drain();
            account.remove(Count::Handles, handles.len() as u64);
            account.remove(Count::Processes, 1);
            handles
        };
        drop(handles);
        let threads = core::mem::take(&mut *self.threads.lock());
        drop(threads);
        self.vm.lock().clear();
        crate::kprintln!(
            "kernel: {} (pid {}) exited (code {}) at {} ms",
            self.name_str(),
            self.pid,
            self.exit_code(),
            vros_keel::clock::now_ns() / 1_000_000
        );
        self.signals.set(signal::TERMINATED);
    }

    /// Ends a process that never started a thread, releasing what it holds.
    pub fn abandon(&self) {
        self.kill(-1);
        if self.live_threads.load(Ordering::Acquire) == 0 {
            self.finish();
        }
    }

    /// Records the exit code the process asked for (the first request wins).
    fn request_exit(&self, code: i64) {
        if !self.exit_requested.swap(true, Ordering::AcqRel) {
            self.exit_code.store(code, Ordering::Relaxed);
        }
    }

    /// Ends every thread of the process with exit `code` (unless an exit
    /// code was already set). Threads in user mode are interrupted, sleeping
    /// ones woken; each ends on its way back to user mode. Returns at once.
    pub fn kill(&self, code: i64) {
        self.request_exit(code);
        self.killed.store(true, Ordering::SeqCst);
        let threads = self.threads.lock().clone();
        for t in threads.iter().filter(|t| t.is_started()) {
            sched::kick(t);
        }
    }

    /// Moves the process (its threads, handle and process counts) to
    /// `target`, if the limits of `target` and its ancestors allow. Memory
    /// objects stay charged to the account that created them.
    pub fn move_to(&self, target: &Arc<Account>) -> Result<(), Error> {
        let mut account = self.account.lock();
        if Arc::ptr_eq(&account, target) {
            return Ok(());
        }
        if self.exited() {
            return Err(Error::InvalidArgument);
        }
        // CPU time used so far belongs to the old account.
        sched::charge_running();
        let threads = self.threads.lock().clone();
        let live = threads
            .iter()
            .filter(|t| t.is_started() && !t.is_dead())
            .count() as u64;
        let handles = self.handles.lock().len() as u64;
        target.try_add(Count::Processes, 1)?;
        if let Err(e) = target.try_add(Count::Handles, handles) {
            target.remove(Count::Processes, 1);
            return Err(e);
        }
        if let Err(e) = target.try_add(Count::Threads, live) {
            target.remove(Count::Processes, 1);
            target.remove(Count::Handles, handles);
            return Err(e);
        }
        account.remove(Count::Processes, 1);
        account.remove(Count::Handles, handles);
        // Thread counts move one by one, each under the thread's own account
        // lock, which exiting threads also take.
        let mut moved = 0;
        for t in &threads {
            if t.move_account(&account, target) {
                moved += 1;
            }
        }
        target.remove(Count::Threads, live.saturating_sub(moved));
        *account = target.clone();
        Ok(())
    }

    /// Adds a handle to `object` with `rights`.
    pub fn add_handle(&self, object: Object, rights: u32) -> Result<u32, Error> {
        let account = self.account.lock();
        let mut table = self.handles.lock();
        account.try_add(Count::Handles, 1)?;
        match table.insert(Handle { object, rights }) {
            Ok(h) => Ok(h),
            Err(e) => {
                account.remove(Count::Handles, 1);
                Err(e)
            }
        }
    }

    /// Removes a handle, returning it (to be dropped outside any lock).
    pub fn take_handle(&self, value: u32) -> Option<Handle> {
        let account = self.account.lock();
        let h = self.handles.lock().remove(value);
        if h.is_some() {
            account.remove(Count::Handles, 1);
        }
        h
    }

    /// The handle with this value, if any.
    pub fn handle(&self, value: u32) -> Option<Handle> {
        self.handles.lock().get(value).cloned()
    }

    /// Gives a new process its start-up handles (`vros_abi::startup`).
    fn add_startup_handles(self: &Arc<Self>, account_rights: u32) -> Result<(), Error> {
        let me = self.add_handle(Object::Process(self.clone()), rights::ALL)?;
        let account = self.add_handle(Object::Account(self.account()), account_rights)?;
        let image = self.add_handle(Object::Memory(self.image.clone()), IMAGE_RIGHTS)?;
        debug_assert_eq!(
            (me, account, image),
            (startup::PROCESS, startup::ACCOUNT, startup::IMAGE)
        );
        Ok(())
    }

    /// Appends to the recent-denials ring.
    pub fn record_denial(&self, d: Denial) {
        self.denial_count.fetch_add(1, Ordering::Relaxed);
        let mut ring = self.denials.lock();
        if ring.len() == DENIALS_KEPT {
            ring.pop_front();
        }
        ring.push_back(d);
    }

    /// The recent-denials ring, oldest first.
    pub fn denials(&self) -> Vec<Denial> {
        self.denials.lock().iter().copied().collect()
    }

    /// This process as an ABI record.
    pub fn record(&self) -> ProcessRecord {
        ProcessRecord {
            pid: self.pid,
            parent: self.parent,
            account: self.account().id,
            exit_code: self.exit_code(),
            state: self.state.load(Ordering::Acquire),
            cpl: 3,
            name: self.name,
            cause: self.provenance.cause,
            cpu_ns: self.cpu_ns.load(Ordering::Relaxed),
            memory: self.memory.load(Ordering::Relaxed),
            wakeups: self.wakeups.load(Ordering::Relaxed),
        }
    }
}

/// Builds a process from the first `len` bytes of `image` (an ELF
/// executable), in `account`, and creates its first thread (not started)
/// with `arg` in `rdi`. Returns the process and the thread.
pub fn create(
    name: &[u8],
    image: Arc<MemoryObject>,
    len: u64,
    account: &Arc<Account>,
    origin: &Origin<'_>,
    arg: u64,
) -> Result<(Arc<Process>, Arc<Thread>), Error> {
    if len > MAX_IMAGE || len > image.size() {
        return Err(Error::InvalidArgument);
    }
    // A failed heap allocation must be an error, not a kernel panic.
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len as usize)
        .map_err(|_| Error::OutOfMemory)?;
    bytes.resize(len as usize, 0);
    image.read(0, &mut bytes)?;
    let elf = Elf::parse(&bytes).map_err(|_| Error::InvalidArgument)?;
    let mut vm = Vm::new()?;
    // A static PIE goes to a random page-aligned base (ARCHITECTURE.md
    // §4.2); a fixed-address executable where it was linked.
    let (lo, hi) = elf.span().map_err(|_| Error::InvalidArgument)?;
    let base = if elf.pie {
        let lo = lo & !(PAGE - 1);
        let room = (IMAGE_END - IMAGE_BASE)
            .checked_sub(hi - lo)
            .ok_or(Error::InvalidArgument)?;
        (IMAGE_BASE + crate::random::below(room / PAGE) * PAGE).wrapping_sub(lo)
    } else {
        0
    };
    let mut loaded: Vec<(u64, u64, Arc<MemoryObject>)> = Vec::new();
    for seg in elf.segments() {
        let seg = seg.map_err(|_| Error::InvalidArgument)?;
        let vaddr = seg.vaddr.checked_add(base).ok_or(Error::InvalidArgument)?;
        let start = vaddr & !(PAGE - 1);
        let end = vaddr
            .checked_add(seg.mem_size)
            .and_then(|e| e.checked_next_multiple_of(PAGE))
            .ok_or(Error::InvalidArgument)?;
        let perms = Perms {
            write: seg.flags & flags::W != 0,
            exec: seg.flags & flags::X != 0,
        };
        let mo = MemoryObject::new(account.clone(), end - start)?;
        mo.write(vaddr - start, seg.data)?;
        vm.map(mo.clone(), 0, end - start, perms, perms, Some(start))?;
        loaded.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        loaded.push((start, end, mo));
    }
    // Relocations are applied to the segments' memory before any thread
    // runs, read-only segments included.
    let relocations = elf.relocations().map_err(|_| Error::InvalidArgument)?;
    for r in relocations {
        let at = r.offset.wrapping_add(base);
        let (start, _, mo) = loaded
            .iter()
            .find(|(s, e, _)| *s <= at && at.checked_add(8).is_some_and(|x| x <= *e))
            .ok_or(Error::InvalidArgument)?;
        mo.write(at - start, &r.addend.wrapping_add(base).to_le_bytes())?;
    }
    drop(loaded);
    // The stack ends at a random page below the top of the user half.
    let stack_top = USER_STACK_TOP - crate::random::below(STACK_SLIDE_PAGES) * PAGE;
    let stack_base = stack_top - USER_STACK_PAGES * PAGE;
    let rw = Perms {
        write: true,
        exec: false,
    };
    let stack = MemoryObject::new(account.clone(), USER_STACK_PAGES * PAGE)?;
    vm.map(stack, 0, USER_STACK_PAGES * PAGE, rw, rw, Some(stack_base))?;
    let entry = elf.entry.wrapping_add(base);

    account.try_add(Count::Processes, 1)?;
    let mut padded = [0; 16];
    let n = name.len().min(16);
    padded[..n].copy_from_slice(&name[..n]);
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let mut reason = [0; REASON_MAX];
    let reason_len = origin.reason.len().min(REASON_MAX);
    reason[..reason_len].copy_from_slice(&origin.reason[..reason_len]);
    let p = Arc::new(Process {
        pid,
        parent: origin.parent,
        name: padded,
        provenance: ProvenanceRecord {
            pid,
            parent: origin.parent,
            account: account.id,
            image: vros_blake3::hash(&bytes),
            image_len: len,
            started_ns: vros_keel::clock::now_ns(),
            cause: origin.cause,
            reason_len: reason_len as u32,
            reason,
            intent: origin.intent,
        },
        image,
        account: SpinLock::new(account.clone()),
        vm: SpinLock::new(vm),
        handles: SpinLock::new(HandleTable::new()),
        threads: SpinLock::new(Vec::new()),
        denials: SpinLock::new(VecDeque::new()),
        denial_count: AtomicU64::new(0),
        state: AtomicU32::new(state::RUNNING),
        exit_code: AtomicI64::new(0),
        exit_requested: AtomicBool::new(false),
        killed: AtomicBool::new(false),
        live_threads: AtomicU64::new(0),
        signals: Signals::new(),
        cpu_ns: AtomicU64::new(0),
        memory: Arc::new(AtomicU64::new(0)),
        wakeups: AtomicU64::new(0),
    });
    let account_rights = if origin.cause == cause::BOOT {
        rights::ALL
    } else {
        OWN_ACCOUNT_RIGHTS
    };
    let made = p.add_startup_handles(account_rights).and_then(|()| {
        // Process entry ABI: rsp ≡ 8 (mod 16) at the entry point, as if it
        // had been called, so `_start` can be an ordinary `extern "C"` fn.
        p.create_thread(p.name_str(), entry, stack_top - 8, arg)
    });
    match made {
        Ok(t) => {
            let mut table = TABLE.lock();
            table.retain(|w| w.strong_count() > 0);
            table.push(Arc::downgrade(&p));
            Ok((p, t))
        }
        Err(e) => {
            p.abandon();
            Err(e)
        }
    }
}

impl Process {
    fn name_str(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(16);
        core::str::from_utf8(&self.name[..len]).unwrap_or("?")
    }
}

/// Loads the `init` image the bootloader provided into a new process under
/// `account` and returns the process and its first thread (not started).
pub fn load_init(
    info: &BootInfo,
    account: &Arc<Account>,
) -> Result<(Arc<Process>, Arc<Thread>), &'static str> {
    let file = vros_keel::user::boot_file(info, info.init_phys, info.init_len)
        .ok_or("init image is not in boot memory")?;
    let image = MemoryObject::new(account.clone(), file.len() as u64)
        .map_err(|_| "no memory for init's image")?;
    image
        .write(0, file)
        .map_err(|_| "cannot copy init's image")?;
    let origin = Origin {
        parent: 0,
        cause: cause::BOOT,
        reason: b"first user process",
        intent: 0,
    };
    // Test images may ask init to measure the idle system, the soak image
    // to report memory each minute.
    let mut arg = 0;
    if info.flags & vros_bootinfo::FLAG_IDLE_CHECK != 0 {
        arg |= vros_abi::init_arg::IDLE_CHECK;
    }
    if info.flags & vros_bootinfo::FLAG_SOAK != 0 {
        arg |= vros_abi::init_arg::SOAK;
    }
    let (p, t) =
        create(b"init", image, file.len() as u64, account, &origin, arg).map_err(|e| match e {
            Error::InvalidArgument => {
                "init is not a valid ELF executable (or a segment overlaps, is W+X or out of range)"
            }
            Error::OutOfMemory => "out of memory loading init",
            _ => "cannot start init",
        })?;
    // All of PCI configuration space, as init's handle `startup::PCI_ROOT`.
    let pci = crate::pci::root().ok_or("PCI is not set up")?;
    let pci = Object::PciRoot(pci);
    let rights = crate::object::default_rights(&pci);
    if p.add_handle(pci, rights) != Ok(startup::PCI_ROOT) {
        return Err("cannot give init the PCI root");
    }
    // The right to make CPU reservations, as `startup::SCHED_CONTROL`.
    let control = Object::SchedControl(Arc::new(crate::reserve::SchedControl));
    let rights = crate::object::default_rights(&control);
    if p.add_handle(control, rights) != Ok(startup::SCHED_CONTROL) {
        return Err("cannot give init the scheduling control");
    }
    // The right to mint intents, as `startup::INTENT_MINT`.
    let mint = Object::IntentMint(Arc::new(crate::intent::IntentMint));
    let rights = crate::object::default_rights(&mint);
    if p.add_handle(mint, rights) != Ok(startup::INTENT_MINT) {
        return Err("cannot give init the intent mint");
    }
    // The right to make memory executable, as `startup::EXEC_GRANT`.
    let grant = Object::ExecGrant(Arc::new(crate::exec_grant::ExecGrant));
    let rights = crate::object::default_rights(&grant);
    if p.add_handle(grant, rights) != Ok(startup::EXEC_GRANT) {
        return Err("cannot give init the exec grant");
    }
    // The boot archive, read-only, as init's handle `startup::BOOT_ARCHIVE`.
    if info.archive_len != 0 {
        let bytes = vros_keel::user::boot_file(info, info.archive_phys, info.archive_len)
            .ok_or("the boot archive is not in boot memory")?;
        let archive = MemoryObject::new(account.clone(), bytes.len() as u64)
            .map_err(|_| "no memory for the boot archive")?;
        archive
            .write(0, bytes)
            .map_err(|_| "cannot copy the boot archive")?;
        // EXECUTE: programs in it may be run (copies made with `mo_copy`
        // inherit it); nobody may write it.
        let rights = rights::READ
            | rights::MAP
            | rights::EXECUTE
            | rights::INSPECT
            | rights::TRANSFER
            | rights::DUPLICATE;
        if p.add_handle(Object::Memory(archive), rights) != Ok(startup::BOOT_ARCHIVE) {
            return Err("cannot give init the boot archive");
        }
    }
    Ok((p, t))
}

/// Snapshot of the process table as ABI records, for processes whose
/// account is `within` or below it.
pub fn records(within: &Account) -> Vec<ProcessRecord> {
    let table: Vec<Arc<Process>> = TABLE.lock().iter().filter_map(Weak::upgrade).collect();
    table
        .iter()
        .filter(|p| p.account().is_within(within))
        .map(|p| p.record())
        .collect()
}

/// The accounts from `within` down to every live process in its subtree,
/// each once, parents before children.
pub fn accounts(within: &Account) -> Vec<vros_abi::AccountStats> {
    let table: Vec<Arc<Process>> = TABLE.lock().iter().filter_map(Weak::upgrade).collect();
    let mut out: Vec<vros_abi::AccountStats> = Vec::new();
    for p in table.iter().filter(|p| !p.exited()) {
        let account = p.account();
        if !account.is_within(within) {
            continue;
        }
        // The chain up to `within`, then added top down.
        let mut chain: Vec<vros_abi::AccountStats> = Vec::new();
        for a in account.chain() {
            chain.push(a.stats());
            if a.id == within.id {
                break;
            }
        }
        for a in chain.into_iter().rev() {
            if !out.iter().any(|o| o.id == a.id) {
                out.push(a);
            }
        }
    }
    out
}

/// Kills every process in `within`'s subtree that has not exited, except
/// `spare` (the caller); returns how many.
pub fn kill_within(within: &Account, code: i64, spare: &Process) -> usize {
    let table: Vec<Arc<Process>> = TABLE.lock().iter().filter_map(Weak::upgrade).collect();
    let mut n = 0;
    for p in table.iter().filter(|p| p.account().is_within(within)) {
        if core::ptr::eq(&**p, spare) || p.exited() {
            continue;
        }
        p.kill(code);
        n += 1;
    }
    n
}

/// The provenance of every process in `within`'s subtree.
pub fn provenances(within: &Account) -> Vec<ProvenanceRecord> {
    let table: Vec<Arc<Process>> = TABLE.lock().iter().filter_map(Weak::upgrade).collect();
    table
        .iter()
        .filter(|p| p.account().is_within(within))
        .map(|p| p.provenance)
        .collect()
}

/// Names of the exceptions user code can raise, for the kill message.
fn exception_name(vector: u8) -> &'static str {
    match vector {
        0 => "divide error",
        3 => "breakpoint",
        6 => "invalid opcode",
        13 => "general protection fault",
        14 => "page fault",
        17 => "alignment check",
        19 => "SIMD exception",
        _ => "exception",
    }
}

/// Handles an exception raised by user code: brings in a demand-zero page
/// if the access is allowed, otherwise ends the faulting thread with code
/// `-1000 - vector` (its process keeps running if it has other threads;
/// there is no user-level exception handling yet).
pub fn on_user_fault(f: vros_keel::interrupts::UserFault) {
    let t = sched::current();
    let Some(p) = t.process.clone() else {
        // Kernel threads never run user code.
        sched::exit_current(-1);
    };
    if f.vector == 14 && f.error & 1 == 0 {
        let write = f.error & 2 != 0;
        let exec = f.error & 16 != 0;
        if p.vm().fault(f.addr, write, exec) {
            return;
        }
    }
    crate::kprintln!(
        "kernel: {} (pid {}) thread {}: {} at rip {:#x} (address {:#x}, error {:#x}); thread ended",
        p.record().name_str(),
        p.pid,
        t.id,
        exception_name(f.vector),
        f.rip,
        f.addr,
        f.error
    );
    let code = -i64::from(f.vector) - 1000;
    drop((t, p));
    vros_keel::interrupts::enable();
    sched::exit_current(code)
}
