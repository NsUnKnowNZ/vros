//! TLB shootdown and deferred freeing of memory that may still be cached in
//! some CPU's TLB (ARCHITECTURE.md §4.2).
//!
//! When a user mapping is removed, other CPUs may still hold the old
//! translation. Instead of waiting for them (which would need interrupts
//! enabled and no locks held), the remover asks every CPU to flush with an
//! IPI and hands the pages that were mapped, and page-table pages, to a
//! deferred list tagged with the flush generation. They are released once
//! every started CPU has flushed at or after that generation; a CPU also
//! counts as flushed whenever it reloads CR3 for any reason.

use crate::layout::MAX_CPUS;
use crate::sync::SpinLock;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use core::any::Any;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Interrupt vector of the flush IPI.
pub const FLUSH_VECTOR: u8 = 0xF1;

static REQUESTED: AtomicU64 = AtomicU64::new(0);
static DONE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Local APIC ID + 1 of each started CPU (0 = not started).
static APIC: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(0) }; MAX_CPUS];

/// Something whose release waits for a flush: kept alive until then.
type Held = Box<dyn Any + Send>;
static DEFERRED: SpinLock<VecDeque<(u64, Held)>> = SpinLock::new(VecDeque::new());

/// Records that CPU `index` (with local APIC ID `apic_id`) is running and
/// takes part in shootdowns.
pub(crate) fn cpu_started(index: usize, apic_id: u32) {
    DONE[index].store(REQUESTED.load(Ordering::Acquire), Ordering::Release);
    APIC[index].store(apic_id + 1, Ordering::Release);
}

/// Reloads CR3 on this CPU, which drops every non-global translation, and
/// records the flush.
pub(crate) fn flush_local() {
    let generation = REQUESTED.load(Ordering::Acquire);
    let cr3 = crate::arch::read_cr3();
    // SAFETY: reloading the current CR3 changes no mapping; it only empties
    // the TLB of user and other non-global entries.
    unsafe { core::arch::asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags)) };
    note_flushed(generation);
}

/// Records that this CPU flushed after `generation` was requested (called
/// after any CR3 load).
pub(crate) fn note_flushed(generation: u64) {
    DONE[crate::gdt::cpu_index()].fetch_max(generation, Ordering::AcqRel);
}

/// The current generation, read before a CR3 load that counts as a flush.
pub fn generation() -> u64 {
    REQUESTED.load(Ordering::Acquire)
}

/// Asks every CPU to flush its TLB and returns the generation to wait for.
/// This CPU flushes at once; the others when their IPI arrives.
pub(crate) fn request() -> u64 {
    let generation = REQUESTED.fetch_add(1, Ordering::AcqRel) + 1;
    let me = crate::gdt::cpu_index();
    for (i, apic) in APIC.iter().enumerate() {
        let id = apic.load(Ordering::Acquire);
        if i != me && id != 0 {
            crate::interrupts::send_ipi_vector(id - 1, FLUSH_VECTOR);
        }
    }
    flush_local();
    generation
}

/// Whether every started CPU has flushed since `generation` was requested.
pub fn flushed(generation: u64) -> bool {
    APIC.iter().zip(&DONE).all(|(apic, done)| {
        apic.load(Ordering::Acquire) == 0 || done.load(Ordering::Acquire) >= generation
    })
}

/// Keeps `held` alive until every CPU has flushed after a new request.
pub(crate) fn release_after_flush(held: Held) -> u64 {
    let generation = request();
    DEFERRED.lock().push_back((generation, held));
    reclaim();
    generation
}

/// Drops deferred items whose flush has completed everywhere.
pub fn reclaim() {
    let ready: alloc::vec::Vec<Held> = {
        let mut list = DEFERRED.lock();
        let mut out = alloc::vec::Vec::new();
        while let Some((generation, _)) = list.front() {
            if !flushed(*generation) {
                break;
            }
            if let Some((_, held)) = list.pop_front() {
                out.push(held);
            }
        }
        out
    };
    drop(ready);
}

/// Waits (with interrupts enabled) until every CPU has flushed since
/// `generation`.
pub fn wait(generation: u64) {
    debug_assert!(crate::arch::interrupts_enabled());
    while !flushed(generation) {
        core::hint::spin_loop();
    }
}
