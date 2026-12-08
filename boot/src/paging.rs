//! Builds the kernel's initial 4-level page tables in safe code.
//!
//! Tables are pages from [`crate::handoff::alloc_pages`]; they are tracked by
//! index so entries can refer to physical addresses without raw pointers.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const HUGE: u64 = 1 << 7;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

/// The page-table hierarchy under construction.
pub struct Tables {
    /// (physical address, contents) for every table page; index 0 is the PML4.
    pages: Vec<(u64, &'static mut [u64])>,
    /// Physical address → index into `pages`.
    index: BTreeMap<u64, usize>,
}

impl Tables {
    /// Allocates an empty PML4.
    pub fn new() -> Result<Self, &'static str> {
        let mut t = Self {
            pages: Vec::new(),
            index: BTreeMap::new(),
        };
        t.new_table()?;
        Ok(t)
    }

    /// Physical address of the PML4.
    pub fn root(&self) -> u64 {
        self.pages[0].0
    }

    fn new_table(&mut self) -> Result<usize, &'static str> {
        let (phys, mem) = crate::handoff::alloc_table()?;
        self.pages.push((phys, mem));
        self.index.insert(phys, self.pages.len() - 1);
        Ok(self.pages.len() - 1)
    }

    fn index_of(&self, phys: u64) -> usize {
        self.index.get(&phys).copied().unwrap_or(0)
    }

    /// Returns the child table for `slot` in table `table`, creating it if needed.
    fn child(&mut self, table: usize, slot: usize) -> Result<usize, &'static str> {
        let entry = self.pages[table].1[slot];
        if entry & PRESENT != 0 {
            if entry & HUGE != 0 {
                return Err("page tables: mapping overlaps a huge page");
            }
            return Ok(self.index_of(entry & ADDR_MASK));
        }
        let child = self.new_table()?;
        let phys = self.pages[child].0;
        self.pages[table].1[slot] = phys | PRESENT | WRITABLE;
        Ok(child)
    }

    fn indices(virt: u64) -> [usize; 4] {
        [39, 30, 21, 12].map(|shift| ((virt >> shift) & 0x1FF) as usize)
    }

    /// Maps one 2 MiB page, writable and executable.
    pub fn map_2m(&mut self, virt: u64, phys: u64) -> Result<(), &'static str> {
        let [l4, l3, l2, _] = Self::indices(virt);
        let pdpt = self.child(0, l4)?;
        let pd = self.child(pdpt, l3)?;
        self.pages[pd].1[l2] = phys | PRESENT | WRITABLE | HUGE;
        Ok(())
    }

    /// Maps one 4 KiB page, writable and executable.
    pub fn map_4k(&mut self, virt: u64, phys: u64) -> Result<(), &'static str> {
        let [l4, l3, l2, l1] = Self::indices(virt);
        let pdpt = self.child(0, l4)?;
        let pd = self.child(pdpt, l3)?;
        let pt = self.child(pd, l2)?;
        self.pages[pt].1[l1] = phys | PRESENT | WRITABLE;
        Ok(())
    }
}
