//! VROS platform layer (ARCHITECTURE.md §9.2). The work is done in
//! `vros-rt`; std's modules for VROS forward to it.

#![deny(unsafe_op_in_unsafe_fn)]

use crate::io;

/// A VROS error as an `io::Error` (raw OS error = the error's number).
pub(crate) fn map_vros_error(e: vros_rt::Error) -> io::Error {
    io::Error::from_raw_os_error(e.code())
}

/// Process entry: sets up the runtime (TLS for the main thread, the
/// start-up block), runs the program's `main` and exits with its result.
#[cfg(not(test))]
#[unsafe(no_mangle)]
pub extern "C" fn _start(arg: u64) -> ! {
    vros_rt::init(arg);
    unsafe extern "C" {
        fn main(argc: i32, argv: *const *const u8) -> i32;
    }
    // SAFETY: `main` is the C-ABI entry point rustc generates for the
    // program's `fn main` (arguments come from `vros_rt::env`, not argv);
    // it is called once, after the runtime is set up.
    let code = unsafe { main(0, crate::ptr::null()) };
    vros_rt::exit(code)
}

// SAFETY: must be called only once during runtime initialization.
// NOTE: `_start` already set up the runtime.
pub unsafe fn init(_argc: isize, _argv: *const *const u8, _sigpipe: u8) {}

// SAFETY: must be called only once during runtime cleanup.
// NOTE: this is not guaranteed to run, for example when the program aborts.
pub unsafe fn cleanup() {}

pub fn unsupported<T>() -> io::Result<T> {
    Err(unsupported_err())
}

pub fn unsupported_err() -> io::Error {
    io::Error::UNSUPPORTED_PLATFORM
}

pub fn abort_internal() -> ! {
    vros_rt::abort()
}
