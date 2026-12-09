//! Volumes on block devices (docs/plans/M8.md): the root volume (VRFS,
//! committed every few seconds, after much writing, and on `SYNC`) and
//! FAT32 media (under `media/<name>`, flushed on the same schedule), found
//! among `devmgr`'s block devices by a thread of their own.

use crate::blk::Blk;
use std::os::vros::rt::sys::Handle;
use std::os::vros::rt::{Error, clock_ns, process, signal, sys};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vros_fat::Fat;
use vros_vrfs::{Fs, Id};

/// How long after the first change a commit happens at the latest.
pub(crate) const COMMIT_NS: u64 = 5_000_000_000;
/// Data written since the last commit that makes one happen at once.
pub(crate) const COMMIT_BYTES: u64 = 64 << 20;
/// How long to look for block devices at start.
const FIND_NS: u64 = 10_000_000_000;

pub(crate) struct Volume {
    pub(crate) fs: Fs<Blk>,
    /// When the first change since the last commit was made.
    pub(crate) dirty_since: Option<u64>,
}

/// A FAT32 volume.
pub(crate) struct Media {
    pub(crate) name: String,
    /// The block device it is on.
    pub(crate) device: String,
    pub(crate) fat: Fat<Blk>,
    pub(crate) dirty_since: Option<u64>,
}

/// What is mounted.
#[derive(Default)]
pub(crate) struct Mounts {
    pub(crate) root: Option<Volume>,
    pub(crate) media: Vec<Media>,
}

/// The mounts, filled in by the finding thread.
pub(crate) type Shared = Arc<Mutex<Mounts>>;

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
}

impl Media {
    pub(crate) fn flush(&mut self) -> Result<(), Error> {
        self.dirty_since = None;
        self.fat.flush().map_err(|e| {
            println!("fs: media/{}: flush failed: {e:?}", self.name);
            fat_error(e)
        })
    }

    pub(crate) fn changed(&mut self) {
        if self.dirty_since.is_none() {
            self.dirty_since = Some(clock_ns());
        }
    }
}

impl Mounts {
    /// Commits and flushes everything whose time has come (all if
    /// `all`); the next deadline (0: none).
    pub(crate) fn tick(&mut self, all: bool) -> Result<u64, Error> {
        let now = clock_ns();
        let due = |since: Option<u64>| since.is_some_and(|t| all || now >= t + COMMIT_NS);
        let mut result = Ok(());
        if let Some(v) = self.root.as_mut()
            && due(v.dirty_since)
            && let Err(e) = v.commit()
        {
            result = Err(e);
        }
        for m in &mut self.media {
            if due(m.dirty_since)
                && let Err(e) = m.flush()
            {
                result = Err(e);
            }
        }
        result?;
        let next = self
            .root
            .iter()
            .map(|v| v.dirty_since)
            .chain(self.media.iter().map(|m| m.dirty_since))
            .flatten()
            .map(|t| t + COMMIT_NS)
            .min()
            .unwrap_or(0);
        Ok(next)
    }
}

/// The `Error` for a VRFS error.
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

/// The `Error` for a FAT error.
pub(crate) fn fat_error(e: vros_fat::Error) -> Error {
    use vros_fat::Error as F;
    match e {
        F::Io => Error::IoError,
        F::NotFat | F::Corrupt => Error::Corrupt,
        F::NoSpace => Error::NoSpace,
        F::NotFound => Error::NotFound,
        F::Exists => Error::AlreadyExists,
        F::NotDir => Error::NotADirectory,
        F::IsDir => Error::IsADirectory,
        F::NotEmpty => Error::DirectoryNotEmpty,
        F::BadName | F::Invalid => Error::InvalidArgument,
    }
}

/// Walks `names` from directory `at`.
pub(crate) fn walk(fs: &mut Fs<Blk>, mut at: Id, names: &[&str]) -> Result<Id, Error> {
    for name in names {
        at = fs.lookup(at, name).map_err(error)?;
    }
    Ok(at)
}

/// A name for media: its label in lower case if it makes a good one and
/// is free, else `disk<N>`.
fn media_name(label: &str, taken: &[Media]) -> String {
    let label = label.to_ascii_lowercase();
    let good = !label.is_empty()
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if good && !taken.iter().any(|m| m.name == label) {
        return label;
    }
    (1..)
        .map(|n| format!("disk{n}"))
        .find(|n| !taken.iter().any(|m| &m.name == n))
        .unwrap_or_default()
}

/// What became of a block device looked at.
enum Seen {
    /// Mounted, or of no use: not looked at again.
    Settled,
    /// Holds no volume yet (perhaps `mkfs` is about to format it).
    Open,
}

