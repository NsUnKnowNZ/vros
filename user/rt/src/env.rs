//! The start-up block (see `vros_abi::block`): arguments, environment and
//! stdio handles the spawner passed. Mapped read-only once at start-up and
//! kept for the life of the process, so the accessors hand out `'static`
//! slices without copying.

use crate::block::{self, Block, Handles, Strings};
use crate::{perm, sys};
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

static ADDR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static LEN: AtomicUsize = AtomicUsize::new(0);

/// Maps the block named by a start-up argument (if it names one). Called
/// once by the entry point; a malformed block counts as none.
pub(crate) fn init(arg: u64) {
    if arg & block::ARG_FLAG == 0 {
        return;
    }
    let mo = arg as u32;
    let mut header = [0u8; block::HEADER];
    let len = match sys::mo_read(mo, 0, &mut header) {
        Ok(()) => Block::length(&header).filter(|&l| l <= block::MAX),
        Err(_) => None,
    };
    let mapped = len.and_then(|len| {
        let pages = len.next_multiple_of(4096);
        sys::vm_map(mo, 0, pages, perm::READ).ok().map(|m| (m, len))
    });
    let _ = sys::handle_close(mo);
    if let Some((m, len)) = mapped {
        let bytes = m.leak();
        if Block::parse(&bytes[..len]).is_some() {
            LEN.store(len, Ordering::Relaxed);
            ADDR.store(bytes.as_ptr().cast_mut(), Ordering::Release);
        }
    }
}

/// The block, if the spawner passed a valid one.
pub fn block() -> Option<Block<'static>> {
    let addr = ADDR.load(Ordering::Acquire);
    if addr.is_null() {
        return None;
    }
    let len = LEN.load(Ordering::Relaxed);
    // `init` stored a leaked, read-only mapping of at least `len` bytes.
    Block::parse(leaked(addr, len))
}

fn leaked(addr: *mut u8, len: usize) -> &'static [u8] {
    // SAFETY: `addr`/`len` come from `Mapping::leak` in `init` (published
    // with release ordering after `LEN`), so they describe memory that stays
    // mapped and is never written.
    unsafe { core::slice::from_raw_parts(addr, len) }
}

/// The process arguments (none without a block).
pub fn args() -> Strings<'static> {
    block().map_or_else(Strings::default, |b| b.args())
}

/// The environment as (key, value) pairs.
pub fn vars() -> impl Iterator<Item = (&'static [u8], &'static [u8])> {
    block().into_iter().flat_map(|b| b.env())
}

/// The value of variable `key` at start-up.
pub fn var(key: &[u8]) -> Option<&'static [u8]> {
    vars().find(|(k, _)| *k == key).map(|(_, v)| v)
}

/// The handle a capability arrived as: the spawner names each in a
/// `VROS_CAP_<name>` variable (the supervisor's convention, ARCHITECTURE.md
/// §10.2), such as `VROS_CAP_pci-root=7`.
pub fn capability(name: &str) -> Option<sys::Handle> {
    vars().find_map(|(k, v)| {
        let rest = k.strip_prefix(b"VROS_CAP_")?;
        (rest == name.as_bytes()).then(|| core::str::from_utf8(v).ok()?.parse().ok())?
    })
}

/// The stdio, namespace and account handles the block names.
pub fn handles() -> Handles {
    block().map(|b| b.handles).unwrap_or_default()
}
