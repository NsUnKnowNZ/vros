//! A minimal ACPI table reader (ARCHITECTURE.md §8.1): finds tables through
//! the RSDP; reads the MADT (processors, I/O APICs, interrupt overrides), the
//! MCFG (PCIe ECAM windows) and the DMAR (VT-d remapping units).
//!
//! Physical memory is reached through a caller-supplied function that
//! returns the bytes at a physical address, so this crate needs no `unsafe`.
//! Every table's length and checksum are checked; malformed tables yield an
//! error, never undefined behaviour.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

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

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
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

    /// Interrupt controller structures as (type, bytes), in table order.
    fn entries(&self) -> impl Iterator<Item = (u8, &'a [u8])> + 'a {
        let mut rest = &self.bytes[HEADER + 8..];
        core::iter::from_fn(move || {
            let (&kind, &len) = (rest.first()?, rest.get(1)?);
            let len = usize::from(len);
            if len < 2 || len > rest.len() {
                return None;
            }
            let (entry, tail) = rest.split_at(len);
            rest = tail;
            Some((kind, entry))
        })
    }

    /// The I/O APICs, in table order.
    pub fn io_apics(&self) -> impl Iterator<Item = IoApic> + 'a {
        // I/O APIC: id u8, reserved u8, address u32, GSI base u32.
        self.entries()
            .filter(|&(kind, e)| kind == 1 && e.len() >= 12)
            .map(|(_, e)| IoApic {
                id: e[2],
                address: u64::from(u32_at(e, 4).unwrap_or(0)),
                gsi_base: u32_at(e, 8).unwrap_or(0),
            })
    }

    /// Where ISA interrupt `irq` arrives: its global system interrupt and
    /// polarity/trigger flags (identity mapping, flags 0, if no override).
    pub fn isa_irq(&self, irq: u8) -> IsaIrq {
        self.entries()
            .find_map(|(kind, e)| {
                // Interrupt Source Override: bus u8, source u8, GSI u32, flags u16.
                (kind == 2 && e.len() >= 10 && e[2] == 0 && e[3] == irq).then(|| IsaIrq {
                    gsi: u32_at(e, 4).unwrap_or(u32::from(irq)),
                    flags: u16_at(e, 8).unwrap_or(0),
                })
            })
            .unwrap_or(IsaIrq {
                gsi: u32::from(irq),
                flags: 0,
            })
    }
}

/// An I/O APIC listed in the MADT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoApic {
    /// Its APIC ID.
    pub id: u8,
    /// Physical address of its registers.
    pub address: u64,
    /// First global system interrupt it handles.
    pub gsi_base: u32,
}

/// Where an ISA IRQ is routed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsaIrq {
    /// Global system interrupt.
    pub gsi: u32,
    /// MPS INTI flags: bits 0-1 polarity (0 = bus default, 1 = high, 3 =
    /// low), bits 2-3 trigger mode (0 = bus default, 1 = edge, 3 = level).
    pub flags: u16,
}

/// A PCIe enhanced configuration (ECAM) window from the MCFG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ecam {
    /// Physical address bus 0's configuration space would have: bus `b`
    /// starts at `base + (b << 20)` (only buses `start_bus..=end_bus` are
    /// decoded).
    pub base: u64,
    /// PCI segment group.
    pub segment: u16,
    /// First bus decoded.
    pub start_bus: u8,
    /// Last bus decoded.
    pub end_bus: u8,
}

impl Ecam {
    /// Physical address of the first decoded bus's configuration space.
    pub fn first_bus_address(&self) -> u64 {
        self.base + (u64::from(self.start_bus) << 20)
    }

    /// Bytes of configuration space the window decodes.
    pub fn len(&self) -> u64 {
        (u64::from(self.end_bus.saturating_sub(self.start_bus)) + 1) << 20
    }

