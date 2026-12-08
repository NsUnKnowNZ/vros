//! `std::fs` on VROS (M3): the read-only boot archive, served by `fs`
//! through the process's namespace (`vros_rt::fs`). Paths resolve from the
//! namespace's root whether or not they start with `/`; `..` stops at the
//! root. A file is a read-only memory object holding its bytes, so reads
//! are `mo_read` calls with no round trip to `fs`. Anything that writes
//! fails with `ReadOnlyFilesystem`.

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
use vros_rt::fsproto::{self, Stat, kind};
use vros_rt::sys::{self, Handle};

fn bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}

fn read_only() -> io::Error {
    io::const_error!(io::ErrorKind::ReadOnlyFilesystem, "the VROS boot filesystem is read-only")
}

pub struct File {
    mo: Handle,
    size: u64,
    executable: bool,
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
    write: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FileTimes {}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FilePermissions {
    executable: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct FileType {
    kind: u8,
}

#[derive(Debug)]
pub struct DirBuilder {}

impl Drop for File {
    fn drop(&mut self) {
        let _ = sys::handle_close(self.mo);
    }
}

impl FileAttr {
    pub fn size(&self) -> u64 {
        self.stat.size
    }

    pub fn perm(&self) -> FilePermissions {
        FilePermissions { executable: self.stat.executable }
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
        true
    }

    pub fn set_readonly(&mut self, _readonly: bool) {}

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
        OpenOptions { nofollow: false, write: false }
    }

    pub fn read(&mut self, _read: bool) {}
    pub fn write(&mut self, write: bool) {
        self.write |= write;
    }
    pub fn append(&mut self, append: bool) {
        self.write |= append;
    }
    pub fn truncate(&mut self, truncate: bool) {
        self.write |= truncate;
    }
    pub fn create(&mut self, create: bool) {
        self.write |= create;
    }
    pub fn create_new(&mut self, create_new: bool) {
        self.write |= create_new;
    }
    pub fn nofollow(&mut self, nofollow: bool) {
        self.nofollow = nofollow;
    }
}

impl File {
    pub fn open(path: &Path, opts: &OpenOptions) -> io::Result<File> {
        if opts.write {
            return Err(read_only());
        }
        let (stat, mo) = vros_rt::fs::open(bytes(path)).map_err(map_vros_error)?;
        match mo {
            Some(mo) => Ok(File { mo, size: stat.size, executable: stat.executable, pos: AtomicU64::new(0) }),
            None => Err(io::const_error!(io::ErrorKind::IsADirectory, "is a directory")),
        }
    }

    /// The memory object holding the file's bytes (for spawning programs).
    pub(crate) fn memory_object(&self) -> Handle {
        self.mo
    }

    pub fn file_attr(&self) -> io::Result<FileAttr> {
        Ok(FileAttr { stat: Stat { kind: kind::FILE, executable: self.executable, size: self.size } })
    }

    pub fn fsync(&self) -> io::Result<()> {
        Ok(())
    }

    pub fn datasync(&self) -> io::Result<()> {
        Ok(())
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

    pub fn truncate(&self, _size: u64) -> io::Result<()> {
        Err(read_only())
    }

    /// Reads at `offset`, without moving the position.
    pub fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let left = self.size.saturating_sub(offset);
        // At most 64 KiB per call (the kernel's copy limit).
        let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX)).min(64 << 10);
        if n == 0 {
            return Ok(0);
        }
        sys::mo_read(self.mo, offset, &mut buf[..n]).map_err(map_vros_error)?;
        Ok(n)
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        // Concurrent reads through one `File` (via `&File`) each get a
        // distinct range, as with a shared file offset elsewhere.
        let mut pos = self.pos.load(Ordering::Relaxed);
        loop {
            let n = buf.len().min(usize::try_from(self.size.saturating_sub(pos)).unwrap_or(usize::MAX)).min(64 << 10);
            match self.pos.compare_exchange_weak(pos, pos + n as u64, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return self.read_at(&mut buf[..n], pos),
                Err(now) => pos = now,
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

    pub fn write(&self, _buf: &[u8]) -> io::Result<usize> {
        Err(read_only())
    }

    pub fn write_vectored(&self, _bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        Err(read_only())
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
            SeekFrom::End(_) => self.size,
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
        Some(Ok(self.size))
    }

    pub fn tell(&self) -> io::Result<u64> {
        Ok(self.pos.load(Ordering::Relaxed))
    }

    pub fn duplicate(&self) -> io::Result<File> {
        let (_, rights) = sys::handle_info(self.mo).map_err(map_vros_error)?;
        let mo = sys::handle_duplicate(self.mo, rights).map_err(map_vros_error)?;
        Ok(File { mo, size: self.size, executable: self.executable, pos: AtomicU64::new(self.pos.load(Ordering::Relaxed)) })
    }

    pub fn set_permissions(&self, _perm: FilePermissions) -> io::Result<()> {
        Err(read_only())
    }

    pub fn set_times(&self, _times: FileTimes) -> io::Result<()> {
        Err(read_only())
    }
}

impl DirBuilder {
    pub fn new() -> DirBuilder {
        DirBuilder {}
    }

    pub fn mkdir(&self, _p: &Path) -> io::Result<()> {
        Err(read_only())
    }
}

impl fmt::Debug for File {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("File").field("handle", &self.mo).field("size", &self.size).finish()
    }
}

pub fn readdir(p: &Path) -> io::Result<ReadDir> {
    let mut buf = crate::vec![0u8; vros_rt::MESSAGE_BYTES_MAX];
    let body = vros_rt::fs::read_dir(bytes(p), &mut buf).map_err(map_vros_error)?;
    let root = p.to_path_buf();
    let entries: Vec<DirEntry> = fsproto::dir_entries(body)
        .map(|e| DirEntry { root: root.clone(), name: OsString::from_vec(e.name.to_vec()), kind: e.kind })
        .collect();
    Ok(ReadDir { root, entries: entries.into_iter() })
}

pub fn unlink(_p: &Path) -> io::Result<()> {
    Err(read_only())
}

pub fn rename(_old: &Path, _new: &Path) -> io::Result<()> {
    Err(read_only())
}

pub fn rename_noreplace(_old: &Path, _new: &Path) -> io::Result<()> {
    Err(read_only())
}

pub fn set_perm(_p: &Path, _perm: FilePermissions) -> io::Result<()> {
    Err(read_only())
}

pub fn set_perm_nofollow(_p: &Path, _perm: FilePermissions) -> io::Result<()> {
    Err(read_only())
}

pub fn set_times(_p: &Path, _times: FileTimes) -> io::Result<()> {
    Err(read_only())
}

pub fn set_times_nofollow(_p: &Path, _times: FileTimes) -> io::Result<()> {
    Err(read_only())
}

pub fn rmdir(_p: &Path) -> io::Result<()> {
    Err(read_only())
}

pub fn remove_dir_all(_path: &Path) -> io::Result<()> {
    Err(read_only())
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
    Err(read_only())
}

pub fn link(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(read_only())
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

pub fn copy(_from: &Path, _to: &Path) -> io::Result<u64> {
    Err(read_only())
}
