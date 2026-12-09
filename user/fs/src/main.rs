//! `fs`: serves the boot archive (`vros-archive` format, M3 step 6) and
//! the root volume (VRFS, docs/plans/M8.md) over the `vros_abi::fsproto`
//! protocol. A std program.
//!
//! Started with arguments `fs <archive handle> <control handle>
//! [--volume]`: the archive is a read-only memory object; the control
//! channel brings new client channels (one handle per message), and each
//! client channel is a namespace rooted at the archive's root. Archive
//! files are copied once into memory objects of their own (`mo_copy`), and
//! each `OPEN` hands out a read-only duplicate (executable for programs).
//!
//! With `--volume` (and a `devmgr` capability), a thread looks for a
//! writable block device holding a VRFS volume and mounts it; it then
//! appears as the directory `volume`. FAT32 volumes found on block devices
//! appear under `media` (`media/<label>`). Volume files are used through
//! sessions (`OPEN_FILE`, `READ`, `WRITE`, ...). All requests are served
//! by one thread, in order, so each one sees every earlier one.
#![forbid(unsafe_code)]
// `std::os::vros::rt` re-exports vros-rt, which std builds as a private
// dependency, so its items need `rustc_private` as well.
#![feature(rustc_private)]

mod blk;
mod volume;

use std::collections::HashMap;
use std::os::vros::rt::fsproto::{
    DATA_MAX, NO_SESSION, PATH_MAX, Stat, VOLUME, kind, normalize, op, open,
};
use std::os::vros::rt::sys::{self, Handle};
use std::os::vros::rt::{Error, MESSAGE_BYTES_MAX, WaitResult, clock_ns, perm, rights, signal};
use std::sync::{Arc, Mutex};
use volume::{Media, Volume, error, fat_error, walk};
use vros_archive::{Archive, EXECUTABLE, Node};
use vros_vrfs::{Id, Kind, ROOT};

/// Waitset key of the control channel; clients use their handle number.
const CONTROL: u64 = u64::MAX;

/// Rights a client gets on a file's memory object.
const FILE_RIGHTS: u32 =
    rights::READ | rights::MAP | rights::INSPECT | rights::DUPLICATE | rights::TRANSFER;

/// Most open sessions per client.
const SESSIONS_MAX: usize = 1024;

/// The directory under which FAT media appear.
const MEDIA: &[u8] = b"media";

/// Largest volume file `OPEN` copies into a memory object.
const OPEN_COPY_MAX: u64 = 256 << 20;

/// Where a client's paths start.
#[derive(Clone, Debug)]
enum Root {
    /// A directory of the boot archive (normal form; empty: its root,
    /// under which the volume appears).
    Archive(Vec<u8>),
    /// A directory of the volume.
    Volume(Id),
    /// A directory of FAT media: its name and the path in it.
    Media(String, Vec<String>),
}

/// What a session reads and writes.
#[derive(Clone, Debug)]
enum Target {
    Volume(Id),
    Media(String, Vec<String>),
}

#[derive(Clone, Debug)]
struct Session {
    target: Target,
    write: bool,
}

struct Client {
    root: Root,
    sessions: Vec<Option<Session>>,
}

/// What a path names.
enum Place {
    /// A path in the boot archive.
    Archive(Vec<u8>),
    /// Names to walk from a volume directory.
    Volume(Id, Vec<String>),
    /// The `media` directory.
    MediaList,
    /// A path in FAT media.
    Media(String, Vec<String>),
}

struct Server<'a> {
    archive: Archive<'a>,
    /// The archive's memory object (files are copied out of it).
    archive_mo: Handle,
    /// Memory object per file index, made on first open.
    files: HashMap<usize, Handle>,
    waitset: Handle,
    clients: HashMap<Handle, Client>,
    volume: volume::Shared,
}

