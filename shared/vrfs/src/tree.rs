//! The copy-on-write B+tree (docs/plans/M8.md §3). Nodes are loaded on
//! demand and kept in memory; a node changed since the last commit is
//! dirty and has no block yet (its old block is retired, to be freed when
//! the commit lands). A commit writes the dirty nodes bottom-up, each to a
//! new block, and returns the new root's reference.
//!
//! Internal entries hold the first key of their child's subtree.

// Nodes stay boxed when they move between a parent's entries and the
// lists of new siblings, so a split does not copy them.
#![allow(clippy::vec_box)]

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::Error;
use crate::format::{
    INTERNAL_ENTRY, Key, LEAF_ENTRY, NODE_SPACE, Ref, Stored, decode_node, encode_node,
};

/// What the tree needs from the volume.
pub trait Store {
    /// Reads and verifies the block `r` names.
    fn read(&mut self, r: Ref) -> Result<Vec<u8>, Error>;
    /// The block of a node that changed: free once the commit lands.
    fn retire(&mut self, block: u64);
    /// A block for a node being written by the commit.
    fn alloc_node(&mut self) -> Result<u64, Error>;
}

enum Child {
    Disk(Ref),
    Mem(Box<Node>),
}

enum Body {
    Leaf(Vec<(Key, Vec<u8>)>),
    Internal(Vec<(Key, Child)>),
}

struct Node {
    level: u8,
    /// Where it is on disk, while clean.
    disk: Option<Ref>,
    dirty: bool,
    body: Body,
}

impl Node {
    fn empty_leaf() -> Self {
        Self {
            level: 0,
            disk: None,
            dirty: true,
            body: Body::Leaf(Vec::new()),
        }
    }

    fn size(&self) -> usize {
        match &self.body {
            Body::Leaf(items) => items.iter().map(|(_, v)| LEAF_ENTRY + v.len()).sum(),
            Body::Internal(e) => e.len() * INTERNAL_ENTRY,
        }
    }

    fn len(&self) -> usize {
        match &self.body {
            Body::Leaf(items) => items.len(),
            Body::Internal(e) => e.len(),
        }
    }

    fn first_key(&self) -> Option<Key> {
        match &self.body {
            Body::Leaf(items) => items.first().map(|i| i.0),
            Body::Internal(e) => e.first().map(|e| e.0),
        }
    }

    /// Marks it changed: its old block is retired.
    fn touch(&mut self, store: &mut dyn Store) {
        if !self.dirty {
            if let Some(r) = self.disk.take() {
                store.retire(r.block);
            }
            self.dirty = true;
        }
    }
}

fn load(store: &mut dyn Store, r: Ref) -> Result<Box<Node>, Error> {
    let b = store.read(r)?;
    let (level, stored) = decode_node(r.block, &b)?;
    let body = match stored {
        Stored::Leaf(items) => Body::Leaf(items),
        Stored::Internal(e) => {
            Body::Internal(e.into_iter().map(|(k, r)| (k, Child::Disk(r))).collect())
        }
    };
    if matches!(body, Body::Internal(ref e) if e.is_empty()) {
        return Err(Error::Corrupt(r.block));
    }
    Ok(Box::new(Node {
        level,
        disk: Some(r),
        dirty: false,
        body,
    }))
}

/// The child at `i`, loaded.
fn child<'a>(
    entries: &'a mut [(Key, Child)],
    i: usize,
    store: &mut dyn Store,
    loaded: &mut usize,
) -> Result<&'a mut Node, Error> {
    if let Child::Disk(r) = entries[i].1 {
        let n = load(store, r)?;
        *loaded += 1;
        entries[i].1 = Child::Mem(n);
    }
    match &mut entries[i].1 {
        Child::Mem(n) => Ok(n),
        Child::Disk(_) => Err(Error::Invalid),
    }
}

/// The entry whose subtree may hold `key`: the last with first key <=
/// `key`, or the first.
fn slot(entries: &[(Key, Child)], key: &Key) -> usize {
    entries.partition_point(|e| e.0 <= *key).saturating_sub(1)
}

/// Splits `items` (of sizes `size`) into consecutive chunks that each fit
/// a node, about equal.
fn chunks<T>(items: Vec<T>, size: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let total: usize = items.iter().map(&size).sum();
    let parts = total.div_ceil(NODE_SPACE).max(1);
    let target = total.div_ceil(parts);
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut cur_size = 0;
    for it in items {
        let s = size(&it);
        if !cur.is_empty() && (cur_size + s > NODE_SPACE || cur_size >= target) {
            out.push(core::mem::take(&mut cur));
            cur_size = 0;
        }
        cur_size += s;
        cur.push(it);
    }
    out.push(cur);
    out
}

