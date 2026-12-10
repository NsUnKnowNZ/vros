//! PNG pictures (the PNG specification, third edition): every colour
//! type and bit depth, palettes, transparency by `tRNS`, interlaced or
//! not. Sixteen-bit samples keep their high byte. Colour is not corrected
//! for `gAMA` or profiles, and of an animated PNG the still picture is
//! read.

use alloc::vec;
use alloc::vec::Vec;

use crate::inflate::{Adler, Inflater, crc32, zlib_header};
use crate::{Error, Image};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Output is forgotten once this much of it has been read.
const FORGET: usize = 1 << 20;

#[derive(Clone, Copy)]
struct Head {
    width: usize,
    height: usize,
    depth: u8,
    colour: u8,
    interlaced: bool,
}

impl Head {
    fn read(body: &[u8]) -> Result<Head, Error> {
        let &[
            w0,
            w1,
            w2,
            w3,
            h0,
            h1,
            h2,
            h3,
            depth,
            colour,
            pack,
            filter,
            lace,
        ] = body
        else {
            return Err(Error::Damaged("PNG: a header of the wrong length"));
        };
        let width = u32::from_be_bytes([w0, w1, w2, w3]);
        let height = u32::from_be_bytes([h0, h1, h2, h3]);
        if width == 0 || height == 0 || width > 0x7FFF_FFFF || height > 0x7FFF_FFFF {
            return Err(Error::Damaged("PNG: a size that cannot be"));
        }
        let fits = match colour {
            0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
            3 => matches!(depth, 1 | 2 | 4 | 8),
            2 | 4 | 6 => matches!(depth, 8 | 16),
            _ => false,
        };
        if !fits {
            return Err(Error::Damaged(
                "PNG: a colour type and depth that do not go together",
            ));
        }
        if pack != 0 || filter != 0 || lace > 1 {
            return Err(Error::Damaged("PNG: packed in a way that does not exist"));
        }
        Ok(Head {
            width: width as usize,
            height: height as usize,
            depth,
            colour,
            interlaced: lace == 1,
        })
    }

    /// Bits in one pixel as stored.
    fn bits(&self) -> usize {
        let samples = match self.colour {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        };
        samples * usize::from(self.depth)
    }
}

/// The rows as they come out of the zlib stream.
struct Rows<'a> {
    inf: Inflater<'a>,
    at: usize,
    adler: Adler,
}

impl Rows<'_> {
    /// The next row's filter byte, its `row.len()` bytes copied to `row`.
    fn next(&mut self, row: &mut [u8]) -> Result<u8, Error> {
        let end = self.at + 1 + row.len();
        self.inf.more(end)?;
        let bytes = self.inf.out().get(self.at..end).ok_or(Error::Short)?;
        self.adler.update(bytes);
        let filter = bytes[0];
        row.copy_from_slice(&bytes[1..]);
        self.at = end;
        if self.at >= FORGET {
            self.at -= self.inf.forget(self.at);
        }
        Ok(filter)
    }
}

/// Undoes a row's filter in place. `prev` is the row above (zeros for
/// the first), `step` the bytes in a pixel (at least one).
fn unfilter(filter: u8, row: &mut [u8], prev: &[u8], step: usize) -> Result<(), Error> {
    match (filter, step) {
        (0, _) => {}
        (2, _) => {
            for (r, &up) in row.iter_mut().zip(prev) {
                *r = r.wrapping_add(up);
            }
        }
        (1 | 3 | 4, 1) => by_pixel::<1>(filter, row, prev),
        (1 | 3 | 4, 2) => by_pixel::<2>(filter, row, prev),
        (1 | 3 | 4, 3) => by_pixel::<3>(filter, row, prev),
        (1 | 3 | 4, 4) => by_pixel::<4>(filter, row, prev),
        (1 | 3 | 4, 6) => by_pixel::<6>(filter, row, prev),
        (1 | 3 | 4, _) => by_pixel::<8>(filter, row, prev),
        _ => return Err(Error::Damaged("PNG: a row filter that does not exist")),
    }
    Ok(())
}

/// The three filters that look at the pixel to the left (1 the left
/// one, 3 the mean of left and above, 4 Paeth's guess from left, above
/// and above-left), a pixel of `N` bytes at a time: the bytes of one
/// pixel do not depend on each other, which lets them be worked
/// together.
fn by_pixel<const N: usize>(filter: u8, row: &mut [u8], prev: &[u8]) {
    let (mut left, mut corner) = ([0u8; N], [0u8; N]);
    for (px, above) in row
        .as_chunks_mut::<N>()
        .0
        .iter_mut()
        .zip(prev.as_chunks::<N>().0)
    {
        for (((p, &a), &b), &c) in px.iter_mut().zip(&left).zip(above).zip(&corner) {
            *p = p.wrapping_add(match filter {
                1 => a,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                _ => {
                    let (a, b, c) = (i16::from(a), i16::from(b), i16::from(c));
                    let guess = a + b - c;
                    let (pa, pb, pc) = ((guess - a).abs(), (guess - b).abs(), (guess - c).abs());
                    if pa <= pb && pa <= pc {
                        a as u8
                    } else if pb <= pc {
                        b as u8
                    } else {
                        c as u8
                    }
                }
            });
        }
        (left, corner) = (*px, *above);
    }
}

