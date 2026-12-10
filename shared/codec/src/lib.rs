//! VROS's own decoders (docs/plans/browser.md, stage B2).
//!
//! - [`inflate`]: deflate data (RFC 1951) and its two wrappers, zlib
//!   (RFC 1950) and gzip (RFC 1952), with their checksums.
//! - [`png`]: PNG pictures, every colour type and bit depth, interlaced
//!   or not.
//! - [`jpeg`]: JPEG pictures, baseline and progressive.
//!
//! Every decoder takes a limit from its caller (bytes out, or pixels) and
//! answers [`Error`] instead of panicking, whatever the bytes are: the
//! callers are `web` and `view`, which read files from anywhere.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;

pub mod inflate;
pub mod jpeg;
pub mod png;

#[cfg(test)]
mod tests;

/// Why a decoder stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The bytes do not follow the format; the text says what was wrong.
    Damaged(&'static str),
    /// The data ends before the format says it does.
    Short,
    /// More would come out than the caller allowed.
    TooLarge,
    /// A part of the format this decoder does not read.
    Unsupported(&'static str),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Error::Damaged(what) => write!(f, "damaged: {what}"),
            Error::Short => f.write_str("cut short"),
            Error::TooLarge => f.write_str("too large"),
            Error::Unsupported(what) => write!(f, "not read here: {what}"),
        }
    }
}

/// A decoded picture.
pub struct Image {
    pub width: u32,
    pub height: u32,
    /// 0xAARRGGBB, `width` per row, colour not multiplied by alpha.
    pub pixels: Vec<u32>,
    /// Every pixel has alpha 255.
    pub opaque: bool,
}

impl Image {
    /// Multiplies each colour by its alpha, as a canvas wants it.
    pub fn premultiply(&mut self) {
        if self.opaque {
            return;
        }
        for p in &mut self.pixels {
            let a = *p >> 24;
            if a != 255 {
                let m = |c: u32| ((c & 255) * a + 127) / 255;
                *p = a << 24 | m(*p >> 16) << 16 | m(*p >> 8) << 8 | m(*p);
            }
        }
    }

    /// The pixels as bytes: red, green, blue, alpha.
    pub fn rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for p in &self.pixels {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8]);
        }
        out
    }
}

/// Reads a PNG or JPEG picture, told apart by its first bytes. `None`
/// when it starts like neither.
pub fn picture(data: &[u8], max_pixels: u64) -> Option<Result<Image, Error>> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some(png::decode(data, max_pixels)),
        [0xFF, 0xD8, ..] => Some(jpeg::decode(data, max_pixels)),
        _ => None,
    }
}
