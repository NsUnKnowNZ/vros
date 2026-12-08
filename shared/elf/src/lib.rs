//! A minimal ELF64 reader: just enough to load static x86_64 executables,
//! including static PIEs (whose only relocations are `R_X86_64_RELATIVE`).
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
    /// Dynamic section or relocation table malformed, or a relocation other
    /// than `R_X86_64_RELATIVE` (static PIEs need no others).
    BadRelocation,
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
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const ET_DYN: u16 = 3;

const DT_NULL: u64 = 0;
const DT_PLTRELSZ: u64 = 2;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_REL: u64 = 17;
const DT_JMPREL: u64 = 23;
const DT_RELR: u64 = 36;
const R_X86_64_RELATIVE: u32 = 8;
const RELA_SIZE: usize = 24;

/// A relocation the loader applies: write `base + addend` (64 bits) at
/// `base + offset`, where `base` is the address the image was loaded at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Relative {
    /// Link-time virtual address to patch.
    pub offset: u64,
    /// Link-time value to store, before adding the base.
    pub addend: u64,
}

/// A parsed ELF file.
#[derive(Clone, Copy, Debug)]
pub struct Elf<'a> {
    data: &'a [u8],
    /// Entry point virtual address.
    pub entry: u64,
    /// Position-independent (`ET_DYN`): may be loaded at any page-aligned
    /// base, after applying [`Elf::relocations`].
    pub pie: bool,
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
        // A program that asks for a dynamic linker (PT_INTERP) is not static.
        let interp = (0..phnum).any(|i| u32_at(data, phoff + i * phentsize) == Some(PT_INTERP));
        if interp {
            return Err(ElfError::WrongKind);
        }
        Ok(Self {
            data,
            entry,
            pie: e_type == ET_DYN,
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

    /// The file bytes behind `len` bytes at link-time address `vaddr`, if a
    /// loadable segment holds them in the file.
    fn bytes_at(&self, vaddr: u64, len: usize) -> Option<&'a [u8]> {
        self.segments().flatten().find_map(|seg| {
            let start = usize::try_from(vaddr.checked_sub(seg.vaddr)?).ok()?;
            seg.data.get(start..start.checked_add(len)?)
        })
    }

    /// The relocations a static PIE needs, all `R_X86_64_RELATIVE`. Empty
    /// for a file without a dynamic section. Any other kind of relocation,
    /// or a table that does not fit in the file, is an error.
    pub fn relocations(&self) -> Result<impl Iterator<Item = Relative> + 'a, ElfError> {
        let bad = ElfError::BadRelocation;
        let d = self.data;
        let dynamic = (0..self.phnum).find_map(|i| {
            let ph = self.phoff + i * self.phentsize;
            (u32_at(d, ph)? == PT_DYNAMIC).then(|| {
                let offset = usize::try_from(u64_at(d, ph + 8)?).ok()?;
                let size = usize::try_from(u64_at(d, ph + 32)?).ok()?;
                d.get(offset..offset.checked_add(size)?)
            })
        });
        let table: &'a [u8] = match dynamic {
            None => &[],
            Some(None) => return Err(bad),
            Some(Some(dynamic)) => {
                let (mut rela, mut size, mut ent) = (None, 0u64, RELA_SIZE as u64);
                for entry in dynamic.as_chunks::<16>().0 {
                    let tag = u64_at(entry, 0).ok_or(bad)?;
                    let value = u64_at(entry, 8).ok_or(bad)?;
                    match tag {
                        DT_NULL => break,
                        DT_RELA => rela = Some(value),
                        DT_RELASZ => size = value,
                        DT_RELAENT => ent = value,
                        DT_REL | DT_RELR | DT_JMPREL => return Err(bad),
                        DT_PLTRELSZ if value != 0 => return Err(bad),
                        _ => {}
                    }
                }
                if ent != RELA_SIZE as u64 {
                    return Err(bad);
                }
                match rela {
                    None if size == 0 => &[],
                    None => return Err(bad),
                    Some(at) => {
                        let len = usize::try_from(size).map_err(|_| bad)?;
                        self.bytes_at(at, len).ok_or(bad)?
                    }
                }
            }
        };
        let entries = table.as_chunks::<RELA_SIZE>();
        if !entries.1.is_empty() {
            return Err(bad);
        }
        let parsed = |e: &[u8; RELA_SIZE]| {
            let info = u64_at(e, 8)?;
            // Symbol 0 and type RELATIVE: nothing else is allowed.
            (info == u64::from(R_X86_64_RELATIVE)).then(|| Relative {
                offset: u64_at(e, 0).unwrap_or(0),
                addend: u64_at(e, 16).unwrap_or(0),
            })
        };
        if entries.0.iter().any(|e| parsed(e).is_none()) {
            return Err(bad);
        }
        Ok(entries.0.iter().filter_map(parsed))
    }
}