fn pixel(r: u8, g: u8, b: u8, a: u8) -> u32 {
    u32::from(a) << 24 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

/// What turns stored samples into pixels.
struct Paint {
    head: Head,
    /// For palette pictures: each index's pixel.
    palette: [u32; 256],
    /// For grey and colour pictures: the one sample value (grey) or three
    /// (red, green, blue) that mean "see through".
    key: Option<[u16; 3]>,
}

impl Paint {
    /// Puts one unfiltered row into `dst`, a pixel for each place it
    /// gives.
    fn row<'p>(&self, row: &[u8], dst: impl Iterator<Item = &'p mut u32>) {
        let depth = usize::from(self.head.depth);
        let grey = |g: u8, raw: u16| {
            let a = if self.key.is_some_and(|k| k[0] == raw) {
                0
            } else {
                255
            };
            pixel(g, g, g, a)
        };
        let colour = |r: u8, g: u8, b: u8, raw: [u16; 3]| {
            let a = if self.key == Some(raw) { 0 } else { 255 };
            pixel(r, g, b, a)
        };
        let wide = |s: &[u8], i: usize| u16::from_be_bytes([s[i], s[i + 1]]);
        match (self.head.colour, depth) {
            (0, 8) => {
                for (d, &g) in dst.zip(row) {
                    *d = grey(g, u16::from(g));
                }
            }
            (0, 16) => {
                for (d, s) in dst.zip(row.as_chunks::<2>().0) {
                    *d = grey(s[0], wide(s, 0));
                }
            }
            (3, 8) => {
                for (d, &i) in dst.zip(row) {
                    *d = self.palette[usize::from(i)];
                }
            }
            (0 | 3, _) => {
                // Samples of one, two or four bits, the first in the high
                // bits of its byte.
                let mask = (1u8 << depth) - 1;
                let scale = 255 / mask;
                for (i, d) in dst.enumerate() {
                    let bit = i * depth;
                    let v = row[bit >> 3] >> (8 - depth - (bit & 7)) & mask;
                    *d = if self.head.colour == 3 {
                        self.palette[usize::from(v)]
                    } else {
                        grey(v * scale, u16::from(v))
                    };
                }
            }
            (2, 8) => {
                for (d, s) in dst.zip(row.as_chunks::<3>().0) {
                    *d = colour(s[0], s[1], s[2], [s[0].into(), s[1].into(), s[2].into()]);
                }
            }
            (2, _) => {
                for (d, s) in dst.zip(row.as_chunks::<6>().0) {
                    *d = colour(s[0], s[2], s[4], [wide(s, 0), wide(s, 2), wide(s, 4)]);
                }
            }
            (4, 8) => {
                for (d, s) in dst.zip(row.as_chunks::<2>().0) {
                    *d = pixel(s[0], s[0], s[0], s[1]);
                }
            }
            (4, _) => {
                for (d, s) in dst.zip(row.as_chunks::<4>().0) {
                    *d = pixel(s[0], s[0], s[0], s[2]);
                }
            }
            (_, 8) => {
                for (d, s) in dst.zip(row.as_chunks::<4>().0) {
                    *d = pixel(s[0], s[1], s[2], s[3]);
                }
            }
            _ => {
                for (d, s) in dst.zip(row.as_chunks::<8>().0) {
                    *d = pixel(s[0], s[2], s[4], s[6]);
                }
            }
        }
    }
}

/// The seven passes of an interlaced picture: where each starts and how
/// far apart its pixels are, across and down.
const PASSES: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// The width and height a PNG says it has, from its first bytes.
pub fn size(data: &[u8]) -> Option<(u32, u32)> {
    let rest = data.strip_prefix(&SIGNATURE)?;
    let w = rest.get(8..12)?;
    let h = rest.get(12..16)?;
    Some((
        u32::from_be_bytes([w[0], w[1], w[2], w[3]]),
        u32::from_be_bytes([h[0], h[1], h[2], h[3]]),
    ))
}

