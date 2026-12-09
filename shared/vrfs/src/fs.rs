//! Files and directories on the tree (docs/plans/M8.md §3-§4), and the
//! commit that makes them durable.

use alloc::string::String;
use alloc::vec::Vec;

use crate::format::{
    BLOCK, FIRST_FREE, Key, Ref, SPACE_PER_BLOCK, SUPER_A, SUPER_B, Super, decode_space,
    encode_space,
};
use crate::space::Space;
use crate::tree::{Store, Tree};
use crate::{BlockDevice, EXTENT_BLOCKS, Error, INLINE_MAX, Id, NAME_MAX, ROOT};

/// Item kinds (the middle field of a key).
pub(crate) mod item {
    pub const INODE: u8 = 1;
    pub const DIRENT: u8 = 2;
    pub const DIRINDEX: u8 = 3;
    pub const INLINE: u8 = 4;
    pub const EXTENT: u8 = 5;
}

/// Nodes kept in memory before clean ones are dropped after a commit.
const CACHE_NODES: usize = 4096;

/// What an object is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

impl Kind {
    fn code(self) -> u8 {
        match self {
            Kind::File => 1,
            Kind::Dir => 2,
        }
    }

    fn from_code(c: u8) -> Option<Self> {
        match c {
            1 => Some(Kind::File),
            2 => Some(Kind::Dir),
            _ => None,
        }
    }
}

/// An object's inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub kind: Kind,
    /// Bytes (files); entries are not counted for directories.
    pub size: u64,
    /// Names it has.
    pub links: u32,
    pub created: u64,
    pub modified: u64,
    /// The directory holding it (directories; the root's is itself).
    pub parent: Id,
    /// The next directory index (directories).
    pub(crate) next_index: u64,
}

impl Stat {
    const SIZE: usize = 64;

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut b = alloc::vec![0u8; Self::SIZE];
        b[0] = self.kind.code();
        b[8..16].copy_from_slice(&self.size.to_le_bytes());
        b[16..20].copy_from_slice(&self.links.to_le_bytes());
        b[24..32].copy_from_slice(&self.created.to_le_bytes());
        b[32..40].copy_from_slice(&self.modified.to_le_bytes());
        b[48..56].copy_from_slice(&self.parent.to_le_bytes());
        b[56..64].copy_from_slice(&self.next_index.to_le_bytes());
        b
    }

    pub(crate) fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::SIZE {
            return None;
        }
        let u = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap_or([0; 8]));
        Some(Self {
            kind: Kind::from_code(b[0])?,
            size: u(8),
            links: u32::from_le_bytes(b[16..20].try_into().unwrap_or([0; 4])),
            created: u(24),
            modified: u(32),
            parent: u(48),
            next_index: u(56),
        })
    }
}

/// One name in a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub id: Id,
    pub kind: Kind,
}

/// A name in a `DIRENT` item (several when names collide on the hash).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Named {
    pub id: Id,
    pub kind: Kind,
    pub index: u64,
    pub name: String,
}

pub(crate) fn encode_names(list: &[Named]) -> Vec<u8> {
    let mut b = Vec::new();
    for n in list {
        b.extend_from_slice(&n.id.to_le_bytes());
        b.push(n.kind.code());
        b.extend_from_slice(&n.index.to_le_bytes());
        b.push(n.name.len() as u8);
        b.extend_from_slice(n.name.as_bytes());
    }
    b
}

pub(crate) fn decode_names(mut b: &[u8]) -> Option<Vec<Named>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        if b.len() < 18 {
            return None;
        }
        let id = u64::from_le_bytes(b[0..8].try_into().ok()?);
        let kind = Kind::from_code(b[8])?;
        let index = u64::from_le_bytes(b[9..17].try_into().ok()?);
        let len = b[17] as usize;
        let name = core::str::from_utf8(b.get(18..18 + len)?).ok()?;
        out.push(Named {
            id,
            kind,
            index,
            name: String::from(name),
        });
        b = &b[18 + len..];
    }
    Some(out)
}

