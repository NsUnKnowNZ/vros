//! `vros-rt`: the user-space runtime (ARCHITECTURE.md §9.2, Phase A).
//!
//! Provides the process entry point, safe wrappers for the system calls, and
//! a panic handler. Programs supply `fn main() -> i32` through [`entry!`].
//! All `unsafe` in user space lives in this crate.
#![no_std]

pub use vros_abi::nr;
pub use vros_abi::{
    AccountLimits, AccountStats, Denial, Error, MESSAGE_BYTES_MAX, MESSAGE_HANDLES_MAX,
    MessageArgs, ProcessRecord, ProvenanceRecord, RANDOM_MAX, REASON_MAX, SPAWN_HANDLES_MAX,
    SpawnArgs, SystemStats, WaitResult, cause, init_arg, object_type, perm, rights, signal,
    startup, state, topic,
};

pub mod sys;
pub mod tls;

#[inline(always)]
fn syscall(number: usize, args: [usize; 5]) -> usize {
    let ret: usize;
    // SAFETY: `syscall` enters the kernel, which only reads/writes user memory
    // after validating the pointers it is given. The kernel clobbers rcx and r11
    // (return address and flags) and may clobber the argument registers;
    // everything else except rax is preserved.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") number => ret,
            inlateout("rdi") args[0] => _,
            inlateout("rsi") args[1] => _,
            inlateout("rdx") args[2] => _,
            inlateout("r10") args[3] => _,
            inlateout("r8") args[4] => _,
            lateout("rcx") _,
            lateout("r11") _,
            lateout("r9") _,
            options(nostack),
        );
    }
    ret
}

fn syscall2(number: usize, a0: usize, a1: usize) -> usize {
    syscall(number, [a0, a1, 0, 0, 0])
}

fn call(number: usize, args: [usize; 5]) -> Result<usize, Error> {
    Error::decode(syscall(number, args))
}

/// Makes system call `number` with raw arguments. Safe, because the kernel
/// checks every argument; meant for tests of exactly those checks.
pub fn raw_call(number: usize, args: [usize; 5]) -> Result<usize, Error> {
    call(number, args)
}

/// Writes UTF-8 text to the kernel log and console.
pub fn log_write(text: &str) -> Result<usize, Error> {
    Error::decode(syscall2(nr::LOG_WRITE, text.as_ptr() as usize, text.len()))
}

/// Monotonic nanoseconds since the kernel started.
pub fn clock_ns() -> u64 {
    syscall2(nr::CLOCK_GET, 0, 0) as u64
}

/// The argument the spawner passed (`SpawnArgs::arg`; 0 for `init`).
pub fn startup_arg() -> u64 {
    STARTUP_ARG.load(core::sync::atomic::Ordering::Relaxed)
}

#[doc(hidden)]
pub static STARTUP_ARG: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Ends the process.
pub fn exit(code: i32) -> ! {
    syscall2(nr::PROCESS_EXIT, code as usize, 0);
    // The kernel never returns from `process_exit`.
    loop {
        core::hint::spin_loop();
    }
}

/// The privilege level this code runs at (low two bits of CS).
pub fn current_privilege_level() -> u8 {
    let cs: u16;
    // SAFETY: reading the CS selector has no side effects.
    unsafe {
        core::arch::asm!("mov {:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags))
    };
    (cs & 3) as u8
}

/// A `core::fmt::Write` sink that buffers a line and sends it with `log_write`.
#[derive(Debug)]
pub struct Line {
    buf: [u8; 512],
    len: usize,
}

impl Line {
    /// An empty line.
    pub const fn new() -> Self {
        Self {
            buf: [0; 512],
            len: 0,
        }
    }

    /// Sends the buffered text (if any).
    pub fn flush(&mut self) {
        if let Ok(text) = core::str::from_utf8(&self.buf[..self.len]) {
            let _ = log_write(text);
        }
        self.len = 0;
    }
}

impl Default for Line {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for chunk in s.as_bytes().chunks(64) {
            if self.len + chunk.len() > self.buf.len() {
                self.flush();
            }
            self.buf[self.len..self.len + chunk.len()].copy_from_slice(chunk);
            self.len += chunk.len();
        }
        Ok(())
    }
}

/// Prints formatted text followed by a newline.
#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => {{
        let mut line = $crate::Line::new();
        let _ = core::fmt::Write::write_fmt(&mut line, format_args!("{}\n", format_args!($($arg)*)));
        line.flush();
    }};
}

/// Defines the process entry point `_start`, which records the spawn
/// argument (in `rdi`), runs `$main` and exits with its return value.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[allow(unsafe_code)]
        #[unsafe(no_mangle)]
        extern "C" fn _start(arg: u64) -> ! {
            $crate::start(arg, $main)
        }
    };
}

static MAIN_TLS: tls::Block = tls::Block::new();

/// What [`entry!`]'s `_start` does: records the start-up argument, gives
/// the main thread its thread-local block, runs `main` and exits with its
/// result.
pub fn start(arg: u64, main: fn() -> i32) -> ! {
    STARTUP_ARG.store(arg, core::sync::atomic::Ordering::Relaxed);
    if tls::install_static(&MAIN_TLS).is_err() {
        exit(126);
    }
    exit(main())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    println!("panic: {}", info.message());
    exit(101)
}