/// Looks at block device `name`: the first writable one holding a VRFS
/// volume becomes the root; FAT32 volumes become media.
fn consider(devmgr: Handle, shared: &Shared, name: &str, noted: &mut Vec<String>) -> Seen {
    let blk = match process::open_device(devmgr, name).and_then(Blk::connect) {
        Ok(b) => b,
        Err(e) => {
            println!("fs: cannot use {name}: {e:?}");
            return Seen::Settled;
        }
    };
    let read_only = blk.info.read_only;
    let have_root = shared.lock().is_ok_and(|m| m.root.is_some());
    let blk = if read_only || have_root {
        blk
    } else {
        match Fs::mount(blk) {
            Ok(mut fs) => {
                fs.set_time(clock_ns());
                println!(
                    "fs: volume on {name}: {} blocks, {} free, generation {}",
                    fs.blocks(),
                    fs.free_blocks(),
                    fs.generation()
                );
                if let Ok(mut m) = shared.lock() {
                    m.root = Some(Volume {
                        fs,
                        dirty_since: None,
                    });
                }
                return Seen::Settled;
            }
            Err(vros_vrfs::Error::NotVrfs) => {
                match process::open_device(devmgr, name).and_then(Blk::connect) {
                    Ok(b) => b,
                    Err(_) => return Seen::Open,
                }
            }
            Err(e) => {
                println!("fs: {name} holds a damaged volume: {e:?}");
                return Seen::Settled;
            }
        }
    };
    match Fat::mount(blk) {
        Ok(fat) => {
            if let Ok(mut m) = shared.lock() {
                let media = media_name(fat.label(), &m.media);
                let (clusters, free) = fat.clusters();
                println!(
                    "fs: FAT32 on {name}{}: media/{media}, {clusters} clusters of {} bytes, {free} free",
                    if read_only { " (read-only)" } else { "" },
                    fat.cluster_bytes()
                );
                m.media.push(Media {
                    name: media,
                    device: name.to_string(),
                    fat,
                    dirty_since: None,
                });
            }
            Seen::Settled
        }
        Err(_) if read_only => Seen::Settled,
        Err(_) => {
            if !noted.iter().any(|t| t == name) {
                println!("fs: {name} holds no volume (yet)");
                noted.push(name.to_string());
            }
            Seen::Open
        }
    }
}

/// `devmgr`'s block devices, one name per line.
fn block_devices(devmgr: Handle) -> Vec<String> {
    let mut list = [0u8; 1024];
    let n = process::list_devices(devmgr, "block", &mut list).unwrap_or(0);
    String::from_utf8_lossy(&list[..n])
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// Looks at `devmgr`'s block devices (see [`consider`]); a device holding
/// no volume is looked at again until a few seconds have passed. Then
/// follows `devmgr`'s changes: media on devices that appear are mounted,
/// media whose device left are dropped. The body of a thread: the boot
/// archive is served meanwhile.
pub(crate) fn find(devmgr: Handle, shared: Shared) {
    // Watch first, then list: no change is missed in between.
    let watch = process::watch_devices(devmgr).ok();
    let give_up = clock_ns() + FIND_NS;
    // Devices settled (mounted, or of no use).
    let mut settled: Vec<String> = Vec::new();
    let mut noted: Vec<String> = Vec::new();
    loop {
        let mut open = 0;
        for name in block_devices(devmgr) {
            if settled.contains(&name) {
                continue;
            }
            match consider(devmgr, &shared, &name, &mut noted) {
                Seen::Settled => settled.push(name),
                Seen::Open => open += 1,
            }
        }
        let have_root = shared.lock().is_ok_and(|m| m.root.is_some());
        if open == 0 && have_root {
            break;
        }
        if clock_ns() > give_up {
            if !have_root {
                println!("fs: no root volume found; serving the boot archive only");
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let Some(watch) = watch else {
        return;
    };
    loop {
        match sys::object_wait_one(watch, signal::READABLE | signal::PEER_CLOSED, 0) {
            Ok(bits) if bits & signal::READABLE != 0 => {}
            _ => return,
        }
        let mut b = [0u8; 16];
        while sys::channel_recv(watch, &mut b, &mut [], 1).is_ok() {}
        let names = block_devices(devmgr);
        // Media whose device left.
        if let Ok(mut m) = shared.lock() {
            m.media.retain(|media| {
                if names.contains(&media.device) {
                    return true;
                }
                if media.dirty_since.is_some() {
                    println!(
                        "fs: media/{} removed with changes not yet written (lost)",
                        media.name
                    );
                } else {
                    println!("fs: media/{} removed (its device left)", media.name);
                }
                false
            });
        }
        settled.retain(|n| names.contains(n));
        noted.retain(|n| names.contains(n));
        for name in names {
            if !settled.contains(&name) {
                consider(devmgr, &shared, &name, &mut noted);
                settled.push(name);
            }
        }
    }
}