/// After a change, splits an overfull node: it keeps the first part and
/// the others are returned (dirty, new).
fn split(node: &mut Node) -> Vec<Box<Node>> {
    if node.size() <= NODE_SPACE {
        return Vec::new();
    }
    let level = node.level;
    let parts: Vec<Body> = match core::mem::replace(&mut node.body, Body::Leaf(Vec::new())) {
        Body::Leaf(items) => chunks(items, |(_, v)| LEAF_ENTRY + v.len())
            .into_iter()
            .map(Body::Leaf)
            .collect(),
        Body::Internal(e) => chunks(e, |_| INTERNAL_ENTRY)
            .into_iter()
            .map(Body::Internal)
            .collect(),
    };
    let mut parts = parts.into_iter();
    node.body = parts.next().unwrap_or(Body::Leaf(Vec::new()));
    parts
        .map(|body| {
            Box::new(Node {
                level,
                disk: None,
                dirty: true,
                body,
            })
        })
        .collect()
}

/// The tree, with how many nodes are in memory.
pub struct Tree {
    root: Box<Node>,
    loaded: usize,
}

impl Tree {
    /// An empty tree (not yet written).
    pub fn new() -> Self {
        Self {
            root: Box::new(Node::empty_leaf()),
            loaded: 1,
        }
    }

    /// The tree whose root is at `r`.
    pub fn open(store: &mut dyn Store, r: Ref) -> Result<Self, Error> {
        Ok(Self {
            root: load(store, r)?,
            loaded: 1,
        })
    }

    /// Nodes in memory.
    pub fn loaded(&self) -> usize {
        self.loaded
    }

    pub fn is_dirty(&self) -> bool {
        self.root.dirty
    }

    pub fn get(&mut self, store: &mut dyn Store, key: &Key) -> Result<Option<Vec<u8>>, Error> {
        let mut node: &mut Node = &mut self.root;
        loop {
            match &mut node.body {
                Body::Leaf(items) => {
                    return Ok(items
                        .binary_search_by(|i| i.0.cmp(key))
                        .ok()
                        .map(|i| items[i].1.clone()));
                }
                Body::Internal(e) => {
                    let i = slot(e, key);
                    node = child(e, i, store, &mut self.loaded)?;
                }
            }
        }
    }

    /// The item with the greatest key at or below `key`.
    pub fn seek_le(
        &mut self,
        store: &mut dyn Store,
        key: &Key,
    ) -> Result<Option<(Key, Vec<u8>)>, Error> {
        let mut node: &mut Node = &mut self.root;
        loop {
            match &mut node.body {
                Body::Leaf(items) => {
                    let n = items.partition_point(|i| i.0 <= *key);
                    return Ok(n.checked_sub(1).map(|i| items[i].clone()));
                }
                Body::Internal(e) => {
                    if e.first().is_none_or(|f| f.0 > *key) {
                        return Ok(None);
                    }
                    let i = slot(e, key);
                    node = child(e, i, store, &mut self.loaded)?;
                }
            }
        }
    }

    /// Every item with `lo <= key < hi`, in order.
    pub fn range(
        &mut self,
        store: &mut dyn Store,
        lo: &Key,
        hi: &Key,
    ) -> Result<Vec<(Key, Vec<u8>)>, Error> {
        let mut out = Vec::new();
        range(&mut self.root, store, lo, hi, &mut out, &mut self.loaded)?;
        Ok(out)
    }

    /// Inserts or replaces.
    pub fn insert(&mut self, store: &mut dyn Store, key: Key, value: Vec<u8>) -> Result<(), Error> {
        let extra = insert(&mut self.root, store, key, value, &mut self.loaded)?;
        if !extra.is_empty() {
            let level = self.root.level + 1;
            let old = core::mem::replace(&mut self.root, Box::new(Node::empty_leaf()));
            let mut entries = Vec::with_capacity(extra.len() + 1);
            entries.push((old.first_key().unwrap_or(Key::MIN), Child::Mem(old)));
            for n in extra {
                entries.push((n.first_key().unwrap_or(Key::MIN), Child::Mem(n)));
                self.loaded += 1;
            }
            *self.root = Node {
                level,
                disk: None,
                dirty: true,
                body: Body::Internal(entries),
            };
            self.loaded += 1;
            // A root of many children may itself be too big.
            let more = split(&mut self.root);
            if !more.is_empty() {
                let old = core::mem::replace(&mut self.root, Box::new(Node::empty_leaf()));
                let mut entries =
                    alloc::vec![(old.first_key().unwrap_or(Key::MIN), Child::Mem(old))];
                for n in more {
                    entries.push((n.first_key().unwrap_or(Key::MIN), Child::Mem(n)));
                }
                *self.root = Node {
                    level: level + 1,
                    disk: None,
                    dirty: true,
                    body: Body::Internal(entries),
                };
            }
        }
        Ok(())
    }

