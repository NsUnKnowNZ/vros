//! Pictures for `view` and `web`: PNG and JPEG through the decoders the
//! tree already has, QOI through `vros-qoi`, and GIF (the first frame)
//! read here. A [`Picture`] is premultiplied 0xAARRGGBB, ready for
//! `Canvas::blit`.

/// A decoded picture.
pub struct Picture {
    pub w: u32,
    pub h: u32,
    /// Premultiplied 0xAARRGGBB, `w` per row.
    pub px: Vec<u32>,
    /// Every pixel has alpha 255.
    pub opaque: bool,
}

/// Most pixels a picture may have (64 megapixels: 256 MiB decoded).
const PIXELS_MAX: u64 = 64 << 20;

fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let m = |c: u8| (u32::from(c) * u32::from(a) + 127) / 255;
    u32::from(a) << 24 | m(r) << 16 | m(g) << 8 | m(b)
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

/// What kind of picture `data` starts like, if one read here.
pub fn kind(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some("PNG"),
        [0xFF, 0xD8, ..] => Some("JPEG"),
        [b'q', b'o', b'i', b'f', ..] => Some("QOI"),
        [b'G', b'I', b'F', b'8', ..] => Some("GIF"),
        _ => None,
    }
}

/// The width and height `data` says it has, read from its first bytes
/// without decoding (to turn a huge picture down before it costs
/// memory). `None` when it does not say, or is not a picture read here.
pub fn size(data: &[u8]) -> Option<(u32, u32)> {
    let be = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let le16 = |at: usize| {
        Some(u32::from(u16::from_le_bytes(
            data.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    match kind(data)? {
        "PNG" => Some((be(16)?, be(20)?)),
        "QOI" => Some((be(4)?, be(8)?)),
        "GIF" => Some((le16(6)?, le16(8)?)),
        _ => {
            // JPEG: the first start-of-frame segment.
            let mut at = 2;
            loop {
                let marker = *data.get(at + 1)?;
                if *data.get(at)? != 0xFF {
                    return None;
                }
                let len = usize::from(u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?]));
                if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                    let h = u16::from_be_bytes([*data.get(at + 5)?, *data.get(at + 6)?]);
                    let w = u16::from_be_bytes([*data.get(at + 7)?, *data.get(at + 8)?]);
                    return Some((u32::from(w), u32::from(h)));
                }
                at += 2 + len;
            }
        }
    }
}

/// Decodes a PNG, JPEG, QOI or GIF picture.
pub fn decode(data: &[u8]) -> Result<Picture, String> {
    let pic = match kind(data) {
        Some("PNG") => png(data)?,
        Some("JPEG") => jpeg(data)?,
        Some("QOI") => qoi(data)?,
        Some("GIF") => gif(data)?,
        _ => return Err("not a PNG, JPEG, GIF or QOI picture".into()),
    };
    if pic.w == 0 || pic.h == 0 || pic.px.len() as u64 != u64::from(pic.w) * u64::from(pic.h) {
        return Err("the picture is cut short".into());
    }
    Ok(pic)
}

fn png(data: &[u8]) -> Result<Picture, String> {
    let mut d = png::Decoder::new(std::io::Cursor::new(data));
    d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = d.read_info().map_err(|e| e.to_string())?;
    let info = r.info();
    if u64::from(info.width) * u64::from(info.height) > PIXELS_MAX {
        return Err("the picture is too large".into());
    }
    let mut buf = vec![0; r.output_buffer_size().ok_or("PNG too large")?];
    let f = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let buf = &buf[..f.buffer_size()];
    let (px, opaque): (Vec<u32>, bool) = match f.color_type {
        png::ColorType::Rgb => (
            buf.as_chunks::<3>()
                .0
                .iter()
                .map(|p| rgb(p[0], p[1], p[2]))
                .collect(),
            true,
        ),
        png::ColorType::Rgba => (
            buf.as_chunks::<4>()
                .0
                .iter()
                .map(|p| rgba(p[0], p[1], p[2], p[3]))
                .collect(),
            false,
        ),
        png::ColorType::Grayscale => (buf.iter().map(|&g| rgb(g, g, g)).collect(), true),
        png::ColorType::GrayscaleAlpha => (
            buf.as_chunks::<2>()
                .0
                .iter()
                .map(|p| rgba(p[0], p[0], p[0], p[1]))
                .collect(),
            false,
        ),
        png::ColorType::Indexed => return Err("indexed PNG not expanded".into()),
    };
    let opaque = opaque || px.iter().all(|p| p >> 24 == 0xFF);
    Ok(Picture {
        w: f.width,
        h: f.height,
        px,
        opaque,
    })
}

fn jpeg(data: &[u8]) -> Result<Picture, String> {
    let options = zune_jpeg::zune_core::options::DecoderOptions::default()
        .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB)
        .set_max_width(1 << 14)
        .set_max_height(1 << 14);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(
        zune_jpeg::zune_core::bytestream::ZCursor::new(data),
        options,
    );
    let out = d.decode().map_err(|e| format!("{e:?}"))?;
    let (w, h) = d.dimensions().ok_or("no size")?;
    let px = out
        .as_chunks::<3>()
        .0
        .iter()
        .map(|p| rgb(p[0], p[1], p[2]))
        .collect();
    Ok(Picture {
        w: w as u32,
        h: h as u32,
        px,
        opaque: true,
    })
}

