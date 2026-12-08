//! The data disk every test run attaches as a virtio-blk device (M4): 256 MiB
//! of known bytes, so a driver's reads can be checked against a hash the
//! harness computed.
//!
//! Each 512-byte sector starts with its own number (little-endian `u64`),
//! which makes a misplaced read easy to spot; the rest comes from a
//! splitmix64 stream with a fixed seed. The disk and its BLAKE3 hash are
//! written once to `build/` and reused.

use crate::{Result, root};
use std::io::Write;
use std::path::PathBuf;

/// Size of the data disk.
pub const SIZE: u64 = 256 << 20;
const SECTOR: usize = 512;
const SEED: u64 = 0x5652_4f53_4d34_0001; // "VROSM4", 1

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The data disk and its BLAKE3 hash (hex), made if missing.
pub fn data_disk() -> Result<(PathBuf, String)> {
    let dir = root().join("build");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create build/: {e}"))?;
    let path = dir.join("data.img");
    let hash_path = dir.join("data.img.blake3");
    let fresh = std::fs::metadata(&path).is_ok_and(|m| m.len() == SIZE);
    if fresh && let Ok(hash) = std::fs::read_to_string(&hash_path) {
        return Ok((path, hash.trim().to_string()));
    }
    let mut file = std::io::BufWriter::new(
        std::fs::File::create(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?,
    );
    let mut hasher = vros_blake3::Hasher::new();
    let mut state = SEED;
    let mut chunk = vec![0u8; 1 << 20];
    for c in 0..SIZE as usize / chunk.len() {
        for (s, sector) in chunk.as_chunks_mut::<SECTOR>().0.iter_mut().enumerate() {
            let lba = (c * (1 << 20) / SECTOR + s) as u64;
            sector[..8].copy_from_slice(&lba.to_le_bytes());
            for word in sector[8..].as_chunks_mut::<8>().0 {
                word.copy_from_slice(&splitmix(&mut state).to_le_bytes());
            }
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    file.flush()
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let hash: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::write(&hash_path, format!("{hash}\n"))
        .map_err(|e| format!("cannot write {}: {e}", hash_path.display()))?;
    Ok((path, hash))
}
