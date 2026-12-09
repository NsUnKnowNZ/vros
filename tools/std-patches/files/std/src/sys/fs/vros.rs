//! `std::fs` on VROS, served by `fs` through the process's namespace
//! (`vros_rt::fs`). Paths resolve from the namespace's root whether or not
//! they start with `/`; `..` stops at the root.
//!
//! Two kinds of file (docs/plans/M8.md): a file of the read-only boot
//! archive is a memory object holding its bytes, so reads are `mo_read`
//! calls with no round trip to `fs`; a file on a volume (M8) is a session
//! on the `fs` side, read and written with calls. Writes to the archive
//! fail with `ReadOnlyFilesystem`. Writes become durable at the volume's
//! next commit (within seconds), or when `sync_all`/`sync_data` return.

use crate::ffi::OsString;
use crate::fmt;
use crate::fs::TryLockError;
use crate::hash::Hash;
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut, SeekFrom};
use crate::os::vros::ffi::{OsStrExt, OsStringExt};
use crate::path::{Path, PathBuf};
use crate::sync::atomic::{AtomicU64, Ordering};
pub use crate::sys::fs::common::{Dir, ExtraHomeDirs, ExtraMediaDirs};
use crate::sys::map_vros_error;
use crate::sys::time::SystemTime;
use crate::sys::unsupported;
use vros_rt::fs::Opened;
use vros_rt::fsproto::{self, DATA_MAX, Stat, kind, open};
use vros_rt::sys::{self, Handle};

fn bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}

fn read_only() -> io::Error {
    io::const_error!(io::ErrorKind::ReadOnlyFilesystem, "the VROS boot filesystem is read-only")
}

enum Inner {
    /// A boot archive file: its bytes and size.
    Object { mo: Handle, size: u64 },
    /// A volume file: a session of the namespace.
    Session(u32),
}

pub struct File {
    inner: Inner,
    executable: bool,
    append: bool,
    pos: AtomicU64,
}

#[derive(Clone)]
pub struct FileAttr {
    stat: Stat,
}

pub struct ReadDir {
    root: PathBuf,
    entries: crate::vec::IntoIter<DirEntry>,
}

pub struct DirEntry {
    root: PathBuf,
    name: OsString,
    kind: u8,
}

#[derive(Clone, Debug)]
pub struct OpenOptions {
    pub(super) nofollow: bool,
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FileTimes {}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FilePermissions {
    executable: bool,
    readonly: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct FileType {
    kind: u8,
}

#[derive(Debug)]
pub struct DirBuilder {}

impl Drop for File {
    fn drop(&mut self) {
        match self.inner {
            Inner::Object { mo, .. } => {
                let _ = sys::handle_close(mo);
            }
            Inner::Session(s) => {
                let _ = vros_rt::fs::close(s);
            }
        }
    }
}

impl FileAttr {
    pub fn size(&self) -> u64 {
        self.stat.size
    }

    pub fn perm(&self) -> FilePermissions {
        FilePermissions { executable: self.stat.executable, readonly: !self.stat.writable }
    }

    pub fn file_type(&self) -> FileType {
        FileType { kind: self.stat.kind }
    }

    pub fn modified(&self) -> io::Result<SystemTime> {
        unsupported()
    }

    pub fn accessed(&self) -> io::Result<SystemTime> {
        unsupported()
    }

    pub fn created(&self) -> io::Result<SystemTime> {
        unsupported()
    }
}

impl FilePermissions {
    pub fn readonly(&self) -> bool {
        self.readonly
    }

    pub fn set_readonly(&mut self, readonly: bool) {
        self.readonly = readonly;
    }

    /// Whether the file is a program (VROS has no mode bits; the archive
    /// marks programs).
    pub fn executable(&self) -> bool {
        self.executable
    }
}

impl FileTimes {
    pub fn set_accessed(&mut self, _t: SystemTime) {}
    pub fn set_modified(&mut self, _t: SystemTime) {}
}

impl FileType {
    pub fn is_dir(&self) -> bool {
        self.kind == kind::DIR
    }

    pub fn is_file(&self) -> bool {
        self.kind == kind::FILE
    }

    pub fn is_symlink(&self) -> bool {
        false
    }
}

impl ReadDir {
    pub fn dir(&self) -> io::Result<Dir> {
        Dir::open_for_traversal(&self.root)
    }
}

impl fmt::Debug for ReadDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadDir").field("root", &self.root).finish_non_exhaustive()
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;

    fn next(&mut self) -> Option<io::Result<DirEntry>> {
        self.entries.next().map(Ok)
    }
}

impl DirEntry {
    pub fn path(&self) -> PathBuf {
        self.root.join(&self.name)
    }

    pub fn file_name(&self) -> OsString {
        self.name.clone()
    }