fn qoi(data: &[u8]) -> Result<Picture, String> {
    let mut d = vros_qoi::Decoder::new(data).ok_or("bad QOI")?;
    let hd = d.header();
    if u64::from(hd.width) * u64::from(hd.height) > PIXELS_MAX {
        return Err("the picture is too large".into());
    }
    let n = hd.width as usize * hd.height as usize;
    let px: Vec<u32> = (0..n)
        .map(|_| {
            let [r, g, b, a] = d.next_rgba();
            rgba(r, g, b, a)
        })
        .collect();
    let opaque = px.iter().all(|p| p >> 24 == 0xFF);
    Ok(Picture {
        w: hd.width,
        h: hd.height,
        px,
        opaque,
    })
}

/// The first frame of a GIF (87a or 89a), on its logical screen.
fn gif(data: &[u8]) -> Result<Picture, String> {
    let cut = || String::from("the GIF is cut short");
    let u16_at = |i: usize| -> Result<usize, String> {
        Ok(usize::from(u16::from_le_bytes([
            *data.get(i).ok_or_else(cut)?,
            *data.get(i + 1).ok_or_else(cut)?,
        ])))
    };
    let (sw, sh) = (u16_at(6)?, u16_at(8)?);
    if sw == 0 || sh == 0 || (sw * sh) as u64 > PIXELS_MAX {
        return Err("the GIF has no usable size".into());
    }
    let flags = *data.get(10).ok_or_else(cut)?;
    let mut i = 13;
    let table = |at: usize, flags: u8| -> Result<(&[u8], usize), String> {
        let n = 3 * (2usize << (flags & 7));
        Ok((data.get(at..at + n).ok_or_else(cut)?, at + n))
    };
    let mut global: &[u8] = &[];
    if flags & 0x80 != 0 {
        (global, i) = table(i, flags)?;
    }
    let mut transparent = None;
    loop {
        match *data.get(i).ok_or_else(cut)? {
            // An extension: the graphic control one says which colour
            // is transparent; the rest are skipped.
            0x21 => {
                let label = *data.get(i + 1).ok_or_else(cut)?;
                i += 2;
                if label == 0xF9 && data.get(i) == Some(&4) {
                    let f = *data.get(i + 1).ok_or_else(cut)?;
                    if f & 1 != 0 {
                        transparent = Some(*data.get(i + 4).ok_or_else(cut)?);
                    }
                }
                loop {
                    let n = usize::from(*data.get(i).ok_or_else(cut)?);
                    i += 1 + n;
                    if n == 0 {
                        break;
                    }
                }
            }
            0x2C => break,
            _ => return Err("the GIF has no picture".into()),
        }
    }
    let (fx, fy, fw, fh) = (
        u16_at(i + 1)?,
        u16_at(i + 3)?,
        u16_at(i + 5)?,
        u16_at(i + 7)?,
    );
    let f = *data.get(i + 9).ok_or_else(cut)?;
    i += 10;
    let mut colours = global;
    if f & 0x80 != 0 {
        (colours, i) = table(i, f)?;
    }
    let interlaced = f & 0x40 != 0;
    let min_bits = u32::from(*data.get(i).ok_or_else(cut)?);
    i += 1;
    if !(2..=8).contains(&min_bits) {
        return Err("bad GIF code size".into());
    }
    // The LZW data, out of its sub-blocks.
    let mut lzw = Vec::new();
    loop {
        let n = usize::from(*data.get(i).ok_or_else(cut)?);
        i += 1;
        if n == 0 {
            break;
        }
        lzw.extend_from_slice(data.get(i..i + n).ok_or_else(cut)?);
        i += n;
    }
    let want = fw * fh;
    let mut out: Vec<u8> = Vec::with_capacity(want);
    let clear = 1u32 << min_bits;
    let end = clear + 1;
    // Each code: (the code before it, its last byte); its text is that
    // code's text and the byte.
    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut stack: Vec<u8> = Vec::new();
    let (mut bits, mut next, mut prev) = (min_bits + 1, end + 1, None::<u32>);
    let (mut acc, mut have, mut pos) = (0u32, 0u32, 0usize);
    let mut first = 0u8;
    'codes: while out.len() < want {
        while have < bits {
            let Some(&b) = lzw.get(pos) else {
                break 'codes;
            };
            acc |= u32::from(b) << have;
            have += 8;
            pos += 1;
        }
        let code = acc & ((1 << bits) - 1);
        acc >>= bits;
        have -= bits;
        if code == clear {
            (bits, next, prev) = (min_bits + 1, end + 1, None);
            continue;
        }
        if code == end {
            break;
        }
        let mut c = code;
        if c >= next {
            // The code being defined: the previous text and its first.
            let Some(p) = prev else { break };
            if c > next {
                break;
            }
            stack.push(first);
            c = p;
        }
        while c >= clear {
            if c >= 4096 {
                break 'codes;
            }
            stack.push(suffix[c as usize]);
            c = u32::from(prefix[c as usize]);
        }
        first = c as u8;
        stack.push(first);
        while let Some(b) = stack.pop() {
            out.push(b);
        }
        if let Some(p) = prev
            && next < 4096
        {
            prefix[next as usize] = p as u16;
            suffix[next as usize] = first;
            next += 1;
            if next == 1 << bits && bits < 12 {
                bits += 1;
            }
        }
        prev = Some(code);
    }
    out.resize(want, transparent.unwrap_or(0));
    let mut px = vec![0u32; sw * sh];
    // Interlaced rows come in four passes.
    let rows: Vec<usize> = if interlaced {
        [(0, 8), (4, 8), (2, 4), (1, 2)]
            .iter()
            .flat_map(|&(from, step)| (from..fh).step_by(step))
            .collect()
    } else {
        (0..fh).collect()
    };
    for (n, &row) in rows.iter().enumerate() {
        let y = fy + row;
        if y >= sh {
            continue;
        }
        for x in 0..fw.min(sw.saturating_sub(fx)) {
            let c = out[n * fw + x];
            if Some(c) == transparent {
                continue;
            }
            let at = 3 * usize::from(c);
            if let Some(&[r, g, b]) = colours.get(at..at + 3).and_then(|s| s.first_chunk::<3>()) {
                px[y * sw + fx + x] = rgb(r, g, b);
            }
        }
    }
    let opaque = px.iter().all(|p| p >> 24 == 0xFF);
    Ok(Picture {
        w: sw as u32,
        h: sh as u32,
        px,
        opaque,
    })
}

