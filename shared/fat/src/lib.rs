//! FAT32 read and write (docs/plans/M8.md step 6), for removable media:
//! the format every other system reads.
//!
//! Path-based: every call names its file by the names from the root, as
//! FAT has no stable file numbers (a file's place is its directory entry,
//! which a rename moves). Long names (VFAT) are read and written; names
//! compare without regard to ASCII case, as on other systems. The file
//! allocation table is kept in memory (volumes up to 16 M clusters) and
//! written to every copy by [`Fat::flush`]; directory and file data are
//! written as they change. FAT has no crash safety: a volume cut off in
//! the middle of a change may lose clusters (as on other systems).
//!
//! The crate does no I/O of its own: it works on a [`Disk`] of 512-byte
//! sectors.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(test)]
extern crate std;

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[cfg(test)]
mod tests;

/// Bytes per sector (the only size supported).
pub const SECTOR: usize = 512;
/// Most clusters a volume may have (the table stays in memory).
pub const CLUSTERS_MAX: u32 = 16 << 20;
/// Longest name.
pub const NAME_MAX: usize = 255;

const EOC: u32 = 0x0FFF_FFFF;
const MASK: u32 = 0x0FFF_FFFF;
const ATTR_RO: u8 = 0x01;
const ATTR_VOLUME: u8 = 0x08;
const ATTR_DIR: u8 = 0x10;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LFN: u8 = 0x0F;
const DELETED: u8 = 0xE5;
/// 1980-01-01, the earliest FAT date (VROS has no wall clock yet).
const DATE: u16 = 0x21;

/// Why an operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The disk failed a read, write or flush.
    Io,
    /// Not a FAT32 volume (or one this module does not handle).
    NotFat,
    /// A structure on the volume is malformed (a cluster chain leaves
    /// the volume or loops).
    Corrupt,
    NoSpace,
    NotFound,
    Exists,
    NotDir,
    IsDir,
    NotEmpty,
    /// The name is empty, too long, or has characters FAT does not allow.
    BadName,
    /// The operation makes no sense (a directory moved into itself, a
    /// file past 4 GiB, a change to the root).
    Invalid,
}

type Result<T> = core::result::Result<T, Error>;

/// A disk of [`SECTOR`]-byte sectors.
pub trait Disk {
    fn sectors(&self) -> u64;
    /// Reads `buf.len() / SECTOR` sectors from `lba`.
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<()>;
    /// Writes `buf.len() / SECTOR` sectors at `lba`.
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<()>;
    /// Returns once everything written is durable.
    fn flush(&mut self) -> Result<()>;
}

/// What a name is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dir: bool,
    pub size: u64,
    pub read_only: bool,
}

/// One name in a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

/// A directory entry as found: its fields and where it is.
#[derive(Clone, Debug)]
struct Entry {
    name: String,
    short: [u8; 11],
    attr: u8,
    first: u32,
    size: u32,
    /// First cluster of the directory holding it (0: none, the root).
    dir: u32,
    /// Index of its short entry in that directory.
    slot: usize,
    /// Long-name entries before it.
    lfn: usize,
}

impl Entry {
    fn is_dir(&self) -> bool {
        self.attr & ATTR_DIR != 0
    }
}

/// A mounted FAT32 volume.
pub struct Fat<D> {
    disk: D,
    sectors_per_cluster: u32,
    /// First sector of the first table.
    fat_start: u64,
    fat_sectors: u64,
    fats: u32,
    data_start: u64,
    root: u32,
    /// Highest cluster number + 1.
    end: u32,
    fat: Vec<u32>,
    /// Table sectors changed since the last flush.
    dirty: BTreeSet<u64>,
    fsinfo: Option<u64>,
    next_free: u32,
    label: String,
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The short-name checksum long-name entries carry.
fn checksum(short: &[u8; 11]) -> u8 {
    short
        .iter()
        .fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b))
}

/// The name a short entry shows (with the case flags other systems use).
fn short_display(short: &[u8; 11], case: u8) -> String {
    let base = core::str::from_utf8(&short[..8]).unwrap_or("").trim_end();
    let ext = core::str::from_utf8(&short[8..]).unwrap_or("").trim_end();
    let base = if case & 0x08 != 0 {
        base.to_ascii_lowercase()
    } else {
        String::from(base)
    };
    let ext = if case & 0x10 != 0 {
        ext.to_ascii_lowercase()
    } else {
        String::from(ext)
    };
    let mut name = base;
    if !ext.is_empty() {
        name.push('.');
        name.push_str(&ext);
    }
    if name.as_bytes().first() == Some(&0x05) {
        name.replace_range(..1, "\u{e5}");
    }
    name
}