/// An extent item: `count` blocks of the file from the key's offset are at
/// disk blocks `start..`, with one checksum each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Extent {
    pub start: u64,
    pub sums: Vec<[u8; 16]>,
}

impl Extent {
    pub fn count(&self) -> u64 {
        self.sums.len() as u64
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(16 + 16 * self.sums.len());
        b.extend_from_slice(&self.start.to_le_bytes());
        b.extend_from_slice(&(self.sums.len() as u32).to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        for s in &self.sums {
            b.extend_from_slice(s);
        }
        b
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        let start = u64::from_le_bytes(b.get(0..8)?.try_into().ok()?);
        let count = u32::from_le_bytes(b.get(8..12)?.try_into().ok()?) as usize;
        if b.len() != 16 + 16 * count || count == 0 {
            return None;
        }
        let sums = (0..count)
            .map(|i| {
                let mut s = [0; 16];
                s.copy_from_slice(&b[16 + 16 * i..32 + 16 * i]);
                s
            })
            .collect();
        Some(Self { start, sums })
    }
}

/// The device and the space bookkeeping of the transaction being built.
pub(crate) struct Disk<D> {
    pub dev: D,
    /// Blocks that may be allocated now.
    pub free: Space,
    /// Blocks freed by this transaction: free once it commits.
    pub pending: Space,
    /// Data blocks allocated by this transaction (freed at once if
    /// dropped again before the commit).
    pub fresh: Space,
    /// Blocks kept for the commit's own writes (nodes, the space map).
    pub reserve: u64,
    pub hint: u64,
}

impl<D: BlockDevice> Store for Disk<D> {
    fn read(&mut self, r: Ref) -> Result<Vec<u8>, Error> {
        let mut b = alloc::vec![0u8; BLOCK];
        self.dev.read(r.block, &mut b)?;
        r.verify(&b)?;
        Ok(b)
    }

    fn retire(&mut self, block: u64) {
        self.pending.insert(block, 1);
    }

    fn alloc_node(&mut self) -> Result<u64, Error> {
        let (b, _) = self.free.alloc(1, self.hint).ok_or(Error::NoSpace)?;
        self.hint = b + 1;
        Ok(b)
    }
}

impl<D: BlockDevice> Disk<D> {
    /// Up to `n` blocks of data, as runs of at most [`EXTENT_BLOCKS`].
    fn alloc_data(&mut self, n: u64) -> Result<Vec<(u64, u64)>, Error> {
        if self.free.total() < n + self.reserve {
            return Err(Error::NoSpace);
        }
        let mut out = Vec::new();
        let mut left = n;
        while left > 0 {
            let (s, l) = self
                .free
                .alloc(left.min(EXTENT_BLOCKS), self.hint)
                .ok_or(Error::NoSpace)?;
            self.hint = s + l;
            self.fresh.insert(s, l);
            out.push((s, l));
            left -= l;
        }
        Ok(out)
    }

