//! Which system to start (docs/plans/M15.md): the current generation's
//! `vros-base` package from the store on the VRFS volume, the last good
//! generation after two failed starts, or generation 0, the system on
//! the boot partition.
//!
//! The volume is read through the firmware's block I/O with `vros-vrfs`,
//! read only: nothing here writes it. The only thing written is the
//! firmware variable that counts starts of a generation not yet known to
//! start well.

use crate::handoff;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use uefi::boot::{self, ScopedProtocol};
use uefi::proto::media::block::BlockIO;
use uefi::runtime::{self, VariableAttributes, VariableVendor};
use uefi::{CStr16, cstr16, guid, println};
use vros_vrfs::{BLOCK, BlockDevice, Error, Fs, ROOT};

/// The package that holds the kernel, init and boot archive.
pub const BASE: &str = vros_pkg::BASE;

/// What to start.
pub struct Choice {
    /// The generation started: its packages are the ones the store runs.
    /// 0 = none (no volume, no generation yet, picked in the menu, or its
    /// base did not check out).
    pub generation: u32,
    /// The generation fallen back from after two failed starts, or 0.
    pub fell_back_from: u32,
    /// Its base system from the store; `None` = the boot partition's.
    pub base: Option<Base>,
    /// Why the boot partition's system starts although a generation has
    /// a base (shown on screen).
    pub why: Option<String>,
}

/// A generation's `vros-base`, unpacked.
pub struct Base {
    /// `vros-base 0.2.0`.
    pub name: String,
    pub kernel: Vec<u8>,
    pub init: Vec<u8>,
    pub archive: Vec<u8>,
}

impl Choice {
    fn boot_partition(why: Option<String>) -> Choice {
        Choice {
            generation: 0,
            fell_back_from: 0,
            base: None,
            why,
        }
    }
}

/// A VRFS volume on a firmware block device, read only.
struct Disk {
    io: ScopedProtocol<BlockIO>,
    media: u32,
    /// Device blocks per VRFS block.
    per: u64,
    blocks: u64,
    align: usize,
}

impl Disk {
    fn open(handle: uefi::Handle) -> Option<Disk> {
        let io = handoff::block_io(handle)?;
        let m = io.media();
        let size = m.block_size() as usize;
        if !m.is_media_present() || size == 0 || !BLOCK.is_multiple_of(size) {
            return None;
        }
        let per = (BLOCK / size) as u64;
        Some(Disk {
            media: m.media_id(),
            per,
            blocks: (m.last_block() + 1) / per,
            align: m.io_align().max(1) as usize,
            io,
        })
    }
}

impl BlockDevice for Disk {
    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read(&mut self, start: u64, buf: &mut [u8]) -> Result<(), Error> {
        let lba = start * self.per;
        if (buf.as_ptr() as usize).is_multiple_of(self.align) {
            return self
                .io
                .read_blocks(self.media, lba, buf)
                .map_err(|_| Error::Io);
        }
        // The device wants an aligned buffer: read into one and copy.
        let mut bounce = alloc::vec![0u8; buf.len() + self.align];
        let off = bounce.as_ptr().align_offset(self.align);
        let aligned = &mut bounce[off..off + buf.len()];
        self.io
            .read_blocks(self.media, lba, aligned)
            .map_err(|_| Error::Io)?;
        buf.copy_from_slice(aligned);
        Ok(())
    }

    fn write(&mut self, _: u64, _: &[u8]) -> Result<(), Error> {
        Err(Error::Io)
    }

    fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

/// The first block device holding a VRFS volume with a `system`
/// directory.
fn find_volume() -> Option<Fs<Disk>> {
    let handles = boot::find_handles::<BlockIO>().ok()?;
    for h in handles {
        let Some(disk) = Disk::open(h) else { continue };
        let Ok(mut fs) = Fs::mount(disk) else {
            continue;
        };
        if fs.lookup(ROOT, "system").is_ok() {
            return Some(fs);
        }
    }
    None
}

fn read(fs: &mut Fs<Disk>, path: &[&str]) -> Result<Vec<u8>, String> {
    let mut id = ROOT;
    for name in path {
        id = fs
            .lookup(id, name)
            .map_err(|e| format!("/volume/{}: {e:?}", path.join("/")))?;
    }
    let size = fs
        .stat(id)
        .map_err(|e| format!("/volume/{}: {e:?}", path.join("/")))?
        .size as usize;
    let mut out = alloc::vec![0u8; size];
    let mut at = 0;
    while at < size {
        let n = fs
            .read(id, at as u64, &mut out[at..])
            .map_err(|e| format!("/volume/{}: {e:?}", path.join("/")))?;
        if n == 0 {
            break;
        }
        at += n;
    }
    out.truncate(at);
    Ok(out)
}

fn read_number(fs: &mut Fs<Disk>, path: &[&str]) -> Option<u32> {
    let bytes = read(fs, path).ok()?;
    vros_pkg::parse_current(core::str::from_utf8(&bytes).ok()?)
}

/// The vendor of VROS's firmware variables.
const VENDOR: VariableVendor = VariableVendor(guid!("5a1f6e3c-8d2b-4f0a-9e17-56524f530001"));
/// Starts of a generation not yet known to start well: generation and
/// count, two little-endian `u32`s.
const TRIES: &CStr16 = cstr16!("VrosBootTries");

fn tries() -> Option<(u32, u32)> {
    let mut buf = [0u8; 8];
    let (data, _) = runtime::get_variable(TRIES, &VENDOR, &mut buf).ok()?;
    if data.len() != 8 {
        return None;
    }
    let n = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let k = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    Some((n, k))
}

fn set_tries(generation: u32, count: u32) {
    let mut data = [0u8; 8];
    data[..4].copy_from_slice(&generation.to_le_bytes());
    data[4..].copy_from_slice(&count.to_le_bytes());
    let attrs = VariableAttributes::NON_VOLATILE | VariableAttributes::BOOTSERVICE_ACCESS;
    if runtime::set_variable(TRIES, &VENDOR, attrs, &data).is_err() {
        println!("boot: cannot keep the start count (firmware variable)");
    }
}

fn clear_tries() {
    if tries().is_some() {
        let _ = runtime::delete_variable(TRIES, &VENDOR);
    }
}

/// Decides what to start; `forced` = a generation picked in the boot
/// menu (started once, counted as nothing).
pub fn choose(forced: Option<u32>) -> Choice {
    let Some(mut fs) = find_volume() else {
        return Choice::boot_partition(None);
    };
    let Some(current) = read_number(&mut fs, &["system", "current"]) else {
        return Choice::boot_partition(None);
    };
    let good = read_number(&mut fs, &["system", "good"]);
    let exists = |fs: &mut Fs<Disk>, n: u32| {
        read(
            fs,
            &["system", "generations", &n.to_string(), "system.lock"],
        )
        .is_ok()
    };
    let (pick, fell_back_from) = match forced {
        Some(0) => return Choice::boot_partition(Some("chosen in the boot menu".into())),
        Some(n) => (n, 0),
        None if good == Some(current) => {
            clear_tries();
            (current, 0)
        }
        None => {
            let count = match tries() {
                Some((n, k)) if n == current => k + 1,
                _ => 1,
            };
            set_tries(current, count);
            match good {
                Some(g) if count > 2 && exists(&mut fs, g) => {
                    println!(
                        "boot: generation {current} did not start twice; starting generation {g}"
                    );
                    (g, current)
                }
                _ => {
                    println!(
                        "boot: generation {current}: start {count} (not yet known to start well)"
                    );
                    (current, 0)
                }
            }
        }
    };
    match load(&mut fs, pick) {
        Ok(base) => Choice {
            generation: pick,
            fell_back_from,
            base,
            why: None,
        },
        // The base does not check out: the rescue system, as generation 0.
        Err(why) => Choice::boot_partition(Some(format!("generation {pick}: {why}"))),
    }
}

/// Generation `n`'s base package, checked against its lock and unpacked;
/// `None` if the generation has none.
fn load(fs: &mut Fs<Disk>, n: u32) -> Result<Option<Base>, String> {
    let lock = read(
        fs,
        &["system", "generations", &n.to_string(), "system.lock"],
    )?;
    let lock = core::str::from_utf8(&lock).map_err(|_| "system.lock is not UTF-8".to_string())?;
    let lock = vros_pkg::Lock::parse(lock).map_err(|_| "system.lock does not parse".to_string())?;
    let Some(base) = lock.get(BASE) else {
        return Ok(None);
    };
    let file = read(fs, &["store", &base.entry(), "package.vpkg"])?;
    let hash = vros_pkg::package_hash(&file);
    if hash != base.blake3 {
        return Err(format!(
            "{BASE} {} does not match its lock (blake3 {}..., expected {}...)",
            base.version,
            &hash[..16],
            base.blake3.get(..16).unwrap_or("?")
        ));
    }
    let archive = vros_archive::Archive::parse(&file)
        .ok_or_else(|| format!("{BASE} {} is not a VROS archive", base.version))?;
    let part = |name: &str| {
        vros_pkg::find(&archive, name)
            .map(|f| f.data.to_vec())
            .ok_or_else(|| format!("{BASE} {} has no {name}", base.version))
    };
    Ok(Some(Base {
        name: format!("{BASE} {}", base.version),
        kernel: part("base/KERNEL")?,
        init: part("base/INIT")?,
        archive: part("base/ARCHIVE")?,
    }))
}

/// One line of the boot menu.
pub struct Entry {
    pub generation: u32,
    /// `current`, `current?` (not yet known good), `good` or empty.
    pub state: &'static str,
    /// The base version, or `boot partition`.
    pub base: String,
}

/// Every generation on the volume, newest first, then generation 0.
pub fn entries() -> Vec<Entry> {
    let mut out = Vec::new();
    if let Some(mut fs) = find_volume() {
        let current = read_number(&mut fs, &["system", "current"]);
        let good = read_number(&mut fs, &["system", "good"]);
        let mut gens: Vec<u32> = ROOT_PATH
            .iter()
            .try_fold(ROOT, |id, name| fs.lookup(id, name).ok())
            .and_then(|dir| fs.readdir(dir).ok())
            .map(|list| list.iter().filter_map(|e| e.name.parse().ok()).collect())
            .unwrap_or_default();
        gens.sort_unstable_by(|a, b| b.cmp(a));
        for n in gens {
            let lock = read(
                &mut fs,
                &["system", "generations", &n.to_string(), "system.lock"],
            )
            .ok()
            .and_then(|b| vros_pkg::Lock::parse(core::str::from_utf8(&b).ok()?).ok());
            let Some(lock) = lock else { continue };
            out.push(Entry {
                generation: n,
                state: match (current == Some(n), good == Some(n)) {
                    (true, true) => "current",
                    (true, false) => "current?",
                    (false, true) => "good",
                    _ => "",
                },
                base: lock
                    .get(BASE)
                    .map_or_else(|| "boot partition".to_string(), |p| p.version.clone()),
            });
        }
    }
    out.push(Entry {
        generation: 0,
        state: "",
        base: "boot partition".to_string(),
    });
    out
}

const ROOT_PATH: [&str; 2] = ["system", "generations"];
