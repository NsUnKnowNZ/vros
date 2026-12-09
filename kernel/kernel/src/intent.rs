//! Intents (ARCHITECTURE.md §7.2): unforgeable evidence that a real input
//! event led to a spawn. Only holders of the `IntentMint` (given to `init`,
//! passed on as capability `intent-mint` to the input service) can make
//! one. An intent is good for one spawn within `INTENT_LIFETIME_NS` of its
//! minting; that spawn's provenance is `Cause::UserIntent` with the
//! intent's id.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use vros_abi::{Error, INTENT_LIFETIME_NS};

/// The right to mint intents (one exists; `init` holds it).
pub struct IntentMint;

/// A one-shot intent.
pub struct Intent {
    /// Unique within a boot, never 0.
    pub id: u64,
    minted_ns: u64,
    used: AtomicBool,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl Intent {
    /// A fresh intent, minted now.
    pub fn mint() -> Arc<Self> {
        Arc::new(Intent {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            minted_ns: vros_keel::clock::now_ns(),
            used: AtomicBool::new(false),
        })
    }

    /// Uses the intent up; its id, or `AccessDenied` if it was used before
    /// or has expired.
    pub fn take(&self) -> Result<u64, Error> {
        let age = vros_keel::clock::now_ns().saturating_sub(self.minted_ns);
        if age > INTENT_LIFETIME_NS || self.used.swap(true, Ordering::AcqRel) {
            return Err(Error::AccessDenied);
        }
        Ok(self.id)
    }
}