    /// Data blocks no longer referenced.
    fn free_data(&mut self, start: u64, len: u64) {
        let mine = self.fresh.take(start, len);
        let mut at = start;
        for (s, l) in mine {
            self.pending.insert(at, s - at);
            self.free.insert(s, l);
            at = s + l;
        }
        self.pending.insert(at, start + len - at);
    }
}

/// A mounted volume.
pub struct Fs<D> {
    pub(crate) disk: Disk<D>,
    pub(crate) tree: Tree,
    pub(crate) sb: Super,
    /// The current space map's blocks (retired at the next commit).
    pub(crate) space_blocks: Vec<u64>,
    now: u64,
    dirty_data: u64,
    /// A commit failed half-way.
    broken: bool,
}

fn check_name(name: &str) -> Result<(), Error> {
    if name.is_empty()
        || name.len() > NAME_MAX
        || name == "."
        || name == ".."
        || name.bytes().any(|b| b == b'/' || b == 0)
    {
        Err(Error::BadName)
    } else {
        Ok(())
    }
}

fn reserve_for(blocks: u64) -> u64 {
    (blocks / 100).clamp(16, 16384)
}

impl<D: BlockDevice> Fs<D> {
    /// Makes a new, empty volume on `dev` (everything on it is lost).
    pub fn format(mut dev: D, uuid: [u8; 16], now: u64) -> Result<Self, Error> {
        let blocks = dev.blocks();
        if blocks < 64 {
            return Err(Error::NoSpace);
        }
        let zero = alloc::vec![0u8; BLOCK];
        dev.write(SUPER_A, &zero)?;
        dev.write(SUPER_B, &zero)?;
        dev.flush()?;
        let mut free = Space::new();
        free.insert(FIRST_FREE, blocks - FIRST_FREE);
        let mut fs = Self {
            disk: Disk {
                dev,
                free,
                pending: Space::new(),
                fresh: Space::new(),
                reserve: reserve_for(blocks),
                hint: FIRST_FREE,
            },
            tree: Tree::new(),
            sb: Super {
                generation: 0,
                uuid,
                blocks,
                root: Ref::default(),
                space: Ref::default(),
                next_id: ROOT + 1,
                time: now,
            },
            space_blocks: Vec::new(),
            now,
            dirty_data: 0,
            broken: false,
        };
        let root = Stat {
            kind: Kind::Dir,
            size: 0,
            links: 1,
            created: now,
            modified: now,
            parent: ROOT,
            next_index: 0,
        };
        fs.put_inode(ROOT, &root)?;
        fs.commit()?;
        Ok(fs)
    }

    /// Opens the volume on `dev`: the newest valid superblock and the tree
    /// it names.
    pub fn mount(mut dev: D) -> Result<Self, Error> {
        let mut b = alloc::vec![0u8; BLOCK];
        let mut best: Option<Super> = None;
        for at in [SUPER_A, SUPER_B] {
            dev.read(at, &mut b)?;
            if let Some(s) = Super::decode(&b)
                && s.blocks <= dev.blocks()
                && best.is_none_or(|b| s.generation > b.generation)
            {
                best = Some(s);
            }
        }
        let sb = best.ok_or(Error::NotVrfs)?;
        let mut disk = Disk {
            dev,
            free: Space::new(),
            pending: Space::new(),
            fresh: Space::new(),
            reserve: reserve_for(sb.blocks),
            hint: FIRST_FREE,
        };
        let mut space_blocks = Vec::new();
        let mut next = Some(sb.space);
        while let Some(r) = next {
            if space_blocks.len() as u64 > sb.blocks {
                return Err(Error::Corrupt(r.block));
            }
            let bytes = disk.read(r)?;
            let (extents, n) = decode_space(r.block, &bytes)?;
            for (s, l) in extents {
                if s < FIRST_FREE || s + l > sb.blocks || l == 0 {
                    return Err(Error::Corrupt(r.block));
                }
                disk.free.insert(s, l);
            }
            space_blocks.push(r.block);
            next = n;
        }
        let tree = Tree::open(&mut disk, sb.root)?;
        Ok(Self {
            disk,
            tree,
            sb,
            space_blocks,
            now: sb.time,
            dirty_data: 0,
            broken: false,
        })
    }

    /// The clock for times recorded from now on (nanoseconds).
    pub fn set_time(&mut self, now: u64) {
        self.now = now;
    }

    /// The last commit's generation.
    pub fn generation(&self) -> u64 {
        self.sb.generation
    }

    pub fn uuid(&self) -> [u8; 16] {
        self.sb.uuid
    }

    /// Blocks on the volume.
    pub fn blocks(&self) -> u64 {
        self.sb.blocks
    }

    /// Blocks free for data now (the commit's reserve not counted).
    pub fn free_blocks(&self) -> u64 {
        self.disk.free.total().saturating_sub(self.disk.reserve)
    }

    /// Whether anything changed since the last commit.
    pub fn dirty(&self) -> bool {
        self.tree.is_dirty()
    }

    /// Data bytes written since the last commit.
    pub fn dirty_bytes(&self) -> u64 {
        self.dirty_data
    }