impl Picture {
    /// The part of this picture, scaled to `sw` x `sh`, that shows in a
    /// `w` x `h` view whose top left is at (`ox`, `oy`) of the scaled
    /// picture: pixels, width, height. Box filter down, nearest up.
    pub fn scaled(
        &self,
        sw: i32,
        sh: i32,
        w: i32,
        h: i32,
        ox: i32,
        oy: i32,
    ) -> (Vec<u32>, i32, i32) {
        let (sw, sh) = (sw.max(1), sh.max(1));
        let vw = (sw - ox).clamp(0, w.max(0));
        let vh = (sh - oy).clamp(0, h.max(0));
        let mut out = vec![0u32; (vw * vh) as usize];
        let kx = self.w as f32 / sw as f32;
        let ky = self.h as f32 / sh as f32;
        for y in 0..vh {
            let sy0 = (((y + oy) as f32 * ky) as u32).min(self.h - 1);
            let sy1 = (((y + oy + 1) as f32 * ky) as u32).clamp(sy0 + 1, self.h);
            // At most 4x4 samples per pixel: enough for a clean fit.
            let step_y = ((sy1 - sy0) / 4).max(1);
            for x in 0..vw {
                let sx0 = (((x + ox) as f32 * kx) as u32).min(self.w - 1);
                let sx1 = (((x + ox + 1) as f32 * kx) as u32).clamp(sx0 + 1, self.w);
                let step_x = ((sx1 - sx0) / 4).max(1);
                let (mut a, mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                let mut yy = sy0;
                while yy < sy1 {
                    let mut xx = sx0;
                    while xx < sx1 {
                        let p = self.px[(yy * self.w + xx) as usize];
                        a += p >> 24;
                        r += p >> 16 & 0xFF;
                        g += p >> 8 & 0xFF;
                        b += p & 0xFF;
                        n += 1;
                        xx += step_x;
                    }
                    yy += step_y;
                }
                let n = n.max(1);
                out[(y * vw + x) as usize] = (a / n) << 24 | (r / n) << 16 | (g / n) << 8 | (b / n);
            }
        }
        (out, vw, vh)
    }
}
