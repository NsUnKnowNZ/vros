//! The boot archive: the read-only file tree `xtask` puts next to `INIT`
//! (`\VROS\ARCHIVE`), which the kernel hands to the first process and the
//! `fs` service serves (ARCHITECTURE.md §9.2; M3 step 6).
//!
//! Layout, little-endian:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 4 | magic `VRAR` |
//! | 4 | 4 | version (1) |
//! | 8 | 4 | entry count `n` |
//! | 12 | 4 | total length |
//! | 16 | 32 × n | entries, sorted by path |
//! | ... | | path bytes, then file data |
//!
//! An entry is: path offset `u32`, path length `u16`, flags `u16`
//! ([`EXECUTABLE`]), data offset `u64`, data length `u64`, reserved `u64`.
//! Paths are relative (`bin/fs`), with `/` between non-empty components
//! other than `.` and `..`. Only files are listed; a directory exists when
//! some path lies below it. Data is 16-byte aligned.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(all(test, feature = "alloc"))]
mod tests;

/// "VRAR".
pub const MAGIC: [u8; 4] = *b"VRAR";
/// Format version.
pub const VERSION: u32 = 1;
const HEADER: usize = 16;
const ENTRY: usize = 32;
/// Entry flag: the file is a program (its memory object may be executed).
pub const EXECUTABLE: u16 = 1;

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(v)
}

/// Whether `path` is in the archive's normal form.
pub fn valid_path(path: &[u8]) -> bool {
    !path.is_empty()
        && path
            .split(|&c| c == b'/')
            .all(|c| !c.is_empty() && c != b"." && c != b"..")
}

/// A checked archive.
#[derive(Clone, Copy, Debug)]
pub struct Archive<'a> {
    bytes: &'a [u8],
    count: usize,
}

/// A file in the archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct File<'a> {
    /// Its path.
    pub path: &'a [u8],
    /// [`EXECUTABLE`] or 0.
    pub flags: u16,
    /// Its contents.
    pub data: &'a [u8],
    /// Where the contents start in the archive.
    pub offset: usize,
}

/// What a path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node<'a> {
    /// A file.
    File(File<'a>),
    /// A directory (the root, or a prefix of some file's path).
    Dir,
}

/// One name in a directory listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirEntry<'a> {
    /// The last path component.
    pub name: &'a [u8],
    /// Whether it is a directory.
    pub dir: bool,
}

impl<'a> Archive<'a> {
    /// Checks an archive: header, every entry in bounds, paths valid and
    /// strictly sorted. `None` if anything is off.
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < HEADER || bytes[..4] != MAGIC || u32_at(bytes, 4) != VERSION {
            return None;
        }
        let count = u32_at(bytes, 8) as usize;
        let len = u32_at(bytes, 12) as usize;
        let bytes = bytes.get(..len)?;
        let table_end = HEADER.checked_add(count.checked_mul(ENTRY)?)?;
        if table_end > bytes.len() {
            return None;
        }
        let a = Self { bytes, count };
        let mut previous: Option<&[u8]> = None;
        for i in 0..count {
            let e = HEADER + i * ENTRY;
            let (p_off, p_len) = (u32_at(bytes, e) as usize, u16_at(bytes, e + 4) as usize);
            let (d_off, d_len) = (u64_at(bytes, e + 8), u64_at(bytes, e + 16));
            let path = bytes.get(p_off..p_off.checked_add(p_len)?)?;
            let d_off = usize::try_from(d_off).ok()?;
            bytes.get(d_off..d_off.checked_add(usize::try_from(d_len).ok()?)?)?;
            if !valid_path(path) || previous.is_some_and(|p| p >= path) {
                return None;
            }
            previous = Some(path);
        }
        Some(a)
    }

    /// Number of files.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether there are no files.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// File `i` (in path order).
    pub fn file(&self, i: usize) -> Option<File<'a>> {
        if i >= self.count {
            return None;
        }
        let b = self.bytes;
        let e = HEADER + i * ENTRY;
        let (p_off, p_len) = (u32_at(b, e) as usize, u16_at(b, e + 4) as usize);
        let (d_off, d_len) = (u64_at(b, e + 8) as usize, u64_at(b, e + 16) as usize);
        Some(File {
            path: &b[p_off..p_off + p_len],
            flags: u16_at(b, e + 6),
            data: &b[d_off..d_off + d_len],
            offset: d_off,
        })
    }

    /// Every file, in path order.
    pub fn files(&self) -> impl Iterator<Item = File<'a>> + '_ {
        (0..self.count).filter_map(|i| self.file(i))
    }

    /// Index of the first file whose path is not less than `path`.
    fn lower_bound(&self, path: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.file(mid).is_some_and(|f| f.path < path) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// What `path` (normal form; empty for the root) names.
    pub fn lookup(&self, path: &[u8]) -> Option<Node<'a>> {
        if path.is_empty() {
            return Some(Node::Dir);
        }
        let i = self.lower_bound(path);
        let f = self.file(i)?;
        if f.path == path {
            return Some(Node::File(f));
        }
        // A directory if some later path continues with "path/". Paths
        // between `path` and `path/` sort before it only if they extend
        // `path` with a byte below '/', so check a few onwards.
        self.files()
            .skip(i)
            .take_while(|f| f.path.starts_with(path))
            .any(|f| f.path.get(path.len()) == Some(&b'/'))
            .then_some(Node::Dir)
    }

    /// The names directly inside directory `dir` (normal form; empty for
    /// the root), each once, in the order of the paths below them (so
    /// `data-x` comes before the directory `data`). Empty if `dir` is not a
    /// directory.
    pub fn list(&self, dir: &'a [u8]) -> impl Iterator<Item = DirEntry<'a>> + '_ {
        let start = if dir.is_empty() {
            0
        } else {
            self.lower_bound(dir)
        };
        let mut last: Option<&[u8]> = None;
        self.files().skip(start).filter_map(move |f| {
            let rest = if dir.is_empty() {
                f.path
            } else {
                f.path.strip_prefix(dir)?.strip_prefix(b"/")?
            };
            let (name, is_dir) = match rest.iter().position(|&c| c == b'/') {
                Some(n) => (&rest[..n], true),
                None => (rest, false),
            };
            if last == Some(name) {
                return None;
            }
            last = Some(name);
            Some(DirEntry { name, dir: is_dir })
        })
    }
}

