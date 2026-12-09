//! Display modes from an EDID base block (VESA E-EDID 1.4, the first 128
//! bytes): the detailed timing descriptors, the established timings and
//! the standard timings, each as a size and a refresh rate. Extension
//! blocks and the "established timings III" descriptor are not read.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;

/// A display mode: size in pixels, refresh rate in millihertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

impl Mode {
    pub const fn new(width: u32, height: u32, hz: u32) -> Self {
        Mode {
            width,
            height,
            refresh_mhz: hz * 1000,
        }
    }
}

/// What the block says: the preferred mode (the first detailed timing) and
/// every mode it lists, largest first, without repeats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edid {
    pub preferred: Option<Mode>,
    pub modes: Vec<Mode>,
}

const HEADER: [u8; 8] = [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0];

/// Established timings I and II (bytes 35 and 36, bit 7 first).
const ESTABLISHED: [(u32, u32, u32); 16] = [
    (720, 400, 70),
    (720, 400, 88),
    (640, 480, 60),
    (640, 480, 67),
    (640, 480, 72),
    (640, 480, 75),
    (800, 600, 56),
    (800, 600, 60),
    (800, 600, 72),
    (800, 600, 75),
    (832, 624, 75),
    (1024, 768, 87),
    (1024, 768, 60),
    (1024, 768, 70),
    (1024, 768, 75),
    (1280, 1024, 75),
];

/// Reads a 128-byte base block; `None` if it is not one (header or
/// checksum wrong).
pub fn parse(block: &[u8]) -> Option<Edid> {
    let b = block.get(..128)?;
    if b[..8] != HEADER || b.iter().fold(0u8, |s, &x| s.wrapping_add(x)) != 0 {
        return None;
    }
    let mut out = Edid::default();
    for d in (54..126).step_by(18) {
        if let Some(m) = detailed(&b[d..d + 18]) {
            out.preferred.get_or_insert(m);
            out.modes.push(m);
        }
    }
    let bits = u16::from_be_bytes([b[35], b[36]]);
    for (i, &(w, h, hz)) in ESTABLISHED.iter().enumerate() {
        if bits & (0x8000 >> i) != 0 {
            out.modes.push(Mode::new(w, h, hz));
        }
    }
    if b[37] & 0x80 != 0 {
        out.modes.push(Mode::new(1152, 870, 75));
    }
    for s in (38..54).step_by(2) {
        if let Some(m) = standard(b[s], b[s + 1], b[18], b[19]) {
            out.modes.push(m);
        }
    }
    out.modes.sort_unstable_by(|a, b| b.cmp(a));
    out.modes.dedup();
    Some(out)
}

/// A detailed timing descriptor (pixel clock not 0).
fn detailed(d: &[u8]) -> Option<Mode> {
    let clock_10khz = u64::from(u16::from_le_bytes([d[0], d[1]]));
    if clock_10khz == 0 {
        return None;
    }
    let hactive = u32::from(d[2]) | u32::from(d[4] >> 4) << 8;
    let hblank = u32::from(d[3]) | u32::from(d[4] & 0xF) << 8;
    let vactive = u32::from(d[5]) | u32::from(d[7] >> 4) << 8;
    let vblank = u32::from(d[6]) | u32::from(d[7] & 0xF) << 8;
    let total = u64::from(hactive + hblank) * u64::from(vactive + vblank);
    if hactive == 0 || vactive == 0 || total == 0 {
        return None;
    }
    // Hz × 1000 = clock (Hz) × 1000 / total, rounded.
    let mhz = (clock_10khz * 10_000 * 1000 + total / 2) / total;
    Some(Mode {
        width: hactive,
        height: vactive,
        refresh_mhz: mhz as u32,
    })
}

/// A standard timing (two bytes); aspect code 0 is 16:10 from EDID 1.3 on
/// and 1:1 before.
fn standard(a: u8, b: u8, version: u8, revision: u8) -> Option<Mode> {
    if (a, b) == (1, 1) || a == 0 {
        return None;
    }
    let width = (u32::from(a) + 31) * 8;
    let height = match b >> 6 {
        0 if (version, revision) < (1, 3) => width,
        0 => width * 10 / 16,
        1 => width * 3 / 4,
        2 => width * 4 / 5,
        _ => width * 9 / 16,
    };
    Some(Mode::new(width, height, u32::from(b & 0x3F) + 60))
}

#[cfg(test)]
mod tests;
