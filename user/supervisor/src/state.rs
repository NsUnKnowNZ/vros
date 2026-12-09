//! The supervisor's state on the root volume (docs/plans/M8.md step 7):
//! the services turned off, one name a line, in
//! `volume/system/state/services-off`, so they stay off after a reboot.
//! The supervisor reaches `fs` through its accept channel (it started it),
//! with a connection of its own for each use.

use alloc::string::String;
use alloc::vec::Vec;
use vros_rt::fs as rfs;
use vros_rt::fsproto::open;
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, clock_ns};

const DIRS: [&[u8]; 2] = [b"volume/system", b"volume/system/state"];
const FILE: &[u8] = b"volume/system/state/services-off";

/// Runs `f` with a new connection to `fs` (its accept channel `accept`)
/// as the namespace.
fn with_fs<T>(accept: Handle, f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    let (ours, theirs) = sys::channel_create()?;
    if let Err(e) = sys::channel_send(accept, b"supervisor", &[theirs]) {
        let _ = sys::handle_close(ours);
        let _ = sys::handle_close(theirs);
        return Err(e);
    }
    let before = rfs::set_namespace(ours);
    let result = f();
    rfs::set_namespace(before);
    let _ = sys::handle_close(ours);
    result
}

/// Waits up to `ms` for `fs` to have the root volume; whether it does.
pub fn wait_volume(accept: Handle, ms: u64) -> bool {
    let until = clock_ns() + ms * 1_000_000;
    loop {
        if with_fs(accept, || rfs::stat(b"volume")).is_ok() {
            return true;
        }
        if clock_ns() >= until {
            return false;
        }
        vros_rt::thread::sleep_until(clock_ns() + 50_000_000);
    }
}

/// The services saved as off (none if the file is missing).
pub fn load(accept: Handle) -> Result<Vec<String>, Error> {
    with_fs(accept, || {
        let session = match rfs::open_file(FILE, 0) {
            Ok((_, rfs::Opened::Session(s))) => s,
            Ok(_) => return Err(Error::InvalidArgument),
            Err(Error::NotFound) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut text = Vec::new();
        let mut buf = alloc::vec![0u8; 4096];
        let result = loop {
            match rfs::read_at(session, text.len() as u64, &mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) if text.len() < 65536 => text.extend_from_slice(&buf[..n]),
                Ok(_) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        let _ = rfs::close(session);
        result?;
        Ok(String::from_utf8_lossy(&text)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect())
    })
}

/// Saves `names` as the services that are off, durably.
pub fn save(accept: Handle, names: &[&str]) -> Result<(), Error> {
    with_fs(accept, || {
        for d in DIRS {
            match rfs::mkdir(d) {
                Ok(()) | Err(Error::AlreadyExists) => {}
                Err(e) => return Err(e),
            }
        }
        let flags = open::WRITE | open::CREATE | open::TRUNCATE;
        let session = match rfs::open_file(FILE, flags)? {
            (_, rfs::Opened::Session(s)) => s,
            (_, rfs::Opened::Object(h)) => {
                let _ = sys::handle_close(h);
                return Err(Error::InvalidArgument);
            }
        };
        let mut text = String::new();
        for n in names {
            text.push_str(n);
            text.push('\n');
        }
        let mut buf = alloc::vec![0u8; 13 + text.len()];
        buf[13..].copy_from_slice(text.as_bytes());
        let result =
            rfs::write_at(session, 0, &mut buf, text.len()).and_then(|_| rfs::sync(session));
        let _ = rfs::close(session);
        result
    })
}
