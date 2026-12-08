//! Processes: an address space, a handle table, threads, an account, and the
//! record of recently denied calls (ARCHITECTURE.md §5, §6.1, §7).

use crate::account::Account;
use crate::memory::{MemoryObject, Vm};
use crate::object::{Handle, HandleTable, Object};
use crate::sched::{self, Start, Thread};
use crate::wait::{Signals, signal};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use vros_abi::{Denial, Error, ProcessRecord, rights, startup, state};
use vros_bootinfo::BootInfo;
use vros_elf::{Elf, flags};
use vros_keel::sync::SpinLock;
use vros_keel::user::Perms;

/// Where the first thread's user stack ends (exclusive) and how big it is.
const USER_STACK_TOP: u64 = 0x0000_7FFF_FFFF_0000;
const USER_STACK_PAGES: u64 = 16;
/// Entries kept in each process's recent-denials ring.
pub const DENIALS_KEPT: usize = 64;

/// A process.
pub struct Process {
    /// Process id, never reused within a boot.
    pub pid: u64,
    /// Parent pid; 0 means "started by the kernel".
    pub parent: u64,
    /// Name, zero padded.
    pub name: [u8; 16],
    account: SpinLock<Arc<Account>>,
    vm: SpinLock<Vm>,
    handles: SpinLock<HandleTable>,
    denials: SpinLock<VecDeque<Denial>>,
    /// Denials ever recorded (the ring keeps the last [`DENIALS_KEPT`]).
    pub denial_count: AtomicU64,
    state: AtomicU32,
    exit_code: AtomicI64,
    exit_requested: core::sync::atomic::AtomicBool,
    live_threads: AtomicU64,
    /// `TERMINATED` once the last thread has exited.
    pub signals: Signals,
}

static TABLE: SpinLock<Vec<Arc<Process>>> = SpinLock::new(Vec::new());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);

impl Process {
    fn new(name: &str, parent: u64, account: Arc<Account>, vm: Vm) -> Arc<Self> {
        let mut padded = [0; 16];
        let n = name.len().min(16);
        padded[..n].copy_from_slice(&name.as_bytes()[..n]);
        account.processes.fetch_add(1, Ordering::Relaxed);
        let p = Arc::new(Self {
            pid: NEXT_PID.fetch_add(1, Ordering::Relaxed),
            parent,
            name: padded,
            account: SpinLock::new(account),
            vm: SpinLock::new(vm),
            handles: SpinLock::new(HandleTable::new()),
            denials: SpinLock::new(VecDeque::new()),
            denial_count: AtomicU64::new(0),
            state: AtomicU32::new(state::RUNNING),
            exit_code: AtomicI64::new(0),
            exit_requested: core::sync::atomic::AtomicBool::new(false),
            live_threads: AtomicU64::new(0),
            signals: Signals::new(),
        });
        TABLE.lock().push(p.clone());
        p
    }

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

    /// Creates a thread in this process (not started).
    pub fn create_thread(
        self: &Arc<Self>,
        name: &str,
        entry: u64,
        stack: u64,
        arg: u64,
    ) -> Result<Arc<Thread>, Error> {
        if self.exited() {
            return Err(Error::InvalidArgument);
        }
        let t = sched::create(
            name,
            Start::User { entry, stack, arg },
            Some(self.clone()),
            self.account(),
        )
        .map_err(|_| Error::OutOfMemory)?;
        Ok(t)
    }

    /// Starts a thread of this process, if the process is still running and
    /// the account's thread limit allows.
    pub fn start_thread(&self, t: &Arc<Thread>) -> Result<(), Error> {
        let account = self.account();
        let limit = account.limits().threads;
        if limit != 0 && account.threads.load(Ordering::Relaxed) >= limit {
            return Err(Error::LimitReached);
        }
        // Counted before the exit check, so a concurrent last-thread exit
        // either sees this thread or has already marked the process exited.
        self.live_threads.fetch_add(1, Ordering::AcqRel);
        if self.exited() {
            self.live_threads.fetch_sub(1, Ordering::AcqRel);
            return Err(Error::InvalidArgument);
        }
        if !sched::start(t) {
            self.live_threads.fetch_sub(1, Ordering::AcqRel);
            return Err(Error::InvalidArgument);
        }
        Ok(())
    }

