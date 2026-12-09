//! Hardware entropy: RDSEED, else RDRAND (ARCHITECTURE.md §6.2), to seed the
//! kernel's random generator.

use core::arch::asm;
use core::sync::atomic::{AtomicU8, Ordering};

const UNKNOWN: u8 = 0;
const HAS_RDSEED: u8 = 1 << 1;
const HAS_RDRAND: u8 = 1 << 2;
/// Set once the features are known.
const KNOWN: u8 = 1 << 0;

static FEATURES: AtomicU8 = AtomicU8::new(UNKNOWN);

fn features() -> u8 {
    let f = FEATURES.load(Ordering::Relaxed);
    if f & KNOWN != 0 {
        return f;
    }
    // CPUID leaf 1 ECX bit 30: RDRAND; leaf 7 EBX bit 18: RDSEED. (CPUID
    // costs a VM exit under a hypervisor, so the answer is kept.)
    let mut f = KNOWN;
    if crate::arch::cpuid(1, 0).ecx & (1 << 30) != 0 {
        f |= HAS_RDRAND;
    }
    if crate::arch::cpuid(0, 0).eax >= 7 && crate::arch::cpuid(7, 0).ebx & (1 << 18) != 0 {
        f |= HAS_RDSEED;
    }
    FEATURES.store(f, Ordering::Relaxed);
    f
}

/// Which hardware sources this CPU has: `(rdseed, rdrand)`.
pub fn sources() -> (bool, bool) {
    let f = features();
    (f & HAS_RDSEED != 0, f & HAS_RDRAND != 0)
}

fn rdseed() -> Option<u64> {
    let value: u64;
    let ok: u8;
    // SAFETY: only called when CPUID reports RDSEED (so it cannot raise #UD);
    // it writes the two output registers and the flags, nothing else.
    unsafe {
        asm!("rdseed {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok, options(nomem, nostack))
    };
    (ok != 0).then_some(value)
}

fn rdrand() -> Option<u64> {
    let value: u64;
    let ok: u8;
    // SAFETY: only called when CPUID reports RDRAND; as for `rdseed`.
    unsafe {
        asm!("rdrand {v}", "setc {ok}", v = out(reg) value, ok = out(reg_byte) ok, options(nomem, nostack))
    };
    (ok != 0).then_some(value)
}

/// 64 bits from the CPU's entropy source: RDSEED (true entropy) if it has
/// it, else RDRAND (a hardware DRBG), each retried a few times as Intel and
/// AMD advise. `None` if the CPU has neither or both keep failing.
pub fn hardware_u64() -> Option<u64> {
    let f = features();
    // RDSEED first, but only twice: it often has nothing ready, and under
    // a hypervisor each try may be a VM exit (13.8 ms for the boot seed on
    // CI's nested KVM with 20 tries); RDRAND's generator is reseeded from
    // the same source.
    if f & HAS_RDSEED != 0
        && let Some(v) = (0..2).find_map(|_| rdseed())
    {
        return Some(v);
    }
    if f & HAS_RDRAND != 0 {
        return (0..10).find_map(|_| rdrand());
    }
    None
}
