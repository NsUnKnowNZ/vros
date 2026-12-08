//! COM1 (16550 UART at 0x3F8): the kernel's debug log, polled.

use crate::arch::{inb, outb};
use crate::sync::SpinLock;

const COM1: u16 = 0x3F8;

static LOCK: SpinLock<()> = SpinLock::new(());

/// Programs COM1 for 115200 8N1 with FIFOs, no interrupts.
pub fn init() {
    let _guard = LOCK.lock();
    for (offset, value) in [
        (1, 0x00),
        (3, 0x80),
        (0, 0x01),
        (1, 0x00),
        (3, 0x03),
        (2, 0xC7),
        (4, 0x03),
    ] {
        // SAFETY: COM1 is a legacy UART with no DMA; these writes only configure it.
        unsafe { outb(COM1 + offset, value) };
    }
}

fn put(byte: u8) {
    // Wait for the transmit holding register to empty (bounded, so a missing
    // UART cannot hang the kernel).
    for _ in 0..100_000 {
        // SAFETY: reading the UART line status register has no side effects.
        if unsafe { inb(COM1 + 5) } & 0x20 != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    // SAFETY: writing the transmit register sends one byte; no memory effects.
    unsafe { outb(COM1, byte) };
}

/// Writes text, translating `\n` to `\r\n`.
pub fn write_str(s: &str) {
    let _guard = LOCK.lock();
    for byte in s.bytes() {
        if byte == b'\n' {
            put(b'\r');
        }
        put(byte);
    }
}

/// Waits up to `timeout_ns` for one byte; returns it, or `None` on timeout.
/// Needs the clock (`interrupts::start_timer`) to be running.
pub fn read_byte_timeout(timeout_ns: u64) -> Option<u8> {
    let start = crate::clock::now_ns();
    while crate::clock::now_ns() - start < timeout_ns {
        // SAFETY: reading the line status register has no side effects.
        if unsafe { inb(COM1 + 5) } & 0x01 != 0 {
            // SAFETY: reading the receive register consumes one byte; no memory effects.
            return Some(unsafe { inb(COM1) });
        }
        core::hint::spin_loop();
    }
    None
}

/// A `core::fmt::Write` sink for the serial port.
pub struct Writer;

impl core::fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        write_str(s);
        Ok(())
    }
}
