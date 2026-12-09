//! The checker (docs/plans/M8.md §5): walks the whole volume and lists
//! every inconsistency it finds. A clean volume has none.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::format::{BLOCK, FIRST_FREE, Key};
use crate::fs::{Extent, Kind, Stat, decode_names, item};
use crate::{BlockDevice, Error, Fs, ROOT};

/// What [`Fs::check`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub items: u64,
    pub files: u64,
    pub dirs: u64,
    /// Bytes in files (their sizes).
    pub bytes: u64,
    pub used_blocks: u64,
    pub free_blocks: u64,
    /// Data blocks read and verified (deep checks only).
    pub verified_blocks: u64,
    /// Everything wrong; empty for a clean volume.
    pub problems: Vec<String>,
}

struct Used {
    bits: Vec<u64>,
    blocks: u64,
    count: u64,
    problems: Vec<String>,
}

impl Used {
    fn mark(&mut self, b: u64, what: &str) {
        if b < FIRST_FREE || b >= self.blocks {
            self.problems
                .push(alloc::format!("{what} block {b} is outside the volume"));
            return;
        }
        let (w, bit) = ((b / 64) as usize, 1u64 << (b % 64));
        if self.bits[w] & bit != 0 {
            self.problems
                .push(alloc::format!("block {b} is used twice ({what})"));
        }
        self.bits[w] |= bit;
        self.count += 1;
    }

    fn is_used(&self, b: u64) -> bool {
        self.bits[(b / 64) as usize] & (1 << (b % 64)) != 0
    }
}