    /// Called by the scheduler when one of the process's threads exits.
    pub fn thread_exited(&self, t: &Arc<Thread>) {
        if self.live_threads.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.finish(t.exit_code.load(Ordering::Relaxed));
        }
    }

    fn finish(&self, code: i64) {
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
        if !self.exit_requested.load(Ordering::Acquire) {
            self.exit_code.store(code, Ordering::Relaxed);
        }
        let handles = self.handles.lock().drain();
        drop(handles);
        self.vm.lock().clear();
        self.account().processes.fetch_sub(1, Ordering::Relaxed);
        self.signals.set(signal::TERMINATED);
    }

    /// Records the exit code the process asked for; the process ends when
    /// its last thread does.
    pub fn set_exit_code(&self, code: i64) {
        self.exit_code.store(code, Ordering::Relaxed);
        self.exit_requested.store(true, Ordering::Release);
    }

    /// Adds a handle to `object` with `rights`.
    pub fn add_handle(&self, object: Object, rights: u32) -> Result<u32, Error> {
        let account = self.account();
        let limit = account.limits().handles;
        let mut table = self.handles.lock();
        if limit != 0 && account.handles.load(Ordering::Relaxed) >= limit {
            return Err(Error::LimitReached);
        }
        let h = table.insert(Handle { object, rights })?;
        account.handles.fetch_add(1, Ordering::Relaxed);
        Ok(h)
    }

    /// Removes a handle, returning it (to be dropped outside any lock).
    pub fn take_handle(&self, value: u32) -> Option<Handle> {
        let h = self.handles.lock().remove(value);
        if h.is_some() {
            self.account().handles.fetch_sub(1, Ordering::Relaxed);
        }
        h
    }

    /// The handle with this value, if any.
    pub fn handle(&self, value: u32) -> Option<Handle> {
        self.handles.lock().get(value).cloned()
    }

    /// Gives a new process its start-up handles (`vros_abi::startup`): itself
    /// and its account.
    fn add_startup_handles(self: &Arc<Self>) -> Result<(), Error> {
        let me = self.add_handle(Object::Process(self.clone()), rights::ALL)?;
        let account = self.add_handle(Object::Account(self.account()), rights::ALL)?;
        debug_assert_eq!((me, account), (startup::PROCESS, startup::ACCOUNT));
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
            state: self.state.load(Ordering::Acquire),
            cpl: 3,
            name: self.name,
        }
    }
}

/// Loads the `init` image the bootloader provided into a new process under
/// `account` and returns the process and its first thread (not started).
pub fn load_init(
    info: &BootInfo,
    account: Arc<Account>,
) -> Result<(Arc<Process>, Arc<Thread>), &'static str> {
    let image = vros_keel::user::boot_file(info, info.init_phys, info.init_len)
        .ok_or("init image is not in boot memory")?;
    let elf = Elf::parse(image).map_err(|_| "init is not a valid ELF executable")?;
    let mut vm = Vm::new().map_err(|_| "out of memory")?;
    let fail = |_| "init segment cannot be loaded (overlap, W+X, bad address, or out of memory)";
    for seg in elf.segments() {
        let seg = seg.map_err(|_| "init has a malformed segment")?;
        let start = seg.vaddr & !0xFFF;
        let end = (seg.vaddr + seg.mem_size).next_multiple_of(4096);
        let perms = Perms {
            write: seg.flags & flags::W != 0,
            exec: seg.flags & flags::X != 0,
        };
        let mo = MemoryObject::new(account.clone(), end - start).map_err(fail)?;
        mo.write(seg.vaddr - start, seg.data).map_err(fail)?;
        vm.map(mo, 0, end - start, perms, perms, Some(start))
            .map_err(fail)?;
    }
    let stack_base = USER_STACK_TOP - USER_STACK_PAGES * 4096;
    let rw = Perms {
        write: true,
        exec: false,
    };
    let stack = MemoryObject::new(account.clone(), USER_STACK_PAGES * 4096)
        .map_err(|_| "no memory for init's stack")?;
    vm.map(stack, 0, USER_STACK_PAGES * 4096, rw, rw, Some(stack_base))
        .map_err(|_| "cannot map init's stack")?;
    let p = Process::new("init", 0, account, vm);
    // Process entry ABI: rsp ≡ 8 (mod 16) at the entry point, as if it had
    // been called, so `_start` can be an ordinary `extern "C"` function.
    let t = p
        .create_thread("init", elf.entry, USER_STACK_TOP - 8, 0)
        .map_err(|_| "out of memory")?;
    p.add_startup_handles()
        .map_err(|_| "cannot create init's handles")?;
    Ok((p, t))
}

/// Snapshot of the process table as ABI records.
pub fn records() -> Vec<ProcessRecord> {
    TABLE.lock().iter().map(|p| p.record()).collect()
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
/// if the access is allowed, otherwise ends the thread (`process_kill` of
/// the whole process arrives with M2 step 7).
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
    p.set_exit_code(code);
    drop((t, p));
    vros_keel::interrupts::enable();
    sched::exit_current(code)
}
