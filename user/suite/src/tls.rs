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

static RAN: AtomicUsize = AtomicUsize::new(0);
static RT_KEY: AtomicUsize = AtomicUsize::new(usize::MAX);

fn rt_thread(n: usize) {
    let key = RT_KEY.load(Ordering::SeqCst);
    // A fresh thread starts with empty slots, then keeps its own value.
    if tls::get(key).is_null() {
        tls::set(key, (n + 1) as *mut u8);
        if tls::get(key) as usize == n + 1 {
            RAN.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// `vros_rt::thread`: threads with their own mapped stack and TLS block
/// start, run their entry with its argument, and are joined (which frees
/// the stack); the CPU count is known.
pub fn rt_spawn_and_join(_: &mut crate::Ctx) -> Outcome {
    use vros_rt::thread;
    let key = tls::create(None).ok_or("no TLS key left")?;
    RT_KEY.store(key, Ordering::SeqCst);
    let mut threads = [const { None }; 8];
    for (n, slot) in threads.iter_mut().enumerate() {
        *slot = Some(ok_or(thread::spawn(0, rt_thread, n), "spawn failed")?);
    }
    for t in threads.into_iter().flatten() {
        ok_or(t.join(), "join failed")?;
    }
    if RAN.load(Ordering::SeqCst) != 8 {
        return Err("not every thread ran with its own TLS slot");
    }
    let stats = ok_or(
        sys::system_stats(vros_rt::startup::ACCOUNT),
        "system_stats failed",
    )?;
    if thread::cpus() as u64 != stats.cpus {
        return Err("the CPU count differs from the system's");
    }
    Ok(())
}

static DETACHED_RAN: AtomicUsize = AtomicUsize::new(0);

fn detached_thread(_: usize) {
    DETACHED_RAN.fetch_add(1, Ordering::SeqCst);
}

/// A detached thread's stack is freed once it has ended (by a later spawn):
/// 64 detached threads with 4 MiB stacks leave no 256 MiB behind.
pub fn rt_detached_stacks_are_freed(_: &mut crate::Ctx) -> Outcome {
    use vros_rt::thread;
    const N: usize = 64;
    const STACK: usize = 4 << 20;
    let committed = || {
        sys::system_stats(vros_rt::startup::ACCOUNT)
            .map(|s| s.committed)
            .map_err(|_| "system_stats failed")
    };
    let before = committed()?;
    for _ in 0..N {
        ok_or(thread::spawn(STACK, detached_thread, 0), "spawn failed")?.detach();
    }
    let deadline = ms_from_now(5000);
    while DETACHED_RAN.load(Ordering::SeqCst) < N {
        if vros_rt::clock_ns() > deadline {
            return Err("detached threads did not run");
        }
        thread::yield_now();
    }
    // Let the last ones end, then a spawn reaps them.
    thread::sleep_until(ms_from_now(20));
    ok_or(
        ok_or(thread::spawn(0, detached_thread, 0), "spawn failed")?.join(),
        "join failed",
    )?;
    let after = committed()?;
    if after > before + 8 * STACK as u64 {
        return Err("detached threads' stacks were not freed");
    }
    Ok(())
}