    pub fn metadata(&self) -> io::Result<FileAttr> {
        stat(&self.path())
    }

    pub fn file_type(&self) -> io::Result<FileType> {
        Ok(FileType { kind: self.kind })
    }
}

impl OpenOptions {
    pub fn new() -> OpenOptions {
        OpenOptions {
            nofollow: false,
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
        }
    }

    pub fn read(&mut self, read: bool) {
        self.read = read;
    }
    pub fn write(&mut self, write: bool) {
        self.write = write;
    }
    pub fn append(&mut self, append: bool) {
        self.append = append;
    }
    pub fn truncate(&mut self, truncate: bool) {
        self.truncate = truncate;
    }
    pub fn create(&mut self, create: bool) {
        self.create = create;
    }
    pub fn create_new(&mut self, create_new: bool) {
        self.create_new = create_new;
    }
    pub fn nofollow(&mut self, nofollow: bool) {
        self.nofollow = nofollow;
    }

    /// The `fsproto::open` flags (the same rules as on Unix).
    fn flags(&self) -> io::Result<u8> {
        let write = self.write || self.append;
        if !self.read && !write {
            return Err(io::const_error!(io::ErrorKind::InvalidInput, "neither read nor write access asked for"));
        }
        if (self.truncate || self.create || self.create_new) && !write {
            return Err(io::const_error!(io::ErrorKind::InvalidInput, "creating or truncating needs write access"));
        }
        if self.truncate && self.append && !self.create_new {
            return Err(io::const_error!(io::ErrorKind::InvalidInput, "truncate and append together"));
        }
        let mut f = 0;
        if write {
            f |= open::WRITE;
        }
        if self.create || self.create_new {
            f |= open::CREATE;
        }
        if self.create_new {
            f |= open::EXCLUSIVE;
        }
        if self.truncate {
            f |= open::TRUNCATE;
        }
        Ok(f)
    }
}

impl File {
    pub fn open(path: &Path, opts: &OpenOptions) -> io::Result<File> {
        let flags = opts.flags()?;
        let (stat, opened) = vros_rt::fs::open_file(bytes(path), flags).map_err(map_vros_error)?;
        let inner = match opened {
            Opened::Object(mo) => Inner::Object { mo, size: stat.size },
            Opened::Session(s) => Inner::Session(s),
        };
        Ok(File { inner, executable: stat.executable, append: opts.append, pos: AtomicU64::new(0) })
    }

    fn stat_now(&self) -> io::Result<Stat> {
        match self.inner {
            Inner::Object { size, .. } => Ok(Stat { kind: kind::FILE, executable: self.executable, writable: false, size }),
            Inner::Session(s) => vros_rt::fs::file_stat(s).map_err(map_vros_error),
        }
    }

    fn session(&self) -> io::Result<u32> {
        match self.inner {
            Inner::Session(s) => Ok(s),
            Inner::Object { .. } => Err(read_only()),
        }
    }

    pub fn file_attr(&self) -> io::Result<FileAttr> {
        self.stat_now().map(|stat| FileAttr { stat })
    }

    pub fn fsync(&self) -> io::Result<()> {
        match self.inner {
            Inner::Object { .. } => Ok(()),
            Inner::Session(s) => vros_rt::fs::sync(s).map_err(map_vros_error),
        }
    }

    pub fn datasync(&self) -> io::Result<()> {
        self.fsync()
    }

    pub fn lock(&self) -> io::Result<()> {
        unsupported()
    }

    pub fn lock_shared(&self) -> io::Result<()> {
        unsupported()
    }

    pub fn try_lock(&self) -> Result<(), TryLockError> {
        Err(TryLockError::Error(io::Error::UNSUPPORTED_PLATFORM))
    }

    pub fn try_lock_shared(&self) -> Result<(), TryLockError> {
        Err(TryLockError::Error(io::Error::UNSUPPORTED_PLATFORM))
    }

    pub fn unlock(&self) -> io::Result<()> {
        unsupported()
    }

    pub fn truncate(&self, size: u64) -> io::Result<()> {
        vros_rt::fs::truncate(self.session()?, size).map_err(map_vros_error)
    }

