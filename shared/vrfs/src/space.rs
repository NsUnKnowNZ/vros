//! Sets of blocks as sorted, coalesced extents (the free space, the
//! blocks freed by the transaction being built, the blocks it allocated).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Space {
    /// start -> length, never adjacent or overlapping.
    map: BTreeMap<u64, u64>,
    total: u64,
}

impl Space {
    pub fn new() -> Self {
        Self::default()
    }

    /// Blocks in the set.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Extents in the set.
    pub fn extents(&self) -> usize {
        self.map.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.map.iter().map(|(&s, &l)| (s, l))
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.total = 0;
    }

    /// Adds `[start, start + len)`, which must not overlap the set.
    pub fn insert(&mut self, mut start: u64, mut len: u64) {
        if len == 0 {
            return;
        }
        self.total += len;
        if let Some((&s, &l)) = self.map.range(..start).next_back()
            && s + l == start
        {
            self.map.remove(&s);
            start = s;
            len += l;
        }
        if let Some(&l) = self.map.get(&(start + len)) {
            self.map.remove(&(start + len));
            len += l;
        }
        self.map.insert(start, len);
    }

    /// Removes the parts of `[start, start + len)` in the set and returns
    /// them.
    pub fn take(&mut self, start: u64, len: u64) -> Vec<(u64, u64)> {
        let end = start + len;
        let mut out = Vec::new();
        let first = self
            .map
            .range(..=start)
            .next_back()
            .map_or(start, |(&s, _)| s);
        let hits: Vec<(u64, u64)> = self
            .map
            .range(first..end)
            .map(|(&s, &l)| (s, l))
            .filter(|&(s, l)| s + l > start)
            .collect();
        for (s, l) in hits {
            self.map.remove(&s);
            self.total -= l;
            let (a, b) = (s.max(start), (s + l).min(end));
            if s < a {
                self.map.insert(s, a - s);
                self.total += a - s;
            }
            if b < s + l {
                self.map.insert(b, s + l - b);
                self.total += s + l - b;
            }
            out.push((a, b - a));
        }
        out
    }

    /// Takes up to `want` contiguous blocks, preferring an extent at or
    /// after `hint` that holds all of them, then the first that does, then
    /// the largest.
    pub fn alloc(&mut self, want: u64, hint: u64) -> Option<(u64, u64)> {
        if want == 0 {
            return None;
        }
        let fits = |(&s, &l): (&u64, &u64)| (l >= want).then_some((s, l));
        let pick = self
            .map
            .range(hint..)
            .find_map(fits)
            .or_else(|| self.map.iter().find_map(fits))
            .or_else(|| self.map.iter().map(|(&s, &l)| (s, l)).max_by_key(|e| e.1))?;
        let n = want.min(pick.1);
        self.take(pick.0, n);
        Some((pick.0, n))
    }

    /// The union with `other`.
    pub fn union(&self, other: &Space) -> Space {
        let mut out = self.clone();
        for (s, l) in other.iter() {
            out.insert(s, l);
        }
        out
    }
}
