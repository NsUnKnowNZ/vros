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
    let fs =
        Fs::format(dev, uuid, 0).map_err(|e| format!("cannot format {}: {e:?}", path.display()))?;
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

/// Puts the packages that come with the system (`files`: names and
/// bytes, one of them `index.toml`) in `system/bundled` of the volume at
/// `path`, where the store finds them at its next start
/// (docs/plans/apps-friendly.md). Nothing is written when the index
/// there is the same. Whether anything was written.
pub fn bundle(path: &Path, files: &[(String, Vec<u8>)]) -> Result<bool> {
    let index = files
        .iter()
        .find(|f| f.0 == "index.toml")
        .ok_or("bundle: no index.toml")?;
    let dev = FileDevice::open(path)?;
    let mut fs = Fs::mount(dev).map_err(|e| format!("cannot mount {}: {e:?}", path.display()))?;
    let failed = |what: &str, e: vros_vrfs::Error| format!("{}: {what}: {e:?}", path.display());
    let mut dir = vros_vrfs::ROOT;
    for name in ["system", "bundled"] {
        dir = match fs.lookup(dir, name) {
            Ok(id) => id,
            Err(_) => fs
                .create(dir, name, vros_vrfs::Kind::Dir)
                .map_err(|e| failed(name, e))?,
        };
    }
    // The same index: the same packages.
    if let Ok(id) = fs.lookup(dir, "index.toml") {
        let size = fs.stat(id).map_err(|e| failed("stat", e))?.size as usize;
        let mut have = vec![0u8; size];
        let mut at = 0;
        while at < size {
            match fs.read(id, at as u64, &mut have[at..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => at += n,
            }
        }
        if at == size && have == index.1 {
            return Ok(false);
        }
    }
    // Out with the old packages (`offered`, the store's note, stays); the
    // index goes last, so a half-written bundle is never taken.
    for e in fs.readdir(dir).map_err(|e| failed("list", e))? {
        if e.name.ends_with(".vpkg") || e.name == "index.toml" {
            fs.remove(dir, &e.name).map_err(|e| failed("remove", e))?;
        }
    }
    let mut ordered: Vec<&(String, Vec<u8>)> =
        files.iter().filter(|f| f.0 != "index.toml").collect();
    ordered.push(index);
    for (name, data) in ordered {
        let id = fs
            .create(dir, name, vros_vrfs::Kind::File)
            .map_err(|e| failed(name, e))?;
        for (i, chunk) in data.chunks(1 << 20).enumerate() {
            fs.write(id, (i as u64) << 20, chunk)
                .map_err(|e| failed(name, e))?;
        }
        fs.commit().map_err(|e| failed("commit", e))?;
    }
    Ok(true)
}

/// Bytes at `offset` (a multiple of 8) of the test file made from `seed`
/// (the same generator as `m8check`).
pub fn content(seed: u64, offset: u64, buf: &mut [u8]) {
    for (i, chunk) in buf.chunks_mut(8).enumerate() {
        let mut s = seed ^ (offset / 8 + i as u64).wrapping_mul(0x2545_f491_4f6c_dd1d);
        s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let v = (z ^ (z >> 31)).to_le_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
}

/// Makes a FAT32 image of `mib` MiB at `path` labelled `label`, holding
/// `files` (paths with `/`; directories made as needed).
pub fn fat_media(path: &Path, mib: u64, label: &[u8; 11], files: &[(&str, Vec<u8>)]) -> Result<()> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.set_len(mib << 20)
        .map_err(|e| format!("cannot size {}: {e}", path.display()))?;
    let mut file = file;
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    fatfs::format_volume(
        &mut file,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .volume_label(*label),
    )
    .map_err(err)?;
    let fs = fatfs::FileSystem::new(&mut file, fatfs::FsOptions::new()).map_err(err)?;
    for (name, data) in files {
        let mut dir = fs.root_dir();
        let parts: Vec<&str> = name.split('/').collect();
        for d in &parts[..parts.len() - 1] {
            dir = match dir.open_dir(d) {
                Ok(x) => x,
                Err(_) => dir.create_dir(d).map_err(err)?,
            };
        }
        let mut f = dir.create_file(parts[parts.len() - 1]).map_err(err)?;
        f.truncate().map_err(err)?;
        f.write_all(data).map_err(err)?;
    }
    fs.unmount().map_err(err)?;
    Ok(())
}

/// Every file of the FAT image at `path`: its path (with `/`) and bytes.
pub fn fat_files(path: &Path) -> Result<std::collections::BTreeMap<String, Vec<u8>>> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let file = std::fs::File::open(path).map_err(err)?;
    let fs = fatfs::FileSystem::new(file, fatfs::FsOptions::new()).map_err(err)?;
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![(String::new(), fs.root_dir())];
    while let Some((prefix, dir)) = stack.pop() {
        for e in dir.iter() {
            let e = e.map_err(err)?;
            let name = e.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let full = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if e.is_dir() {
                stack.push((full, e.to_dir()));
            } else {
                let mut data = Vec::new();
                e.to_file().read_to_end(&mut data).map_err(err)?;
                out.insert(full, data);
            }
        }
    }
    Ok(out)
}

/// The bytes of the file at `names` (from the root) in the volume at
/// `path`.
pub fn read_file(path: &Path, names: &[&str]) -> Result<Vec<u8>> {
    let dev = FileDevice::open(path)?;
    let mut fs = Fs::mount(dev).map_err(|e| format!("cannot mount {}: {e:?}", path.display()))?;
    let mut id = vros_vrfs::ROOT;
    for name in names {
        id = fs
            .lookup(id, name)
            .map_err(|e| format!("{}: no {name}: {e:?}", path.display()))?;
    }
    let size = fs.stat(id).map_err(|e| format!("stat: {e:?}"))?.size;
    let mut out = vec![0u8; size as usize];
    let mut at = 0;
    while at < out.len() {
        let n = fs
            .read(id, at as u64, &mut out[at..])
            .map_err(|e| format!("read: {e:?}"))?;
        if n == 0 {
            break;
        }
        at += n;
    }
    out.truncate(at);
    Ok(out)
}

/// Overwrites `data.len()` bytes at `offset` of the file at `names` on the
/// VRFS image at `path` and commits (the M15 test changes one byte of a
/// stored package this way).
pub fn patch_file(path: &Path, names: &[&str], offset: u64, data: &[u8]) -> Result<()> {
    let dev = FileDevice::open(path)?;
    let mut fs = Fs::mount(dev).map_err(|e| format!("cannot mount {}: {e:?}", path.display()))?;
    let mut id = vros_vrfs::ROOT;
    for name in names {
        id = fs
            .lookup(id, name)
            .map_err(|e| format!("{}: no {name}: {e:?}", path.display()))?;
    }
    fs.write(id, offset, data)
        .map_err(|e| format!("write: {e:?}"))?;
    fs.commit().map_err(|e| format!("commit: {e:?}"))?;
    Ok(())
}
