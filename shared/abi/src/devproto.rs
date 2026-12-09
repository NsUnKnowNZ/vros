//! Requests to `devmgr` (M4), on the channel a client gets through the
//! supervisor (`connect:devmgr`). Each request is one message; the reply
//! starts with an `i32` status as in [`fsproto`](crate::fsproto) (0, or an
//! [`Error`](crate::Error) code).
//!
//! - `open <class>` (`block`, `input`, ...) or `open <driver>`: the reply
//!   carries a new channel to a driver offering that class, or to that
//!   driver. When the driver ends, the
//!   channel's peer closes; ask again for one to its restarted instance.
//! - `list <class>` or `list <driver>`: the reply's bytes after the status
//!   are the matching drivers' instance names, one per line: the driver's
//!   name, then `@` and the PCI function (`input-virtio@01:00.0`); the
//!   i8042's driver is named alone. `open` takes an instance name too.
//! - `watch`: the reply carries a new channel on which `devmgr` sends a
//!   message (`changed`) whenever drivers come or go (USB devices plugged
//!   in or out, a controller ending). Read `list` again then.
//! - `kill <driver>`: test images only (`devmgr --test-controls`): ends a
//!   driver, which `devmgr` then restarts; `stop <driver>`: the same
//!   without the restart.
//!
//! A driver receives client connections on its `accept` channel: each
//! message is the client's name with one channel handle, as from the
//! supervisor.

/// Opens a channel to a driver of a class.
pub const OPEN: &[u8] = b"open ";
/// A channel told when drivers come or go.
pub const WATCH: &[u8] = b"watch";
/// Lists the instances of a class or driver.
pub const LIST: &[u8] = b"list ";
/// Ends a driver (test images only).
pub const KILL: &[u8] = b"kill ";
/// Ends a driver for good (test images only).
pub const STOP: &[u8] = b"stop ";