    /// The device (after the last commit).
    pub fn into_device(self) -> D {
        self.disk.dev
    }

    pub fn device(&mut self) -> &mut D {
        &mut self.disk.dev
    }

    fn live(&self) -> Result<(), Error> {
        if self.broken {
            Err(Error::Broken)
        } else {
            Ok(())
        }
    }

    // --- inodes ---

    pub(crate) fn get(&mut self, key: Key) -> Result<Option<Vec<u8>>, Error> {
        self.tree.get(&mut self.disk, &key)
    }

    fn put(&mut self, key: Key, value: Vec<u8>) -> Result<(), Error> {
        self.tree.insert(&mut self.disk, key, value)
    }

    fn del(&mut self, key: Key) -> Result<Option<Vec<u8>>, Error> {
        self.tree.remove(&mut self.disk, &key)
    }

    /// The inode of `id`.
    pub fn stat(&mut self, id: Id) -> Result<Stat, Error> {
        let b = self
            .get(Key::new(id, item::INODE, 0))?
            .ok_or(Error::NotFound)?;
        Stat::decode(&b).ok_or(Error::Corrupt(0))
    }

    fn put_inode(&mut self, id: Id, st: &Stat) -> Result<(), Error> {
        self.put(Key::new(id, item::INODE, 0), st.encode())
    }

    fn dir(&mut self, id: Id) -> Result<Stat, Error> {
        let st = self.stat(id)?;
        if st.kind != Kind::Dir {
            return Err(Error::NotDir);
        }
        Ok(st)
    }

    // --- directories ---

    pub(crate) fn name_hash(&self, name: &str) -> u64 {
        let mut h = vros_blake3::Hasher::new();
        h.update(&self.sb.uuid);
        h.update(name.as_bytes());
        let out = h.finalize();
        let mut a = [0; 8];
        a.copy_from_slice(&out[..8]);
        u64::from_le_bytes(a)
    }

    fn names(&mut self, dir: Id, hash: u64) -> Result<Vec<Named>, Error> {
        match self.get(Key::new(dir, item::DIRENT, hash))? {
            Some(b) => decode_names(&b).ok_or(Error::Corrupt(0)),
            None => Ok(Vec::new()),
        }
    }

    fn find(&mut self, dir: Id, name: &str) -> Result<Option<Named>, Error> {
        let hash = self.name_hash(name);
        Ok(self.names(dir, hash)?.into_iter().find(|n| n.name == name))
    }

    /// The object called `name` in `dir`.
    pub fn lookup(&mut self, dir: Id, name: &str) -> Result<Id, Error> {
        self.dir(dir)?;
        check_name(name)?;
        Ok(self.find(dir, name)?.ok_or(Error::NotFound)?.id)
    }

    fn add_name(&mut self, dir: Id, name: &str, id: Id, kind: Kind) -> Result<(), Error> {
        let mut d = self.dir(dir)?;
        let index = d.next_index;
        d.next_index += 1;
        d.modified = self.now;
        self.put_inode(dir, &d)?;
        let hash = self.name_hash(name);
        let mut list = self.names(dir, hash)?;
        let named = Named {
            id,
            kind,
            index,
            name: String::from(name),
        };
        self.put(
            Key::new(dir, item::DIRINDEX, index),
            encode_names(core::slice::from_ref(&named)),
        )?;
        list.push(named);
        self.put(Key::new(dir, item::DIRENT, hash), encode_names(&list))
    }

    fn drop_name(&mut self, dir: Id, name: &str) -> Result<Named, Error> {
        let hash = self.name_hash(name);
        let mut list = self.names(dir, hash)?;
        let at = list
            .iter()
            .position(|n| n.name == name)
            .ok_or(Error::NotFound)?;
        let named = list.remove(at);
        let key = Key::new(dir, item::DIRENT, hash);
        if list.is_empty() {
            self.del(key)?;
        } else {
            self.put(key, encode_names(&list))?;
        }
        self.del(Key::new(dir, item::DIRINDEX, named.index))?;
        let mut d = self.stat(dir)?;
        d.modified = self.now;
        self.put_inode(dir, &d)?;
        Ok(named)
    }

