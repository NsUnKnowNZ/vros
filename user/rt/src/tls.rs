//! Thread-local storage by keys (the model std uses on Motor OS and Windows):
//! each thread installs a [`Block`] of per-key slots, found through the
//! thread pointer (FS base, set with `thread_set_pointer`), and keys are
//! handed out process-wide with an optional destructor each.

use crate::Error;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Keys a process can create.
pub const KEYS: usize = 256;

/// A thread-local key.
pub type Key = usize;

/// Destructor run at thread exit for a key's non-null value.
pub type Destructor = unsafe extern "C" fn(*mut u8);

/// One thread's slots. The first word points at the block itself, so the
/// block is found with one load through FS.
#[repr(C)]
pub struct Block {
    this: UnsafeCell<usize>,
    claimed: core::sync::atomic::AtomicBool,
    values: [UnsafeCell<usize>; KEYS],
}

// SAFETY: a block is only touched by the thread that installed it (through
// its own FS base); `Sync` only lets it live in a `static` (the main
// thread's block) or another thread's memory.
unsafe impl Sync for Block {}

impl Block {
    /// An empty block.
    pub const fn new() -> Self {
        Self {
            this: UnsafeCell::new(0),
            claimed: core::sync::atomic::AtomicBool::new(false),
            values: [const { UnsafeCell::new(0) }; KEYS],
        }
    }
}

impl Default for Block {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for Block {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Block { .. }")
    }
}

static NEXT_KEY: AtomicUsize = AtomicUsize::new(0);
static DESTRUCTORS: [AtomicUsize; KEYS] = [const { AtomicUsize::new(0) }; KEYS];

/// Makes a static block the calling thread's TLS block. Fails with
/// `InvalidArgument` if some thread has used this block before (a static
/// block serves one thread, ever).
pub fn install_static(block: &'static Block) -> Result<(), Error> {
    if block.claimed.swap(true, Ordering::AcqRel) {
        return Err(Error::InvalidArgument);
    }
    // SAFETY: the block is static and, as just claimed, used by this thread
    // only.
    unsafe { install(block) }
}

/// Makes `block` the calling thread's TLS block.
///
/// # Safety
/// `block` must stay valid, and not be installed by any other thread, until
/// this thread has run [`run_destructors`] for the last time and exited.
pub unsafe fn install(block: *const Block) -> Result<(), Error> {
    // SAFETY: the caller guarantees the block is live and ours alone.
    let b = unsafe { &*block };
    // SAFETY: as above: no other thread touches this block.
    unsafe { *b.this.get() = block as usize };
    crate::sys::thread_set_pointer(block as usize)
}

fn block() -> &'static Block {
    let this: usize;
    // SAFETY: every thread that uses TLS installed a block first (the entry
    // points do so before any user code), so FS:0 is that block's first
    // word, which holds the block's address.
    unsafe {
        core::arch::asm!("mov {}, fs:[0]", out(reg) this, options(nostack, readonly, preserves_flags))
    };
    // SAFETY: as above; the block outlives every use by this thread
    // (`install`'s contract), which is all `'static` is used for here.
    unsafe { &*(this as *const Block) }
}

/// A new key, or `None` when all [`KEYS`] are taken (keys are not reused).
pub fn create(destructor: Option<Destructor>) -> Option<Key> {
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    if key >= KEYS {
        return None;
    }
    DESTRUCTORS[key].store(destructor.map_or(0, |d| d as usize), Ordering::Release);
    Some(key)
}

/// Forgets a key's destructor (its slots stay unused).
pub fn destroy(key: Key) {
    if let Some(d) = DESTRUCTORS.get(key) {
        d.store(0, Ordering::Release);
    }
}

/// This thread's value for `key` (null if never set).
pub fn get(key: Key) -> *mut u8 {
    // SAFETY: the block is this thread's (see `block`), and only this thread
    // reads or writes its slots.
    block().values.get(key).map_or(0, |v| unsafe { *v.get() }) as *mut u8
}

/// Sets this thread's value for `key`.
pub fn set(key: Key, value: *mut u8) {
    if let Some(v) = block().values.get(key) {
        // SAFETY: as in `get`.
        unsafe { *v.get() = value as usize };
    }
}

/// Runs the destructors of this thread's non-null values, as threads do on
/// exit; repeats while destructors set new values (at most four rounds).
pub fn run_destructors() {
    for _ in 0..4 {
        let mut ran = false;
        let keys = NEXT_KEY.load(Ordering::Acquire).min(KEYS);
        for (key, destructor) in DESTRUCTORS.iter().enumerate().take(keys) {
            let d = destructor.load(Ordering::Acquire);
            let value = get(key);
            if d != 0 && !value.is_null() {
                set(key, core::ptr::null_mut());
                // SAFETY: `d` was stored from a `Destructor` in `create`; the
                // value was set by this thread for this key, as the
                // destructor expects.
                let d = unsafe { core::mem::transmute::<usize, Destructor>(d) };
                // SAFETY: as above.
                unsafe { d(value) };
                ran = true;
            }
        }
        if !ran {
            return;
        }
    }
}
