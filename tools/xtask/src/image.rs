//! A GPT disk with one FAT32 EFI system partition, built byte-for-byte
//! deterministically: fixed GUIDs, fixed volume id, and FAT timestamps of
//! 1980-01-01 (fatfs without its clock feature).

use crate::Result;
use std::io::{Cursor, Write};

const SECTOR: usize = 512;
/// Whole disk: 64 MiB.
const DISK_SECTORS: usize = 64 * 1024 * 1024 / SECTOR;
const PART_START: usize = 2048;
const ENTRIES: usize = 128;
const ENTRY_SIZE: usize = 128;
const ENTRY_SECTORS: usize = ENTRIES * ENTRY_SIZE / SECTOR;

/// EFI system partition type GUID C12A7328-F81F-11D2-BA4B-00A0C93EC93B, in GPT byte order.
const ESP_TYPE: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];
/// Fixed identifiers so every build is identical ("VROS" + counters).
const DISK_GUID: [u8; 16] = *b"VROS-disk-guid-1";
const PART_GUID: [u8; 16] = *b"VROS-esp-guid--1";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn fat32(files: &[(&str, Vec<u8>)], sectors: usize) -> Result<Vec<u8>> {
    let io = |e: std::io::Error| format!("building the FAT32 partition: {e}");
    let mut part = Cursor::new(vec![0u8; sectors * SECTOR]);
    fatfs::format_volume(
        &mut part,
        fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(512)
            .volume_id(0x5652_4F53)
            .volume_label(*b"VROS ESP   "),
    )
    .map_err(io)?;
    {
        let fs = fatfs::FileSystem::new(
            &mut part,
            fatfs::FsOptions::new().update_accessed_date(false),
        )
        .map_err(io)?;
        for (path, data) in files {
            let root = fs.root_dir();
            let mut dir = root.clone();
            let parts: Vec<&str> = path.split('/').collect();
            for name in &parts[..parts.len() - 1] {
                dir = match dir.open_dir(name) {
                    Ok(d) => d,
                    Err(_) => dir.create_dir(name).map_err(io)?,
                };
            }
            let mut file = dir.create_file(parts[parts.len() - 1]).map_err(io)?;
            file.truncate().map_err(io)?;
            file.write_all(data).map_err(io)?;
            file.flush().map_err(io)?;
        }
        fs.unmount().map_err(io)?;
    }
    Ok(part.into_inner())
}

fn header(current: usize, backup: usize, entries_lba: usize, entries_crc: u32) -> [u8; SECTOR] {
    let mut h = [0u8; SECTOR];
    h[0..8].copy_from_slice(b"EFI PART");
    h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    h[12..16].copy_from_slice(&92u32.to_le_bytes());
    h[24..32].copy_from_slice(&(current as u64).to_le_bytes());
    h[32..40].copy_from_slice(&(backup as u64).to_le_bytes());
    h[40..48].copy_from_slice(&((2 + ENTRY_SECTORS) as u64).to_le_bytes());
    h[48..56].copy_from_slice(&((DISK_SECTORS - 2 - ENTRY_SECTORS) as u64).to_le_bytes());
    h[56..72].copy_from_slice(&DISK_GUID);
    h[72..80].copy_from_slice(&(entries_lba as u64).to_le_bytes());
    h[80..84].copy_from_slice(&(ENTRIES as u32).to_le_bytes());
    h[84..88].copy_from_slice(&(ENTRY_SIZE as u32).to_le_bytes());
    h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let crc = crc32(&h[..92]);
    h[16..20].copy_from_slice(&crc.to_le_bytes());
    h
}

/// Builds the whole disk image containing `files` (paths use `/`).
pub fn disk(files: &[(&str, Vec<u8>)]) -> Result<Vec<u8>> {
    let last = DISK_SECTORS - 1;
    let part_end = DISK_SECTORS - 2 - ENTRY_SECTORS; // last usable LBA
    let part_sectors = part_end - PART_START + 1;
    let mut disk = vec![0u8; DISK_SECTORS * SECTOR];

    // Protective MBR.
    let mbr = &mut disk[..SECTOR];
    mbr[446 + 1..446 + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[446 + 4] = 0xEE;
    mbr[446 + 5..446 + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    mbr[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
    mbr[446 + 12..446 + 16].copy_from_slice(&((DISK_SECTORS - 1) as u32).to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    // Partition entries (identical primary and backup copies).
    let mut entries = vec![0u8; ENTRIES * ENTRY_SIZE];
    entries[0..16].copy_from_slice(&ESP_TYPE);
    entries[16..32].copy_from_slice(&PART_GUID);
    entries[32..40].copy_from_slice(&(PART_START as u64).to_le_bytes());
    entries[40..48].copy_from_slice(&(part_end as u64).to_le_bytes());
    for (i, unit) in "EFI system partition".encode_utf16().enumerate() {
        entries[56 + 2 * i..58 + 2 * i].copy_from_slice(&unit.to_le_bytes());
    }
    let entries_crc = crc32(&entries);
    disk[2 * SECTOR..(2 + ENTRY_SECTORS) * SECTOR].copy_from_slice(&entries);
    let backup_entries = last - ENTRY_SECTORS;
    disk[backup_entries * SECTOR..last * SECTOR].copy_from_slice(&entries);
    disk[SECTOR..2 * SECTOR].copy_from_slice(&header(1, last, 2, entries_crc));
    disk[last * SECTOR..].copy_from_slice(&header(last, 1, backup_entries, entries_crc));

    let esp = fat32(files, part_sectors)?;
    disk[PART_START * SECTOR..(part_end + 1) * SECTOR].copy_from_slice(&esp);
    Ok(disk)
}