    /// The names in `dir`, in the order they were made.
    pub fn readdir(&mut self, dir: Id) -> Result<Vec<DirEntry>, Error> {
        self.dir(dir)?;
        let items = self.tree.range(
            &mut self.disk,
            &Key::new(dir, item::DIRINDEX, 0),
            &Key::new(dir, item::DIRINDEX + 1, 0),
        )?;
        let mut out = Vec::with_capacity(items.len());
        for (_, v) in items {
            for n in decode_names(&v).ok_or(Error::Corrupt(0))? {
                out.push(DirEntry {
                    name: n.name,
                    id: n.id,
                    kind: n.kind,
                });
            }
        }
        Ok(out)
    }

    fn is_empty_dir(&mut self, dir: Id) -> Result<bool, Error> {
        let next = self
            .tree
            .seek_le(&mut self.disk, &Key::new(dir, item::DIRINDEX, u64::MAX))?;
        Ok(!next.is_some_and(|(k, _)| k.id == dir && k.kind == item::DIRINDEX))
    }

    /// Makes a file or directory `name` in `dir`.
    pub fn create(&mut self, dir: Id, name: &str, kind: Kind) -> Result<Id, Error> {
        self.live()?;
        check_name(name)?;
        self.dir(dir)?;
        if self.find(dir, name)?.is_some() {
            return Err(Error::Exists);
        }
        let id = self.sb.next_id;
        self.sb.next_id += 1;
        let st = Stat {
            kind,
            size: 0,
            links: 1,
            created: self.now,
            modified: self.now,
            parent: dir,
            next_index: 0,
        };
        self.put_inode(id, &st)?;
        self.add_name(dir, name, id, kind)?;
        Ok(id)
    }

    /// Removes `name` from `dir`: a file, or an empty directory.
    pub fn remove(&mut self, dir: Id, name: &str) -> Result<(), Error> {
        self.live()?;
        check_name(name)?;
        self.dir(dir)?;
        let n = self.find(dir, name)?.ok_or(Error::NotFound)?;
        if n.kind == Kind::Dir && !self.is_empty_dir(n.id)? {
            return Err(Error::NotEmpty);
        }
        self.drop_name(dir, name)?;
        self.destroy(n.id)
    }

    /// Deletes every item of `id` and frees its data.
    fn destroy(&mut self, id: Id) -> Result<(), Error> {
        let items =
            self.tree
                .range(&mut self.disk, &Key::new(id, 0, 0), &Key::new(id + 1, 0, 0))?;
        for (k, v) in items {
            if k.kind == item::EXTENT {
                let e = Extent::decode(&v).ok_or(Error::Corrupt(0))?;
                self.disk.free_data(e.start, e.count());
            }
            self.del(k)?;
        }
        Ok(())
    }

    /// Moves `from_name` in `from` to `to_name` in `to`, replacing a file
    /// (or an empty directory) of that name. Atomic: one commit holds all
    /// of it.
    pub fn rename(
        &mut self,
        from: Id,
        from_name: &str,
        to: Id,
        to_name: &str,
    ) -> Result<(), Error> {
        self.live()?;
        check_name(from_name)?;
        check_name(to_name)?;
        self.dir(from)?;
        self.dir(to)?;
        let n = self.find(from, from_name)?.ok_or(Error::NotFound)?;
        if n.kind == Kind::Dir {
            // Not into itself or its own subtree.
            let mut at = to;
            loop {
                if at == n.id {
                    return Err(Error::Invalid);
                }
                if at == ROOT {
                    break;
                }
                at = self.stat(at)?.parent;
            }
        }
        if let Some(old) = self.find(to, to_name)? {
            if old.id == n.id {
                return Ok(());
            }
            match (n.kind, old.kind) {
                (Kind::File, Kind::Dir) => return Err(Error::IsDir),
                (Kind::Dir, Kind::File) => return Err(Error::NotDir),
                (_, Kind::Dir) if !self.is_empty_dir(old.id)? => return Err(Error::NotEmpty),
                _ => {}
            }
            self.drop_name(to, to_name)?;
            self.destroy(old.id)?;
        }
        self.drop_name(from, from_name)?;
        self.add_name(to, to_name, n.id, n.kind)?;
        let mut st = self.stat(n.id)?;
        st.parent = to;
        self.put_inode(n.id, &st)
    }

