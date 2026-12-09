//! `init`, the first user process.
//!
//! When the image has a boot archive with `bin/supervisor`, `init` starts
//! the supervisor in a `system` account, gives it the PCI root and the boot
//! archive, and waits for it (M4). Otherwise it proves the system works
//! end to end (M1): it runs at CPL 3, measures the kernel clock, prints the
//! process table, and exits.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

use vros_archive::{Archive, Node};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::{
    Error, ProcessRecord, clock_ns, init_arg, perm, println, signal, startup, state, sys,
};

vros_rt::entry!(main);

fn main() -> i32 {
    let measure = vros_rt::startup_arg() & init_arg::IDLE_CHECK != 0;
    let soak = vros_rt::startup_arg() & init_arg::SOAK != 0;
    if let Some(code) = supervisor(measure, soak) {
        return code;
    }
    if measure {
        return idle_check();
    }
    println!(
        "init: running at CPL {}",
        vros_rt::current_privilege_level()
    );

    // The harness times these two lines against the host clock to check that
    // kernel time advances at the right rate.
    let start = vros_rt::clock_ns();
    println!("init: clock start");
    while vros_rt::clock_ns() - start < 1_000_000_000 {
        core::hint::spin_loop();
    }
    println!(
        "init: clock end ({} ms)",
        (vros_rt::clock_ns() - start) / 1_000_000
    );

    let mut records = [ProcessRecord::default(); 16];
    let total = match vros_rt::sys::account_processes(startup::ACCOUNT, &mut records) {
        Ok(n) => n,
        Err(e) => {
            println!("init: listing processes failed: {e:?}");
            return 1;
        }
    };
    println!(
        "init: process table ({total} process{})",
        if total == 1 { "" } else { "es" }
    );
    println!("PID  NAME  STATE    PARENT");
    for p in records.iter().take(total.min(records.len())) {
        let state = match p.state {
            state::RUNNING => "running",
            state::EXITED => "exited",
            _ => "unknown",
        };
        let parent = if p.parent == 0 { "kernel" } else { "?" };
        println!(
            "{:>3}  {:<4}  {:<7}  {}",
            p.pid,
            p.name_str(),
            state,
            parent
        );
    }
    println!("init: done");
    0
}

/// Test images only: measures the idle system for `cargo xtask test`
/// (ROADMAP.md M2: whole-system wake-ups at most 5/s over 60 s with only
/// `init` running, idle). `init` sleeps on its own 60 s deadline, the only
/// timer in the system, then reads the kernel's counters.
/// The metrics image: the desktop is left alone for `SETTLE` seconds after
/// the supervisor starts (services, drivers and the shell come up and
/// settle), then measured idle for 60 s like the idle test image, with the
/// kernel's own memory.
fn desktop_check() {
    const SETTLE: u64 = 30;
    println!("init: desktop check: waiting {SETTLE} s for the desktop to settle");
    if let Ok(event) = sys::event_create() {
        let _ = sys::object_wait_one(event, signal::SIGNALED, clock_ns() + SETTLE * 1_000_000_000);
        let _ = sys::handle_close(event);
    }
    let _ = idle_check();
    if let Ok(s) = sys::system_stats(startup::ACCOUNT) {
        println!(
            "measure: footprint::kernel_kib {} ({} processes, {} threads)",
            s.kernel_bytes / 1024,
            s.processes,
            s.threads
        );
    }
    println!("init: desktop check done");
}

/// The soak image: the system's memory each minute (only the root
/// account may read it), until the supervisor ends.
fn soak_report(supervisor: sys::Handle) {
    let start = clock_ns();
    let mut minute = 0u64;
    loop {
        if let Ok(s) = sys::system_stats(startup::ACCOUNT) {
            println!(
                "soak: minute {minute} used_kib {} kernel_kib {} processes {} threads {}",
                (s.memory_total - s.memory_free) / 1024,
                s.kernel_bytes / 1024,
                s.processes,
                s.threads
            );
        }
        minute += 1;
        let next = start + minute * 60_000_000_000;
        if sys::object_wait_one(supervisor, signal::TERMINATED, next).is_ok() {
            return;
        }
    }
}