fn check_name(name: &str) -> Result<()> {
    let bad = |c: char| c < ' ' || "\"*/:<>?\\|".contains(c);
    if name.is_empty()
        || name.len() > NAME_MAX
        || name == "."
        || name == ".."
        || name.chars().any(bad)
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        Err(Error::BadName)
    } else {
        Ok(())
    }
}

/// `name` as a short name if it is one exactly (upper case 8.3).
fn exact_short(name: &str) -> Option<[u8; 11]> {
    let ok =
        |c: u8| c.is_ascii_uppercase() || c.is_ascii_digit() || b"!#$%&'()-@^_`{}~".contains(&c);
    let (base, ext) = match name.split_once('.') {
        Some((b, e)) => (b, e),
        None => (name, ""),
    };
    if base.is_empty()
        || base.len() > 8
        || ext.len() > 3
        || ext.contains('.')
        || !base.bytes().chain(ext.bytes()).all(ok)
    {
        return None;
    }
    let mut s = [b' '; 11];
    s[..base.len()].copy_from_slice(base.as_bytes());
    s[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    Some(s)
}

/// The short-name basis for a long name (`BASIS~N.EXT`, N filled later).
fn basis(name: &str) -> ([u8; 6], usize, [u8; 3], usize) {
    let clean = |s: &str, out: &mut [u8]| {
        let mut n = 0;
        for c in s.chars() {
            if n == out.len() {
                break;
            }
            let c = c.to_ascii_uppercase();
            if c.is_ascii_alphanumeric() || "!#$%&'()-@^_`{}~".contains(c) {
                out[n] = c as u8;
                n += 1;
            } else if c != ' ' && c != '.' {
                out[n] = b'_';
                n += 1;
            }
        }
        n
    };
    let (b, e) = match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    };
    let mut base = [b' '; 6];
    let mut ext = [b' '; 3];
    let mut nb = clean(b, &mut base);
    if nb == 0 {
        base[0] = b'_';
        nb = 1;
    }
    let ne = clean(e, &mut ext);
    (base, nb, ext, ne)
}

