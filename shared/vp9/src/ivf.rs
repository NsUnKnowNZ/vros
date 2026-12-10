//! IVF: the plain file format the reference tools keep a VP9 stream in
//! (a 32-byte header, then each chunk behind its length and time). VROS
//! plays WebM; this is for the tests and the tools that compare decoders.

use alloc::vec::Vec;

/// The chunks of an IVF file in order; `None` if it is not one. A last
/// chunk cut short is left out.
pub fn chunks(file: &[u8]) -> Option<Vec<&[u8]>> {
    if file.len() < 32 || &file[..4] != b"DKIF" {
        return None;
    }
    let mut at = usize::from(u16::from_le_bytes([file[6], file[7]]));
    let mut out = Vec::new();
    while let Some(head) = file.get(at..at + 12) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        at += 12;
        let Some(chunk) = file.get(at..at + size) else {
            break;
        };
        out.push(chunk);
        at += size;
    }
    Some(out)
}

/// An IVF file of `chunks`, one every thirtieth of a second, for a
/// picture of `width` x `height`.
pub fn write(width: usize, height: usize, chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"DKIF");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"VP90");
    out.extend_from_slice(&(width as u16).to_le_bytes());
    out.extend_from_slice(&(height as u16).to_le_bytes());
    out.extend_from_slice(&30u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for (i, chunk) in chunks.iter().enumerate() {
        out.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&(i as u64).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}
