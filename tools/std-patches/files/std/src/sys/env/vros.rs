//! The environment: the start-up block's variables (ARCHITECTURE.md §9.2:
//! a plain key/value list, nothing inherited implicitly), copied on first
//! use into a process-local list that `set_var` and `remove_var` change.

pub use super::common::Env;
use crate::ffi::{OsStr, OsString};
use crate::io;
use crate::os::vros::ffi::{OsStrExt, OsStringExt};
use crate::sync::Mutex;

static VARS: Mutex<Option<Vec<(OsString, OsString)>>> = Mutex::new(None);

fn with_vars<R>(f: impl FnOnce(&mut Vec<(OsString, OsString)>) -> R) -> R {
    let mut guard = VARS.lock().unwrap_or_else(|e| e.into_inner());
    let vars = guard.get_or_insert_with(|| {
        vros_rt::env::vars()
            .map(|(k, v)| (OsString::from_vec(k.to_vec()), OsString::from_vec(v.to_vec())))
            .collect()
    });
    f(vars)
}

pub fn env() -> Env {
    Env::new(with_vars(|vars| vars.clone()))
}

pub fn getenv(key: &OsStr) -> Option<OsString> {
    with_vars(|vars| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
}

pub unsafe fn setenv(key: &OsStr, val: &OsStr) -> io::Result<()> {
    if key.is_empty() || key.as_bytes().contains(&b'=') {
        return Err(io::const_error!(io::ErrorKind::InvalidInput, "invalid environment variable name"));
    }
    with_vars(|vars| match vars.iter_mut().find(|(k, _)| k == key) {
        Some((_, v)) => *v = val.to_owned(),
        None => vars.push((key.to_owned(), val.to_owned())),
    });
    Ok(())
}

pub unsafe fn unsetenv(key: &OsStr) -> io::Result<()> {
    with_vars(|vars| vars.retain(|(k, _)| k != key));
    Ok(())
}
