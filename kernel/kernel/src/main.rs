//! The VROS kernel (ARCHITECTURE.md §2–§7).
//!
//! Milestone 1: bring the machine up through `keel`, show the boot log on the
//! framebuffer, start one user process (`init`) and serve its system calls.
//!
//! This crate contains no `unsafe` code except the attribute that exports the
//! entry symbol `_start`, which the linker script names as the entry point.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod console;
mod ktest;
mod log;
mod process;
mod syscalls;

use vros_bootinfo::{FLAG_KERNEL_TESTS, FLAG_TEST_EXIT};
use vros_keel::{cpu, interrupts};

#[global_allocator]
static HEAP: vros_keel::KernelHeap = vros_keel::KernelHeap::new();

/// Kernel entry point, jumped to by `vros-boot` with `rdi` = address of the
/// `BootInfo` in the direct map.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn _start(boot_info: u64) -> ! {
    main(boot_info)
}

fn main(boot_info: u64) -> ! {
    let entry_tsc = vros_keel::clock::raw_tsc();
    vros_keel::serial::init();
    kprintln!("kernel: VROS {} starting", env!("CARGO_PKG_VERSION"));
    let Some(info) = vros_keel::boot_info(boot_info) else {
        kprintln!("kernel: FATAL: no valid boot information");
        cpu::halt_forever();
    };
    let test_image = info.flags & FLAG_TEST_EXIT != 0;
    vros_keel::qemu::set_test_image(test_image);

    let report = match vros_keel::init(info) {
        Ok(report) => report,
        Err(e) => fail(format_args!("kernel: FATAL: early setup failed: {e:?}")),
    };
    let p = report.protections;
    kprintln!(
        "kernel: paging on (nx={} smep={} smap={} umip={}), {} MiB usable",
        p.nx,
        p.smep,
        p.smap,
        p.umip,
        (report.frames.total * 4096) >> 20
    );
    kprintln!("kernel: idt on, syscall on");

    if let Some(fb) = vros_keel::framebuffer::take(info) {
        let (w, h) = (fb.width, fb.height);
        console::attach(fb);
        kprintln!("kernel: framebuffer {w}x{h}");
    } else {
        kprintln!("kernel: no usable framebuffer; serial only");
    }

    let timer = interrupts::start_timer(100);
    interrupts::enable();
    kprintln!(
        "kernel: timer on ({} Hz; TSC {} MHz, LAPIC {} MHz)",
        timer.tick_hz,
        timer.tsc_hz / 1_000_000,
        timer.lapic_hz / 1_000_000
    );

    if info.flags & FLAG_KERNEL_TESTS != 0 {
        ktest::run();
    }

    syscalls::install();
    let (space, entry, stack_top) = match process::load_init(info) {
        Ok(loaded) => loaded,
        Err(e) => fail(format_args!("kernel: FATAL: cannot start init: {e}")),
    };
    let now = vros_keel::clock::raw_tsc();
    let loader_ms = vros_keel::clock::tsc_interval_ms(info.boot_tsc, entry_tsc);
    let kernel_ms = vros_keel::clock::tsc_interval_ms(entry_tsc, now);
    kprintln!(
        "kernel: init spawned (pid 1); boot timeline: bootloader {loader_ms} ms, kernel {kernel_ms} ms"
    );
    space.enter(entry, stack_top)
}

/// Reports a fatal boot error and stops (exiting QEMU with failure in tests).
fn fail(msg: core::fmt::Arguments<'_>) -> ! {
    kprintln!("{msg}");
    vros_keel::qemu::exit(false);
    cpu::halt_forever()
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    use core::fmt::Write;
    let _ = writeln!(
        vros_keel::serial::Writer,
        "\nkernel: PANIC: {}",
        info.message()
    );
    vros_keel::qemu::exit(false);
    cpu::halt_forever()
}
