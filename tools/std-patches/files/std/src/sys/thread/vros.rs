use crate::ffi::CStr;
use crate::io;
use crate::num::NonZeroUsize;
use crate::sys::map_vros_error;
use crate::thread::ThreadInit;
use crate::time::Duration;

pub const DEFAULT_MIN_STACK_SIZE: usize = vros_rt::thread::DEFAULT_STACK;

pub struct Thread {
    inner: vros_rt::thread::Thread,
}

impl Thread {
    // SAFETY (contract): `init` is run on the new thread exactly once.
    pub unsafe fn new(stack: usize, init: Box<ThreadInit>) -> io::Result<Thread> {
        fn thread_main(arg: usize) {
            // SAFETY: `arg` is the pointer `Box::into_raw` gave below, passed
            // to this thread only, so the box is rebuilt exactly once.
            let init = unsafe { Box::from_raw(crate::ptr::with_exposed_provenance_mut::<ThreadInit>(arg)) };
            let rust_start = init.init();
            rust_start();
        }
        let arg = Box::into_raw(init).expose_provenance();
        match vros_rt::thread::spawn(stack, thread_main, arg) {
            Ok(inner) => Ok(Thread { inner }),
            Err(e) => {
                // SAFETY: the thread did not start, so the box is still ours.
                drop(unsafe { Box::from_raw(crate::ptr::with_exposed_provenance_mut::<ThreadInit>(arg)) });
                Err(map_vros_error(e))
            }
        }
    }

    pub fn join(self) {
        let this = crate::mem::ManuallyDrop::new(self);
        if this.inner.join().is_err() {
            rtabort!("joining a thread failed");
        }
    }
}

impl Drop for Thread {
    /// Dropped without `join`: detached.
    fn drop(&mut self) {
        self.inner.detach();
    }
}

pub fn set_name(_name: &CStr) {}

pub fn current_os_id() -> Option<u64> {
    None
}

pub fn available_parallelism() -> io::Result<NonZeroUsize> {
    Ok(NonZeroUsize::new(vros_rt::thread::cpus()).unwrap_or(NonZeroUsize::MIN))
}

pub fn yield_now() {
    vros_rt::thread::yield_now()
}

pub fn sleep(dur: Duration) {
    let ns = u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX);
    vros_rt::thread::sleep_until(vros_rt::clock_ns().saturating_add(ns))
}