/// Reads a PNG picture of at most `max_pixels` pixels.
pub fn decode(data: &[u8], max_pixels: u64) -> Result<Image, Error> {
    let rest = data
        .strip_prefix(&SIGNATURE)
        .ok_or(Error::Damaged("PNG: not a PNG"))?;
    let mut at = 0;
    let mut head: Option<Head> = None;
    let mut colours = [[0u8; 3]; 256];
    let mut alphas = [255u8; 256];
    let mut key = None;
    let mut clear = false;
    let mut packed: Vec<&[u8]> = Vec::new();
    // The parts: a length, a name, the body, a CRC over name and body.
    while let Some(h) = rest.get(at..).and_then(|r| r.first_chunk::<8>()) {
        let len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let name = [h[4], h[5], h[6], h[7]];
        if &name == b"IEND" {
            break;
        }
        let body = rest
            .get(at + 8..)
            .and_then(|r| r.get(..len))
            .ok_or(Error::Short)?;
        let sum = rest
            .get(at + 8 + len..)
            .and_then(|r| r.first_chunk::<4>())
            .ok_or(Error::Short)?;
        at += 12 + len;
        if !matches!(&name, b"IHDR" | b"PLTE" | b"tRNS" | b"IDAT") {
            continue;
        }
        if crc32(crc32(0, &name), body) != u32::from_be_bytes(*sum) {
            return Err(Error::Damaged("PNG: a part does not match its checksum"));
        }
        if &name == b"IHDR" {
            if head.is_some() {
                return Err(Error::Damaged("PNG: two headers"));
            }
            let h = Head::read(body)?;
            if h.width as u64 * h.height as u64 > max_pixels {
                return Err(Error::TooLarge);
            }
            head = Some(h);
            continue;
        }
        let h = head.ok_or(Error::Damaged("PNG: does not start with its header"))?;
        match &name {
            b"PLTE" => {
                let (entries, odd) = body.as_chunks::<3>();
                if entries.len() > 256 || !odd.is_empty() {
                    return Err(Error::Damaged("PNG: a palette of the wrong length"));
                }
                colours[..entries.len()].copy_from_slice(entries);
            }
            b"tRNS" => {
                let be = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
                match (h.colour, body.len()) {
                    (0, 2) => key = Some([be(0); 3]),
                    (2, 6) => key = Some([be(0), be(2), be(4)]),
                    (3, n) if n <= 256 => alphas[..n].copy_from_slice(body),
                    _ => return Err(Error::Damaged("PNG: transparency of the wrong length")),
                }
                clear = true;
            }
            _ => packed.push(body),
        }
    }
    let head = head.ok_or(Error::Short)?;
    let joined;
    let packed = match packed[..] {
        [] => return Err(Error::Short),
        [one] => one,
        _ => {
            joined = packed.concat();
            &joined[..]
        }
    };
    let (z, deflate) = packed.split_first_chunk::<2>().ok_or(Error::Short)?;
    zlib_header(*z)?;

    let mut paint = Paint {
        head,
        palette: [0xFF00_0000; 256],
        key,
    };
    for (p, (c, &a)) in paint.palette.iter_mut().zip(colours.iter().zip(&alphas)) {
        *p = pixel(c[0], c[1], c[2], a);
    }
    let mut rows = Rows {
        inf: Inflater::new(deflate),
        at: 0,
        adler: Adler::new(),
    };
    let (w, h) = (head.width, head.height);
    let bits = head.bits();
    let step = bits.div_ceil(8);
    let mut pixels = vec![0u32; w * h];
    let mut row = vec![0u8; (w * bits).div_ceil(8)];
    let mut prev = row.clone();
    let passes: &[(usize, usize, usize, usize)] = if head.interlaced {
        &PASSES
    } else {
        &[(0, 0, 1, 1)]
    };
    for &(x0, y0, dx, dy) in passes {
        if x0 >= w || y0 >= h {
            continue;
        }
        let across = (w - x0).div_ceil(dx);
        let bytes = (across * bits).div_ceil(8);
        prev[..bytes].fill(0);
        for y in (y0..h).step_by(dy) {
            let filter = rows.next(&mut row[..bytes])?;
            unfilter(filter, &mut row[..bytes], &prev[..bytes], step)?;
            let line = &mut pixels[y * w..(y + 1) * w];
            paint.row(&row[..bytes], line.iter_mut().skip(x0).step_by(dx));
            core::mem::swap(&mut row, &mut prev);
        }
    }
    // When the stream ends right after the last row and has its checksum,
    // the checksum must be right; a stream that is cut or goes on is let
    // through, since every pixel is there.
    if let Ok(true) = rows.inf.more(rows.at + 1)
        && rows.inf.out().len() == rows.at
        && let Some(sum) = deflate
            .get(rows.inf.used()..)
            .and_then(|r| r.first_chunk::<4>())
        && u32::from_be_bytes(*sum) != rows.adler.sum()
    {
        return Err(Error::Damaged(
            "PNG: the pixels do not match their checksum",
        ));
    }
    let opaque = !(clear || matches!(head.colour, 4 | 6)) || pixels.iter().all(|p| p >> 24 == 255);
    Ok(Image {
        width: w as u32,
        height: h as u32,
        pixels,
        opaque,
    })
}
