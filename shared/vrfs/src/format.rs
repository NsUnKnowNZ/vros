//! On-disk formats (docs/plans/M8.md §2-§3): block references, the
//! superblock, tree nodes and the space map. All integers little-endian.

use alloc::vec::Vec;

use crate::Error;

/// Bytes per block.
pub const BLOCK: usize = 4096;
/// The superblock copies.
pub const SUPER_A: u64 = 1;
pub const SUPER_B: u64 = 2;
/// The first block the allocator may hand out.
pub const FIRST_FREE: u64 = 3;

const SUPER_MAGIC: &[u8; 8] = b"VRFS\0\0\0\x01";
const NODE_MAGIC: &[u8; 8] = b"VRFSnode";
const SPACE_MAGIC: &[u8; 8] = b"VRFSfree";
/// Format version in the superblock.
pub const VERSION: u32 = 1;

/// The checksum of a block: BLAKE3, first 128 bits.
pub fn sum(block: &[u8]) -> [u8; 16] {
    let h = vros_blake3::hash(block);
    let mut s = [0; 16];
    s.copy_from_slice(&h[..16]);
    s
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    let mut a = [0; 8];
    a.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(a)
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    let mut a = [0; 4];
    a.copy_from_slice(&b[i..i + 4]);
    u32::from_le_bytes(a)
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

/// A reference to a block: where it is and the checksum it must have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ref {
    pub block: u64,
    pub sum: [u8; 16],
}

impl Ref {
    pub const SIZE: usize = 24;

    pub fn encode(&self, out: &mut [u8]) {
        out[..8].copy_from_slice(&self.block.to_le_bytes());
        out[8..24].copy_from_slice(&self.sum);
    }

    pub fn decode(b: &[u8]) -> Self {
        let mut sum = [0; 16];
        sum.copy_from_slice(&b[8..24]);
        Self {
            block: u64_at(b, 0),
            sum,
        }
    }

    /// The reference to `data` written at `block`.
    pub fn to(block: u64, data: &[u8]) -> Self {
        Self {
            block,
            sum: sum(data),
        }
    }

    /// Whether `data` is what this reference points to.
    pub fn verify(&self, data: &[u8]) -> Result<(), Error> {
        if sum(data) == self.sum {
            Ok(())
        } else {
            Err(Error::Corrupt(self.block))
        }
    }
}

/// The superblock (two copies, written alternately).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Super {
    /// +1 per commit.
    pub generation: u64,
    pub uuid: [u8; 16],
    pub blocks: u64,
    /// The filesystem tree's root node.
    pub root: Ref,
    /// The space map's first block.
    pub space: Ref,
    /// The next object id to hand out.
    pub next_id: u64,
    /// When the commit was made (the caller's clock, nanoseconds).
    pub time: u64,
}

impl Super {
    const SUM_AT: usize = BLOCK - 16;

    pub fn encode(&self) -> Vec<u8> {
        let mut b = alloc::vec![0u8; BLOCK];
        b[0..8].copy_from_slice(SUPER_MAGIC);
        b[8..12].copy_from_slice(&VERSION.to_le_bytes());
        b[16..24].copy_from_slice(&self.generation.to_le_bytes());
        b[24..40].copy_from_slice(&self.uuid);
        b[40..48].copy_from_slice(&self.blocks.to_le_bytes());
        self.root.encode(&mut b[48..72]);
        self.space.encode(&mut b[72..96]);
        b[96..104].copy_from_slice(&self.next_id.to_le_bytes());
        b[104..112].copy_from_slice(&self.time.to_le_bytes());
        let s = sum(&b[..Self::SUM_AT]);
        b[Self::SUM_AT..].copy_from_slice(&s);
        b
    }

    /// A valid superblock, or `None` (torn, zero, another format).
    pub fn decode(b: &[u8]) -> Option<Self> {
        if &b[0..8] != SUPER_MAGIC
            || u32_at(b, 8) != VERSION
            || sum(&b[..Self::SUM_AT])[..] != b[Self::SUM_AT..BLOCK]
        {
            return None;
        }
        let mut uuid = [0; 16];
        uuid.copy_from_slice(&b[24..40]);
        Some(Self {
            generation: u64_at(b, 16),
            uuid,
            blocks: u64_at(b, 40),
            root: Ref::decode(&b[48..72]),
            space: Ref::decode(&b[72..96]),
            next_id: u64_at(b, 96),
            time: u64_at(b, 104),
        })
    }
}

/// A tree key: object, item kind, offset (sorted in that order).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub id: u64,
    pub kind: u8,
    pub off: u64,
}

impl Key {
    pub const SIZE: usize = 17;

    pub const fn new(id: u64, kind: u8, off: u64) -> Self {
        Self { id, kind, off }
    }

    pub const MIN: Key = Key::new(0, 0, 0);
    pub const MAX: Key = Key::new(u64::MAX, u8::MAX, u64::MAX);

    fn encode(&self, out: &mut [u8]) {
        out[..8].copy_from_slice(&self.id.to_le_bytes());
        out[8] = self.kind;
        out[9..17].copy_from_slice(&self.off.to_le_bytes());
    }

    fn decode(b: &[u8]) -> Self {
        Self {
            id: u64_at(b, 0),
            kind: b[8],
            off: u64_at(b, 9),
        }
    }
}

