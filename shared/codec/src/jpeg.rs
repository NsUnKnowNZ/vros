//! JPEG pictures (ITU T.81, with JFIF and Adobe's colour marker):
//! baseline, extended and progressive, Huffman coded, eight bits a
//! sample; grey, YCbCr, RGB, CMYK and YCCK; any sampling factors (the
//! usual halved colour is smoothed as libjpeg does, other ratios take the
//! nearest sample); restart markers; the turn a camera notes in Exif.
//! Arithmetic coding, lossless and twelve-bit pictures are refused.
//!
//! A file that is cut short or damaged inside its picture data gives the
//! part that was read, as browsers show it; one damaged before that is an
//! error.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use crate::{Error, Image};

/// Where the k-th coefficient in the file's order sits in a block.
const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Codes up to this long are read with one table look-up.
const FAST: u32 = 9;

/// One Huffman table.
struct Table {
    /// `length << 8 | symbol` for each `FAST` bits a short code can start
    /// with; 0 where the code is longer.
    fast: [u16; 1 << FAST],
    /// The largest code of each length, -1 where there is none.
    last: [i32; 17],
    /// What to add to a code of each length to find its symbol.
    delta: [i32; 17],
    symbols: [u8; 256],
}

impl Table {
    fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Box<Table>, Error> {
        let mut t = Box::new(Table {
            fast: [0; 1 << FAST],
            last: [-1; 17],
            delta: [0; 17],
            symbols: [0; 256],
        });
        t.symbols[..symbols.len()].copy_from_slice(symbols);
        let (mut code, mut k) = (0u32, 0usize);
        for len in 1..=16u32 {
            let n = u32::from(counts[len as usize - 1]);
            t.delta[len as usize] = k as i32 - code as i32;
            if code + n > 1 << len {
                return Err(Error::Damaged("JPEG: more codes than their lengths allow"));
            }
            for _ in 0..n {
                if len <= FAST {
                    let first = (code << (FAST - len)) as usize;
                    let entry = (len as u16) << 8 | u16::from(symbols[k]);
                    t.fast[first..first + (1 << (FAST - len))].fill(entry);
                }
                code += 1;
                k += 1;
            }
            if n > 0 {
                t.last[len as usize] = code as i32 - 1;
            }
            code <<= 1;
        }
        Ok(t)
    }

    fn decode(&self, r: &mut Reader) -> Result<u8, Error> {
        let look = r.peek(16);
        let e = self.fast[(look >> (16 - FAST)) as usize];
        if e != 0 {
            r.n -= u32::from(e >> 8);
            return Ok(e as u8);
        }
        for len in FAST as usize + 1..=16 {
            let code = (look >> (16 - len)) as i32;
            if code <= self.last[len] {
                r.n -= len as u32;
                return usize::try_from(code + self.delta[len])
                    .ok()
                    .and_then(|i| self.symbols.get(i).copied())
                    .ok_or(BAD_CODE);
            }
        }
        Err(BAD_CODE)
    }
}

const BAD_CODE: Error = Error::Damaged("JPEG: a code that stands for nothing");

/// The picture data of one scan, read a bit at a time from the high end.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    /// Bits in the low end of `acc` that count.
    n: u32,
    /// A marker (or the end) was met: zeros from here.
    hit: bool,
    /// Zero bits put in after that.
    pad: u32,
}