    /// Removes; the old value, if there was one.
    pub fn remove(&mut self, store: &mut dyn Store, key: &Key) -> Result<Option<Vec<u8>>, Error> {
        let old = remove(&mut self.root, store, key, &mut self.loaded)?;
        // An internal root with one child gives way to it.
        while let Body::Internal(e) = &mut self.root.body {
            match e.len() {
                0 => {
                    *self.root = Node::empty_leaf();
                    break;
                }
                1 => {
                    child(e, 0, store, &mut self.loaded)?;
                    let Some((_, Child::Mem(c))) = e.pop() else {
                        break;
                    };
                    // The old root's block was retired when it was touched.
                    self.root = c;
                    self.loaded -= 1;
                }
                _ => break,
            }
        }
        Ok(old)
    }

    /// Writes every dirty node (`write(block, bytes)` for each) and
    /// returns the root's reference.
    pub fn commit(
        &mut self,
        store: &mut dyn Store,
        generation: u64,
        write: &mut dyn FnMut(u64, Vec<u8>),
    ) -> Result<Ref, Error> {
        commit(&mut self.root, store, generation, write)
    }

    /// Drops clean nodes from memory (they are read again when needed).
    pub fn evict(&mut self) {
        evict(&mut self.root);
        self.loaded = count(&self.root);
    }

    /// Walks the whole tree (loading it), checking key order, first keys
    /// and levels; calls `mark` with every node block. Problems found are
    /// added to `problems`.
    pub fn verify(
        &mut self,
        store: &mut dyn Store,
        mark: &mut dyn FnMut(u64),
        problems: &mut Vec<String>,
    ) -> Result<u64, Error> {
        let mut last = None;
        let mut items = 0;
        verify(
            &mut self.root,
            store,
            mark,
            problems,
            &mut last,
            &mut items,
            &mut self.loaded,
        )?;
        Ok(items)
    }
}

fn range(
    node: &mut Node,
    store: &mut dyn Store,
    lo: &Key,
    hi: &Key,
    out: &mut Vec<(Key, Vec<u8>)>,
    loaded: &mut usize,
) -> Result<(), Error> {
    match &mut node.body {
        Body::Leaf(items) => {
            let start = items.partition_point(|i| i.0 < *lo);
            for (k, v) in &items[start..] {
                if *k >= *hi {
                    break;
                }
                out.push((*k, v.clone()));
            }
        }
        Body::Internal(e) => {
            let first = slot(e, lo);
            for i in first..e.len() {
                if e[i].0 >= *hi {
                    break;
                }
                let c = child(e, i, store, loaded)?;
                range(c, store, lo, hi, out, loaded)?;
            }
        }
    }
    Ok(())
}

fn insert(
    node: &mut Node,
    store: &mut dyn Store,
    key: Key,
    value: Vec<u8>,
    loaded: &mut usize,
) -> Result<Vec<Box<Node>>, Error> {
    node.touch(store);
    match &mut node.body {
        Body::Leaf(items) => match items.binary_search_by(|i| i.0.cmp(&key)) {
            Ok(i) => items[i].1 = value,
            Err(i) => items.insert(i, (key, value)),
        },
        Body::Internal(e) => {
            let i = slot(e, &key);
            let c = child(e, i, store, loaded)?;
            let extra = insert(c, store, key, value, loaded)?;
            if key < e[i].0 {
                e[i].0 = key;
            }
            for (j, n) in extra.into_iter().enumerate() {
                *loaded += 1;
                e.insert(
                    i + 1 + j,
                    (n.first_key().unwrap_or(Key::MIN), Child::Mem(n)),
                );
            }
        }
    }
    Ok(split(node))
}

fn remove(
    node: &mut Node,
    store: &mut dyn Store,
    key: &Key,
    loaded: &mut usize,
) -> Result<Option<Vec<u8>>, Error> {
    match &mut node.body {
        Body::Leaf(items) => match items.binary_search_by(|i| i.0.cmp(key)) {
            Ok(i) => {
                node.touch(store);
                let Body::Leaf(items) = &mut node.body else {
                    return Ok(None);
                };
                Ok(Some(items.remove(i).1))
            }
            Err(_) => Ok(None),
        },
        Body::Internal(e) => {
            let i = slot(e, key);
            let c = child(e, i, store, loaded)?;
            let old = remove(c, store, key, loaded)?;
            if old.is_none() {
                return Ok(None);
            }
            node.touch(store);
            let Body::Internal(e) = &mut node.body else {
                return Ok(old);
            };
            fix(e, i, store, loaded)?;
            Ok(old)
        }
    }
}

