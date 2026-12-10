//! What the threads of `web` share: the network (`vros-fetch`: kept
//! connections, cookies, TLS) and the count of pages asked for.

use std::sync::atomic::AtomicU64;

pub struct Shared {
    pub net: vros_fetch::Net,
    /// Counts the pages asked for: work for an older page is dropped.
    pub page: AtomicU64,
}

impl Default for Shared {
    fn default() -> Shared {
        Shared {
            net: vros_fetch::Net::new("web"),
            page: AtomicU64::new(0),
        }
    }
}