/// Why [`write`] could not write an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// File `.0` is not after the one before it in path order (or
    /// repeats it).
    Unsorted(usize),
    /// File `.0`'s path is not a valid archive path (or is too long).
    InvalidPath(usize),
    /// The archive would be 4 GiB or more.
    TooLarge,
    /// `out` is shorter than [`built_len`].
    ShortBuffer,
}

/// The length of the archive of `files` (see [`write`]).
pub fn built_len(files: &[(&str, u16, &[u8])]) -> usize {
    let mut n = 16 + files.len() * ENTRY + files.iter().map(|f| f.0.len()).sum::<usize>();
    for f in files {
        n = n.next_multiple_of(16) + f.2.len();
    }
    n
}

/// Writes the archive of `(path, flags, data)` triples, sorted by path,
/// into `out` (at least [`built_len`] bytes, zeroed); returns its length.
/// Needs no allocator (the shell builds theme packages with it).
pub fn write(files: &[(&str, u16, &[u8])], out: &mut [u8]) -> Result<usize, WriteError> {
    for (i, f) in files.iter().enumerate() {
        if !valid_path(f.0.as_bytes()) || f.0.len() > usize::from(u16::MAX) {
            return Err(WriteError::InvalidPath(i));
        }
        if i > 0 && files[i - 1].0.as_bytes() >= f.0.as_bytes() {
            return Err(WriteError::Unsorted(i));
        }
    }
    let total = built_len(files);
    let total32 = u32::try_from(total).map_err(|_| WriteError::TooLarge)?;
    if out.len() < total {
        return Err(WriteError::ShortBuffer);
    }
    out[0..4].copy_from_slice(&MAGIC);
    out[4..8].copy_from_slice(&VERSION.to_le_bytes());
    out[8..12].copy_from_slice(&(files.len() as u32).to_le_bytes());
    out[12..16].copy_from_slice(&total32.to_le_bytes());
    let table = 16;
    let mut at = table + files.len() * ENTRY;
    for (i, f) in files.iter().enumerate() {
        let e = table + i * ENTRY;
        out[e..e + 4].copy_from_slice(&(at as u32).to_le_bytes());
        out[e + 4..e + 6].copy_from_slice(&(f.0.len() as u16).to_le_bytes());
        out[e + 6..e + 8].copy_from_slice(&f.1.to_le_bytes());
        out[at..at + f.0.len()].copy_from_slice(f.0.as_bytes());
        at += f.0.len();
    }
    for (i, f) in files.iter().enumerate() {
        at = at.next_multiple_of(16);
        let e = table + i * ENTRY;
        out[e + 8..e + 16].copy_from_slice(&(at as u64).to_le_bytes());
        out[e + 16..e + 24].copy_from_slice(&(f.2.len() as u64).to_le_bytes());
        out[at..at + f.2.len()].copy_from_slice(f.2);
        at += f.2.len();
    }
    Ok(at)
}

/// Builds an archive from `(path, flags, data)` triples (sorted here).
/// Fails on an invalid or repeated path.
#[cfg(feature = "alloc")]
pub fn build(files: &[(&str, u16, &[u8])]) -> Result<alloc::vec::Vec<u8>, alloc::string::String> {
    use alloc::format;
    use alloc::vec::Vec;
    let mut files: Vec<(&str, u16, &[u8])> = files.to_vec();
    files.sort_by_key(|f| f.0.as_bytes());
    let mut out = alloc::vec![0; built_len(&files)];
    match write(&files, &mut out) {
        Ok(n) => {
            out.truncate(n);
            Ok(out)
        }
        Err(WriteError::Unsorted(i)) => Err(format!("archive: {} appears twice", files[i].0)),
        Err(WriteError::InvalidPath(i)) => {
            if files[i].0.len() > usize::from(u16::MAX) {
                Err(format!("archive: path too long: {}", files[i].0))
            } else {
                Err(format!("archive: invalid path {:?}", files[i].0))
            }
        }
        Err(WriteError::TooLarge) => Err("archive: larger than 4 GiB".into()),
        Err(WriteError::ShortBuffer) => Err("archive: short buffer".into()),
    }
}
