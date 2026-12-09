//! Between the shell and an app it started (M6, docs/plans/M6.md step 5):
//! one channel, passed to the app as capability `app`. Each message is a
//! `u32` kind and its body, little-endian.
//!
//! Shell to app:
//! - [`KEY`]: a key for the app, as an [`inputproto::Record`]
//!   (`Record::SIZE` bytes). The shell keeps `Super` combinations.
//! - [`SIZE`] `(width, height, scale_milli)`: the size, in physical
//!   pixels, its window's content surface should have now (sent first, and
//!   again when the window changes size; the app makes a new surface).
//! - [`CLOSE`]: the window was closed (`Super+W`); the app should end.
//! - [`TASK`] `(colour)`: its window moved to a task with this colour
//!   (index on the task colour wheel); focus marks it draws use it.
//! - [`THEME`] `(length)`, with one handle: a read-only memory object
//!   holding the theme's `theme.toml` (`length` bytes, UTF-8), sent before
//!   the first `SIZE` and again whenever the theme changes. The app
//!   resolves it (`Tokens::from_toml`) and draws with it from then on.
//!
//! App to shell:
//! - [`TITLE`]: its window's title, UTF-8.
//!
//! [`inputproto::Record`]: crate::inputproto::Record

pub const KEY: u32 = 1;
pub const SIZE: u32 = 2;
pub const CLOSE: u32 = 3;
pub const TASK: u32 = 4;
pub const THEME: u32 = 5;
pub const TITLE: u32 = 16;

/// Most bytes in one message.
pub const MAX: usize = 256;