    // --- file data ---

    fn file(&mut self, id: Id) -> Result<Stat, Error> {
        let st = self.stat(id)?;
        if st.kind != Kind::File {
            return Err(Error::IsDir);
        }
        Ok(st)
    }

    /// The extents overlapping file blocks `[b0, b1)`, with their first
    /// file block.
    fn extents(&mut self, id: Id, b0: u64, b1: u64) -> Result<Vec<(u64, Extent)>, Error> {
        let lo = Key::new(id, item::EXTENT, b0 * BLOCK as u64);
        let mut items = Vec::new();
        if let Some((k, v)) = self.tree.seek_le(&mut self.disk, &lo)?
            && k.id == id
            && k.kind == item::EXTENT
            && k.off < lo.off
        {
            items.push((k, v));
        }
        let hi = Key::new(id, item::EXTENT, b1.saturating_mul(BLOCK as u64));
        items.extend(self.tree.range(&mut self.disk, &lo, &hi)?);
        let mut out = Vec::new();
        for (k, v) in items {
            let e = Extent::decode(&v).ok_or(Error::Corrupt(0))?;
            let s = k.off / BLOCK as u64;
            if s + e.count() > b0 && s < b1 {
                out.push((s, e));
            }
        }
        Ok(out)
    }

    /// Reads file blocks `[b0, b1)` into `out` (zeros for holes).
    fn read_blocks(&mut self, id: Id, b0: u64, b1: u64, out: &mut [u8]) -> Result<(), Error> {
        out.fill(0);
        for (s, e) in self.extents(id, b0, b1)? {
            let (a, b) = (s.max(b0), (s + e.count()).min(b1));
            let dst = &mut out[((a - b0) as usize * BLOCK)..((b - b0) as usize * BLOCK)];
            self.disk.dev.read(e.start + (a - s), dst)?;
            for (i, chunk) in dst.chunks(BLOCK).enumerate() {
                let r = Ref {
                    block: e.start + (a - s) + i as u64,
                    sum: e.sums[(a - s) as usize + i],
                };
                r.verify(chunk)?;
            }
        }
        Ok(())
    }