impl<D: BlockDevice> Fs<D> {
    /// Checks the whole volume: tree structure and checksums, every block
    /// used once and the rest free, directory entries and link counts,
    /// extents within their files. `deep` also reads every data block and
    /// verifies its checksum.
    pub fn check(&mut self, deep: bool) -> Result<Report, Error> {
        let blocks = self.sb.blocks;
        let mut used = Used {
            bits: alloc::vec![0; blocks.div_ceil(64) as usize],
            blocks,
            count: 0,
            problems: Vec::new(),
        };
        let mut report = Report::default();
        let mut tree_problems = Vec::new();
        let mut node_blocks = Vec::new();
        report.items = self.tree.verify(
            &mut self.disk,
            &mut |b| node_blocks.push(b),
            &mut tree_problems,
        )?;
        for b in node_blocks {
            used.mark(b, "node");
        }
        for b in self.space_blocks.clone() {
            used.mark(b, "space map");
        }
        let items = self.tree.range(&mut self.disk, &Key::MIN, &Key::MAX)?;
        self.tree.evict();
        let mut p = tree_problems;
        let mut inodes: BTreeMap<u64, Stat> = BTreeMap::new();
        // How many names point at each object, and from which directory.
        let mut names: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        let mut dirents: BTreeMap<(u64, u64), String> = BTreeMap::new();
        let mut indexes: BTreeMap<(u64, u64), String> = BTreeMap::new();
        let mut extent_end: BTreeMap<u64, u64> = BTreeMap::new();
        let mut inline: BTreeMap<u64, usize> = BTreeMap::new();
        let mut buf = alloc::vec![0u8; BLOCK];
        for (k, v) in &items {
            match k.kind {
                item::INODE => match Stat::decode(v) {
                    Some(s) => {
                        inodes.insert(k.id, s);
                    }
                    None => p.push(alloc::format!("object {}: bad inode", k.id)),
                },
                item::DIRENT | item::DIRINDEX => match decode_names(v) {
                    Some(list) => {
                        for n in list {
                            if k.kind == item::DIRENT {
                                if self.name_hash(&n.name) != k.off {
                                    p.push(alloc::format!(
                                        "{:?} in {} under the wrong hash",
                                        n.name,
                                        k.id
                                    ));
                                }
                                names.entry(n.id).or_default().push(k.id);
                                dirents.insert((k.id, n.index), n.name);
                            } else {
                                if n.index != k.off {
                                    p.push(alloc::format!(
                                        "index {} of {} names index {}",
                                        k.off,
                                        k.id,
                                        n.index
                                    ));
                                }
                                indexes.insert((k.id, n.index), n.name);
                            }
                        }
                    }
                    None => p.push(alloc::format!("object {}: bad directory item", k.id)),
                },
                item::INLINE => {
                    inline.insert(k.id, v.len());
                }
                item::EXTENT => match Extent::decode(v) {
                    Some(e) => {
                        let first = k.off / BLOCK as u64;
                        if k.off % BLOCK as u64 != 0 {
                            p.push(alloc::format!(
                                "object {}: extent at unaligned {}",
                                k.id,
                                k.off
                            ));
                        }
                        if extent_end.get(&k.id).is_some_and(|&end| first < end) {
                            p.push(alloc::format!(
                                "object {}: extents overlap at block {first}",
                                k.id
                            ));
                        }
                        extent_end.insert(k.id, first + e.count());
                        for i in 0..e.count() {
                            used.mark(e.start + i, "data");
                            if deep && e.start + i < blocks {
                                match self.disk.dev.read(e.start + i, &mut buf) {
                                    Ok(()) if crate::format::sum(&buf) == e.sums[i as usize] => {
                                        report.verified_blocks += 1;
                                    }
                                    _ => p.push(alloc::format!(
                                        "object {}: data block {} fails its checksum",
                                        k.id,
                                        e.start + i
                                    )),
                                }
                            }
                        }
                    }
                    None => p.push(alloc::format!("object {}: bad extent", k.id)),
                },
                other => p.push(alloc::format!("object {}: unknown item kind {other}", k.id)),
            }
        }
        if dirents != indexes {
            p.push(String::from("directory entries and their index differ"));
        }
        if !inodes.contains_key(&ROOT) {
            p.push(String::from("no root directory"));
        }
        for (&id, st) in &inodes {
            let refs = names.get(&id).map_or(0, Vec::len) as u32;
            match st.kind {
                Kind::Dir => report.dirs += 1,
                Kind::File => {
                    report.files += 1;
                    report.bytes += st.size;
                }
            }
            if id != ROOT && refs != st.links {
                p.push(alloc::format!(
                    "object {id}: {refs} name(s), link count {}",
                    st.links
                ));
            }
            if st.kind == Kind::Dir
                && id != ROOT
                && names
                    .get(&id)
                    .is_some_and(|d| d.first() != Some(&st.parent))
            {
                p.push(alloc::format!(
                    "directory {id}: parent {} is wrong",
                    st.parent
                ));
            }
            let blocks_end = extent_end.get(&id).copied().unwrap_or(0);
            if blocks_end * BLOCK as u64 >= st.size + BLOCK as u64 {
                p.push(alloc::format!(
                    "object {id}: extents beyond its size {}",
                    st.size
                ));
            }
            if let Some(&n) = inline.get(&id)
                && (n as u64 != st.size || blocks_end != 0)
            {
                p.push(alloc::format!("object {id}: inline data does not match"));
            }
            if st.kind == Kind::Dir && (blocks_end != 0 || inline.contains_key(&id)) {
                p.push(alloc::format!("directory {id} has data"));
            }
        }
        for (id, dirs) in &names {
            match inodes.get(id) {
                None => p.push(alloc::format!("a name points at missing object {id}")),
                Some(_) => {
                    for d in dirs {
                        if inodes.get(d).is_none_or(|s| s.kind != Kind::Dir) {
                            p.push(alloc::format!(
                                "object {id} is named in {d}, not a directory"
                            ));
                        }
                    }
                }
            }
        }
        for k in items.iter().map(|i| i.0.id) {
            if !inodes.contains_key(&k) {
                p.push(alloc::format!("items of object {k}, which has no inode"));
                break;
            }
        }
        // Every block not used must be free, and nothing free used.
        let free = self.disk.free.union(&self.disk.pending);
        for (s, l) in free.iter() {
            for b in s..s + l {
                if b >= blocks || b < FIRST_FREE || used.is_used(b) {
                    p.push(alloc::format!("block {b} is both free and used"));
                    break;
                }
            }
        }
        report.used_blocks = used.count;
        report.free_blocks = free.total();
        if used.count + free.total() + FIRST_FREE != blocks {
            p.push(alloc::format!(
                "{} used + {} free + {FIRST_FREE} reserved != {blocks} blocks (lost blocks)",
                used.count,
                free.total()
            ));
        }
        p.extend(used.problems);
        report.problems = p;
        Ok(report)
    }
}
