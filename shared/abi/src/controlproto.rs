//! Requests to the shell's command executor (M7, docs/plans/M7.md step 4),
//! on the channel an app gets as capability `control`. The shell runs
//! every command, whether it came from a key, the Lens, the Command
//! surface or this channel, so the UI and the `vros` CLI cannot drift
//! apart.
//!
//! Each request is one message:
//! - a command line, UTF-8, in the grammar of the `vros-command` crate
//!   (`vros proc limit task2/hog --cpu 10%`);
//! - or [`CONNECT`] with one channel handle: the shell serves that channel
//!   as another control connection (so a program can be given its own,
//!   as `term` does for `vros`).
//!
//! Each reply starts with an `i32` status (0, or an
//! [`Error`](crate::Error) code), then UTF-8 text: the answer, or why the
//! command failed.

/// Serve the attached channel as another control connection.
pub const CONNECT: &[u8] = b"connect";
