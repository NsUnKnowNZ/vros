//! VROS-specific extensions (ARCHITECTURE.md §9.2).

#![stable(feature = "rust1", since = "1.0.0")]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod ffi;
pub mod process;

/// The VROS runtime std is built on: system calls, handles, accounts and
/// channels.
#[unstable(feature = "vros_rt", issue = "none")]
pub use vros_rt as rt;

#[stable(feature = "rust1", since = "1.0.0")]
pub mod prelude {
    #[doc(no_inline)]
    #[stable(feature = "rust1", since = "1.0.0")]
    pub use super::ffi::{OsStrExt, OsStringExt};
}