impl Reader<'_> {
    fn fill(&mut self) {
        while self.n <= 56 {
            let mut b = 0;
            if !self.hit {
                match self.data.get(self.pos) {
                    Some(&0xFF) => match self.data.get(self.pos + 1) {
                        // FF 00 stands for a data byte FF.
                        Some(0) => {
                            b = 0xFF;
                            self.pos += 2;
                        }
                        _ => self.hit = true,
                    },
                    Some(&x) => {
                        b = x;
                        self.pos += 1;
                    }
                    None => self.hit = true,
                }
            }
            if self.hit {
                self.pad += 8;
            }
            self.acc = self.acc << 8 | u64::from(b);
            self.n += 8;
        }
    }

    /// The next `k` bits (1 to 16), not yet used up.
    fn peek(&mut self, k: u32) -> u32 {
        if self.n < k {
            self.fill();
        }
        (self.acc >> (self.n - k)) as u32 & ((1 << k) - 1)
    }

    fn take(&mut self, k: u32) -> i32 {
        if k == 0 {
            return 0;
        }
        let v = self.peek(k);
        self.n -= k;
        v as i32
    }

    /// `k` bits as the signed number JPEG means by them.
    fn signed(&mut self, k: u32) -> i32 {
        let v = self.take(k);
        if k > 0 && v < 1 << (k - 1) {
            v - (1 << k) + 1
        } else {
            v
        }
    }

    /// Bits were used that the data did not have.
    fn overrun(&self) -> bool {
        self.pad > self.n
    }

    /// At a restart point: drops the bits left over and steps past the
    /// restart marker, if one is there.
    fn restart(&mut self) {
        (self.acc, self.n, self.pad) = (0, 0, 0);
        loop {
            match (self.data.get(self.pos), self.data.get(self.pos + 1)) {
                (Some(0xFF), Some(0xD0..=0xD7)) => {
                    self.pos += 2;
                    self.hit = false;
                    return;
                }
                (Some(0xFF), Some(0 | 0xFF)) | (Some(0..=0xFE), _) => self.pos += 1,
                _ => {
                    self.hit = true;
                    return;
                }
            }
        }
    }
}

/// One colour component of the frame.
struct Comp {
    id: u8,
    /// Sampling factors across and down.
    h: usize,
    v: usize,
    /// Which quantisation table.
    tq: usize,
    /// Blocks across, in whole units of the frame.
    bw: usize,
    /// Blocks across and down that hold picture.
    sw: usize,
    sh: usize,
    /// Samples across and down that hold picture.
    cw: usize,
    ch: usize,
    /// The quantisation table as it was at the component's first scan,
    /// in the file's order.
    q: Option<[u16; 64]>,
    /// The last DC value, which the next is a difference from.
    pred: i32,
    /// Progressive only: every block's coefficients, in the file's order.
    coef: Vec<i16>,
    /// The samples, `bw * 8` a row.
    plane: Vec<u8>,
}

#[derive(Default)]
struct Decoder {
    width: usize,
    height: usize,
    progressive: bool,
    comps: Vec<Comp>,
    hmax: usize,
    vmax: usize,
    quant: [Option<[u16; 64]>; 4],
    dc: [Option<Box<Table>>; 4],
    ac: [Option<Box<Table>>; 4],
    /// Units between restart markers; 0 for none.
    interval: usize,
    jfif: bool,
    /// The colour transform Adobe's marker names.
    adobe: Option<u8>,
    /// The turn Exif asks for, 1 to 8.
    turn: u8,
}

fn be16(d: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes([
        *d.get(at)?,
        *d.get(at + 1)?,
    ])))
}

const SHORT_PART: Error = Error::Damaged("JPEG: a part shorter than it says");

impl Decoder {
    fn quant(&mut self, mut seg: &[u8]) -> Result<(), Error> {
        while let Some((&head, rest)) = seg.split_first() {
            let slot = self
                .quant
                .get_mut(usize::from(head & 15))
                .ok_or(Error::Damaged("JPEG: a fifth quantisation table"))?;
            let mut q = [0u16; 64];
            seg = if head >> 4 == 0 {
                let (v, rest) = rest.split_first_chunk::<64>().ok_or(SHORT_PART)?;
                for (q, &v) in q.iter_mut().zip(v) {
                    *q = u16::from(v);
                }
                rest
            } else {
                let (v, rest) = rest.split_first_chunk::<128>().ok_or(SHORT_PART)?;
                for (q, v) in q.iter_mut().zip(v.as_chunks::<2>().0) {
                    *q = u16::from_be_bytes(*v);
                }
                rest
            };
            *slot = Some(q);
        }
        Ok(())
    }

    fn huffman(&mut self, mut seg: &[u8]) -> Result<(), Error> {
        while let Some((&head, rest)) = seg.split_first() {
            let (counts, rest) = rest.split_first_chunk::<16>().ok_or(SHORT_PART)?;
            let n: usize = counts.iter().map(|&c| usize::from(c)).sum();
            if n > 256 || rest.len() < n || head >> 4 > 1 || head & 15 > 3 {
                return Err(Error::Damaged("JPEG: a Huffman table that cannot be"));
            }
            let table = Table::new(counts, &rest[..n])?;
            let class = if head >> 4 == 0 {
                &mut self.dc
            } else {
                &mut self.ac
            };
            class[usize::from(head & 15)] = Some(table);
            seg = &rest[n..];
        }
        Ok(())
    }

