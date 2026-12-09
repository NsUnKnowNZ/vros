//! The root volume (docs/plans/M8.md): found among `devmgr`'s block
//! devices, mounted with `vros-vrfs`, and committed every few seconds,
//! after much writing, and on `SYNC`.

use crate::blk::Blk;
use std::os::vros::rt::sys::Handle;
use std::os::vros::rt::{Error, clock_ns, process};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vros_vrfs::{Fs, Id};

/// How long after the first change a commit happens at the latest.
pub(crate) const COMMIT_NS: u64 = 5_000_000_000;
/// Data written since the last commit that makes one happen at once.
pub(crate) const COMMIT_BYTES: u64 = 64 << 20;
/// How long to look for a block device at start.
const FIND_NS: u64 = 10_000_000_000;

pub(crate) struct Volume {
    pub(crate) fs: Fs<Blk>,
    /// When the first change since the last commit was made.
    pub(crate) dirty_since: Option<u64>,
}

/// The volume, once the mounting thread has found it.
pub(crate) type Shared = Arc<Mutex<Option<Volume>>>;

impl Volume {
    /// Commits, logging a failure (the mount then refuses changes).
    pub(crate) fn commit(&mut self) -> Result<(), Error> {
        self.dirty_since = None;
        self.fs.commit().map_err(|e| {
            println!("fs: commit failed: {e:?}; the volume keeps its last committed state");
            error(e)
        })
    }

    /// After a change: notes the time, and commits now if much was
    /// written.
    pub(crate) fn changed(&mut self) -> Result<(), Error> {
        if self.fs.dirty_bytes() >= COMMIT_BYTES {
            return self.commit();
        }
        if self.dirty_since.is_none() && self.fs.dirty() {
            self.dirty_since = Some(clock_ns());
        }
        Ok(())
    }

    /// When the next timed commit is due (0: none).
    pub(crate) fn deadline(&self) -> u64 {
        self.dirty_since.map_or(0, |t| t + COMMIT_NS)
    }
}

/// The `Error` for a volume error.
pub(crate) fn error(e: vros_vrfs::Error) -> Error {
    use vros_vrfs::Error as V;
    match e {
        V::Io | V::Broken => Error::IoError,
        V::Corrupt(_) | V::NotVrfs => Error::Corrupt,
        V::NoSpace => Error::NoSpace,
        V::NotFound => Error::NotFound,
        V::Exists => Error::AlreadyExists,
        V::NotDir => Error::NotADirectory,
        V::IsDir => Error::IsADirectory,
        V::NotEmpty => Error::DirectoryNotEmpty,
        V::BadName | V::Invalid => Error::InvalidArgument,
    }
}

/// Walks `names` from directory `at`.
pub(crate) fn walk(fs: &mut Fs<Blk>, mut at: Id, names: &[&str]) -> Result<Id, Error> {
    for name in names {
        at = fs.lookup(at, name).map_err(error)?;
    }
    Ok(at)
}

/// Finds the first writable block device holding a volume and mounts it
/// into `shared` (the body of a thread: the boot archive is served
/// meanwhile). Gives up after a few seconds without one.
pub(crate) fn find(devmgr: Handle, shared: Shared) {
    let give_up = clock_ns() + FIND_NS;
    let mut tried: Vec<String> = Vec::new();
    let mut blank: Vec<String> = Vec::new();
    loop {
        let mut list = [0u8; 1024];
        let n = process::list_devices(devmgr, "block", &mut list).unwrap_or(0);
        let names = String::from_utf8_lossy(&list[..n]).into_owned();
        for name in names.lines().filter(|l| !l.is_empty()) {
            if tried.iter().any(|t| t == name) {
                continue;
            }
            tried.push(name.to_string());
            let blk = match process::open_device(devmgr, name).and_then(Blk::connect) {
                Ok(b) => b,
                Err(e) => {
                    println!("fs: cannot use {name}: {e:?}");
                    continue;
                }
            };
            if blk.info.read_only {
                continue;
            }
            match Fs::mount(blk) {
                Ok(mut fs) => {
                    fs.set_time(clock_ns());
                    println!(
                        "fs: volume on {name}: {} blocks, {} free, generation {}",
                        fs.blocks(),
                        fs.free_blocks(),
                        fs.generation()
                    );
                    if let Ok(mut v) = shared.lock() {
                        *v = Some(Volume {
                            fs,
                            dirty_since: None,
                        });
                    }
                    return;
                }
                Err(vros_vrfs::Error::NotVrfs) => {
                    // Perhaps blank, and `mkfs` about to format it: look
                    // again until giving up.
                    tried.pop();
                    if !blank.iter().any(|t| t == name) {
                        println!("fs: {name} holds no volume (yet)");
                        blank.push(name.to_string());
                    }
                }
                Err(e) => println!("fs: {name} holds a damaged volume: {e:?}"),
            }
        }
        if clock_ns() > give_up {
            println!("fs: no volume found; serving the boot archive only");
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
