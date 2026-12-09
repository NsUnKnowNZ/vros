//! VRFS volumes in files on the build machine (docs/plans/M8.md): `cargo
//! xtask mkfs` makes one, `cargo xtask fsck` checks one, and `cargo xtask
//! run` gives the machine `build/volume.img` (made on first use).

use crate::{Result, root};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use vros_vrfs::{BLOCK, BlockDevice, Fs};

/// A volume in a file.
pub struct FileDevice {
    file: File,
    blocks: u64,
}

fn io(_: std::io::Error) -> vros_vrfs::Error {
    vros_vrfs::Error::Io
}

impl FileDevice {
    /// Opens `path` for reading and writing.
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        let len = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        Ok(Self {
            file,
            blocks: len / BLOCK as u64,
        })
    }
}

impl BlockDevice for FileDevice {
    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read(&mut self, start: u64, buf: &mut [u8]) -> core::result::Result<(), vros_vrfs::Error> {
        self.file
            .seek(SeekFrom::Start(start * BLOCK as u64))
            .map_err(io)?;
        self.file.read_exact(buf).map_err(io)
    }

    fn write(&mut self, start: u64, buf: &[u8]) -> core::result::Result<(), vros_vrfs::Error> {
        self.file
            .seek(SeekFrom::Start(start * BLOCK as u64))
            .map_err(io)?;
        self.file.write_all(buf).map_err(io)
    }

    fn flush(&mut self) -> core::result::Result<(), vros_vrfs::Error> {
        self.file.sync_data().map_err(io)
    }
}

/// Makes a blank file of `mib` MiB at `path` (replacing it).
pub fn blank(path: &Path, mib: u64) -> Result<()> {
    let file = File::create(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.set_len(mib << 20)
        .map_err(|e| format!("cannot size {}: {e}", path.display()))
}

/// Formats `path` as an empty VRFS volume (making it `mib` MiB first, if
/// given).
pub fn mkfs(path: &Path, mib: Option<u64>) -> Result<()> {
    if let Some(mib) = mib {
        blank(path, mib)?;
    }
    let dev = FileDevice::open(path)?;
    let mut seed = vros_blake3::Hasher::new();
    seed.update(path.display().to_string().as_bytes());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    seed.update(&now.to_le_bytes());
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&seed.finalize()[..16]);
    let fs = Fs::format(dev, uuid, 0).map_err(|e| format!("cannot format {}: {e:?}", path.display()))?;
    println!(
        "mkfs: {}: {} blocks of {BLOCK} bytes, {} free",
        path.display(),
        fs.blocks(),
        fs.free_blocks()
    );
    Ok(())
}

/// Mounts and checks the volume at `path` (reading every block); the
/// report as text, and whether it is clean.
pub fn fsck(path: &Path) -> Result<(String, bool)> {
    let dev = FileDevice::open(path)?;
    let mut fs = Fs::mount(dev).map_err(|e| format!("cannot mount {}: {e:?}", path.display()))?;
    let generation = fs.generation();
    let r = fs
        .check(true)
        .map_err(|e| format!("cannot check {}: {e:?}", path.display()))?;
    let mut text = format!(
        "generation {generation} items {} files {} dirs {} bytes {} used {} free {} verified {} problems {}",
        r.items,
        r.files,
        r.dirs,
        r.bytes,
        r.used_blocks,
        r.free_blocks,
        r.verified_blocks,
        r.problems.len()
    );
    for p in &r.problems {
        text.push('\n');
        text.push_str(p);
    }
    Ok((text, r.problems.is_empty()))
}

/// `build/volume.img` for `cargo xtask run`, made (512 MiB) if missing.
pub fn interactive() -> Result<PathBuf> {
    let path = root().join("build").join("volume.img");
    if !path.exists() {
        mkfs(&path, Some(512))?;
    }
    Ok(path)
}
