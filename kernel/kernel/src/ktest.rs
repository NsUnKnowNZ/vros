//! The in-kernel test suite, run before `init` when the boot configuration
//! sets `kernel_tests = true` (test images only).
//!
//! Output, one line per test, parsed by `cargo xtask test`:
//! `test: kernel::<name> ... ok` or `test: kernel::<name> ... FAILED: <why>`,
//! then `tests: kernel: <n> passed, <m> failed`.

use crate::kprintln;
use alloc::vec::Vec;
use vros_keel::frames;

type Test = (&'static str, fn() -> Result<(), &'static str>);

const TESTS: &[Test] = &[
    ("frames::single_frame", || {
        frames::selftest::alloc_free_roundtrip(&[0])
    }),
    ("frames::mixed_orders", || {
        frames::selftest::alloc_free_roundtrip(&[0, 3, 0, 9, 1, 0, 5, 2, 0])
    }),
    ("frames::large_blocks", || {
        frames::selftest::alloc_free_roundtrip(&[10, 12])
    }),
    ("frames::buddies_merge", || {
        frames::selftest::interleaved_free(256)
    }),
    ("frames::order_for", order_for),
    ("frames::accounting", accounting),
    ("heap::large_allocation_returns_frames", heap_large),
];

fn order_for() -> Result<(), &'static str> {
    let cases = [
        (0, 0),
        (1, 0),
        (2, 1),
        (3, 2),
        (4, 2),
        (5, 3),
        (512, 9),
        (513, 10),
    ];
    cases
        .iter()
        .all(|&(n, k)| frames::order_for(n) == k)
        .then_some(())
        .ok_or("wrong order for a frame count")
}

fn accounting() -> Result<(), &'static str> {
    let s = frames::stats();
    let blocks = frames::free_blocks();
    let listed: u64 = blocks
        .iter()
        .enumerate()
        .map(|(k, &n)| u64::from(n) << k)
        .sum();
    if s.free > s.total || s.metadata == 0 {
        return Err("inconsistent totals");
    }
    // Metadata is 16 bytes per frame: at least total/256 frames of it.
    if s.metadata < s.total / 256 {
        return Err("metadata array smaller than 16 bytes per frame");
    }
    (listed == s.free)
        .then_some(())
        .ok_or("free lists disagree with the free count")
}

fn heap_large() -> Result<(), &'static str> {
    let before = frames::stats().free;
    let v: Vec<u8> = alloc::vec![7; 200 * 1024];
    if frames::stats().free >= before || v.iter().any(|&b| b != 7) {
        return Err("large allocation did not come from the frame allocator");
    }
    drop(v);
    (frames::stats().free == before)
        .then_some(())
        .ok_or("frames not returned when the allocation was dropped")
}

/// Runs every test and returns whether all passed.
pub fn run() -> bool {
    let mut failed = 0;
    for (name, test) in TESTS {
        match test() {
            Ok(()) => kprintln!("test: kernel::{name} ... ok"),
            Err(why) => {
                failed += 1;
                kprintln!("test: kernel::{name} ... FAILED: {why}");
            }
        }
    }
    kprintln!(
        "tests: kernel: {} passed, {failed} failed",
        TESTS.len() - failed
    );
    failed == 0
}
