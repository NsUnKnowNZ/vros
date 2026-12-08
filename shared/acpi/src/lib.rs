//! A minimal ACPI table reader: finds tables through the RSDP and lists the
//! processors in the MADT (ARCHITECTURE.md §8.1, SMP start-up).
//!
//! Physical memory is reached through a caller-supplied function that
//! returns the bytes at a physical address, so this crate needs no `unsafe`.
//! Every table's length and checksum are checked; malformed tables yield an
//! error, never undefined behaviour.
#![no_std]
#![forbid(unsafe_code)]

/// Why the tables could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcpiError {
    /// The RSDP signature, revision or checksum is wrong.
    BadRsdp,
    /// A table is truncated, unreadable or fails its checksum.
    BadTable,
    /// No table with the requested signature.
    NotFound,
}

/// Reads `len` bytes of physical memory at `phys`, if the caller allows it.
pub trait PhysRead<'a> {
    /// The bytes, or `None` if the range is not readable.
    fn read(&self, phys: u64, len: usize) -> Option<&'a [u8]>;
}

impl<'a, F: Fn(u64, usize) -> Option<&'a [u8]>> PhysRead<'a> for F {
    fn read(&self, phys: u64, len: usize) -> Option<&'a [u8]> {
        self(phys, len)
    }
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

fn checksum_ok(b: &[u8]) -> bool {
    b.iter().fold(0u8, |s, &x| s.wrapping_add(x)) == 0
}

/// Header length of every system description table.
const HEADER: usize = 36;
/// Largest table this reader accepts (guards against garbage lengths).
const MAX_TABLE: usize = 1 << 20;

/// Reads the whole table at `phys`, checking its length and checksum.
fn table<'a>(mem: &impl PhysRead<'a>, phys: u64) -> Result<&'a [u8], AcpiError> {
    let header = mem.read(phys, HEADER).ok_or(AcpiError::BadTable)?;
    let len = u32_at(header, 4).ok_or(AcpiError::BadTable)? as usize;
    if !(HEADER..=MAX_TABLE).contains(&len) {
        return Err(AcpiError::BadTable);
    }
    let bytes = mem.read(phys, len).ok_or(AcpiError::BadTable)?;
    checksum_ok(bytes)
        .then_some(bytes)
        .ok_or(AcpiError::BadTable)
}

/// Finds the table with signature `sig` (e.g. `b"APIC"` for the MADT) via
/// the RSDP at `rsdp`, preferring the XSDT when there is one.
pub fn find_table<'a>(
    mem: &impl PhysRead<'a>,
    rsdp: u64,
    sig: &[u8; 4],
) -> Result<&'a [u8], AcpiError> {
    let r = mem.read(rsdp, 20).ok_or(AcpiError::BadRsdp)?;
    if &r[..8] != b"RSD PTR " || !checksum_ok(r) {
        return Err(AcpiError::BadRsdp);
    }
    let revision = r[15];
    let (root, entry_size) = if revision >= 2 {
        let r2 = mem.read(rsdp, 36).ok_or(AcpiError::BadRsdp)?;
        if !checksum_ok(r2) {
            return Err(AcpiError::BadRsdp);
        }
        (u64_at(r2, 24).ok_or(AcpiError::BadRsdp)?, 8)
    } else {
        (u64::from(u32_at(r, 16).ok_or(AcpiError::BadRsdp)?), 4)
    };
    let root = table(mem, root)?;
    for entry in root[HEADER..].chunks_exact(entry_size) {
        let phys = if entry_size == 8 {
            u64_at(entry, 0)
        } else {
            u32_at(entry, 0).map(u64::from)
        }
        .ok_or(AcpiError::BadTable)?;
        let Some(header) = mem.read(phys, 4) else {
            continue;
        };
        if header == sig {
            return table(mem, phys);
        }
    }
    Err(AcpiError::NotFound)
}

/// A processor listed in the MADT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Processor {
    /// Its local APIC ID.
    pub apic_id: u32,
    /// Enabled now (else only "online capable": may be hot-added later).
    pub enabled: bool,
}

/// Facts from the MADT.
#[derive(Clone, Copy, Debug)]
pub struct Madt<'a> {
    bytes: &'a [u8],
}

impl<'a> Madt<'a> {
    /// Interprets a table found by [`find_table`] with signature `APIC`.
    pub fn new(bytes: &'a [u8]) -> Result<Self, AcpiError> {
        if bytes.len() < HEADER + 8 || &bytes[..4] != b"APIC" {
            return Err(AcpiError::BadTable);
        }
        Ok(Self { bytes })
    }

    /// Physical address of the local APIC registers.
    pub fn lapic_address(&self) -> u64 {
        u32_at(self.bytes, HEADER).map_or(0xFEE0_0000, u64::from)
    }

    /// Processors (local APIC and local x2APIC entries) that are enabled or
    /// can be brought online, in table order.
    pub fn processors(&self) -> impl Iterator<Item = Processor> + 'a {
        let mut rest = &self.bytes[HEADER + 8..];
        core::iter::from_fn(move || {
            loop {
                let (&kind, &len) = (rest.first()?, rest.get(1)?);
                let len = usize::from(len);
                if len < 2 || len > rest.len() {
                    return None;
                }
                let (entry, tail) = rest.split_at(len);
                rest = tail;
                let found = match kind {
                    // Processor Local APIC: uid u8, apic id u8, flags u32.
                    0 if len >= 8 => Some((u32::from(entry[3]), u32_at(entry, 4)?)),
                    // Processor Local x2APIC: reserved u16, x2apic id u32, flags u32, uid u32.
                    9 if len >= 16 => Some((u32_at(entry, 4)?, u32_at(entry, 8)?)),
                    _ => None,
                };
                if let Some((apic_id, flags)) = found {
                    let enabled = flags & 1 != 0;
                    let online_capable = flags & 2 != 0;
                    if enabled || online_capable {
                        return Some(Processor { apic_id, enabled });
                    }
                }
            }
        })
    }
}
