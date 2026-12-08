//! Thread-local storage (`vros_rt::tls`, `thread_set_pointer`).

use crate::{Outcome, ms_from_now, ok_or, stack};
use core::sync::atomic::{AtomicUsize, Ordering};
use vros_rt::sys;
use vros_rt::tls::{self, Block};
use vros_rt::{Error, signal};

static FREED: AtomicUsize = AtomicUsize::new(0);
static THREAD_BLOCK: Block = Block::new();
static SEEN: AtomicUsize = AtomicUsize::new(0);

extern "C" fn count_free(value: *mut u8) {
    FREED.fetch_add(value as usize, Ordering::SeqCst);
}

extern "C" fn other_thread(key: usize) -> ! {
    let ok = tls::install_static(&THREAD_BLOCK).is_ok() && tls::get(key).is_null() && {
        tls::set(key, 40 as *mut u8);
        tls::get(key) as usize == 40
    };
    SEEN.store(if ok { 1 } else { 2 }, Ordering::SeqCst);
    // A thread's exit path runs the destructors of its values.
    tls::run_destructors();
    sys::thread_exit(0)
}

/// Each thread sees its own value for a key; destructors run for the
/// exiting thread's values only; the kernel keeps each thread's pointer
/// across switches and refuses one outside the user half.
pub fn keys_are_per_thread(_: &mut crate::Ctx) -> Outcome {
    let key = tls::create(Some(count_free)).ok_or("no TLS key left")?;
    tls::set(key, 2 as *mut u8);
    let t = ok_or(
        sys::thread_create(other_thread, stack()?, key),
        "thread_create failed",
    )?;
    ok_or(sys::thread_start(t), "thread_start failed")?;
    ok_or(
        sys::object_wait_one(t, signal::TERMINATED, ms_from_now(5000)),
        "thread did not exit",
    )?;
    ok_or(sys::handle_close(t), "close failed")?;
    if SEEN.load(Ordering::SeqCst) != 1 {
        return Err("the other thread did not see its own empty slot");
    }
    if FREED.load(Ordering::SeqCst) != 40 {
        return Err("the exiting thread's destructor did not run (exactly once)");
    }
    if tls::get(key) as usize != 2 {
        return Err("another thread changed this thread's value");
    }
    if tls::install_static(&THREAD_BLOCK) != Err(Error::InvalidArgument) {
        return Err("a static block was installed twice");
    }
    if sys::thread_set_pointer(0xFFFF_8000_0000_0000) != Err(Error::InvalidArgument) {
        return Err("a kernel address was accepted as thread pointer");
    }
    tls::set(key, core::ptr::null_mut());
    Ok(())
}