/// Node header bytes; the rest of the block holds entries.
pub const NODE_HEADER: usize = 32;
/// Bytes for entries and values in a node.
pub const NODE_SPACE: usize = BLOCK - NODE_HEADER;
/// A leaf entry: key, value offset, value length.
pub const LEAF_ENTRY: usize = Key::SIZE + 4;
/// An internal entry: key and child reference.
pub const INTERNAL_ENTRY: usize = Key::SIZE + Ref::SIZE;

/// A node as stored: leaf items or internal (first key, child) pairs.
pub enum Stored {
    Leaf(Vec<(Key, Vec<u8>)>),
    Internal(Vec<(Key, Ref)>),
}

/// Encodes a node of `level` (0 = leaf). The caller keeps it within
/// [`NODE_SPACE`].
pub fn encode_node(level: u8, generation: u64, node: &Stored) -> Vec<u8> {
    let mut b = alloc::vec![0u8; BLOCK];
    b[0..8].copy_from_slice(NODE_MAGIC);
    b[8] = level;
    b[16..24].copy_from_slice(&generation.to_le_bytes());
    match node {
        Stored::Leaf(items) => {
            b[10..12].copy_from_slice(&(items.len() as u16).to_le_bytes());
            let mut end = BLOCK;
            for (i, (k, v)) in items.iter().enumerate() {
                end -= v.len();
                b[end..end + v.len()].copy_from_slice(v);
                let at = NODE_HEADER + i * LEAF_ENTRY;
                k.encode(&mut b[at..]);
                b[at + 17..at + 19].copy_from_slice(&(end as u16).to_le_bytes());
                b[at + 19..at + 21].copy_from_slice(&(v.len() as u16).to_le_bytes());
            }
        }
        Stored::Internal(entries) => {
            b[10..12].copy_from_slice(&(entries.len() as u16).to_le_bytes());
            for (i, (k, r)) in entries.iter().enumerate() {
                let at = NODE_HEADER + i * INTERNAL_ENTRY;
                k.encode(&mut b[at..]);
                r.encode(&mut b[at + 17..at + 41]);
            }
        }
    }
    b
}

/// Decodes a node read from `block` (already checksum-verified): its
/// level and content.
pub fn decode_node(block: u64, b: &[u8]) -> Result<(u8, Stored), Error> {
    let bad = Error::Corrupt(block);
    if &b[0..8] != NODE_MAGIC {
        return Err(bad);
    }
    let level = b[8];
    let count = u16_at(b, 10) as usize;
    if level == 0 {
        if NODE_HEADER + count * LEAF_ENTRY > BLOCK {
            return Err(bad);
        }
        let mut items = Vec::with_capacity(count);
        for i in 0..count {
            let at = NODE_HEADER + i * LEAF_ENTRY;
            let off = u16_at(b, at + 17) as usize;
            let len = u16_at(b, at + 19) as usize;
            if off < NODE_HEADER + count * LEAF_ENTRY || off + len > BLOCK {
                return Err(bad);
            }
            items.push((Key::decode(&b[at..]), b[off..off + len].to_vec()));
        }
        Ok((level, Stored::Leaf(items)))
    } else {
        if NODE_HEADER + count * INTERNAL_ENTRY > BLOCK {
            return Err(bad);
        }
        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let at = NODE_HEADER + i * INTERNAL_ENTRY;
            entries.push((Key::decode(&b[at..]), Ref::decode(&b[at + 17..at + 41])));
        }
        Ok((level, Stored::Internal(entries)))
    }
}

/// Free extents per space map block.
pub const SPACE_PER_BLOCK: usize = (BLOCK - 48) / 16;

/// Encodes one space map block: `extents` (at most
/// [`SPACE_PER_BLOCK`]) and the next block's reference (or none).
pub fn encode_space(extents: &[(u64, u64)], next: Option<Ref>) -> Vec<u8> {
    let mut b = alloc::vec![0u8; BLOCK];
    b[0..8].copy_from_slice(SPACE_MAGIC);
    b[8..12].copy_from_slice(&(extents.len() as u32).to_le_bytes());
    b[12] = u8::from(next.is_some());
    next.unwrap_or_default().encode(&mut b[16..40]);
    for (i, (s, l)) in extents.iter().enumerate() {
        let at = 48 + i * 16;
        b[at..at + 8].copy_from_slice(&s.to_le_bytes());
        b[at + 8..at + 16].copy_from_slice(&l.to_le_bytes());
    }
    b
}

/// Decodes a space map block: its extents and the next reference.
#[allow(clippy::type_complexity)]
pub fn decode_space(block: u64, b: &[u8]) -> Result<(Vec<(u64, u64)>, Option<Ref>), Error> {
    let count = u32_at(b, 8) as usize;
    if &b[0..8] != SPACE_MAGIC || count > SPACE_PER_BLOCK {
        return Err(Error::Corrupt(block));
    }
    let next = (b[12] != 0).then(|| Ref::decode(&b[16..40]));
    let extents = (0..count)
        .map(|i| (u64_at(b, 48 + i * 16), u64_at(b, 56 + i * 16)))
        .collect();
    Ok((extents, next))
}
