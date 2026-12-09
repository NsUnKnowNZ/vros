//! Requests to the supervisor (M7, docs/plans/M7.md step 5), on the
//! channel a service gets as capability `supervisor` (the shell, which
//! runs `vros svc ...`). Each request is one message, UTF-8; each reply
//! starts with an `i32` status (0, or an [`Error`](crate::Error) code),
//! then UTF-8 text.
//!
//! - [`SERVICES`]: one line per service, in manifest order: its name,
//!   state, pid (0 when not running), restarts, and the services it
//!   depends on (comma-separated, `-` for none), separated by single
//!   spaces. States: `running`; `waiting` (to be restarted); `stopped`
//!   (ended, not restarted by its policy); `off` (turned off).
//! - [`LOG`] `<name>`: the last [`LOG_ANSWER`] bytes (at most) of its log,
//!   from the start of a line.
//! - [`OFF`] `<name>`: stops it and keeps it stopped until turned on again
//!   (this boot). A service cannot turn itself off.
//! - [`ON`] `<name>`: lets it run again, starting it now.

/// List the services.
pub const SERVICES: &[u8] = b"services";
/// A service's log.
pub const LOG: &[u8] = b"log ";
/// Turn a service on.
pub const ON: &[u8] = b"on ";
/// Turn a service off.
pub const OFF: &[u8] = b"off ";
/// Most log bytes one answer carries.
pub const LOG_ANSWER: usize = 8192;