fn idle_check() -> i32 {
    const SECONDS: u64 = 60;
    let stats = || {
        Some((
            sys::system_stats(startup::ACCOUNT).ok()?,
            sys::account_stats(startup::ACCOUNT).ok()?,
        ))
    };
    let Ok(event) = sys::event_create() else {
        println!("init: idle check: cannot create an event");
        return 1;
    };
    println!("init: idle check: sleeping {SECONDS} s");
    let Some((s0, a0)) = stats() else {
        println!("init: idle check: no statistics");
        return 1;
    };
    // Nothing signals the event: the wait ends at its deadline.
    let _ = sys::object_wait_one(
        event,
        signal::SIGNALED,
        clock_ns() + SECONDS * 1_000_000_000,
    );
    let Some((s1, a1)) = stats() else {
        println!("init: idle check: no statistics");
        return 1;
    };
    let ns = (s1.uptime_ns - s0.uptime_ns).max(1);
    let interrupts = s1.interrupts - s0.interrupts;
    let wakeups = s1.wakeups - s0.wakeups;
    let per_s_x100 = interrupts * 100_000_000_000 / ns;
    println!(
        "measure: idle::wakeups_per_s {}.{:02} ({interrupts} interrupts, {wakeups} thread wake-ups in {} ms, {} CPUs)",
        per_s_x100 / 100,
        per_s_x100 % 100,
        ns / 1_000_000,
        s1.cpus
    );
    // Thread time of the whole system (the root account) as a share of
    // every CPU's time, in thousandths of a percent.
    let busy_ns = a1.cpu_ns - a0.cpu_ns;
    let pct_x1000 = busy_ns * 100_000 / (ns * s1.cpus.max(1));
    println!(
        "measure: idle::cpu_use_pct {}.{:03} ({busy_ns} ns of thread time)",
        pct_x1000 / 1000,
        pct_x1000 % 1000
    );
    println!(
        "measure: footprint::memory_used_kib {} of {} (committed {} KiB)",
        (s1.memory_total - s1.memory_free) / 1024,
        s1.memory_total / 1024,
        s1.committed / 1024
    );
    0
}

/// The boot archive, mapped read-only for the life of the process, if the
/// image has one.
fn archive() -> Option<Archive<'static>> {
    let mut header = [0u8; 16];
    sys::mo_read(startup::BOOT_ARCHIVE, 0, &mut header).ok()?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(startup::BOOT_ARCHIVE, 0, len, perm::READ)
        .ok()?
        .leak();
    Archive::parse(bytes)
}

/// Starts `bin/supervisor` and waits for it; returns its exit code, or
/// `None` when the image has no supervisor.
/// Starts the supervisor and waits for it, if the image has one. With
/// `measure` (the metrics image: the default desktop with the idle flag),
/// the desktop is measured idle first (ARCHITECTURE.md §12).
fn supervisor(measure: bool, soak: bool) -> Option<i32> {
    let archive = archive()?;
    let Some(Node::File(file)) = archive.lookup(b"bin/supervisor") else {
        return None;
    };
    Some(match start_supervisor(&file) {
        Ok(p) => {
            if measure {
                desktop_check();
            }
            if soak {
                soak_report(p);
            }
            let code = process::wait(p).unwrap_or(-1);
            println!("init: supervisor exited with {code}");
            code as i32
        }
        Err(e) => {
            println!("init: cannot start the supervisor: {e:?}");
            1
        }
    })
}

fn start_supervisor(file: &vros_archive::File<'_>) -> Result<sys::Handle, Error> {
    let len = file.data.len() as u64;
    let image = sys::mo_copy(startup::BOOT_ARCHIVE, file.offset as u64, len)?;
    let result = sys::account_create(startup::ACCOUNT, "system").and_then(|account| {
        let mut s = Spawn {
            image,
            image_len: len,
            account,
            name: b"supervisor",
            reason: b"starts the system services in the manifest",
            args: &[b"supervisor"],
            env: &[],
            stdio: [Stdio::Null, Stdio::Console, Stdio::Console],
            namespace: None,
            spawn_account: Some(account),
            network: None,
            extra: &[
                startup::PCI_ROOT,
                startup::BOOT_ARCHIVE,
                startup::SCHED_CONTROL,
                startup::INTENT_MINT,
                startup::EXEC_GRANT,
            ],
            intent: None,
        };
        let (mut pci, mut arc, mut sched) = ([0u8; 10], [0u8; 10], [0u8; 10]);
        let (mut mint, mut grant) = ([0u8; 10], [0u8; 10]);
        let pci = decimal(s.extra_number(0), &mut pci);
        let arc = decimal(s.extra_number(1), &mut arc);
        let sched = decimal(s.extra_number(2), &mut sched);
        let mint = decimal(s.extra_number(3), &mut mint);
        let grant = decimal(s.extra_number(4), &mut grant);
        let env: [(&[u8], &[u8]); 5] = [
            (b"VROS_CAP_pci-root", pci),
            (b"VROS_CAP_boot-archive", arc),
            (b"VROS_CAP_sched-control", sched),
            (b"VROS_CAP_intent-mint", mint),
            (b"VROS_CAP_exec-grant", grant),
        ];
        s.env = &env;
        let p = process::spawn(&s);
        let _ = sys::handle_close(account);
        p
    });
    let _ = sys::handle_close(image);
    result
}

fn decimal(mut n: u32, buf: &mut [u8; 10]) -> &[u8] {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &buf[i..];
        }
    }
}
