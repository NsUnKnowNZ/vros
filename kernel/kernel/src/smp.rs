//! Bringing up the other CPUs: the ACPI MADT says which exist, `keel`
//! starts each one, and each joins the scheduler with an idle thread.

use crate::account::Account;
use crate::{kprintln, sched};
use vros_acpi::{Madt, find_table};
use vros_bootinfo::BootInfo;
use vros_keel::layout::MAX_CPUS;
use vros_keel::{interrupts, smp};

/// Starts every enabled CPU the MADT lists (up to `MAX_CPUS`) and returns
/// how many CPUs are running, the boot CPU included.
pub fn start_others(info: &BootInfo) -> usize {
    let read = |phys: u64, len: usize| smp::firmware_bytes(info, phys, len);
    let madt = match find_table(&read, info.rsdp, b"APIC").and_then(Madt::new) {
        Ok(m) => m,
        Err(e) => {
            kprintln!("kernel: smp: no usable MADT ({e:?}); one CPU");
            return 1;
        }
    };
    let me = interrupts::lapic_id();
    let listed = madt.processors().filter(|p| p.enabled).count();
    let trampoline = match smp::prepare(info) {
        Ok(t) => t,
        Err(e) => {
            kprintln!("kernel: smp: cannot prepare start-up code ({e:?}); one CPU");
            return 1;
        }
    };
    let mut online = 1;
    for p in madt.processors().filter(|p| p.enabled && p.apic_id != me) {
        if online == MAX_CPUS {
            kprintln!("kernel: smp: more than {MAX_CPUS} CPUs; using {MAX_CPUS}");
            break;
        }
        match trampoline.start(p.apic_id, online, ap_main) {
            Ok(true) => online += 1,
            Ok(false) => kprintln!("kernel: smp: CPU with APIC ID {} did not start", p.apic_id),
            Err(e) => {
                kprintln!("kernel: smp: {e:?}");
                break;
            }
        }
    }
    // Each started CPU registers itself; wait until all have.
    while sched::online_count() < online {
        core::hint::spin_loop();
    }
    kprintln!("kernel: smp: {online} of {listed} CPUs online");
    online
}

/// A started CPU's first code: join the scheduler, then let the idle thread
/// take over.
fn ap_main(index: usize) -> ! {
    let name = alloc::format!("cpu{index}-start");
    if sched::init_cpu(&name, Account::root()).is_err() {
        kprintln!("kernel: smp: CPU {index}: no memory for its idle thread");
        vros_keel::cpu::halt_forever();
    }
    sched::start_ticking();
    interrupts::enable();
    sched::exit_current(0)
}
