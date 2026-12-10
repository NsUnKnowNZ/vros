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
//! - [`CLIPBOARD`] `(length)`, with one handle when `length > 0`: the
//!   answer to [`PASTE`], a read-only memory object holding the
//!   clipboard's text (`length` bytes, UTF-8).
//! - [`REFUSED`]: the answer to a [`PASTE`] the shell did not allow (the
//!   window does not have focus, or no key press went to it within
//!   [`PASTE_WINDOW_NS`]); the body is the reason, UTF-8.
//!
//! App to shell:
//! - [`TITLE`]: its window's title, UTF-8.
//! - [`COPY`] `(length)`, with one handle: a memory object holding text
//!   (`length` bytes, UTF-8, at most [`CLIPBOARD_MAX`]) that becomes the
//!   clipboard (M17). The shell keeps its own copy.
//! - [`PASTE`]: asks for the clipboard; answered with [`CLIPBOARD`] or
//!   [`REFUSED`]. An app can read the clipboard only when the user has
//!   just pressed a key in its focused window.
//! - [`NOTIFY`]: a notification (M17): one line of UTF-8 text, at most
//!   [`NOTIFY_MAX`] bytes. The shell shows it on a card for a few
//!   seconds, names the app, and keeps it; an app's second within a
//!   second is dropped and counted.
//!
//! [`inputproto::Record`]: crate::inputproto::Record

pub const KEY: u32 = 1;
pub const SIZE: u32 = 2;
pub const CLOSE: u32 = 3;
pub const TASK: u32 = 4;
pub const THEME: u32 = 5;
pub const CLIPBOARD: u32 = 6;
pub const REFUSED: u32 = 7;
pub const TITLE: u32 = 16;
pub const COPY: u32 = 17;
pub const PASTE: u32 = 18;
pub const NOTIFY: u32 = 19;

/// Most bytes of a notification's text.
pub const NOTIFY_MAX: usize = 200;

/// Most bytes of text the clipboard holds.
pub const CLIPBOARD_MAX: usize = 1 << 20;

/// How long after a key press in a window its app may ask for the
/// clipboard.
pub const PASTE_WINDOW_NS: u64 = 1_000_000_000;

/// Most bytes in one message.
pub const MAX: usize = 256;