impl<D: Disk> Fat<D> {
    /// Mounts the FAT32 volume on `disk`.
    pub fn mount(mut disk: D) -> Result<Self> {
        let mut b = vec![0u8; SECTOR];
        disk.read(0, &mut b)?;
        if b[510] != 0x55 || b[511] != 0xAA || u16_at(&b, 11) as usize != SECTOR {
            return Err(Error::NotFat);
        }
        let spc = u32::from(b[13]);
        let reserved = u64::from(u16_at(&b, 14));
        let fats = u32::from(b[16]);
        let root_entries = u16_at(&b, 17);
        let total = match u16_at(&b, 19) {
            0 => u64::from(u32_at(&b, 32)),
            n => u64::from(n),
        };
        let fat16_size = u16_at(&b, 22);
        let fat_sectors = u64::from(u32_at(&b, 36));
        let root = u32_at(&b, 44);
        if !spc.is_power_of_two()
            || reserved == 0
            || fats == 0
            || root_entries != 0
            || fat16_size != 0
            || fat_sectors == 0
            || total > disk.sectors()
        {
            return Err(Error::NotFat);
        }
        let data_start = reserved + u64::from(fats) * fat_sectors;
        let clusters = total.saturating_sub(data_start) / u64::from(spc);
        if !(65525..=u64::from(CLUSTERS_MAX)).contains(&clusters)
            || fat_sectors * (SECTOR as u64 / 4) < clusters + 2
        {
            return Err(Error::NotFat);
        }
        let end = clusters as u32 + 2;
        if root < 2 || root >= end {
            return Err(Error::NotFat);
        }
        let fsinfo = match u16_at(&b, 48) {
            0 | 0xFFFF => None,
            s => Some(u64::from(s)),
        };
        let label = core::str::from_utf8(&b[71..82])
            .unwrap_or("")
            .trim_end()
            .into();
        // The table, as far as it covers clusters.
        let need = (u64::from(end) * 4).div_ceil(SECTOR as u64);
        let mut raw = vec![0u8; need as usize * SECTOR];
        disk.read(reserved, &mut raw)?;
        let fat: Vec<u32> = raw
            .as_chunks::<4>()
            .0
            .iter()
            .take(end as usize)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) & MASK)
            .collect();
        let mut next_free = 2;
        if let Some(s) = fsinfo {
            disk.read(s, &mut b)?;
            if u32_at(&b, 0) == 0x4161_5252 && u32_at(&b, 484) == 0x6141_7272 {
                let hint = u32_at(&b, 492);
                if (2..end).contains(&hint) {
                    next_free = hint;
                }
            }
        }
        Ok(Self {
            disk,
            sectors_per_cluster: spc,
            fat_start: reserved,
            fat_sectors,
            fats,
            data_start,
            root,
            end,
            fat,
            dirty: BTreeSet::new(),
            fsinfo,
            next_free,
            label,
        })
    }

    /// The volume label from the boot sector (may be empty).
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn cluster_bytes(&self) -> usize {
        self.sectors_per_cluster as usize * SECTOR
    }

    /// Clusters on the volume and how many are free.
    pub fn clusters(&self) -> (u32, u32) {
        let free = self.fat[2..].iter().filter(|&&e| e == 0).count() as u32;
        (self.end - 2, free)
    }

    pub fn into_disk(self) -> D {
        self.disk
    }

    // --- the table ---

    fn set(&mut self, c: u32, v: u32) {
        self.fat[c as usize] = v & MASK;
        self.dirty.insert(u64::from(c) * 4 / SECTOR as u64);
    }

    /// The cluster after `c` (`None` at the end of the chain).
    fn next(&self, c: u32) -> Result<Option<u32>> {
        match self.fat.get(c as usize).copied() {
            Some(n) if n >= 0x0FFF_FFF8 => Ok(None),
            Some(n) if (2..self.end).contains(&n) => Ok(Some(n)),
            _ => Err(Error::Corrupt),
        }
    }

    /// The chain from `first` (empty for 0).
    fn chain(&self, first: u32) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        let mut c = if first == 0 { None } else { Some(first) };
        while let Some(x) = c {
            if !(2..self.end).contains(&x) || out.len() > self.end as usize {
                return Err(Error::Corrupt);
            }
            out.push(x);
            c = self.next(x)?;
        }
        Ok(out)
    }

    /// A free cluster, marked as the end of a chain.
    fn alloc(&mut self) -> Result<u32> {
        let span = self.end - 2;
        for i in 0..span {
            let c = 2 + (self.next_free - 2 + i) % span;
            if self.fat[c as usize] == 0 {
                self.set(c, EOC);
                self.next_free = if c + 1 < self.end { c + 1 } else { 2 };
                return Ok(c);
            }
        }
        Err(Error::NoSpace)
    }

    fn free_chain(&mut self, first: u32) -> Result<()> {
        for c in self.chain(first)? {
            self.set(c, 0);
        }
        Ok(())
    }

    /// Makes the chain from `first` exactly `n` clusters long (0 frees
    /// it); returns the first cluster (0 if none). New clusters are
    /// zeroed if `zero`.
    fn resize_chain(&mut self, first: u32, n: usize, zero: bool) -> Result<u32> {
        let mut chain = self.chain(first)?;
        if chain.len() > n {
            for &c in &chain[n..] {
                self.set(c, 0);
            }
            chain.truncate(n);
            if let Some(&last) = chain.last() {
                self.set(last, EOC);
            }
        }
        let blank = vec![0u8; self.cluster_bytes()];
        let had = chain.len();
        while chain.len() < n {
            let c = match self.alloc() {
                Ok(c) => c,
                Err(e) => {
                    // Give back what this call took.
                    for &c in &chain[had..] {
                        self.set(c, 0);
                    }
                    if had > 0 {
                        self.set(chain[had - 1], EOC);
                    }
                    return Err(e);
                }
            };
            if zero {
                self.write_cluster(c, 0, &blank)?;
            }
            if let Some(&last) = chain.last() {
                self.set(last, c);
            }
            chain.push(c);
        }
        Ok(chain.first().copied().unwrap_or(0))
    }

    /// How many of the first `most` clusters of `chain` follow each
    /// other on the disk (at least 1; `most` is at least 1).
    fn run(chain: &[u32], most: usize) -> usize {
        let mut n = 1;
        while n < most && chain.get(n) == chain[0].checked_add(n as u32).as_ref() {
            n += 1;
        }
        n
    }

    fn lba(&self, c: u32) -> u64 {
        self.data_start + u64::from(c - 2) * u64::from(self.sectors_per_cluster)
    }

    /// Reads `buf` from cluster `c` at byte `at` (both within it).
    fn read_cluster(&mut self, c: u32, at: usize, buf: &mut [u8]) -> Result<()> {
        let first = at / SECTOR;
        let last = (at + buf.len()).div_ceil(SECTOR);
        if at.is_multiple_of(SECTOR) && buf.len().is_multiple_of(SECTOR) {
            return self.disk.read(self.lba(c) + first as u64, buf);
        }
        let mut tmp = vec![0u8; (last - first) * SECTOR];
        self.disk.read(self.lba(c) + first as u64, &mut tmp)?;
        let off = at - first * SECTOR;
        buf.copy_from_slice(&tmp[off..off + buf.len()]);
        Ok(())
    }

    /// Writes `data` into cluster `c` at byte `at` (both within it).
    fn write_cluster(&mut self, c: u32, at: usize, data: &[u8]) -> Result<()> {
        let first = at / SECTOR;
        let last = (at + data.len()).div_ceil(SECTOR);
        let lba = self.lba(c) + first as u64;
        if at.is_multiple_of(SECTOR) && data.len().is_multiple_of(SECTOR) {
            return self.disk.write(lba, data);
        }
        let mut tmp = vec![0u8; (last - first) * SECTOR];
        self.disk.read(lba, &mut tmp)?;
        let off = at - first * SECTOR;
        tmp[off..off + data.len()].copy_from_slice(data);
        self.disk.write(lba, &tmp)
    }

    // --- directories ---

    /// A directory's bytes (all its clusters).
    fn dir_bytes(&mut self, first: u32) -> Result<(Vec<u32>, Vec<u8>)> {
        let chain = self.chain(first)?;
        let cb = self.cluster_bytes();
        let mut bytes = vec![0u8; chain.len() * cb];
        for (i, &c) in chain.iter().enumerate() {
            let lba = self.lba(c);
            self.disk.read(lba, &mut bytes[i * cb..(i + 1) * cb])?;
        }
        Ok((chain, bytes))
    }

    /// Writes back the cluster of a directory holding entry `slot`.
    fn put_slot(&mut self, chain: &[u32], bytes: &[u8], slot: usize) -> Result<()> {
        let cb = self.cluster_bytes();
        let i = slot * 32 / cb;
        let c = *chain.get(i).ok_or(Error::Corrupt)?;
        let lba = self.lba(c);
        self.disk.write(lba, &bytes[i * cb..(i + 1) * cb])
    }

    /// The entries of directory `first` (not `.` and `..`).
    fn entries(&mut self, first: u32) -> Result<Vec<Entry>> {
        let (_, bytes) = self.dir_bytes(first)?;
        let mut out = Vec::new();
        let mut lfn: Vec<u16> = Vec::new();
        let mut lfn_sum = 0u8;
        let mut lfn_count = 0usize;
        for (slot, e) in bytes.as_chunks::<32>().0.iter().enumerate() {
            match e[0] {
                0 => break,
                DELETED => {
                    lfn.clear();
                    lfn_count = 0;
                    continue;
                }
                _ => {}
            }
            let attr = e[11];
            if attr & 0x3F == ATTR_LFN {
                let ord = e[0];
                if ord & 0x40 != 0 {
                    lfn.clear();
                    lfn_count = 0;
                    lfn_sum = e[13];
                }
                let mut part: Vec<u16> = Vec::with_capacity(13);
                for at in (1..11)
                    .step_by(2)
                    .chain((14..26).step_by(2))
                    .chain((28..32).step_by(2))
                {
                    part.push(u16_at(e, at));
                }
                // Parts come last first.
                let mut joined = part;
                joined.extend_from_slice(&lfn);
                lfn = joined;
                lfn_count += 1;
                continue;
            }
            let mut short = [0u8; 11];
            short.copy_from_slice(&e[..11]);
            if attr & ATTR_VOLUME != 0 || short[0] == b'.' {
                lfn.clear();
                lfn_count = 0;
                continue;
            }
            let long = (lfn_count > 0 && lfn_sum == checksum(&short)).then(|| {
                let end = lfn.iter().position(|&u| u == 0).unwrap_or(lfn.len());
                char::decode_utf16(lfn[..end].iter().copied())
                    .map(|c| c.unwrap_or('\u{fffd}'))
                    .collect::<String>()
            });
            let used_lfn = if long.is_some() { lfn_count } else { 0 };
            out.push(Entry {
                name: long.unwrap_or_else(|| short_display(&short, e[12])),
                short,
                attr,
                first: u32::from(u16_at(e, 20)) << 16 | u32::from(u16_at(e, 26)),
                size: u32_at(e, 28),
                dir: first,
                slot,
                lfn: used_lfn,
            });
            lfn.clear();
            lfn_count = 0;
        }
        Ok(out)
    }

    fn find(&mut self, dir: u32, name: &str) -> Result<Option<Entry>> {
        let short = exact_short(&name.to_ascii_uppercase());
        Ok(self
            .entries(dir)?
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name) || short.is_some_and(|s| s == e.short)))
    }

    /// The directory (first cluster) named by `names`.
    fn dir_of(&mut self, names: &[&str]) -> Result<u32> {
        let mut at = self.root;
        for n in names {
            let e = self.find(at, n)?.ok_or(Error::NotFound)?;
            if !e.is_dir() {
                return Err(Error::NotDir);
            }
            at = if e.first == 0 { self.root } else { e.first };
        }
        Ok(at)
    }

    /// The entry named by `path` (`None`: the root).
    fn entry(&mut self, path: &[&str]) -> Result<Option<Entry>> {
        let Some((last, parent)) = path.split_last() else {
            return Ok(None);
        };
        let dir = self.dir_of(parent)?;
        self.find(dir, last)?.map(Some).ok_or(Error::NotFound)
    }

    fn file(&mut self, path: &[&str]) -> Result<Entry> {
        let e = self.entry(path)?.ok_or(Error::IsDir)?;
        if e.is_dir() {
            return Err(Error::IsDir);
        }
        Ok(e)
    }

    /// Rewrites the short entry of `e` (its first cluster and size).
    fn update(&mut self, e: &Entry) -> Result<()> {
        let (chain, mut bytes) = self.dir_bytes(e.dir)?;
        let at = e.slot * 32;
        let raw = bytes.get_mut(at..at + 32).ok_or(Error::Corrupt)?;
        raw[11] = e.attr;
        raw[20..22].copy_from_slice(&((e.first >> 16) as u16).to_le_bytes());
        raw[26..28].copy_from_slice(&(e.first as u16).to_le_bytes());
        raw[28..32].copy_from_slice(&e.size.to_le_bytes());
        raw[22..24].copy_from_slice(&0u16.to_le_bytes());
        raw[24..26].copy_from_slice(&DATE.to_le_bytes());
        self.put_slot(&chain, &bytes, e.slot)
    }

    /// Adds `name` to directory `dir` with the given fields.
    fn add(&mut self, dir: u32, name: &str, attr: u8, first: u32, size: u32) -> Result<()> {
        let (mut chain, mut bytes) = self.dir_bytes(dir)?;
        let existing: Vec<[u8; 11]> = self.entries(dir)?.iter().map(|e| e.short).collect();
        let (short, long) = match exact_short(name) {
            Some(s) => (s, None),
            None => {
                let (base, nb, ext, ne) = basis(name);
                let mut found = None;
                for n in 1..1_000_000u32 {
                    let tail = alloc::format!("~{n}");
                    let keep = nb.min(8 - tail.len());
                    let mut s = [b' '; 11];
                    s[..keep].copy_from_slice(&base[..keep]);
                    s[keep..keep + tail.len()].copy_from_slice(tail.as_bytes());
                    s[8..8 + ne].copy_from_slice(&ext[..ne]);
                    if !existing.contains(&s) {
                        found = Some(s);
                        break;
                    }
                }
                let s = found.ok_or(Error::Exists)?;
                let units: Vec<u16> = name.encode_utf16().collect();
                (s, Some(units))
            }
        };
        let lfn_entries = long.as_ref().map_or(0, |u| u.len().div_ceil(13));
        let need = lfn_entries + 1;
        // A run of free slots (deleted, or past the end marker).
        let slots = bytes.len() / 32;
        let mut start = None;
        let mut run = 0;
        for s in 0..slots {
            let b = bytes[s * 32];
            if b == 0 || b == DELETED {
                run += 1;
                if run == need {
                    start = Some(s + 1 - need);
                    break;
                }
            } else {
                run = 0;
            }
        }
        let start = match start {
            Some(s) => s,
            None => {
                // Grow the directory by enough zeroed clusters.
                let cb = self.cluster_bytes();
                let more = (need - run) * 32;
                let add = more.div_ceil(cb);
                // FAT directories hold at most 65536 entries.
                if (chain.len() + add) * cb / 32 > 65536 {
                    return Err(Error::NoSpace);
                }
                self.resize_chain(dir, chain.len() + add, true)?;
                let (c, b) = self.dir_bytes(dir)?;
                chain = c;
                bytes = b;
                slots - run
            }
        };
        let sum = checksum(&short);
        if let Some(units) = &long {
            for i in 0..lfn_entries {
                // The first entry written holds the last part.
                let part = lfn_entries - 1 - i;
                let mut e = [0u8; 32];
                e[0] = (part + 1) as u8 | if i == 0 { 0x40 } else { 0 };
                e[11] = ATTR_LFN;
                e[13] = sum;
                let mut chars = [0xFFFFu16; 13];
                for (k, ch) in chars.iter_mut().enumerate() {
                    let at = part * 13 + k;
                    if at < units.len() {
                        *ch = units[at];
                    } else if at == units.len() {
                        *ch = 0;
                    }
                }
                let places = (1..11)
                    .step_by(2)
                    .chain((14..26).step_by(2))
                    .chain((28..32).step_by(2));
                for (k, at) in places.enumerate() {
                    e[at..at + 2].copy_from_slice(&chars[k].to_le_bytes());
                }
                let s = start + i;
                bytes[s * 32..s * 32 + 32].copy_from_slice(&e);
            }
        }
        let s = start + lfn_entries;
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(&short);
        e[11] = attr;
        e[16..18].copy_from_slice(&DATE.to_le_bytes());
        e[18..20].copy_from_slice(&DATE.to_le_bytes());
        e[20..22].copy_from_slice(&((first >> 16) as u16).to_le_bytes());
        e[24..26].copy_from_slice(&DATE.to_le_bytes());
        e[26..28].copy_from_slice(&(first as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        bytes[s * 32..s * 32 + 32].copy_from_slice(&e);
        // Write each touched cluster once.
        let cb = self.cluster_bytes();
        let first_c = start * 32 / cb;
        let last_c = s * 32 / cb;
        for i in first_c..=last_c {
            self.put_slot(&chain, &bytes, i * cb / 32)?;
        }
        Ok(())
    }

    /// Marks `e`'s entries deleted.
    fn unlink(&mut self, e: &Entry) -> Result<()> {
        let (chain, mut bytes) = self.dir_bytes(e.dir)?;
        let from = e.slot - e.lfn;
        for s in from..=e.slot {
            bytes[s * 32] = DELETED;
        }
        let cb = self.cluster_bytes();
        for i in from * 32 / cb..=e.slot * 32 / cb {
            self.put_slot(&chain, &bytes, i * cb / 32)?;
        }
        Ok(())
    }

    // --- the interface ---

    /// What `path` names (empty: the root).
    pub fn stat(&mut self, path: &[&str]) -> Result<Stat> {
        Ok(match self.entry(path)? {
            None => Stat {
                dir: true,
                size: 0,
                read_only: false,
            },
            Some(e) => Stat {
                dir: e.is_dir(),
                size: if e.is_dir() { 0 } else { u64::from(e.size) },
                read_only: e.attr & ATTR_RO != 0,
            },
        })
    }

    /// The names in directory `path`.
    pub fn readdir(&mut self, path: &[&str]) -> Result<Vec<DirEntry>> {
        let dir = self.dir_of(path)?;
        Ok(self
            .entries(dir)?
            .into_iter()
            .map(|e| DirEntry {
                dir: e.is_dir(),
                size: if e.is_dir() { 0 } else { u64::from(e.size) },
                name: e.name,
            })
            .collect())
    }

    /// Makes an empty file or directory at `path`.
    pub fn create(&mut self, path: &[&str], dir: bool) -> Result<()> {
        let (name, parent) = path.split_last().ok_or(Error::Exists)?;
        check_name(name)?;
        let at = self.dir_of(parent)?;
        if self.find(at, name)?.is_some() {
            return Err(Error::Exists);
        }
        if !dir {
            return self.add(at, name, ATTR_ARCHIVE, 0, 0);
        }
        let c = self.resize_chain(0, 1, true)?;
        let mut dots = vec![0u8; 64];
        let parent_ref = if at == self.root { 0 } else { at };
        for (i, (n, target)) in [(&b".          "[..], c), (&b"..         "[..], parent_ref)]
            .into_iter()
            .enumerate()
        {
            let e = &mut dots[i * 32..i * 32 + 32];
            e[..11].copy_from_slice(n);
            e[11] = ATTR_DIR;
            e[16..18].copy_from_slice(&DATE.to_le_bytes());
            e[24..26].copy_from_slice(&DATE.to_le_bytes());
            e[20..22].copy_from_slice(&((target >> 16) as u16).to_le_bytes());
            e[26..28].copy_from_slice(&(target as u16).to_le_bytes());
        }
        self.write_cluster(c, 0, &dots)?;
        if let Err(e) = self.add(at, name, ATTR_DIR, c, 0) {
            self.free_chain(c)?;
            return Err(e);
        }
        Ok(())
    }

    /// Removes the file, or empty directory, at `path`.
    pub fn remove(&mut self, path: &[&str]) -> Result<()> {
        let e = self.entry(path)?.ok_or(Error::Invalid)?;
        if e.is_dir() && !self.entries(e.first)?.is_empty() {
            return Err(Error::NotEmpty);
        }
        self.unlink(&e)?;
        self.free_chain(e.first)
    }

    /// Moves `from` to `to`, replacing a file (or empty directory) there.
    pub fn rename(&mut self, from: &[&str], to: &[&str]) -> Result<()> {
        let e = self.entry(from)?.ok_or(Error::Invalid)?;
        let (name, parent) = to.split_last().ok_or(Error::Invalid)?;
        check_name(name)?;
        let target = self.dir_of(parent)?;
        if e.is_dir() {
            // Not into itself: walk up from the target through `..`.
            let mut at = target;
            let mut steps = 0;
            while at != self.root {
                if at == e.first || steps > self.end {
                    return Err(Error::Invalid);
                }
                let (_, bytes) = self.dir_bytes(at)?;
                let up =
                    u32::from(u16_at(&bytes, 32 + 20)) << 16 | u32::from(u16_at(&bytes, 32 + 26));
                at = if up == 0 { self.root } else { up };
                steps += 1;
            }
        }
        if let Some(old) = self.find(target, name)? {
            if old.dir == e.dir && old.slot == e.slot {
                // The same entry (a change of case): take the old name off
                // first.
                self.unlink(&e)?;
                return self.add(target, name, e.attr, e.first, e.size);
            }
            match (old.is_dir(), e.is_dir()) {
                (false, false) => {}
                (true, true) if self.entries(old.first)?.is_empty() => {}
                (true, _) => return Err(Error::IsDir),
                (false, true) => return Err(Error::NotDir),
            }
            self.unlink(&old)?;
            self.free_chain(old.first)?;
        }
        // Re-read: the old target's removal may sit in the same cluster.
        let e = self.entry(from)?.ok_or(Error::Invalid)?;
        self.add(target, name, e.attr, e.first, e.size)?;
        // `add` never moves entries, so the source is where it was.
        let src = self.find(e.dir, &e.name)?.ok_or(Error::Corrupt)?;
        self.unlink(&src)?;
        if e.is_dir() && target != e.dir && e.first != 0 {
            // Its `..` names the new parent.
            let up = if target == self.root { 0 } else { target };
            let mut dots = vec![0u8; 64];
            self.read_cluster(e.first, 0, &mut dots)?;
            dots[32 + 20..32 + 22].copy_from_slice(&((up >> 16) as u16).to_le_bytes());
            dots[32 + 26..32 + 28].copy_from_slice(&(up as u16).to_le_bytes());
            self.write_cluster(e.first, 0, &dots)?;
        }
        Ok(())
    }

    /// Reads at `offset` into `buf`; the bytes read (fewer at the end).
    pub fn read(&mut self, path: &[&str], offset: u64, buf: &mut [u8]) -> Result<usize> {
        let e = self.file(path)?;
        let size = u64::from(e.size);
        if offset >= size {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(size - offset) as usize;
        let cb = self.cluster_bytes();
        let chain = self.chain(e.first)?;
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let i = (at / cb as u64) as usize;
            let within = (at % cb as u64) as usize;
            let take = (cb - within).min(n - done);
            let c = *chain.get(i).ok_or(Error::Corrupt)?;
            if within == 0 && take == cb {
                // Whole clusters that follow each other on the disk are
                // read in one request (a stick with 512-byte clusters
                // would otherwise take one request per sector).
                let run = Self::run(&chain[i..], (n - done) / cb);
                let take = run * cb;
                self.disk.read(self.lba(c), &mut buf[done..done + take])?;
                done += take;
                continue;
            }
            self.read_cluster(c, within, &mut buf[done..done + take])?;
            done += take;
        }
        Ok(n)
    }

    /// Writes `data` at `offset`, growing the file (with zeros) if needed.
    pub fn write(&mut self, path: &[&str], offset: u64, data: &[u8]) -> Result<()> {
        let mut e = self.file(path)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(Error::Invalid)?;
        if end > u64::from(u32::MAX) {
            return Err(Error::Invalid);
        }
        if offset > u64::from(e.size) {
            // Zeros between the old end and `offset`.
            self.truncate(path, offset)?;
            e = self.file(path)?;
        }
        let cb = self.cluster_bytes() as u64;
        let need = end.div_ceil(cb) as usize;
        let have = self.chain(e.first)?.len();
        if need > have {
            e.first = self.resize_chain(e.first, need, false)?;
        }
        let chain = self.chain(e.first)?;
        let mut done = 0usize;
        while done < data.len() {
            let at = offset + done as u64;
            let i = (at / cb) as usize;
            let within = (at % cb) as usize;
            let take = (cb as usize - within).min(data.len() - done);
            if within == 0 && take == cb as usize {
                // As in `read`: one request for clusters in a row.
                let run = Self::run(&chain[i..], (data.len() - done) / cb as usize);
                let take = run * cb as usize;
                self.disk
                    .write(self.lba(chain[i]), &data[done..done + take])?;
                done += take;
                continue;
            }
            self.write_cluster(chain[i], within, &data[done..done + take])?;
            done += take;
        }
        e.size = e.size.max(end as u32);
        self.update(&e)
    }

    /// Sets the size of the file at `path`: cut short, or zeros added.
    pub fn truncate(&mut self, path: &[&str], size: u64) -> Result<()> {
        let mut e = self.file(path)?;
        if size > u64::from(u32::MAX) {
            return Err(Error::Invalid);
        }
        let cb = self.cluster_bytes() as u64;
        let old = u64::from(e.size);
        let need = size.div_ceil(cb) as usize;
        if size > old {
            // Zero the tail of the last cluster, then add zeroed ones.
            let have = self.chain(e.first)?.len();
            if old % cb != 0 && have > 0 {
                let chain = self.chain(e.first)?;
                let last = chain[(old / cb) as usize];
                let within = (old % cb) as usize;
                let zeros = vec![0u8; cb as usize - within];
                self.write_cluster(last, within, &zeros)?;
            }
            e.first = self.resize_chain(e.first, need.max(have), true)?;
        } else {
            e.first = self.resize_chain(e.first, need, false)?;
        }
        e.size = size as u32;
        self.update(&e)
    }

    /// Writes the table to every copy, the free-space hint, and flushes.
    pub fn flush(&mut self) -> Result<()> {
        let dirty: Vec<u64> = core::mem::take(&mut self.dirty).into_iter().collect();
        let mut sector = vec![0u8; SECTOR];
        for s in dirty {
            let words = SECTOR / 4;
            for (k, w) in sector.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let c = s as usize * words + k;
                let v = self.fat.get(c).copied().unwrap_or(0);
                w.copy_from_slice(&v.to_le_bytes());
            }
            if s * words as u64 >= u64::from(self.end) {
                continue;
            }
            // Keep the top four bits of entries beyond the volume as they
            // were (they are reserved): read the copy first for the last
            // sector only.
            if (s + 1) * words as u64 > u64::from(self.end) {
                let mut old = vec![0u8; SECTOR];
                self.disk.read(self.fat_start + s, &mut old)?;
                let keep = (u64::from(self.end) - s * words as u64) as usize * 4;
                sector[keep..].copy_from_slice(&old[keep..]);
            }
            for f in 0..u64::from(self.fats) {
                self.disk
                    .write(self.fat_start + f * self.fat_sectors + s, &sector)?;
            }
        }
        if let Some(s) = self.fsinfo {
            let mut b = vec![0u8; SECTOR];
            self.disk.read(s, &mut b)?;
            if u32_at(&b, 0) == 0x4161_5252 {
                let (_, free) = self.clusters();
                b[488..492].copy_from_slice(&free.to_le_bytes());
                b[492..496].copy_from_slice(&self.next_free.to_le_bytes());
                self.disk.write(s, &b)?;
            }
        }
        self.disk.flush()
    }
}