    /// Never true: a window decodes at least one bus.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Physical address of the 4 KiB configuration space of a function, if
    /// its bus is in this window.
    pub fn function_address(&self, bus: u8, device: u8, function: u8) -> Option<u64> {
        if bus < self.start_bus || bus > self.end_bus || device >= 32 || function >= 8 {
            return None;
        }
        let offset =
            (u64::from(bus) << 20) | (u64::from(device) << 15) | (u64::from(function) << 12);
        Some(self.base + offset)
    }
}

/// The ECAM windows of an MCFG table (signature `MCFG`).
pub fn mcfg(bytes: &[u8]) -> Result<impl Iterator<Item = Ecam> + '_, AcpiError> {
    if bytes.len() < HEADER + 8 || &bytes[..4] != b"MCFG" {
        return Err(AcpiError::BadTable);
    }
    // Header, 8 reserved bytes, then 16-byte allocation entries.
    Ok(bytes[HEADER + 8..]
        .as_chunks::<16>()
        .0
        .iter()
        .map(|e| Ecam {
            base: u64_at(e, 0).unwrap_or(0),
            segment: u16_at(e, 8).unwrap_or(0),
            start_bus: e[10],
            end_bus: e[11],
        }))
}

/// A DMA remapping hardware unit (DRHD) from the DMAR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemappingUnit {
    /// Physical address of its register block.
    pub base: u64,
    /// PCI segment it serves.
    pub segment: u16,
    /// Serves every device of the segment not claimed by another unit.
    pub include_all: bool,
}

/// A reserved memory region (RMRR) that firmware-owned DMA may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReservedRegion {
    /// PCI segment.
    pub segment: u16,
    /// First byte.
    pub base: u64,
    /// Last byte (inclusive).
    pub limit: u64,
}

/// Facts from the DMAR table.
#[derive(Clone, Copy, Debug)]
pub struct Dmar<'a> {
    bytes: &'a [u8],
}

impl<'a> Dmar<'a> {
    /// Interprets a table with signature `DMAR`.
    pub fn new(bytes: &'a [u8]) -> Result<Self, AcpiError> {
        if bytes.len() < HEADER + 12 || &bytes[..4] != b"DMAR" {
            return Err(AcpiError::BadTable);
        }
        Ok(Self { bytes })
    }

    /// Host address width: DMA addresses have this many bits.
    pub fn address_width(&self) -> u8 {
        self.bytes[HEADER] + 1
    }

    /// Whether the platform asks for interrupt remapping (flag bit 0).
    pub fn intr_remap(&self) -> bool {
        self.bytes[HEADER + 1] & 1 != 0
    }

    /// Remapping structures as (type, bytes).
    fn structures(&self) -> impl Iterator<Item = (u16, &'a [u8])> + 'a {
        let mut rest = &self.bytes[HEADER + 12..];
        core::iter::from_fn(move || {
            let kind = u16_at(rest, 0)?;
            let len = usize::from(u16_at(rest, 2)?);
            if len < 4 || len > rest.len() {
                return None;
            }
            let (s, tail) = rest.split_at(len);
            rest = tail;
            Some((kind, s))
        })
    }

    /// The remapping units, in table order.
    pub fn units(&self) -> impl Iterator<Item = RemappingUnit> + 'a {
        // DRHD: flags u8, size u8, segment u16, register base u64.
        self.structures()
            .filter(|&(kind, s)| kind == 0 && s.len() >= 16)
            .map(|(_, s)| RemappingUnit {
                base: u64_at(s, 8).unwrap_or(0),
                segment: u16_at(s, 6).unwrap_or(0),
                include_all: s[4] & 1 != 0,
            })
    }

    /// The reserved memory regions, in table order.
    pub fn reserved_regions(&self) -> impl Iterator<Item = ReservedRegion> + 'a {
        // RMRR: reserved u16, segment u16, base u64, limit u64.
        self.structures()
            .filter(|&(kind, s)| kind == 1 && s.len() >= 24)
            .map(|(_, s)| ReservedRegion {
                segment: u16_at(s, 6).unwrap_or(0),
                base: u64_at(s, 8).unwrap_or(0),
                limit: u64_at(s, 16).unwrap_or(0),
            })
    }
}
