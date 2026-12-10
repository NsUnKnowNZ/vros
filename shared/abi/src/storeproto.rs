//! Requests to the `store` service (docs/plans/M14.md step 4), on the
//! channel a program gets as capability `connect:store` (the shell). As
//! [`superproto`](crate::superproto): each request is one message of
//! UTF-8, a verb and its words separated by single spaces; each reply
//! starts with an `i32` status (0, or an [`Error`](crate::Error) code),
//! then UTF-8 text.
//!
//! - [`PLAN`] `install NAME... | remove NAME... | apply | upgrade`, then
//!   optionally `--from SOURCE` (a folder such as `/media/stick/repo`, or
//!   `http://host:port/path`) and `--unsigned` (D5: take the `*.vpkg`
//!   files in a folder source without a signed index). Edits
//!   `/volume/etc/system.toml` (install, remove), resolves it against the
//!   source's verified index and fetches what is missing. The reply says
//!   what will change. If nothing needs approving the new generation is
//!   made at once; otherwise it waits for [`APPROVE`].
//! - [`APPROVE`], carrying one `Intent` handle (the key press that typed
//!   it): makes the waiting plan the new generation. Without a fresh
//!   intent it is refused with `AccessDenied`.
//! - [`GENERATIONS`]: one line per generation: number, `current` or
//!   `-`, `good` or `-`, then `name@version` per package (`-` for none).
//! - [`ROLLBACK`] `[N]`: makes generation N (default: the one before the
//!   current) current. Nothing is copied.
//! - [`GC`]: deletes generations beyond `[system] keep` and store entries
//!   no kept generation uses; the reply lists what went.
//! - [`APPS`]: one line per app in the current generation:
//!   `app package version description...`.
//! - [`EXEC`] `APP`: the reply carries one handle, the app's program as
//!   executable memory, and its text is `package version generation
//!   unsigned(0|1) image-length permission,...` (`-` for no permissions).
//! - [`GOOD`]: the current generation started (the shell has drawn its
//!   first frame); it becomes the one boots fall back to.

/// Plan (and for changes nobody needs to approve, make) a generation.
pub const PLAN: &[u8] = b"plan ";
/// Approve the waiting plan (with an intent).
pub const APPROVE: &[u8] = b"approve";
/// List the generations.
pub const GENERATIONS: &[u8] = b"generations";
/// Switch to an older generation.
pub const ROLLBACK: &[u8] = b"rollback";
/// Delete what no kept generation uses.
pub const GC: &[u8] = b"gc";
/// The current generation's apps, one per line: name, package, version,
/// approved permissions (comma-separated, `-` for none) and description,
/// separated by tabs.
pub const APPS: &[u8] = b"apps";
/// An app's program, runnable.
pub const EXEC: &[u8] = b"exec ";
/// The current generation started well.
pub const GOOD: &[u8] = b"good";
/// Most bytes in a reply.
pub const REPLY_MAX: usize = 16 * 1024;