    /// Reads at `offset`, without moving the position.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        match self.inner {
            Inner::Object { mo, size } => {
                let left = size.saturating_sub(offset);
                // At most 64 KiB per call (the kernel's copy limit).
                let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX)).min(64 << 10);
                if n == 0 {
                    return Ok(0);
                }
                sys::mo_read(mo, offset, &mut buf[..n]).map_err(map_vros_error)?;
                Ok(n)
            }
            Inner::Session(s) => {
                let want = buf.len().min(DATA_MAX);
                if want == 0 {
                    return Ok(0);
                }
                let mut msg = crate::vec![0u8; want + 32];
                msg.truncate(want + 4);
                let n = vros_rt::fs::read_at(s, offset, &mut msg).map_err(map_vros_error)?.min(want);
                buf[..n].copy_from_slice(&msg[..n]);
                Ok(n)
            }
        }
    }

    /// Writes at `offset`, without moving the position.
    pub fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        let s = self.session()?;
        let n = buf.len().min(DATA_MAX);
        if n == 0 {
            return Ok(0);
        }
        let mut msg = crate::vec![0u8; 13 + n];
        msg[13..].copy_from_slice(&buf[..n]);
        vros_rt::fs::write_at(s, offset, &mut msg, n).map_err(map_vros_error)
    }

    /// Claims `n` bytes at the position (concurrent calls through one
    /// `File`, via `&File`, each get a distinct range, as with a shared
    /// file offset elsewhere); `limit` caps it at a size.
    fn claim(&self, n: usize, limit: Option<u64>) -> (u64, usize) {
        let mut pos = self.pos.load(Ordering::Relaxed);
        loop {
            let n = match limit {
                Some(size) => n.min(usize::try_from(size.saturating_sub(pos)).unwrap_or(usize::MAX)),
                None => n,
            };
            match self.pos.compare_exchange_weak(pos, pos + n as u64, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return (pos, n),
                Err(now) => pos = now,
            }
        }
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        match self.inner {
            Inner::Object { size, .. } => {
                let (pos, n) = self.claim(buf.len().min(64 << 10), Some(size));
                self.read_at(&mut buf[..n], pos)
            }
            Inner::Session(_) => {
                // The size is not known here: read, then move by what came.
                let pos = self.pos.load(Ordering::Relaxed);
                let n = self.read_at(buf, pos)?;
                self.pos.fetch_add(n as u64, Ordering::Relaxed);
                Ok(n)
            }
        }
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        crate::io::default_read_vectored(|buf| self.read(buf), bufs)
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn read_buf(&self, cursor: BorrowedCursor<'_, u8>) -> io::Result<()> {
        crate::io::default_read_buf(|buf| self.read(buf), cursor)
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        self.session()?;
        if self.append {
            let end = self.stat_now()?.size;
            let n = self.write_at(buf, end)?;
            self.pos.store(end + n as u64, Ordering::Relaxed);
            return Ok(n);
        }
        let (pos, n) = self.claim(buf.len().min(DATA_MAX), None);
        let wrote = self.write_at(&buf[..n], pos)?;
        if wrote < n {
            // Give back what was not written (only if nothing moved since).
            let _ = self.pos.compare_exchange(pos + n as u64, pos + wrote as u64, Ordering::Relaxed, Ordering::Relaxed);
        }
        Ok(wrote)
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        crate::io::default_write_vectored(|buf| self.write(buf), bufs)
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn flush(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn seek(&self, pos: SeekFrom) -> io::Result<u64> {
        let base = match pos {
            SeekFrom::Start(n) => {
                self.pos.store(n, Ordering::Relaxed);
                return Ok(n);
            }
            SeekFrom::End(_) => self.stat_now()?.size,
            SeekFrom::Current(_) => self.pos.load(Ordering::Relaxed),
        };
        let delta = match pos {
            SeekFrom::End(d) | SeekFrom::Current(d) => d,
            SeekFrom::Start(_) => 0,
        };
        match base.checked_add_signed(delta) {
            Some(n) => {
                self.pos.store(n, Ordering::Relaxed);
                Ok(n)
            }
            None => Err(io::const_error!(io::ErrorKind::InvalidInput, "invalid seek to a negative or overflowing position")),
        }
    }

    pub fn size(&self) -> Option<io::Result<u64>> {
        Some(self.stat_now().map(|s| s.size))
    }

    pub fn tell(&self) -> io::Result<u64> {
        Ok(self.pos.load(Ordering::Relaxed))
    }

    pub fn duplicate(&self) -> io::Result<File> {
        match self.inner {
            Inner::Object { mo, size } => {
                let (_, rights) = sys::handle_info(mo).map_err(map_vros_error)?;
                let mo = sys::handle_duplicate(mo, rights).map_err(map_vros_error)?;
                Ok(File {
                    inner: Inner::Object { mo, size },
                    executable: self.executable,
                    append: self.append,
                    pos: AtomicU64::new(self.pos.load(Ordering::Relaxed)),
                })
            }
            Inner::Session(_) => unsupported(),
        }
    }

    pub fn set_permissions(&self, _perm: FilePermissions) -> io::Result<()> {
        unsupported()
    }

    pub fn set_times(&self, _times: FileTimes) -> io::Result<()> {
        unsupported()
    }
}

impl DirBuilder {
    pub fn new() -> DirBuilder {
        DirBuilder {}
    }

    pub fn mkdir(&self, p: &Path) -> io::Result<()> {
        vros_rt::fs::mkdir(bytes(p)).map_err(map_vros_error)
    }
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.inner {
            Inner::Object { mo, size } => f.debug_struct("File").field("handle", &mo).field("size", &size).finish(),
            Inner::Session(s) => f.debug_struct("File").field("session", &s).finish(),
        }
    }
}

pub fn readdir(p: &Path) -> io::Result<ReadDir> {
    let mut buf = crate::vec![0u8; vros_rt::MESSAGE_BYTES_MAX];
    let root = p.to_path_buf();
    let mut entries: Vec<DirEntry> = Vec::new();
    let mut start = 0;
    loop {
        let (body, next) = vros_rt::fs::list(bytes(p), start, &mut buf).map_err(map_vros_error)?;
        entries.extend(
            fsproto::dir_entries(body)
                .map(|e| DirEntry { root: root.clone(), name: OsString::from_vec(e.name.to_vec()), kind: e.kind }),
        );
        if next == 0 || next <= start {
            break;
        }
        start = next;
    }
    Ok(ReadDir { root, entries: entries.into_iter() })
}

pub fn unlink(p: &Path) -> io::Result<()> {
    vros_rt::fs::remove(bytes(p), false).map_err(map_vros_error)
}

pub fn rename(old: &Path, new: &Path) -> io::Result<()> {
    vros_rt::fs::rename(bytes(old), bytes(new)).map_err(map_vros_error)
}

pub fn rename_noreplace(old: &Path, new: &Path) -> io::Result<()> {
    // Not atomic: requests are served in order, but another client may
    // create `new` between the two.
    if exists(new)? {
        return Err(io::const_error!(io::ErrorKind::AlreadyExists, "the new name exists"));
    }
    rename(old, new)
}

pub fn set_perm(_p: &Path, _perm: FilePermissions) -> io::Result<()> {
    unsupported()
}

pub fn set_perm_nofollow(_p: &Path, _perm: FilePermissions) -> io::Result<()> {
    unsupported()
}

pub fn set_times(_p: &Path, _times: FileTimes) -> io::Result<()> {
    unsupported()
}

pub fn set_times_nofollow(_p: &Path, _times: FileTimes) -> io::Result<()> {
    unsupported()
}

pub fn rmdir(p: &Path) -> io::Result<()> {
    vros_rt::fs::remove(bytes(p), true).map_err(map_vros_error)
}

pub fn remove_dir_all(path: &Path) -> io::Result<()> {
    if !stat(path)?.file_type().is_dir() {
        return Err(io::const_error!(io::ErrorKind::NotADirectory, "not a directory"));
    }
    for e in readdir(path)? {
        let e = e?;
        if e.kind == kind::DIR {
            remove_dir_all(&e.path())?;
        } else {
            unlink(&e.path())?;
        }
    }
    rmdir(path)
}

pub fn exists(path: &Path) -> io::Result<bool> {
    match stat(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn readlink(_p: &Path) -> io::Result<PathBuf> {
    Err(io::const_error!(io::ErrorKind::InvalidInput, "VROS has no symbolic links"))
}

pub fn symlink(_original: &Path, _link: &Path) -> io::Result<()> {
    unsupported()
}

pub fn link(_src: &Path, _dst: &Path) -> io::Result<()> {
    unsupported()
}

pub fn stat(p: &Path) -> io::Result<FileAttr> {
    vros_rt::fs::stat(bytes(p)).map(|stat| FileAttr { stat }).map_err(map_vros_error)
}

pub fn lstat(p: &Path) -> io::Result<FileAttr> {
    stat(p)
}

/// The path in normal form, from the namespace root (`/a/b`), if it exists.
pub fn canonicalize(p: &Path) -> io::Result<PathBuf> {
    let mut buf = crate::vec![0u8; fsproto::PATH_MAX];
    let len = fsproto::normalize(bytes(p), &mut buf)
        .ok_or(io::const_error!(io::ErrorKind::InvalidFilename, "path too long"))?;
    stat(p)?;
    let mut out = crate::vec![b'/'];
    out.extend_from_slice(&buf[..len]);
    Ok(PathBuf::from(OsString::from_vec(out)))
}

pub fn copy(from: &Path, to: &Path) -> io::Result<u64> {
    let mut read = OpenOptions::new();
    read.read(true);
    let src = File::open(from, &read)?;
    let mut write = OpenOptions::new();
    write.write(true);
    write.create(true);
    write.truncate(true);
    let dst = File::open(to, &write)?;
    let mut buf = crate::vec![0u8; DATA_MAX];
    let mut total = 0u64;
    loop {
        let n = src.read_at(&mut buf, total)?;
        if n == 0 {
            return Ok(total);
        }
        let mut at = 0;
        while at < n {
            at += dst.write_at(&buf[at..n], total + at as u64)?;
        }
        total += n as u64;
    }
}