fn status(out: &mut Vec<u8>, result: Result<(), Error>) {
    out.clear();
    out.extend_from_slice(&result.map_or_else(Error::code, |()| 0).to_le_bytes());
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or(Error::InvalidArgument)
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, Error> {
    b.get(at..at + 8)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or(Error::InvalidArgument)
}

fn volume_stat(s: &vros_vrfs::Stat) -> Stat {
    match s.kind {
        Kind::File => Stat {
            kind: kind::FILE,
            executable: false,
            writable: true,
            size: s.size,
        },
        Kind::Dir => Stat {
            kind: kind::DIR,
            executable: false,
            writable: true,
            size: 0,
        },
    }
}

fn put_stat(reply: &mut Vec<u8>, s: Stat) {
    let mut b = [0u8; Stat::SIZE];
    s.encode(&mut b);
    reply.extend_from_slice(&b);
}

/// Splits off the last name: the parent's names and the name.
fn split_last(names: &[String]) -> Result<(&[String], &str), Error> {
    match names.split_last() {
        Some((last, parent)) => Ok((parent, last)),
        None => Err(Error::InvalidArgument),
    }
}

fn strs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

impl<'a> Server<'a> {
    fn node(&self, path: &[u8]) -> Result<Node<'a>, Error> {
        if !(path.is_empty() || vros_archive::valid_path(path)) {
            return Err(Error::InvalidArgument);
        }
        self.archive.lookup(path).ok_or(Error::NotFound)
    }

    fn stat(node: &Node<'_>) -> Stat {
        match node {
            Node::File(f) => Stat {
                kind: kind::FILE,
                executable: f.flags & EXECUTABLE != 0,
                writable: false,
                size: f.data.len() as u64,
            },
            Node::Dir => Stat {
                kind: kind::DIR,
                executable: false,
                writable: false,
                size: 0,
            },
        }
    }

    fn mounted(&self) -> bool {
        self.volume.lock().is_ok_and(|m| m.root.is_some())
    }

    fn has_media(&self) -> bool {
        self.volume.lock().is_ok_and(|m| !m.media.is_empty())
    }

    /// Runs `f` on the mounted volume.
    fn with_volume<T>(&self, f: impl FnOnce(&mut Volume) -> Result<T, Error>) -> Result<T, Error> {
        let mut guard = self.volume.lock().map_err(|_| Error::IoError)?;
        let v = guard.root.as_mut().ok_or(Error::NotFound)?;
        v.fs.set_time(clock_ns());
        f(v)
    }

    /// Runs `f` on media `name`.
    fn with_media<T>(
        &self,
        name: &str,
        f: impl FnOnce(&mut Media) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut guard = self.volume.lock().map_err(|_| Error::IoError)?;
        let m = guard
            .media
            .iter_mut()
            .find(|m| m.name == name)
            .ok_or(Error::NotFound)?;
        f(m)
    }

    /// Resolves `path` (any form) against `root`.
    fn place(&self, root: &Root, path: &[u8]) -> Result<Place, Error> {
        let mut norm = vec![0u8; PATH_MAX];
        let n = normalize(path, &mut norm).ok_or(Error::InvalidArgument)?;
        norm.truncate(n);
        let names = |b: &[u8]| -> Result<Vec<String>, Error> {
            b.split(|&c| c == b'/')
                .filter(|c| !c.is_empty())
                .map(|c| String::from_utf8(c.to_vec()).map_err(|_| Error::NotUtf8))
                .collect()
        };
        match root {
            Root::Volume(id) => Ok(Place::Volume(*id, names(&norm)?)),
            Root::Media(name, prefix) => {
                let mut all = prefix.clone();
                all.extend(names(&norm)?);
                Ok(Place::Media(name.clone(), all))
            }
            Root::Archive(prefix) => {
                let mut full = prefix.clone();
                if !full.is_empty() && !norm.is_empty() {
                    full.push(b'/');
                }
                full.extend_from_slice(&norm);
                let mut parts = full.splitn(2, |&c| c == b'/');
                let first = parts.next();
                let rest = parts.next().unwrap_or(&[]);
                if first == Some(VOLUME) && self.mounted() {
                    Ok(Place::Volume(ROOT, names(rest)?))
                } else if first == Some(MEDIA) && self.has_media() {
                    let mut all = names(rest)?;
                    if all.is_empty() {
                        return Ok(Place::MediaList);
                    }
                    let media = all.remove(0);
                    Ok(Place::Media(media, all))
                } else {
                    Ok(Place::Archive(full))
                }
            }
        }
    }

    /// The memory object of file `i`, made on first use: a kernel copy of
    /// its bytes in the archive, which is executable (and never writable)
    /// because the archive is.
    fn object(&mut self, i: usize, f: &vros_archive::File<'_>) -> Result<Handle, Error> {
        if let Some(&h) = self.files.get(&i) {
            return Ok(h);
        }
        let mo = if f.data.is_empty() {
            sys::mo_create(1)?
        } else {
            sys::mo_copy(self.archive_mo, f.offset as u64, f.data.len() as u64)?
        };
        self.files.insert(i, mo);
        Ok(mo)
    }

    /// `OPEN` in the archive: its stat and, for a file, a memory object.
    fn open_archive(
        &mut self,
        path: &[u8],
        reply: &mut Vec<u8>,
    ) -> Result<(Stat, Vec<Handle>), Error> {
        let node = self.node(path)?;
        let s = Self::stat(&node);
        let handles = match node {
            Node::File(f) => {
                let i = (0..self.archive.len())
                    .find(|&i| self.archive.file(i).is_some_and(|g| g.path == f.path))
                    .ok_or(Error::NotFound)?;
                let mo = self.object(i, &f)?;
                let extra = if s.executable { rights::EXECUTE } else { 0 };
                vec![sys::handle_duplicate(mo, FILE_RIGHTS | extra)?]
            }
            Node::Dir => Vec::new(),
        };
        status(reply, Ok(()));
        put_stat(reply, s);
        Ok((s, handles))
    }

    /// A memory object holding a copy of volume file `id`.
    fn copy_out(v: &mut Volume, id: Id, size: u64) -> Result<Handle, Error> {
        if size > OPEN_COPY_MAX {
            return Err(Error::LimitReached);
        }
        let mo = sys::mo_create(size.max(1))?;
        let mut buf = vec![0u8; DATA_MAX];
        let mut at = 0u64;
        while at < size {
            let n = v.fs.read(id, at, &mut buf).map_err(error)?;
            if n == 0 {
                break;
            }
            sys::mo_write(mo, at, &buf[..n])?;
            at += n as u64;
        }
        let h = sys::handle_duplicate(mo, FILE_RIGHTS);
        let _ = sys::handle_close(mo);
        h
    }

    /// Lists a directory: `(kind, name)` pairs.
    fn list(&self, root: &Root, path: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, Error> {
        match self.place(root, path)? {
            Place::Archive(p) => {
                if self.node(&p)? != Node::Dir {
                    return Err(Error::NotADirectory);
                }
                let mut out: Vec<(u8, Vec<u8>)> = self
                    .archive
                    .list(&p)
                    .map(|e| (if e.dir { kind::DIR } else { kind::FILE }, e.name.to_vec()))
                    .collect();
                if p.is_empty() && self.mounted() {
                    out.push((kind::DIR, VOLUME.to_vec()));
                }
                if p.is_empty() && self.has_media() {
                    out.push((kind::DIR, MEDIA.to_vec()));
                }
                Ok(out)
            }
            Place::MediaList => {
                let m = self.volume.lock().map_err(|_| Error::IoError)?;
                Ok(m.media
                    .iter()
                    .map(|m| (kind::DIR, m.name.as_bytes().to_vec()))
                    .collect())
            }
            Place::Media(name, path) => self.with_media(&name, |m| {
                Ok(m.fat
                    .readdir(&strs(&path))
                    .map_err(fat_error)?
                    .into_iter()
                    .map(|e| {
                        (
                            if e.dir { kind::DIR } else { kind::FILE },
                            e.name.into_bytes(),
                        )
                    })
                    .collect())
            }),
            Place::Volume(at, names) => self.with_volume(|v| {
                let dir = walk(&mut v.fs, at, &strs(&names))?;
                Ok(v.fs
                    .readdir(dir)
                    .map_err(error)?
                    .into_iter()
                    .map(|e| {
                        let k = if e.kind == Kind::Dir {
                            kind::DIR
                        } else {
                            kind::FILE
                        };
                        (k, e.name.into_bytes())
                    })
                    .collect())
            }),
        }
    }

    fn session(&self, client: Handle, request: &[u8]) -> Result<(u32, Session), Error> {
        let n = u32_at(request, 0)?;
        let c = self.clients.get(&client).ok_or(Error::BadHandle)?;
        c.sessions
            .get(n as usize)
            .cloned()
            .flatten()
            .map(|s| (n, s))
            .ok_or(Error::BadHandle)
    }

    /// The volume id of a session (`InvalidArgument` for media, which
    /// [`Self::media_request`] serves).
    fn volume_session(&self, client: Handle, request: &[u8]) -> Result<(u32, Id, bool), Error> {
        let (n, s) = self.session(client, request)?;
        match s.target {
            Target::Volume(id) => Ok((n, id, s.write)),
            Target::Media(..) => Err(Error::InvalidArgument),
        }
    }

    /// Adds a session for `client`; its number.
    fn add_session(&mut self, client: Handle, s: Session) -> Result<u32, Error> {
        let c = self.clients.get_mut(&client).ok_or(Error::BadHandle)?;
        if c.sessions.iter().flatten().count() >= SESSIONS_MAX {
            return Err(Error::LimitReached);
        }
        let n = match c.sessions.iter().position(Option::is_none) {
            Some(n) => {
                c.sessions[n] = Some(s);
                n
            }
            None => {
                c.sessions.push(Some(s));
                c.sessions.len() - 1
            }
        };
        Ok(n as u32)
    }

    /// Serves a request about FAT media (`media/...` paths and their
    /// sessions); `None` if it is about something else.
    fn media_request(
        &mut self,
        client: Handle,
        root: &Root,
        code: u8,
        body: &[u8],
        reply: &mut Vec<u8>,
    ) -> Result<Option<Vec<Handle>>, Error> {
        let media_stat = |st: vros_fat::Stat| Stat {
            kind: if st.dir { kind::DIR } else { kind::FILE },
            executable: false,
            writable: !st.read_only,
            size: st.size,
        };
        // Session requests.
        if matches!(code, op::READ | op::WRITE | op::TRUNCATE | op::FILE_STAT) {
            let (_, s) = self.session(client, body)?;
            let Target::Media(name, path) = s.target else {
                return Ok(None);
            };
            let path = strs(&path);
            match code {
                op::READ => {
                    let offset = u64_at(body, 4)?;
                    let len = (u32_at(body, 12)? as usize).min(DATA_MAX);
                    let at = reply.len();
                    reply.resize(at + len, 0);
                    let n = self.with_media(&name, |m| {
                        m.fat
                            .read(&path, offset, &mut reply[at..])
                            .map_err(fat_error)
                    })?;
                    reply.truncate(at + n);
                }
                op::WRITE | op::TRUNCATE => {
                    if !s.write {
                        return Err(Error::AccessDenied);
                    }
                    let offset = u64_at(body, 4)?;
                    let data = &body[12..];
                    if data.len() > DATA_MAX {
                        return Err(Error::InvalidArgument);
                    }
                    self.with_media(&name, |m| {
                        m.changed();
                        if code == op::WRITE {
                            m.fat.write(&path, offset, data)
                        } else {
                            m.fat.truncate(&path, offset)
                        }
                        .map_err(fat_error)
                    })?;
                    if code == op::WRITE {
                        reply.extend_from_slice(&(data.len() as u32).to_le_bytes());
                    }
                }
                _ => {
                    let st = self.with_media(&name, |m| m.fat.stat(&path).map_err(fat_error))?;
                    put_stat(reply, media_stat(st));
                }
            }
            return Ok(Some(Vec::new()));
        }
        // Path requests: only those naming media.
        let path = match code {
            op::STAT | op::OPEN | op::READ_DIR | op::MKDIR => body,
            op::LIST => body.get(4..).ok_or(Error::InvalidArgument)?,
            op::OPEN_FILE | op::REMOVE => body.get(1..).ok_or(Error::InvalidArgument)?,
            op::RENAME => {
                let len = body
                    .first_chunk::<2>()
                    .map(|b| u16::from_le_bytes(*b) as usize)
                    .ok_or(Error::InvalidArgument)?;
                body.get(2..2 + len).ok_or(Error::InvalidArgument)?
            }
            _ => return Ok(None),
        };
        let place = self.place(root, path)?;
        let (name, names) = match place {
            Place::Media(n, p) => (n, p),
            Place::MediaList => match code {
                op::STAT | op::OPEN => {
                    put_stat(
                        reply,
                        Stat {
                            kind: kind::DIR,
                            executable: false,
                            writable: false,
                            size: 0,
                        },
                    );
                    return Ok(Some(Vec::new()));
                }
                // Listing is served with the rest; nothing else applies.
                op::READ_DIR | op::LIST => return Ok(None),
                _ => return Err(Error::InvalidArgument),
            },
            _ => return Ok(None),
        };
        let p = strs(&names);
        match code {
            op::STAT | op::OPEN => {
                let st = self.with_media(&name, |m| m.fat.stat(&p).map_err(fat_error))?;
                put_stat(reply, media_stat(st));
                if code == op::OPEN && !st.dir {
                    if st.size > OPEN_COPY_MAX {
                        return Err(Error::LimitReached);
                    }
                    let mo = sys::mo_create(st.size.max(1))?;
                    let mut buf = vec![0u8; DATA_MAX];
                    let mut at = 0u64;
                    while at < st.size {
                        let n = self.with_media(&name, |m| {
                            m.fat.read(&p, at, &mut buf).map_err(fat_error)
                        })?;
                        if n == 0 {
                            break;
                        }
                        sys::mo_write(mo, at, &buf[..n])?;
                        at += n as u64;
                    }
                    let h = sys::handle_duplicate(mo, FILE_RIGHTS);
                    let _ = sys::handle_close(mo);
                    return Ok(Some(vec![h?]));
                }
                Ok(Some(Vec::new()))
            }
            op::READ_DIR | op::LIST => Ok(None),
            op::OPEN_FILE => {
                let flags = body[0];
                let write = flags & open::WRITE != 0;
                let create = flags & open::CREATE != 0;
                let st = self.with_media(&name, |m| {
                    let st = match m.fat.stat(&p) {
                        Ok(_) if create && flags & open::EXCLUSIVE != 0 => {
                            return Err(Error::AlreadyExists);
                        }
                        Ok(st) => st,
                        Err(vros_fat::Error::NotFound) if create => {
                            if !write {
                                return Err(Error::InvalidArgument);
                            }
                            m.changed();
                            m.fat.create(&p, false).map_err(fat_error)?;
                            m.fat.stat(&p).map_err(fat_error)?
                        }
                        Err(e) => return Err(fat_error(e)),
                    };
                    if st.dir && write {
                        return Err(Error::IsADirectory);
                    }
                    if !st.dir && write && flags & open::TRUNCATE != 0 && st.size != 0 {
                        m.changed();
                        m.fat.truncate(&p, 0).map_err(fat_error)?;
                        return m.fat.stat(&p).map_err(fat_error);
                    }
                    Ok(st)
                })?;
                put_stat(reply, media_stat(st));
                let n = self.add_session(
                    client,
                    Session {
                        target: Target::Media(name, names),
                        write,
                    },
                )?;
                reply.extend_from_slice(&n.to_le_bytes());
                Ok(Some(Vec::new()))
            }
            op::MKDIR => {
                self.with_media(&name, |m| {
                    m.changed();
                    m.fat.create(&p, true).map_err(fat_error)
                })?;
                Ok(Some(Vec::new()))
            }
            op::REMOVE => {
                let want_dir = body[0] != 0;
                self.with_media(&name, |m| {
                    match (m.fat.stat(&p).map_err(fat_error)?.dir, want_dir) {
                        (true, false) => return Err(Error::IsADirectory),
                        (false, true) => return Err(Error::NotADirectory),
                        _ => {}
                    }
                    m.changed();
                    m.fat.remove(&p).map_err(fat_error)
                })?;
                Ok(Some(Vec::new()))
            }
            op::RENAME => {
                let len = path.len();
                let to = &body[2 + len..];
                match self.place(root, to)? {
                    Place::Media(to_name, to_names) if to_name == name => {
                        self.with_media(&name, |m| {
                            m.changed();
                            m.fat.rename(&p, &strs(&to_names)).map_err(fat_error)
                        })?;
                        Ok(Some(Vec::new()))
                    }
                    // Across volumes: not a rename.
                    _ => Err(Error::InvalidArgument),
                }
            }
            _ => Ok(None),
        }
    }

    /// Answers one request; returns the reply bytes and handles.
    fn answer(
        &mut self,
        client: Handle,
        request: &[u8],
        reply: &mut Vec<u8>,
    ) -> Result<Vec<Handle>, Error> {
        let (&code, body) = request.split_first().ok_or(Error::InvalidArgument)?;
        let root = self
            .clients
            .get(&client)
            .map(|c| c.root.clone())
            .ok_or(Error::BadHandle)?;
        status(reply, Ok(()));
        if let Some(handles) = self.media_request(client, &root, code, body, reply)? {
            return Ok(handles);
        }
        match code {
            op::STAT | op::OPEN => match self.place(&root, body)? {
                Place::Archive(p) => {
                    let (_, handles) = self.open_archive(&p, reply)?;
                    if code == op::STAT {
                        for h in handles {
                            let _ = sys::handle_close(h);
                        }
                        return Ok(Vec::new());
                    }
                    Ok(handles)
                }
                Place::Volume(at, names) => self.with_volume(|v| {
                    let id = walk(&mut v.fs, at, &strs(&names))?;
                    let st = v.fs.stat(id).map_err(error)?;
                    put_stat(reply, volume_stat(&st));
                    if code == op::OPEN && st.kind == Kind::File {
                        Ok(vec![Self::copy_out(v, id, st.size)?])
                    } else {
                        Ok(Vec::new())
                    }
                }),
                _ => Err(Error::InvalidArgument),
            },
            op::READ_DIR => {
                let entries = self.list(&root, body)?;
                reply.extend_from_slice(&(entries.len() as u32).to_le_bytes());
                for (k, name) in entries {
                    if reply.len() + 3 + name.len() > MESSAGE_BYTES_MAX {
                        return Err(Error::BufferTooSmall);
                    }
                    reply.push(k);
                    reply.extend_from_slice(&(name.len() as u16).to_le_bytes());
                    reply.extend_from_slice(&name);
                }
                Ok(Vec::new())
            }
            op::LIST => {
                let start = u32_at(body, 0)? as usize;
                let entries = self.list(&root, &body[4..])?;
                reply.extend_from_slice(&[0; 8]);
                let mut count = 0u32;
                let mut next = 0u32;
                for (i, (k, name)) in entries.iter().enumerate().skip(start) {
                    if reply.len() + 3 + name.len() > MESSAGE_BYTES_MAX {
                        next = i as u32;
                        break;
                    }
                    reply.push(*k);
                    reply.extend_from_slice(&(name.len() as u16).to_le_bytes());
                    reply.extend_from_slice(name);
                    count += 1;
                }
                reply[4..8].copy_from_slice(&next.to_le_bytes());
                reply[8..12].copy_from_slice(&count.to_le_bytes());
                Ok(Vec::new())
            }
            op::CONNECT => {
                let new_root = if body.is_empty() {
                    root
                } else {
                    match self.place(&root, body)? {
                        Place::Archive(p) => {
                            if self.node(&p)? != Node::Dir {
                                return Err(Error::NotADirectory);
                            }
                            Root::Archive(p)
                        }
                        Place::Volume(at, names) => self.with_volume(|v| {
                            let id = walk(&mut v.fs, at, &strs(&names))?;
                            match v.fs.stat(id).map_err(error)?.kind {
                                Kind::Dir => Ok(Root::Volume(id)),
                                Kind::File => Err(Error::NotADirectory),
                            }
                        })?,
                        Place::Media(name, path) => {
                            if !self
                                .with_media(&name, |m| m.fat.stat(&strs(&path)).map_err(fat_error))?
                                .dir
                            {
                                return Err(Error::NotADirectory);
                            }
                            Root::Media(name, path)
                        }
                        Place::MediaList => return Err(Error::InvalidArgument),
                    }
                };
                let (mine, theirs) = sys::channel_create()?;
                if let Err(e) = self.add_client(mine, new_root) {
                    let _ = sys::handle_close(mine);
                    let _ = sys::handle_close(theirs);
                    return Err(e);
                }
                Ok(vec![theirs])
            }
            op::OPEN_FILE => {
                let (&flags, path) = body.split_first().ok_or(Error::InvalidArgument)?;
                let write = flags & open::WRITE != 0;
                match self.place(&root, path)? {
                    Place::Archive(p) => {
                        if write || flags & open::CREATE != 0 {
                            return Err(Error::ReadOnly);
                        }
                        let (_, handles) = self.open_archive(&p, reply)?;
                        reply.extend_from_slice(&NO_SESSION.to_le_bytes());
                        Ok(handles)
                    }
                    Place::Volume(at, names) => {
                        let id = self.with_volume(|v| {
                            let (parent, name) = split_last(&names)?;
                            let dir = walk(&mut v.fs, at, &strs(parent))?;
                            let id = match v.fs.lookup(dir, name) {
                                Ok(_)
                                    if flags & open::CREATE != 0
                                        && flags & open::EXCLUSIVE != 0 =>
                                {
                                    return Err(Error::AlreadyExists);
                                }
                                Ok(id) => id,
                                Err(vros_vrfs::Error::NotFound) if flags & open::CREATE != 0 => {
                                    if !write {
                                        return Err(Error::InvalidArgument);
                                    }
                                    let id = v.fs.create(dir, name, Kind::File).map_err(error)?;
                                    v.changed()?;
                                    id
                                }
                                Err(e) => return Err(error(e)),
                            };
                            let mut st = v.fs.stat(id).map_err(error)?;
                            if st.kind == Kind::Dir {
                                if write {
                                    return Err(Error::IsADirectory);
                                }
                            } else if flags & open::TRUNCATE != 0 && write && st.size != 0 {
                                v.fs.truncate(id, 0).map_err(error)?;
                                v.changed()?;
                                st.size = 0;
                            }
                            put_stat(reply, volume_stat(&st));
                            Ok(id)
                        })?;
                        let n = self.add_session(
                            client,
                            Session {
                                target: Target::Volume(id),
                                write,
                            },
                        )?;
                        reply.extend_from_slice(&n.to_le_bytes());
                        Ok(Vec::new())
                    }
                    _ => Err(Error::InvalidArgument),
                }
            }
            op::READ => {
                let (_, id, _) = self.volume_session(client, body)?;
                let offset = u64_at(body, 4)?;
                let len = (u32_at(body, 12)? as usize).min(DATA_MAX);
                let at = reply.len();
                reply.resize(at + len, 0);
                let n =
                    self.with_volume(|v| v.fs.read(id, offset, &mut reply[at..]).map_err(error))?;
                reply.truncate(at + n);
                Ok(Vec::new())
            }
            op::WRITE => {
                let (_, id, write) = self.volume_session(client, body)?;
                if !write {
                    return Err(Error::AccessDenied);
                }
                let offset = u64_at(body, 4)?;
                let data = &body[12..];
                if data.len() > DATA_MAX {
                    return Err(Error::InvalidArgument);
                }
                self.with_volume(|v| {
                    v.fs.write(id, offset, data).map_err(error)?;
                    v.changed()
                })?;
                reply.extend_from_slice(&(data.len() as u32).to_le_bytes());
                Ok(Vec::new())
            }
            op::TRUNCATE => {
                let (_, id, write) = self.volume_session(client, body)?;
                if !write {
                    return Err(Error::AccessDenied);
                }
                let size = u64_at(body, 4)?;
                self.with_volume(|v| {
                    v.fs.truncate(id, size).map_err(error)?;
                    v.changed()
                })?;
                Ok(Vec::new())
            }
            op::FILE_STAT => {
                let (_, id, _) = self.volume_session(client, body)?;
                let st = self.with_volume(|v| v.fs.stat(id).map_err(error))?;
                put_stat(reply, volume_stat(&st));
                Ok(Vec::new())
            }
            op::SYNC => {
                if u32_at(body, 0)? != NO_SESSION {
                    self.session(client, body)?;
                }
                let mut m = self.volume.lock().map_err(|_| Error::IoError)?;
                if m.root.is_none() && m.media.is_empty() {
                    return Err(Error::NotFound);
                }
                m.tick(true)?;
                Ok(Vec::new())
            }
            op::CLOSE => {
                let (n, _) = self.session(client, body)?;
                if let Some(c) = self.clients.get_mut(&client) {
                    c.sessions[n as usize] = None;
                    while c.sessions.last().is_some_and(Option::is_none) {
                        c.sessions.pop();
                    }
                }
                Ok(Vec::new())
            }
            op::MKDIR => match self.place(&root, body)? {
                Place::Archive(p) => Err(match self.node(&p) {
                    Ok(_) => Error::AlreadyExists,
                    Err(_) => Error::ReadOnly,
                }),
                Place::Volume(at, names) => self.with_volume(|v| {
                    let (parent, name) = split_last(&names)?;
                    let dir = walk(&mut v.fs, at, &strs(parent))?;
                    v.fs.create(dir, name, Kind::Dir).map_err(error)?;
                    v.changed()?;
                    Ok(Vec::new())
                }),
                _ => Err(Error::InvalidArgument),
            },
            op::REMOVE => {
                let (&want_dir, path) = body.split_first().ok_or(Error::InvalidArgument)?;
                match self.place(&root, path)? {
                    Place::Archive(p) => Err(match self.node(&p) {
                        Ok(_) => Error::ReadOnly,
                        Err(e) => e,
                    }),
                    Place::Volume(at, names) => self.with_volume(|v| {
                        let (parent, name) = split_last(&names)?;
                        let dir = walk(&mut v.fs, at, &strs(parent))?;
                        let id = v.fs.lookup(dir, name).map_err(error)?;
                        match (v.fs.stat(id).map_err(error)?.kind, want_dir != 0) {
                            (Kind::Dir, false) => return Err(Error::IsADirectory),
                            (Kind::File, true) => return Err(Error::NotADirectory),
                            _ => {}
                        }
                        v.fs.remove(dir, name).map_err(error)?;
                        v.changed()?;
                        Ok(Vec::new())
                    }),
                    _ => Err(Error::InvalidArgument),
                }
            }
            op::RENAME => {
                let len = body
                    .first_chunk::<2>()
                    .map(|b| u16::from_le_bytes(*b) as usize)
                    .ok_or(Error::InvalidArgument)?;
                let from = body.get(2..2 + len).ok_or(Error::InvalidArgument)?;
                let to = &body[2 + len..];
                match (self.place(&root, from)?, self.place(&root, to)?) {
                    (Place::Volume(a, from), Place::Volume(b, to)) => self.with_volume(|v| {
                        let (fp, fname) = split_last(&from)?;
                        let (tp, tname) = split_last(&to)?;
                        let fdir = walk(&mut v.fs, a, &strs(fp))?;
                        let tdir = walk(&mut v.fs, b, &strs(tp))?;
                        v.fs.rename(fdir, fname, tdir, tname).map_err(error)?;
                        v.changed()?;
                        Ok(Vec::new())
                    }),
                    _ => Err(Error::ReadOnly),
                }
            }
            op::CHECK => {
                let text = self.with_volume(|v| {
                    v.commit()?;
                    let r = v.fs.check(true).map_err(error)?;
                    let mut t = format!(
                        "items {} files {} dirs {} bytes {} used {} free {} verified {} problems {}\n",
                        r.items,
                        r.files,
                        r.dirs,
                        r.bytes,
                        r.used_blocks,
                        r.free_blocks,
                        r.verified_blocks,
                        r.problems.len()
                    );
                    for p in r.problems.iter().take(50) {
                        t.push_str(p);
                        t.push('\n');
                    }
                    Ok(t)
                })?;
                let room = MESSAGE_BYTES_MAX - reply.len();
                reply.extend_from_slice(&text.as_bytes()[..text.len().min(room)]);
                Ok(Vec::new())
            }
            _ => Err(Error::InvalidArgument),
        }
    }

    fn add_client(&mut self, channel: Handle, root: Root) -> Result<(), Error> {
        sys::waitset_add(
            self.waitset,
            channel,
            signal::READABLE | signal::PEER_CLOSED,
            u64::from(channel),
        )?;
        self.clients.insert(
            channel,
            Client {
                root,
                sessions: Vec::new(),
            },
        );
        Ok(())
    }

    fn drop_client(&mut self, channel: Handle) {
        let _ = sys::waitset_remove(self.waitset, u64::from(channel));
        let _ = sys::handle_close(channel);
        self.clients.remove(&channel);
    }

    fn serve_client(&mut self, channel: Handle, buf: &mut [u8], reply: &mut Vec<u8>) {
        let got = match sys::channel_recv(channel, buf, &mut [], 1) {
            Ok(got) => got,
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => {
                // Gone (or broken): forget it.
                self.drop_client(channel);
                return;
            }
        };
        if got.call_id == 0 {
            return; // not a request
        }
        let handles = match self.answer(channel, &buf[..got.bytes], reply) {
            Ok(h) => h,
            Err(e) => {
                status(reply, Err(e));
                Vec::new()
            }
        };
        if sys::channel_reply(channel, got.call_id, reply, &handles).is_err() {
            for h in handles {
                let _ = sys::handle_close(h);
            }
        }
    }

    fn serve_control(&mut self, control: Handle) {
        // A connection is one handle; the bytes (the client's name, from
        // the supervisor) are not needed.
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        if let Ok(got) = sys::channel_recv(control, &mut name, &mut handles, 1)
            && got.handles == 1
            && self
                .add_client(handles[0], Root::Archive(Vec::new()))
                .is_err()
        {
            let _ = sys::handle_close(handles[0]);
        }
    }

    /// Commits the volume and flushes media whose time has come; the
    /// next deadline (0: none).
    fn tick(&self) -> u64 {
        let Ok(mut m) = self.volume.lock() else {
            return 0;
        };
        // A failure is logged; the next change sets a new deadline.
        m.tick(false).unwrap_or(0)
    }
}

fn handle_arg(arg: Option<String>) -> Handle {
    arg.and_then(|a| a.parse().ok()).unwrap_or_else(|| {
        eprintln!("fs: usage: fs <archive handle> <control handle> [--volume]");
        std::process::exit(2)
    })
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (archive_handle, control) = (handle_arg(args.next()), handle_arg(args.next()));
    let want_volume = args.any(|a| a == "--volume");
    let archive = archive_handle;
    let mut header = [0u8; 16];
    let len = sys::mo_read(archive, 0, &mut header)
        .ok()
        .map(|()| u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize);
    let bytes = len.and_then(|len| sys::vm_map(archive, 0, len, perm::READ).ok());
    let Some(archive) = bytes.as_ref().and_then(|m| Archive::parse(m.bytes())) else {
        eprintln!("fs: the boot archive is unreadable");
        std::process::exit(1)
    };
    let waitset = sys::waitset_create().unwrap_or_else(|e| {
        eprintln!("fs: no wait set: {e:?}");
        std::process::exit(1)
    });
    if sys::waitset_add(
        waitset,
        control,
        signal::READABLE | signal::PEER_CLOSED,
        CONTROL,
    )
    .is_err()
    {
        eprintln!("fs: bad control channel");
        std::process::exit(1)
    }
    println!("fs: serving {} files from the boot archive", archive.len());
    let shared: volume::Shared = Arc::new(Mutex::new(volume::Mounts::default()));
    if want_volume {
        match std::os::vros::rt::env::capability("connect:devmgr") {
            Some(devmgr) => {
                let shared = Arc::clone(&shared);
                if let Err(e) = std::thread::Builder::new()
                    .name("volume".into())
                    .spawn(move || volume::find(devmgr, shared))
                {
                    println!("fs: cannot look for a volume: {e}");
                }
            }
            None => println!("fs: --volume needs the devmgr capability"),
        }
    }
    let mut server = Server {
        archive,
        archive_mo: archive_handle,
        files: HashMap::new(),
        waitset,
        clients: HashMap::new(),
        volume: shared,
    };
    let mut buf = vec![0u8; MESSAGE_BYTES_MAX];
    let mut reply = Vec::with_capacity(MESSAGE_BYTES_MAX);
    let mut ready = [WaitResult::default(); 32];
    loop {
        let deadline = server.tick();
        let n = match sys::waitset_wait(waitset, &mut ready, deadline) {
            Ok(n) => n,
            Err(_) => continue,
        };
        for r in &ready[..n] {
            if r.key == CONTROL {
                if r.bits & signal::READABLE == 0 && r.bits & signal::PEER_CLOSED != 0 {
                    // Whoever started us has gone; keep serving clients.
                    let _ = sys::waitset_remove(waitset, CONTROL);
                } else {
                    server.serve_control(control);
                }
            } else {
                server.serve_client(r.key as Handle, &mut buf, &mut reply);
            }
        }
    }
}
