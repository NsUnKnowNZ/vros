pub use super::common::Args;
use crate::ffi::OsString;
use crate::os::vros::ffi::OsStringExt;

/// The arguments from the start-up block (none without one).
pub fn args() -> Args {
    Args::new(vros_rt::env::args().map(|a| OsString::from_vec(a.to_vec())).collect())
}