    /// Reads from `offset`; the bytes read (0 at the end).
    pub fn read(&mut self, id: Id, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let st = self.file(id)?;
        if offset >= st.size || buf.is_empty() {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(st.size - offset) as usize;
        if let Some(inline) = self.get(Key::new(id, item::INLINE, 0))? {
            let o = offset as usize;
            let have = inline.len().saturating_sub(o).min(n);
            buf[..have].copy_from_slice(&inline[o..o + have]);
            buf[have..n].fill(0);
            return Ok(n);
        }
        let bs = BLOCK as u64;
        let (b0, b1) = (offset / bs, (offset + n as u64).div_ceil(bs));
        // In pieces, so a large read does not need a large buffer.
        let mut done = 0;
        let mut b = b0;
        let mut tmp = Vec::new();
        while b < b1 {
            let e = (b + 256).min(b1);
            tmp.resize(((e - b) * bs) as usize, 0);
            self.read_blocks(id, b, e, &mut tmp)?;
            let skip = if b == b0 { (offset % bs) as usize } else { 0 };
            let take = (tmp.len() - skip).min(n - done);
            buf[done..done + take].copy_from_slice(&tmp[skip..skip + take]);
            done += take;
            b = e;
        }
        Ok(n)
    }

    /// Drops the data of file blocks `[b0, b1)` (they read as zeros).
    fn punch(&mut self, id: Id, b0: u64, b1: u64) -> Result<(), Error> {
        for (s, e) in self.extents(id, b0, b1)? {
            let (a, b) = (s.max(b0), (s + e.count()).min(b1));
            self.del(Key::new(id, item::EXTENT, s * BLOCK as u64))?;
            self.disk.free_data(e.start + (a - s), b - a);
            if s < a {
                let left = Extent {
                    start: e.start,
                    sums: e.sums[..(a - s) as usize].to_vec(),
                };
                self.put(Key::new(id, item::EXTENT, s * BLOCK as u64), left.encode())?;
            }
            if b < s + e.count() {
                let right = Extent {
                    start: e.start + (b - s),
                    sums: e.sums[(b - s) as usize..].to_vec(),
                };
                self.put(Key::new(id, item::EXTENT, b * BLOCK as u64), right.encode())?;
            }
        }
        Ok(())
    }

    /// Writes `data` at file offset `offset` to new blocks.
    fn write_extents(&mut self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        let bs = BLOCK as u64;
        let end = offset + data.len() as u64;
        let (b0, b1) = (offset / bs, end.div_ceil(bs));
        let n = b1 - b0;
        if self.disk.free.total() < n + self.disk.reserve {
            return Err(Error::NoSpace);
        }
        let mut buf = alloc::vec![0u8; (n * bs) as usize];
        if !offset.is_multiple_of(bs) {
            self.read_blocks(id, b0, b0 + 1, &mut buf[..BLOCK])?;
        }
        if !end.is_multiple_of(bs) && (b1 - 1 > b0 || offset.is_multiple_of(bs)) {
            let at = ((n - 1) * bs) as usize;
            self.read_blocks(id, b1 - 1, b1, &mut buf[at..])?;
        }
        let o = (offset - b0 * bs) as usize;
        buf[o..o + data.len()].copy_from_slice(data);
        self.punch(id, b0, b1)?;
        let runs = self.disk.alloc_data(n)?;
        let mut fb = b0;
        let mut at = 0usize;
        for (start, len) in runs {
            let bytes = &buf[at..at + (len * bs) as usize];
            self.disk.dev.write(start, bytes)?;
            let e = Extent {
                start,
                sums: bytes.chunks(BLOCK).map(crate::format::sum).collect(),
            };
            self.put(Key::new(id, item::EXTENT, fb * bs), e.encode())?;
            fb += len;
            at += (len * bs) as usize;
        }
        self.dirty_data += n * bs;
        Ok(())
    }

    /// Writes `data` at `offset`, growing the file if needed.
    pub fn write(&mut self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.live()?;
        let mut st = self.file(id)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(Error::Invalid)?;
        let inline_key = Key::new(id, item::INLINE, 0);
        let inline = self.get(inline_key)?;
        let small = st.size <= INLINE_MAX as u64 && end <= INLINE_MAX as u64;
        let no_extents = inline.is_some() || st.size == 0;
        if small && no_extents {
            let mut b = inline.unwrap_or_default();
            b.resize(st.size.max(end) as usize, 0);
            b[offset as usize..end as usize].copy_from_slice(data);
            self.put(inline_key, b)?;
            self.dirty_data += data.len() as u64;
        } else {
            if let Some(old) = inline {
                // It outgrew the tree: its data moves to blocks.
                self.del(inline_key)?;
                if !old.is_empty() {
                    self.write_extents(id, 0, &old)?;
                }
            }
            // At most 1 MiB at a time, so the buffer stays small.
            let mut at = 0usize;
            while at < data.len() {
                let take = (data.len() - at).min(1 << 20);
                self.write_extents(id, offset + at as u64, &data[at..at + take])?;
                at += take;
            }
        }
        st.size = st.size.max(end);
        st.modified = self.now;
        self.put_inode(id, &st)
    }

    /// Sets the file's size: cuts it short, or extends it with zeros.
    pub fn truncate(&mut self, id: Id, size: u64) -> Result<(), Error> {
        self.live()?;
        let mut st = self.file(id)?;
        let inline_key = Key::new(id, item::INLINE, 0);
        if let Some(mut b) = self.get(inline_key)? {
            if size <= INLINE_MAX as u64 {
                b.resize(size as usize, 0);
                if size == 0 {
                    self.del(inline_key)?;
                } else {
                    self.put(inline_key, b)?;
                }
            } else {
                self.del(inline_key)?;
                self.write_extents(id, 0, &b)?;
            }
        } else if size < st.size {
            let bs = BLOCK as u64;
            let rem = (size % bs) as usize;
            let mut last = alloc::vec![0u8; BLOCK];
            if rem != 0 {
                self.read_blocks(id, size / bs, size / bs + 1, &mut last)?;
            }
            self.punch(id, size / bs, u64::MAX / bs)?;
            if rem != 0 {
                self.write_extents(id, size / bs * bs, &last[..rem])?;
            }
        }
        st.size = size;
        st.modified = self.now;
        self.put_inode(id, &st)
    }

    // --- commit ---

    /// Makes everything so far durable: writes the changed nodes and the
    /// space map, flushes, writes the other superblock copy, flushes. If
    /// it fails, the volume keeps its last committed state on disk, and
    /// this mount refuses further changes ([`Error::Broken`]).
    pub fn commit(&mut self) -> Result<(), Error> {
        self.live()?;
        if !self.tree.is_dirty() && self.sb.generation > 0 {
            return Ok(());
        }
        match self.try_commit() {
            Ok(()) => {
                if self.tree.loaded() > CACHE_NODES {
                    self.tree.evict();
                }
                Ok(())
            }
            Err(e) => {
                self.broken = true;
                Err(e)
            }
        }
    }

    fn try_commit(&mut self) -> Result<(), Error> {
        let generation = self.sb.generation + 1;
        let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
        let root = self
            .tree
            .commit(&mut self.disk, generation, &mut |b, bytes| {
                writes.push((b, bytes))
            })?;
        for b in self.space_blocks.drain(..) {
            self.disk.pending.insert(b, 1);
        }
        // The space map: the blocks free once this commit lands. Its own
        // blocks come out of the free space first.
        let mut blocks = Vec::new();
        let union = loop {
            let union = self.disk.free.union(&self.disk.pending);
            let need = union.extents().div_ceil(SPACE_PER_BLOCK).max(1);
            if blocks.len() >= need {
                break union;
            }
            while blocks.len() < need {
                blocks.push(self.disk.alloc_node()?);
            }
        };
        let extents: Vec<(u64, u64)> = union.iter().collect();
        let per = extents.len().div_ceil(blocks.len()).max(1);
        let mut next: Option<Ref> = None;
        for (i, &b) in blocks.iter().enumerate().rev() {
            let part = extents
                .get(i * per..((i + 1) * per).min(extents.len()))
                .unwrap_or(&[]);
            let bytes = encode_space(part, next);
            next = Some(Ref::to(b, &bytes));
            writes.push((b, bytes));
        }
        let space = next.ok_or(Error::Invalid)?;
        // Write in runs of consecutive blocks.
        writes.sort_unstable_by_key(|w| w.0);
        let mut i = 0;
        while i < writes.len() {
            let mut j = i + 1;
            while j < writes.len() && writes[j].0 == writes[j - 1].0 + 1 && j - i < 64 {
                j += 1;
            }
            let mut run = Vec::with_capacity((j - i) * BLOCK);
            for w in &writes[i..j] {
                run.extend_from_slice(&w.1);
            }
            self.disk.dev.write(writes[i].0, &run)?;
            i = j;
        }
        self.disk.dev.flush()?;
        let sb = Super {
            generation,
            root,
            space,
            time: self.now,
            ..self.sb
        };
        let at = if generation % 2 == 1 {
            SUPER_A
        } else {
            SUPER_B
        };
        self.disk.dev.write(at, &sb.encode())?;
        self.disk.dev.flush()?;
        // Landed.
        self.sb = sb;
        self.disk.free = union;
        for &b in &blocks {
            self.disk.free.take(b, 1);
        }
        self.disk.pending.clear();
        self.disk.fresh.clear();
        self.space_blocks = blocks;
        self.dirty_data = 0;
        Ok(())
    }
}
