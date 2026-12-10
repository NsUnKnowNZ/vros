//! The VROS kernel (ARCHITECTURE.md §2–§7).
//!
//! Bring the machine up through `keel`, show the boot log on the framebuffer,
//! start the scheduler, then start `init` as the first user process and serve
//! system calls. The boot path itself becomes the thread `kmain`, which exits
//! once `init` is started.
//!
//! This crate contains no `unsafe` code except the attribute that exports the
//! entry symbol `_start`, which the linker script names as the entry point.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod account;
mod channel;
mod console;
mod exec_grant;
mod futex;
mod intent;
mod iommu;
mod irq;
mod ktest;
mod log;
mod memory;
mod object;
mod pci;
mod process;
mod random;
mod reserve;
mod sched;
mod smp;
mod syscalls;
mod wait;
mod waitset;

use account::Account;
use vros_bootinfo::{FLAG_KERNEL_TESTS, FLAG_TEST_EXIT};
use vros_keel::{clock, cpu, interrupts};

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
    // Which system this is (M15): the bootloader's choice, passed on.
    // Generation 0 (the boot partition's system) says nothing, so the
    // console of every earlier image stays as it was.
    if info.generation != 0 {
        let base = match info.base_str() {
            "" => "the boot partition's base",
            b => b,
        };
        kprintln!("kernel: {base}, generation {}", info.generation);
    }
    if info.fell_back_from != 0 {
        kprintln!(
            "kernel: the bootloader fell back from generation {} (two failed starts)",
            info.fell_back_from
        );
    }
    *syscalls::BOOT_RECORD.lock() = vros_abi::BootRecord {
        generation: info.generation,
        fell_back_from: info.fell_back_from,
        base: info.base,
    };
    let test_image = info.flags & FLAG_TEST_EXIT != 0;
    vros_keel::qemu::set_test_image(test_image);

    // Where boot time goes (docs/plans/M13.md step 6): each phase's end.
    let mut phases: [(&str, u64); 11] = [("", 0); 11];
    let mut np = 0;
    let mut phase = |name: &'static str| {
        if np < phases.len() {
            phases[np] = (name, vros_keel::clock::raw_tsc());
            np += 1;
        }
    };
    let report = match vros_keel::init(info) {
        Ok(report) => report,
        Err(e) => fail(format_args!("kernel: FATAL: early setup failed: {e:?}")),
    };
    let p = report.protections;
    kprintln!(
        "kernel: paging on (nx={} smep={} smap={} umip={} pcid={}), {} MiB usable",
        p.nx,
        p.smep,
        p.smap,
        p.umip,
        p.pcid,
        (report.frames.total * 4096) >> 20
    );
    kprintln!("kernel: idt on, syscall on");
    phase("keel");

    if let Some(fb) = vros_keel::framebuffer::take(info) {
        let (w, h) = (fb.width, fb.height);
        console::attach(fb);
        kprintln!("kernel: framebuffer {w}x{h}");
    } else {
        kprintln!("kernel: no usable framebuffer; serial only");
    }
    phase("console");

    let timer = interrupts::start_timer();
    // The wall clock (M16): the firmware's time at `wall_tsc`, moved to
    // the kernel clock's 0.
    if info.wall_secs > 0 {
        let at_read = (info.wall_secs as u64).saturating_mul(1_000_000_000);
        let since_read = vros_keel::clock::ns_since_tsc(info.wall_tsc);
        let at_start = at_read
            .saturating_add(since_read)
            .saturating_sub(vros_keel::clock::now_ns());
        syscalls::WALL_AT_START.store(at_start, core::sync::atomic::Ordering::Relaxed);
    }
    let root = Account::root();
    // System-wide commit limit: free memory now, less a reserve for the
    // kernel's own allocations (page tables, stacks, heap): 1/16, at least
    // 16 MiB.
    let free = vros_keel::frames::stats().free * vros_keel::frames::FRAME_SIZE;
    let reserve = (free / 16).max(16 << 20);
    root.set_limits(account::Limits {
        memory_commit: free.saturating_sub(reserve).max(1),
        ..account::NO_LIMITS
    });
    interrupts::set_user_fault_hook(process::on_user_fault);
    if sched::init_cpu("kmain", root.clone()).is_err() {
        fail(format_args!("kernel: FATAL: no memory for the idle thread"));
    }
    sched::start_ticking();
    interrupts::enable();
    kprintln!(
        "kernel: timer on (one-shot, {}; TSC {} MHz, LAPIC {} MHz, {})",
        if timer.tsc_deadline {
            "TSC deadline"
        } else {
            "LAPIC count"
        },
        timer.tsc_hz / 1_000_000,
        timer.lapic_hz / 1_000_000,
        if timer.stated { "stated" } else { "measured" }
    );
    phase("timer");
    smp::start_others(info);
    phase("smp");
    pci::init(info);
    phase("pci");
    irq::init(info);
    phase("irq");
    iommu::start(info);
    if test_image && sched::online_count() == 1 {
        // One CPU: the VT-d thread would share it with the timer check
        // (kernel threads are not preempted), so it finishes first.
        iommu::wait_ready();
    }
    phase("iommu");
    if test_image {
        timer_check();
        // Its own phase: test images only, so the metrics run leaves it
        // out of kernel entry to init.
        phase("timer-check");
    }

    if info.flags & FLAG_KERNEL_TESTS != 0 {
        ktest::run();
    }

    let (rdseed, rdrand) = vros_keel::entropy::sources();
    let seeded = random::init();
    phase("random");
    match seeded {
        random::Source::Hardware => kprintln!(
            "kernel: random: seeded from {}",
            if rdseed {
                "RDSEED"
            } else if rdrand {
                "RDRAND"
            } else {
                "?"
            }
        ),
        random::Source::TimingOnly => {
            kprintln!("kernel: random: WARNING: no RDSEED/RDRAND, seeded from timing only")
        }
    }
    phase("say");
    syscalls::install();
    let (init, thread) = match process::load_init(info, &root) {
        Ok(loaded) => loaded,
        Err(e) => fail(format_args!("kernel: FATAL: cannot start init: {e}")),
    };
    phase("load init");
    let now = clock::raw_tsc();
    let mut from = entry_tsc;
    let mut line = alloc::string::String::new();
    for &(name, at) in &phases[..np] {
        let us = clock::tsc_interval_us(from, at);
        let _ = core::fmt::Write::write_fmt(
            &mut line,
            format_args!(" {name} {}.{}", us / 1000, us % 1000 / 100),
        );
        from = at;
    }
    kprintln!("kernel: boot phases (ms):{line}");
    let loader_ms = clock::tsc_interval_ms(info.boot_tsc, entry_tsc);
    let kernel_ms = clock::tsc_interval_ms(entry_tsc, now);
    kprintln!(
        "kernel: init spawned (pid 1); boot timeline: bootloader {loader_ms} ms, kernel {kernel_ms} ms (clock {} us)",
        clock::now_ns() / 1000
    );
    if init.start_thread(&thread).is_err() {
        fail(format_args!("kernel: FATAL: cannot start init's thread"));
    }
    drop((init, thread));
    sched::exit_current(0)
}

/// Test images only: sleeps 10 ms on the one-shot timer and reports how
/// long the sleep took, for `cargo xtask test`.
fn timer_check() {
    let interrupts_before = sched::interrupt_count();
    let start = clock::raw_tsc();
    sched::sleep_until(start + sched::ns_to_tsc(10_000_000));
    let us = clock::ns_since_tsc(start) / 1000;
    kprintln!(
        "kernel: timer check: 10 ms sleep took {us} us ({} interrupts)",
        sched::interrupt_count() - interrupts_before
    );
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
