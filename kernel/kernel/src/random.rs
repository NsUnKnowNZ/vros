//! The kernel's random generator behind `random_get` (ARCHITECTURE.md
//! §6.2): ChaCha20 with fast key erasure (`vros-chacha20`), seeded from the
//! CPU's RDSEED/RDRAND and reseeded from it about once a second.

use crate::sched;
use vros_chacha20::Rng;
use vros_keel::clock;
use vros_keel::entropy;
use vros_keel::sync::SpinLock;

/// Most bytes produced under the lock at a time.
pub const CHUNK: usize = 256;

struct State {
    rng: Rng,
    reseeded_at: u64,
}

static STATE: SpinLock<Option<State>> = SpinLock::new(None);

/// Where the seed came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// RDSEED or RDRAND.
    Hardware,
    /// No hardware source: TSC timing jitter only, which is weak.
    TimingOnly,
}

/// 32 bytes of entropy: hardware if the CPU has it, mixed with TSC readings
/// either way.
fn entropy() -> ([u8; 32], Source) {
    let mut seed = [0u8; 32];
    let mut source = Source::Hardware;
    for chunk in seed.as_chunks_mut::<8>().0 {
        let tsc = clock::raw_tsc();
        let word = match entropy::hardware_u64() {
            Some(v) => v ^ tsc.rotate_left(32),
            None => {
                source = Source::TimingOnly;
                // Spin a varying while and keep the low bits of the time
                // it took; weak, but better than a constant.
                let mut x = tsc;
                for _ in 0..64 {
                    let t = clock::raw_tsc();
                    x = x.rotate_left(5) ^ t;
                }
                x
            }
        };
        *chunk = word.to_le_bytes();
    }
    (seed, source)
}

/// Seeds the generator. Call once at boot, after the clock is calibrated.
pub fn init() -> Source {
    let (seed, source) = entropy();
    *STATE.lock() = Some(State {
        rng: Rng::new(seed),
        reseeded_at: clock::raw_tsc(),
    });
    source
}

/// Fills `out` (at most [`CHUNK`] bytes) with random bytes.
pub fn fill(out: &mut [u8]) {
    debug_assert!(out.len() <= CHUNK);
    let now = clock::raw_tsc();
    let mut fresh = None;
    {
        let state = STATE.lock();
        let due = state
            .as_ref()
            .is_none_or(|s| now.saturating_sub(s.reseeded_at) > sched::ns_to_tsc(1_000_000_000));
        drop(state);
        if due {
            // Outside the lock: RDSEED may retry for a while.
            fresh = Some(entropy().0);
        }
    }
    let mut state = STATE.lock();
    let s = state.get_or_insert_with(|| State {
        rng: Rng::new(entropy().0),
        reseeded_at: now,
    });
    if let Some(e) = fresh {
        s.rng.reseed(&e);
        s.reseeded_at = now;
    }
    s.rng.fill(out);
}

/// A random value below `bound` (> 0), for address randomisation.
pub fn below(bound: u64) -> u64 {
    let mut b = [0u8; 8];
    fill(&mut b);
    // The modulo bias is below bound / 2^64: irrelevant for addresses.
    u64::from_le_bytes(b) % bound.max(1)
}