/// After a removal under entry `i`: drops an empty child, updates its
/// first key, and merges a small child into a neighbour when both fit
/// one node.
fn fix(
    e: &mut Vec<(Key, Child)>,
    i: usize,
    store: &mut dyn Store,
    loaded: &mut usize,
) -> Result<(), Error> {
    let c = child(e, i, store, loaded)?;
    if c.len() == 0 {
        e.remove(i);
        *loaded -= 1;
        return Ok(());
    }
    let (first, size) = (c.first_key(), c.size());
    if let Some(k) = first {
        e[i].0 = k;
    }
    if size >= NODE_SPACE / 4 {
        return Ok(());
    }
    // Merge with the right neighbour (or into the left one).
    let (l, r) = if i + 1 < e.len() {
        (i, i + 1)
    } else if i > 0 {
        (i - 1, i)
    } else {
        return Ok(());
    };
    let rsize = child(e, r, store, loaded)?.size();
    let lsize = child(e, l, store, loaded)?.size();
    if lsize + rsize > NODE_SPACE {
        return Ok(());
    }
    let (_, right) = e.remove(r);
    let Child::Mem(mut right) = right else {
        return Ok(());
    };
    right.touch(store);
    *loaded -= 1;
    let left = child(e, l, store, loaded)?;
    left.touch(store);
    match (&mut left.body, right.body) {
        (Body::Leaf(a), Body::Leaf(b)) => a.extend(b),
        (Body::Internal(a), Body::Internal(b)) => a.extend(b),
        _ => return Err(Error::Invalid),
    }
    Ok(())
}

fn commit(
    node: &mut Node,
    store: &mut dyn Store,
    generation: u64,
    write: &mut dyn FnMut(u64, Vec<u8>),
) -> Result<Ref, Error> {
    if !node.dirty
        && let Some(r) = node.disk
    {
        return Ok(r);
    }
    let stored = match &mut node.body {
        Body::Leaf(items) => Stored::Leaf(items.clone()),
        Body::Internal(e) => {
            let mut refs = Vec::with_capacity(e.len());
            for (k, c) in e.iter_mut() {
                let r = match c {
                    Child::Disk(r) => *r,
                    Child::Mem(n) => commit(n, store, generation, write)?,
                };
                refs.push((*k, r));
            }
            Stored::Internal(refs)
        }
    };
    let bytes = encode_node(node.level, generation, &stored);
    let block = store.alloc_node()?;
    let r = Ref::to(block, &bytes);
    write(block, bytes);
    node.disk = Some(r);
    node.dirty = false;
    Ok(r)
}

fn evict(node: &mut Node) {
    if let Body::Internal(e) = &mut node.body {
        for (_, c) in e.iter_mut() {
            if let Child::Mem(n) = c {
                match (n.dirty, n.disk) {
                    (false, Some(r)) => *c = Child::Disk(r),
                    _ => evict(n),
                }
            }
        }
    }
}

fn count(node: &Node) -> usize {
    match &node.body {
        Body::Leaf(_) => 1,
        Body::Internal(e) => {
            1 + e
                .iter()
                .map(|(_, c)| match c {
                    Child::Mem(n) => count(n),
                    Child::Disk(_) => 0,
                })
                .sum::<usize>()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify(
    node: &mut Node,
    store: &mut dyn Store,
    mark: &mut dyn FnMut(u64),
    problems: &mut Vec<String>,
    last: &mut Option<Key>,
    items: &mut u64,
    loaded: &mut usize,
) -> Result<(), Error> {
    if let Some(r) = node.disk {
        mark(r.block);
    }
    if node.size() > NODE_SPACE {
        problems.push(alloc::format!("node at level {} is overfull", node.level));
    }
    let level = node.level;
    match &mut node.body {
        Body::Leaf(list) => {
            if level != 0 {
                problems.push(String::from("a leaf above level 0"));
            }
            for (k, _) in list.iter() {
                if last.is_some_and(|l| l >= *k) {
                    problems.push(alloc::format!("key {k:?} out of order"));
                }
                *last = Some(*k);
                *items += 1;
            }
        }
        Body::Internal(e) => {
            for i in 0..e.len() {
                let key = e[i].0;
                let c = child(e, i, store, loaded)?;
                if c.level + 1 != level {
                    problems.push(alloc::format!(
                        "child at level {} under level {level}",
                        c.level
                    ));
                }
                if c.first_key() != Some(key) {
                    problems.push(alloc::format!(
                        "entry key {key:?} is not its child's first key"
                    ));
                }
                verify(c, store, mark, problems, last, items, loaded)?;
            }
        }
    }
    Ok(())
}
