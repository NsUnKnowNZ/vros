//! The kernel log: every line goes to serial and, once attached, the screen.

use core::fmt::{self, Write};

/// Who wrote a line, which decides its colour on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The kernel itself.
    Kernel,
    /// A user process (through `log_write`).
    User,
}

struct Sink(Source);

impl Write for Sink {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        vros_keel::serial::write_str(s);
        crate::console::write(self.0, s);
        Ok(())
    }
}

/// Held while one line is written, so lines from different CPUs do not
/// interleave.
static LINE: vros_keel::sync::SpinLock<()> = vros_keel::sync::SpinLock::new(());

/// Writes formatted text from `source`.
pub fn write(source: Source, args: fmt::Arguments<'_>) {
    let _line = LINE.lock();
    let _ = Sink(source).write_fmt(args);
}

/// Prints a kernel log line.
#[macro_export]
macro_rules! kprintln {
    ($($arg:tt)*) => {
        $crate::log::write($crate::log::Source::Kernel, format_args!("{}\n", format_args!($($arg)*)))
    };
}
