//! Host tests with synthetic tables laid out like QEMU's q35 tables.

use super::*;

/// A table with signature `sig`, body `body` and a valid checksum.
fn table_bytes(sig: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut t = Vec::new();
    t.extend_from_slice(sig);
    t.extend_from_slice(&((HEADER + body.len()) as u32).to_le_bytes());
    t.resize(HEADER, 0);
    t.extend_from_slice(body);
    let sum = t.iter().fold(0u8, |s, &x| s.wrapping_add(x));
    t[9] = 0u8.wrapping_sub(sum);
    t
}

fn madt() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&0xFEE0_0000u32.to_le_bytes());
    b.extend_from_slice(&1u32.to_le_bytes());
    // Local APIC: uid 0, id 0, enabled.
    b.extend_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
    // Local APIC: uid 1, id 1, disabled and not online capable.
    b.extend_from_slice(&[0, 8, 1, 1, 0, 0, 0, 0]);
    // I/O APIC: id 0 at 0xFEC00000, GSI base 0.
    b.extend_from_slice(&[1, 12, 0, 0]);
    b.extend_from_slice(&0xFEC0_0000u32.to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    // Override: ISA IRQ 0 -> GSI 2, flags 0.
    b.extend_from_slice(&[2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);
    // Override: ISA IRQ 9 -> GSI 9, active high, level.
    b.extend_from_slice(&[2, 10, 0, 9, 9, 0, 0, 0, 0x0D, 0]);
    table_bytes(b"APIC", &b)
}

#[test]
fn madt_reads_processors_io_apics_and_overrides() {
    let t = madt();
    let m = Madt::new(&t).unwrap();
    assert_eq!(m.lapic_address(), 0xFEE0_0000);
    let cpus: Vec<_> = m.processors().collect();
    assert_eq!(
        cpus,
        [Processor {
            apic_id: 0,
            enabled: true
        }]
    );
    let io: Vec<_> = m.io_apics().collect();
    assert_eq!(
        io,
        [IoApic {
            id: 0,
            address: 0xFEC0_0000,
            gsi_base: 0
        }]
    );
    assert_eq!(m.isa_irq(0), IsaIrq { gsi: 2, flags: 0 });
    assert_eq!(m.isa_irq(9), IsaIrq { gsi: 9, flags: 0xD });
    assert_eq!(m.isa_irq(1), IsaIrq { gsi: 1, flags: 0 });
}

#[test]
fn madt_stops_at_truncated_entry() {
    let mut t = madt();
    // Claim a longer last entry than the table holds.
    let last = t.len() - 10;
    t[last + 1] = 40;
    let m = Madt::new(&t).unwrap();
    assert_eq!(m.isa_irq(9), IsaIrq { gsi: 9, flags: 0 });
    assert_eq!(m.io_apics().count(), 1);
}

#[test]
fn mcfg_reads_windows_and_addresses() {
    let mut b = vec![0u8; 8];
    b.extend_from_slice(&0xB000_0000u64.to_le_bytes());
    b.extend_from_slice(&[0, 0, 0, 0xFF, 0, 0, 0, 0]);
    let t = table_bytes(b"MCFG", &b);
    let windows: Vec<_> = mcfg(&t).unwrap().collect();
    let e = Ecam {
        base: 0xB000_0000,
        segment: 0,
        start_bus: 0,
        end_bus: 0xFF,
    };
    assert_eq!(windows, [e]);
    assert_eq!(e.function_address(0, 0, 0), Some(0xB000_0000));
    assert_eq!(
        e.function_address(1, 2, 3),
        Some(0xB000_0000 + (1 << 20) + (2 << 15) + (3 << 12))
    );
    assert_eq!(e.function_address(0, 32, 0), None);
    assert_eq!(e.function_address(0, 0, 8), None);
    let narrow = Ecam {
        start_bus: 4,
        end_bus: 7,
        ..e
    };
    assert_eq!(narrow.function_address(3, 0, 0), None);
    assert_eq!(
        narrow.function_address(5, 0, 0),
        Some(0xB000_0000 + (5 << 20))
    );
    assert_eq!(narrow.first_bus_address(), 0xB000_0000 + (4 << 20));
    assert_eq!(narrow.len(), 4 << 20);
    assert_eq!(e.len(), 256 << 20);
    assert!(mcfg(&table_bytes(b"APIC", &b)).is_err());
}

fn dmar() -> Vec<u8> {
    // Host address width 39 (stored as 38), flags: interrupt remapping.
    let mut b = vec![38, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    // DRHD: type 0, length 16, flags INCLUDE_PCI_ALL, segment 0, base.
    b.extend_from_slice(&0u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(&[1, 0, 0, 0]);
    b.extend_from_slice(&0xFED9_0000u64.to_le_bytes());
    // RMRR: type 1, length 24, segment 0, base and limit.
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0, 0, 0, 0]);
    b.extend_from_slice(&0x000E_0000u64.to_le_bytes());
    b.extend_from_slice(&0x000F_FFFFu64.to_le_bytes());
    // An unknown structure type is skipped.
    b.extend_from_slice(&7u16.to_le_bytes());
    b.extend_from_slice(&8u16.to_le_bytes());
    b.extend_from_slice(&[0; 4]);
    table_bytes(b"DMAR", &b)
}

#[test]
fn dmar_reads_units_and_reserved_regions() {
    let t = dmar();
    let d = Dmar::new(&t).unwrap();
    assert_eq!(d.address_width(), 39);
    assert!(d.intr_remap());
    let units: Vec<_> = d.units().collect();
    assert_eq!(
        units,
        [RemappingUnit {
            base: 0xFED9_0000,
            segment: 0,
            include_all: true
        }]
    );
    let rmrr: Vec<_> = d.reserved_regions().collect();
    assert_eq!(
        rmrr,
        [ReservedRegion {
            segment: 0,
            base: 0xE_0000,
            limit: 0xF_FFFF
        }]
    );
    assert!(Dmar::new(&t[..HEADER + 4]).is_err());
}

#[test]
fn find_table_via_xsdt_checks_checksums() {
    // Memory: RSDP at 0x1000, XSDT at 0x2000, MADT at 0x3000, DMAR at 0x4000.
    let madt = madt();
    let mut dmar_bad = dmar();
    let mut xsdt_body = Vec::new();
    xsdt_body.extend_from_slice(&0x3000u64.to_le_bytes());
    xsdt_body.extend_from_slice(&0x4000u64.to_le_bytes());
    let xsdt = table_bytes(b"XSDT", &xsdt_body);
    let mut rsdp = vec![0u8; 36];
    rsdp[..8].copy_from_slice(b"RSD PTR ");
    rsdp[15] = 2;
    rsdp[20..24].copy_from_slice(&36u32.to_le_bytes());
    rsdp[24..32].copy_from_slice(&0x2000u64.to_le_bytes());
    let s1 = rsdp[..20].iter().fold(0u8, |s, &x| s.wrapping_add(x));
    rsdp[8] = 0u8.wrapping_sub(s1);
    let s2 = rsdp.iter().fold(0u8, |s, &x| s.wrapping_add(x));
    rsdp[32] = 0u8.wrapping_sub(s2);
    dmar_bad[HEADER + 20] ^= 1;
    let regions = [
        (0x1000u64, &rsdp),
        (0x2000, &xsdt),
        (0x3000, &madt),
        (0x4000, &dmar_bad),
    ];
    let mem = |phys: u64, len: usize| -> Option<&[u8]> {
        let (_, b) = regions.iter().find(|(a, _)| *a == phys)?;
        b.get(..len)
    };
    assert_eq!(find_table(&mem, 0x1000, b"APIC").unwrap(), &madt[..]);
    assert_eq!(find_table(&mem, 0x1000, b"DMAR"), Err(AcpiError::BadTable));
    assert_eq!(find_table(&mem, 0x1000, b"MCFG"), Err(AcpiError::NotFound));
    assert_eq!(find_table(&mem, 0x2000, b"APIC"), Err(AcpiError::BadRsdp));
}
