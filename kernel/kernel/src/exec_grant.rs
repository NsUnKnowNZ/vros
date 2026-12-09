//! The right to make memory executable (docs/plans/M14.md, decision D1).
//! Code otherwise only ever comes from the boot archive the kernel loaded
//! (`mo_copy` keeps `EXECUTE` only on copies of executable memory). One
//! `ExecGrant` exists; `init` holds it and passes it on as capability
//! `exec-grant` to the `store` service alone, which checks that what it
//! makes runnable belongs to an installed, verified package.

use crate::kprintln;
use crate::memory::MemoryObject;
use alloc::sync::Arc;
use vros_abi::Error;

/// The right to make memory executable (one exists; `init` holds it).
pub struct ExecGrant;

/// Bytes copied a page at a time.
const PAGE: u64 = 4096;

/// A new memory object, charged to `account`, holding `len` bytes of `src`
/// from `offset`, for the caller to hand out executable and never
/// writable. Logs the grant with the bytes' BLAKE3 hash and `pid`.
pub fn copy_executable(
    src: &MemoryObject,
    offset: u64,
    len: u64,
    account: Arc<crate::account::Account>,
    memory: Arc<core::sync::atomic::AtomicU64>,
    pid: u64,
) -> Result<Arc<MemoryObject>, Error> {
    if len == 0 || offset.checked_add(len).is_none_or(|end| end > src.size()) {
        return Err(Error::InvalidArgument);
    }
    let dst = MemoryObject::made_by(account, len, Some(memory))?;
    let mut hasher = vros_blake3::Hasher::new();
    let mut page = alloc::vec![0u8; PAGE as usize];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(PAGE) as usize;
        src.read(offset + done, &mut page[..n])?;
        hasher.update(&page[..n]);
        dst.write(done, &page[..n])?;
        done += n as u64;
    }
    let hash = hasher.finalize();
    let mut hex = [0u8; 16];
    for (i, b) in hash[..8].iter().enumerate() {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";
        hex[2 * i] = DIGITS[usize::from(b >> 4)];
        hex[2 * i + 1] = DIGITS[usize::from(b & 15)];
    }
    kprintln!(
        "kernel: exec grant: pid {pid} made {len} bytes runnable (blake3 {}...)",
        core::str::from_utf8(&hex).unwrap_or("?")
    );
    Ok(dst)
}