    fn frame(&mut self, seg: &[u8], progressive: bool, max_pixels: u64) -> Result<(), Error> {
        if !self.comps.is_empty() {
            return Err(Error::Damaged("JPEG: two frames"));
        }
        let (Some(&depth), Some(height), Some(width), Some(&n)) =
            (seg.first(), be16(seg, 1), be16(seg, 3), seg.get(5))
        else {
            return Err(SHORT_PART);
        };
        if depth != 8 {
            return Err(Error::Unsupported(
                "JPEG with samples of more than eight bits",
            ));
        }
        if width == 0 {
            return Err(Error::Damaged("JPEG: no width"));
        }
        if height == 0 {
            return Err(Error::Unsupported("JPEG that gives its height at the end"));
        }
        if width as u64 * height as u64 > max_pixels {
            return Err(Error::TooLarge);
        }
        if !matches!(n, 1 | 3 | 4) {
            return Err(Error::Unsupported(
                "JPEG with two or more than four components",
            ));
        }
        let (parts, _) = seg[6..].as_chunks::<3>();
        let parts = parts.get(..usize::from(n)).ok_or(SHORT_PART)?;
        let mut list = Vec::new();
        for &[id, hv, tq] in parts {
            let (mut h, mut v) = (usize::from(hv >> 4), usize::from(hv & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || tq > 3 {
                return Err(Error::Damaged("JPEG: a component that cannot be"));
            }
            if n == 1 {
                (h, v) = (1, 1);
            }
            list.push((id, h, v, usize::from(tq)));
        }
        let hmax = list.iter().map(|c| c.1).max().unwrap_or(1);
        let vmax = list.iter().map(|c| c.2).max().unwrap_or(1);
        let across = width.div_ceil(8 * hmax);
        let down = height.div_ceil(8 * vmax);
        for (id, h, v, tq) in list {
            let (bw, bh) = (across * h, down * v);
            let cw = (width * h).div_ceil(hmax);
            let ch = (height * v).div_ceil(vmax);
            self.comps.push(Comp {
                id,
                h,
                v,
                tq,
                bw,
                sw: cw.div_ceil(8),
                sh: ch.div_ceil(8),
                cw,
                ch,
                q: None,
                pred: 0,
                coef: if progressive {
                    vec![0; bw * bh * 64]
                } else {
                    Vec::new()
                },
                plane: vec![128; bw * bh * 64],
            });
        }
        (self.width, self.height, self.progressive) = (width, height, progressive);
        (self.hmax, self.vmax) = (hmax, vmax);
        Ok(())
    }

    /// Reads one scan, whose header is `seg` and whose data starts at
    /// `at`. Says where its data ended.
    fn scan(&mut self, seg: &[u8], data: &[u8], at: usize) -> Result<usize, Error> {
        let n = usize::from(*seg.first().ok_or(SHORT_PART)?);
        if !(1..=4).contains(&n) || seg.len() < 4 + 2 * n {
            return Err(Error::Damaged("JPEG: a scan that cannot be"));
        }
        // Which components, with which tables.
        let mut order: Vec<(usize, usize, usize)> = Vec::new();
        for pair in seg[1..1 + 2 * n].as_chunks::<2>().0 {
            let i = self
                .comps
                .iter()
                .position(|c| c.id == pair[0])
                .filter(|i| order.iter().all(|o| o.0 != *i))
                .ok_or(Error::Damaged(
                    "JPEG: a scan of a component that is not there",
                ))?;
            let (td, ta) = (usize::from(pair[1] >> 4), usize::from(pair[1] & 15));
            if td > 3 || ta > 3 {
                return Err(Error::Damaged("JPEG: a fifth Huffman table"));
            }
            order.push((i, td, ta));
        }
        let (mut ss, mut se) = (usize::from(seg[1 + 2 * n]), usize::from(seg[2 + 2 * n]));
        let (mut ah, mut al) = (
            u32::from(seg[3 + 2 * n] >> 4),
            u32::from(seg[3 + 2 * n] & 15),
        );
        if self.progressive {
            if ss > se
                || se > 63
                || (ss == 0 && se != 0)
                || (ss > 0 && n != 1)
                || ah > 13
                || al > 13
            {
                return Err(Error::Damaged("JPEG: a progressive scan that cannot be"));
            }
        } else {
            (ss, se, ah, al) = (0, 63, 0, 0);
        }
        let Decoder {
            comps,
            quant,
            dc,
            ac,
            ..
        } = self;
        for &(i, td, ta) in &order {
            let c = &mut comps[i];
            c.pred = 0;
            if c.q.is_none() {
                c.q = Some(quant[c.tq].ok_or(Error::Damaged("JPEG: no quantisation table"))?);
            }
            let need_dc = ss == 0 && ah == 0;
            let need_ac = se > 0;
            if (need_dc && dc[td].is_none()) || (need_ac && ac[ta].is_none()) {
                return Err(Error::Damaged("JPEG: no Huffman table"));
            }
        }
        let single = order.len() == 1;
        let (across, down) = if single {
            (comps[order[0].0].sw, comps[order[0].0].sh)
        } else {
            (
                self.width.div_ceil(8 * self.hmax),
                self.height.div_ceil(8 * self.vmax),
            )
        };
        let mut r = Reader {
            data,
            pos: at,
            acc: 0,
            n: 0,
            hit: false,
            pad: 0,
        };
        let mut eobrun = 0u32;
        let mut block = [0i32; 64];
        for unit in 0..across * down {
            if self.interval > 0 && unit > 0 && unit % self.interval == 0 {
                r.restart();
                eobrun = 0;
                for &(i, ..) in &order {
                    comps[i].pred = 0;
                }
            }
            // Past the end of the data nothing more is read: what is left
            // stays grey (or as coarse as the scans before left it) until
            // a restart marker, if any, picks the picture up again.
            if r.overrun() {
                continue;
            }
            let (mx, my) = (unit % across, unit / across);
            for &(i, td, ta) in &order {
                let c = &mut comps[i];
                let (nh, nv) = if single { (1, 1) } else { (c.h, c.v) };
                for v in 0..nv {
                    for h in 0..nh {
                        let (bx, by) = if single {
                            (mx, my)
                        } else {
                            (mx * c.h + h, my * c.v + v)
                        };
                        let read = if self.progressive {
                            let at = (by * c.bw + bx) * 64;
                            let coef = c.coef[at..].first_chunk_mut::<64>().ok_or(BAD_CODE)?;
                            let tables = (dc[td].as_deref(), ac[ta].as_deref());
                            let band = (ss, se, ah, al);
                            progressive(&mut r, coef, &mut c.pred, tables, band, &mut eobrun)
                        } else {
                            let (Some(dc), Some(ac), Some(q)) = (&dc[td], &ac[ta], &c.q) else {
                                return Err(BAD_CODE);
                            };
                            sequential(&mut r, &mut block, &mut c.pred, dc, ac, q).map(|()| {
                                let stride = c.bw * 8;
                                idct(&block, &mut c.plane[by * 8 * stride + bx * 8..], stride);
                            })
                        };
                        if read.is_err() {
                            // Damaged picture data: keep what was read.
                            return Ok(r.pos);
                        }
                    }
                }
            }
        }
        Ok(r.pos)
    }

    /// Turns the planes into pixels.
    fn finish(mut self) -> Image {
        if self.progressive {
            let mut block = [0i32; 64];
            for c in &mut self.comps {
                let Some(q) = c.q else { continue };
                let stride = c.bw * 8;
                for by in 0..c.sh {
                    for bx in 0..c.sw {
                        let at = (by * c.bw + bx) * 64;
                        for k in 0..64 {
                            block[usize::from(ZIGZAG[k])] =
                                i32::from(c.coef[at + k]) * i32::from(q[k]);
                        }
                        idct(&block, &mut c.plane[by * 8 * stride + bx * 8..], stride);
                    }
                }
                c.coef = Vec::new();
            }
        }
        let (w, h) = (self.width, self.height);
        let ids: Vec<u8> = self.comps.iter().map(|c| c.id).collect();
        let colour = match (self.comps.len(), self.adobe) {
            (1, _) => Colour::Grey,
            (3, Some(0)) => Colour::Rgb,
            (3, None) if !self.jfif && ids == *b"RGB" => Colour::Rgb,
            (3, _) => Colour::YCbCr,
            (_, Some(2)) => Colour::Ycck,
            _ => Colour::Cmyk,
        };
        let mut pixels = vec![0u32; w * h];
        let mut lines: Vec<Vec<u8>> = self.comps.iter().map(|_| vec![0u8; w]).collect();
        let mut sums = Vec::new();
        for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
            for (c, line) in self.comps.iter().zip(&mut lines) {
                upsample(c, y, self.hmax, self.vmax, line, &mut sums);
            }
            let pack = |r: i32, g: i32, b: i32| {
                0xFF00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32
            };
            // Adobe's CMYK is stored upside down: 255 is no ink.
            let ink = |c: i32, k: i32| {
                let t = c * k + 128;
                (t + (t >> 8)) >> 8
            };
            let line = |i: usize| {
                lines
                    .get(i)
                    .map_or(&[][..], |l| &l[..])
                    .iter()
                    .map(|&v| i32::from(v))
            };
            let three = row.iter_mut().zip(line(0)).zip(line(1)).zip(line(2));
            match colour {
                Colour::Grey => {
                    for (p, v) in row.iter_mut().zip(line(0)) {
                        *p = pack(v, v, v);
                    }
                }
                Colour::Rgb => {
                    for (((p, r), g), b) in three {
                        *p = pack(r, g, b);
                    }
                }
                Colour::YCbCr => {
                    for (((p, y), cb), cr) in three {
                        let [r, g, b] = ycc(y, cb, cr);
                        *p = pack(r, g, b);
                    }
                }
                Colour::Cmyk => {
                    for ((((p, c), m), y), k) in three.zip(line(3)) {
                        *p = pack(ink(c, k), ink(m, k), ink(y, k));
                    }
                }
                Colour::Ycck => {
                    for ((((p, y), cb), cr), k) in three.zip(line(3)) {
                        let [r, g, b] = ycc(y, cb, cr);
                        *p = pack(ink(255 - r, k), ink(255 - g, k), ink(255 - b, k));
                    }
                }
            }
        }
        let (pixels, w, h) = turned(pixels, w, h, self.turn);
        Image {
            width: w as u32,
            height: h as u32,
            pixels,
            opaque: true,
        }
    }
}

enum Colour {
    Grey,
    YCbCr,
    Rgb,
    Cmyk,
    Ycck,
}

/// JFIF's YCbCr to red, green and blue, in sixteen-bit fixed point as
/// libjpeg does it.
fn ycc(y: i32, cb: i32, cr: i32) -> [i32; 3] {
    let (cb, cr) = (cb - 128, cr - 128);
    [
        (y + ((91881 * cr + 32768) >> 16)).clamp(0, 255),
        (y + ((-22554 * cb - 46802 * cr + 32768) >> 16)).clamp(0, 255),
        (y + ((116130 * cb + 32768) >> 16)).clamp(0, 255),
    ]
}

/// One block of a baseline or extended picture: its coefficients, times
/// their quantisation steps, put in `block` in natural order.
fn sequential(
    r: &mut Reader,
    block: &mut [i32; 64],
    pred: &mut i32,
    dc: &Table,
    ac: &Table,
    q: &[u16; 64],
) -> Result<(), Error> {
    *block = [0; 64];
    let t = u32::from(dc.decode(r)?);
    if t > 15 {
        return Err(BAD_CODE);
    }
    *pred = pred.wrapping_add(r.signed(t));
    block[0] = (*pred).clamp(-32768, 32767) * i32::from(q[0]);
    let mut k = 1;
    while k < 64 {
        let rs = ac.decode(r)?;
        let (run, size) = (usize::from(rs >> 4), u32::from(rs & 15));
        if size == 0 {
            if run < 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += run;
        if k > 63 {
            return Err(BAD_CODE);
        }
        block[usize::from(ZIGZAG[k])] = r.signed(size) * i32::from(q[k]);
        k += 1;
    }
    Ok(())
}

/// One block's share of a progressive scan (T.81 annex G). `band` is the
/// scan's first and last coefficient and its two bit positions.
fn progressive(
    r: &mut Reader,
    coef: &mut [i16; 64],
    pred: &mut i32,
    (dc, ac): (Option<&Table>, Option<&Table>),
    (ss, se, ah, al): (usize, usize, u32, u32),
    eobrun: &mut u32,
) -> Result<(), Error> {
    if ss == 0 {
        if ah == 0 {
            let t = u32::from(dc.ok_or(BAD_CODE)?.decode(r)?);
            if t > 15 {
                return Err(BAD_CODE);
            }
            *pred = pred.wrapping_add(r.signed(t));
            coef[0] = (*pred << al) as i16;
        } else if r.take(1) == 1 {
            coef[0] |= 1 << al;
        }
        return Ok(());
    }
    let ac = ac.ok_or(BAD_CODE)?;
    let mut k = ss;
    if ah == 0 {
        // The first pass over these coefficients.
        if *eobrun > 0 {
            *eobrun -= 1;
            return Ok(());
        }
        while k <= se {
            let rs = ac.decode(r)?;
            let (run, size) = (usize::from(rs >> 4), u32::from(rs & 15));
            if size == 0 {
                if run < 15 {
                    // This block and `eobrun` more have nothing further.
                    *eobrun = (1 << run) - 1 + r.take(run as u32) as u32;
                    break;
                }
                k += 16;
                continue;
            }
            k += run;
            if k > se {
                return Err(BAD_CODE);
            }
            coef[k] = (r.signed(size) << al) as i16;
            k += 1;
        }
        return Ok(());
    }
    // A later pass: one more bit for the coefficients that are not zero,
    // and new ones of size one in between.
    let (plus, minus) = (1i16 << al, -1i16 << al);
    let refine = |r: &mut Reader, c: &mut i16| {
        if r.take(1) == 1 && *c & plus == 0 {
            *c = c.wrapping_add(if *c >= 0 { plus } else { minus });
        }
    };
    if *eobrun == 0 {
        while k <= se {
            let rs = ac.decode(r)?;
            let (mut run, size) = (usize::from(rs >> 4), u32::from(rs & 15));
            let mut new = 0;
            if size != 0 {
                new = if r.take(1) == 1 { plus } else { minus };
            } else if run < 15 {
                *eobrun = (1 << run) + r.take(run as u32) as u32;
                break;
            }
            // Step over `run` zero coefficients, giving a bit to each one
            // on the way that is not zero.
            while k <= se {
                if coef[k] != 0 {
                    refine(r, &mut coef[k]);
                } else if run == 0 {
                    break;
                } else {
                    run -= 1;
                }
                k += 1;
            }
            if new != 0 && k <= se {
                coef[k] = new;
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        while k <= se {
            if coef[k] != 0 {
                refine(r, &mut coef[k]);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
    Ok(())
}

/// The inverse cosine transform of one block, into eight rows of eight
/// samples at `out`: the Loeffler, Ligtenberg and Moschytz method in
/// thirteen-bit fixed point, as libjpeg's accurate integer transform, so
/// the same file gives the same samples.
fn idct(block: &[i32; 64], out: &mut [u8], stride: usize) {
    const F0_298: i64 = 2446;
    const F0_390: i64 = 3196;
    const F0_541: i64 = 4433;
    const F0_765: i64 = 6270;
    const F0_899: i64 = 7373;
    const F1_175: i64 = 9633;
    const F1_501: i64 = 12299;
    const F1_847: i64 = 15137;
    const F1_961: i64 = 16069;
    const F2_053: i64 = 16819;
    const F2_562: i64 = 20995;
    const F3_072: i64 = 25172;
    /// One pass over eight values: the sums before the last shift.
    fn pass(v: [i64; 8]) -> [i64; 8] {
        let z1 = (v[2] + v[6]) * F0_541;
        let tmp2 = z1 - v[6] * F1_847;
        let tmp3 = z1 + v[2] * F0_765;
        let tmp0 = (v[0] + v[4]) << 13;
        let tmp1 = (v[0] - v[4]) << 13;
        let (e0, e3) = (tmp0 + tmp3, tmp0 - tmp3);
        let (e1, e2) = (tmp1 + tmp2, tmp1 - tmp2);
        let (mut t0, mut t1, mut t2, mut t3) = (v[7], v[5], v[3], v[1]);
        let (z1, z2) = (t0 + t3, t1 + t2);
        let (z3, z4) = (t0 + t2, t1 + t3);
        let z5 = (z3 + z4) * F1_175;
        t0 *= F0_298;
        t1 *= F2_053;
        t2 *= F3_072;
        t3 *= F1_501;
        let (z1, z2) = (-z1 * F0_899, -z2 * F2_562);
        let (z3, z4) = (z5 - z3 * F1_961, z5 - z4 * F0_390);
        t0 += z1 + z3;
        t1 += z2 + z4;
        t2 += z2 + z3;
        t3 += z1 + z4;
        [
            e0 + t3,
            e1 + t2,
            e2 + t1,
            e3 + t0,
            e3 - t0,
            e2 - t1,
            e1 - t2,
            e0 - t3,
        ]
    }
    let mut work = [0i64; 64];
    for x in 0..8 {
        let col: [i64; 8] = core::array::from_fn(|y| i64::from(block[y * 8 + x]));
        if col[1..] == [0; 7] {
            for y in 0..8 {
                work[y * 8 + x] = col[0] << 2;
            }
            continue;
        }
        for (y, v) in pass(col).into_iter().enumerate() {
            work[y * 8 + x] = (v + (1 << 10)) >> 11;
        }
    }
    for (y, row) in work.as_chunks::<8>().0.iter().enumerate() {
        let Some(line) = out.get_mut(y * stride..y * stride + 8) else {
            return;
        };
        for (o, v) in line.iter_mut().zip(pass(*row)) {
            *o = (((v + (1 << 17)) >> 18) + 128).clamp(0, 255) as u8;
        }
    }
}

/// Row `y` of the picture from one component, stretched to the picture's
/// width in `out`. A component at half the width, half the height or
/// both is smoothed with libjpeg's triangle filter ("fancy upsampling");
/// other ratios take the nearest sample.
fn upsample(c: &Comp, y: usize, hmax: usize, vmax: usize, out: &mut [u8], sums: &mut Vec<u16>) {
    let stride = c.bw * 8;
    let line = |r: usize| &c.plane[r * stride..r * stride + c.cw];
    let (same_h, same_v) = (c.h == hmax, c.v == vmax);
    let (half_h, half_v) = (c.h * 2 == hmax, c.v * 2 == vmax);
    // (libjpeg smooths a half-width component only when it is more than
    // two samples wide, and so does this.)
    if !((same_h || half_h) && (same_v || half_v)) || (half_h && c.cw <= 2) {
        let from = line((y * c.v / vmax).min(c.ch - 1));
        for (x, o) in out.iter_mut().enumerate() {
            *o = from[(x * c.h / hmax).min(c.cw - 1)];
        }
        return;
    }
    if same_h && same_v {
        out.copy_from_slice(&line(y)[..out.len()]);
        return;
    }
    // Down first: each sample is three parts the near row and one part
    // the far one (kept times four), or the row itself.
    sums.clear();
    let low = y % 2 == 1;
    if half_v {
        let near = (y / 2).min(c.ch - 1);
        let far = if low {
            (near + 1).min(c.ch - 1)
        } else {
            near.saturating_sub(1)
        };
        let pairs = line(near).iter().zip(line(far));
        sums.extend(pairs.map(|(&n, &f)| 3 * u16::from(n) + u16::from(f)));
    } else {
        sums.extend(line(y).iter().map(|&n| u16::from(n)));
    }
    if same_h {
        let bias = if low { 2 } else { 1 };
        for (o, &s) in out.iter_mut().zip(sums.iter()) {
            *o = ((s + bias) >> 2) as u8;
        }
        return;
    }
    // Then across, the same way. The two halves of a sample round
    // opposite ways, so a flat area stays flat; at the picture's edges
    // the sample stands in for the neighbour it lacks.
    let (shift, left, right) = if half_v { (4, 8, 7) } else { (2, 1, 2) };
    let last = sums.len() - 1;
    for (i, pair) in out.chunks_mut(2).enumerate() {
        let s = 3 * sums[i];
        pair[0] = ((s + sums[i.saturating_sub(1)] + left) >> shift) as u8;
        if let Some(second) = pair.get_mut(1) {
            *second = ((s + sums[(i + 1).min(last)] + right) >> shift) as u8;
        }
    }
}

/// The turn a camera asks for: tag 0x0112 of the Exif part, 1 to 8.
fn exif_turn(seg: &[u8]) -> Option<u8> {
    let t = seg.strip_prefix(b"Exif\0\0")?;
    let little = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16at = |at: usize| {
        let b = [*t.get(at)?, *t.get(at + 1)?];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32at = |at: usize| {
        Some(if little {
            u32::from(u16at(at)?) | u32::from(u16at(at + 2)?) << 16
        } else {
            u32::from(u16at(at)?) << 16 | u32::from(u16at(at + 2)?)
        })
    };
    if u16at(2)? != 42 {
        return None;
    }
    let dir = u32at(4)? as usize;
    for i in 0..usize::from(u16at(dir)?) {
        let entry = dir.checked_add(2 + 12 * i)?;
        if u16at(entry)? == 0x0112 {
            let v = u16at(entry + 8)?;
            return (1..=8).contains(&v).then_some(v as u8);
        }
    }
    None
}

/// The picture turned or mirrored as Exif orientation `turn` says, with
/// its new width and height.
fn turned(pixels: Vec<u32>, w: usize, h: usize, turn: u8) -> (Vec<u32>, usize, usize) {
    if !(2..=8).contains(&turn) {
        return (pixels, w, h);
    }
    let (nw, nh) = if turn >= 5 { (h, w) } else { (w, h) };
    let mut out = Vec::with_capacity(pixels.len());
    for y in 0..nh {
        for x in 0..nw {
            let (sx, sy) = match turn {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            out.push(pixels[sy * w + sx]);
        }
    }
    (out, nw, nh)
}

/// The width and height a JPEG says it has: its first frame header.
pub fn size(data: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xFF {
            return None;
        }
        let marker = *data.get(at + 1)?;
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            return Some((be16(data, at + 7)? as u32, be16(data, at + 5)? as u32));
        }
        at += 2 + be16(data, at + 2)?;
    }
}

/// Reads a JPEG picture of at most `max_pixels` pixels.
pub fn decode(data: &[u8], max_pixels: u64) -> Result<Image, Error> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return Err(Error::Damaged("JPEG: not a JPEG"));
    }
    let mut d = Decoder::default();
    let mut at = 2;
    let mut scans = 0;
    loop {
        // The next marker: FF, then a byte that is neither 0 nor FF.
        let marker = loop {
            match (data.get(at), data.get(at + 1)) {
                (Some(0xFF), Some(&m)) if m != 0 && m != 0xFF => {
                    at += 2;
                    break Some(m);
                }
                (Some(_), Some(_)) => at += 1,
                _ => break None,
            }
        };
        let Some(marker) = marker else { break };
        match marker {
            0xD9 => break,
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        // Every other part says its length; one cut short ends the file.
        let Some(seg) = be16(data, at).and_then(|len| data.get(at + 2..at + len)) else {
            break;
        };
        at += seg.len() + 2;
        match marker {
            0xC0 | 0xC1 => d.frame(seg, false, max_pixels)?,
            0xC2 => d.frame(seg, true, max_pixels)?,
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(Error::Unsupported(
                    "JPEG that is lossless, hierarchical or arithmetic coded",
                ));
            }
            0xC4 => d.huffman(seg)?,
            0xDB => d.quant(seg)?,
            0xDD => d.interval = be16(seg, 0).ok_or(SHORT_PART)?,
            0xDA => {
                if d.comps.is_empty() {
                    return Err(Error::Damaged("JPEG: picture data before the frame"));
                }
                at = d.scan(seg, data, at)?;
                scans += 1;
            }
            0xE0 => d.jfif |= seg.starts_with(b"JFIF\0"),
            0xE1 => {
                if let Some(turn) = exif_turn(seg) {
                    d.turn = turn;
                }
            }
            0xEE if seg.starts_with(b"Adobe") && seg.len() >= 12 => d.adobe = Some(seg[11]),
            _ => {}
        }
    }
    if scans == 0 {
        return Err(Error::Short);
    }
    Ok(d.finish())
}
