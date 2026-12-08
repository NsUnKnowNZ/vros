//! Requests to `devmgr` (M4), on the channel a client gets through the
//! supervisor (`connect:devmgr`). Each request is one message; the reply
//! starts with an `i32` status as in [`fsproto`](crate::fsproto) (0, or an
//! [`Error`](crate::Error) code).
//!
//! - `open <class>` (`block`, `input`, ...): the reply carries a new
//!   channel to a driver offering that class. When the driver ends, the
//!   channel's peer closes; ask again for one to its restarted instance.
//! - `kill <driver>`: test images only (`devmgr --test-controls`): ends a
//!   driver, which `devmgr` then restarts.
//!
//! A driver receives client connections on its `accept` channel: each
//! message is the client's name with one channel handle, as from the
//! supervisor.

/// Opens a channel to a driver of a class.
pub const OPEN: &[u8] = b"open ";
/// Ends a driver (test images only).
pub const KILL: &[u8] = b"kill ";
