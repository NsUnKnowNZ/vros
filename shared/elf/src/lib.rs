//! A minimal ELF64 reader: just enough to load static x86_64 executables.
//!
//! Everything is read through bounds-checked slices; malformed input yields an
//! error, never undefined behaviour.
#![no_std]
#![forbid(unsafe_code)]

/// Why an ELF file was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    /// Not an ELF file, or truncated.
    BadHeader,
    /// Not a 64-bit little-endian x86_64 executable.
    WrongKind,
    /// A program header points outside the file.
    BadSegment,
}

/// Segment permission bits (`p_flags`).
pub mod flags {
    /// Executable.
    pub const X: u32 = 1;
    /// Writable.
    pub const W: u32 = 2;
    /// Readable.
    pub const R: u32 = 4;
}

const PT_LOAD: u32 = 1;

/// A parsed ELF file.
#[derive(Clone, Copy, Debug)]
pub struct Elf<'a> {
    data: &'a [u8],
    /// Entry point virtual address.
    pub entry: u64,
    phoff: usize,
    phentsize: usize,
    phnum: usize,
}

/// A loadable segment (`PT_LOAD`).
#[derive(Clone, Copy, Debug)]
pub struct Segment<'a> {
    /// Virtual address the segment starts at.
    pub vaddr: u64,
    /// Size in memory; bytes past `data.len()` are zero.
    pub mem_size: u64,
    /// Bytes from the file.
    pub data: &'a [u8],
    /// [`flags`] bits.
    pub flags: u32,
}

fn u16_at(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?))
}
fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?))
}
fn u64_at(d: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(d.get(i..i + 8)?.try_into().ok()?))
}

impl<'a> Elf<'a> {
    /// Parses and validates the ELF header.
    pub fn parse(data: &'a [u8]) -> Result<Self, ElfError> {
        if data.get(0..4) != Some(b"\x7fELF".as_slice()) {
            return Err(ElfError::BadHeader);
        }
        // Class 64-bit, little endian, version 1.
        if data.get(4..7) != Some([2u8, 1, 1].as_slice()) {
            return Err(ElfError::WrongKind);
        }
        let e_type = u16_at(data, 16).ok_or(ElfError::BadHeader)?;
        let machine = u16_at(data, 18).ok_or(ElfError::BadHeader)?;
        // ET_EXEC or ET_DYN (static PIE), EM_X86_64.
        if !(e_type == 2 || e_type == 3) || machine != 62 {
            return Err(ElfError::WrongKind);
        }
        let entry = u64_at(data, 24).ok_or(ElfError::BadHeader)?;
        let phoff = u64_at(data, 32).ok_or(ElfError::BadHeader)? as usize;
        let phentsize = u16_at(data, 54).ok_or(ElfError::BadHeader)? as usize;
        let phnum = u16_at(data, 56).ok_or(ElfError::BadHeader)? as usize;
        if phentsize < 56
            || phoff
                .checked_add(phentsize * phnum)
                .is_none_or(|end| end > data.len())
        {
            return Err(ElfError::BadHeader);
        }
        Ok(Self {
            data,
            entry,
            phoff,
            phentsize,
            phnum,
        })
    }

    /// Iterates over the loadable segments, validating each one.
    pub fn segments(&self) -> impl Iterator<Item = Result<Segment<'a>, ElfError>> + '_ {
        (0..self.phnum).filter_map(move |i| {
            let ph = self.phoff + i * self.phentsize;
            let d = self.data;
            let p_type = u32_at(d, ph)?;
            if p_type != PT_LOAD {
                return None;
            }
            let parsed = (|| {
                let flags = u32_at(d, ph + 4)?;
                let offset = u64_at(d, ph + 8)? as usize;
                let vaddr = u64_at(d, ph + 16)?;
                let file_size = u64_at(d, ph + 32)? as usize;
                let mem_size = u64_at(d, ph + 40)?;
                if (file_size as u64) > mem_size {
                    return None;
                }
                let data = d.get(offset..offset.checked_add(file_size)?)?;
                Some(Segment {
                    vaddr,
                    mem_size,
                    data,
                    flags,
                })
            })();
            Some(parsed.ok_or(ElfError::BadSegment))
        })
    }

    /// Lowest and highest (exclusive) virtual address covered by loadable segments.
    pub fn span(&self) -> Result<(u64, u64), ElfError> {
        let mut lo = u64::MAX;
        let mut hi = 0;
        for seg in self.segments() {
            let seg = seg?;
            lo = lo.min(seg.vaddr);
            hi = hi.max(
                seg.vaddr
                    .checked_add(seg.mem_size)
                    .ok_or(ElfError::BadSegment)?,
            );
        }
        if lo >= hi {
            return Err(ElfError::BadSegment);
        }
        Ok((lo, hi))
    }
}
