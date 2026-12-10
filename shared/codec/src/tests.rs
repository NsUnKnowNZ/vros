//! Host tests. The decoders this crate replaced (`miniz_oxide`, `png`,
//! `zune-jpeg`) are its test partners: every stream and picture here is
//! read by both and compared. The files in `tests/data` come from other
//! writers (Python's zlib and gzip, Pillow with libjpeg-turbo and
//! libpng); `tests/data/README.md` says how each was made.

extern crate std;

use alloc::vec;
use alloc::vec::Vec;
use std::format;
use std::println;
use std::string::String;

use crate::inflate::{self, Adler, crc32};
use crate::{Error, jpeg, png};

fn file(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A small generator of the same numbers every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Inputs of several kinds: text, noise, long runs, a mix.
fn samples() -> Vec<Vec<u8>> {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let text = b"It was the best of times, it was the worst of times, ".repeat(700);
    let noise: Vec<u8> = (0..70_000).map(|_| rng.next() as u8).collect();
    let mut mix = Vec::new();
    while mix.len() < 200_000 {
        match rng.below(4) {
            0 => mix.extend((0..rng.below(300)).map(|_| rng.next() as u8)),
            1 => mix.extend(core::iter::repeat_n(rng.next() as u8, rng.below(5000))),
            2 => {
                let from = rng.below(mix.len().max(1));
                let to = (from + rng.below(400)).min(mix.len());
                mix.extend_from_within(from..to);
            }
            _ => mix.extend((0..rng.below(200)).map(|_| b'a' + (rng.next() % 4) as u8)),
        }
    }
    vec![
        Vec::new(),
        vec![0],
        b"a".to_vec(),
        vec![7; 100_000],
        text,
        noise,
        mix,
    ]
}

#[test]
fn checksums() {
    assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xCBF4_3926);
    assert_eq!(crc32(0, b""), 0);
    let mut a = Adler::new();
    a.update(b"Wiki");
    a.update(b"pedia");
    assert_eq!(a.sum(), 0x11E6_0398);
    // Long enough that the sums must be brought down on the way.
    let mut a = Adler::new();
    a.update(&[0xFF; 100_000]);
    assert_eq!(a.sum(), {
        let (mut x, mut y) = (1u64, 0u64);
        for _ in 0..100_000 {
            x = (x + 255) % 65521;
            y = (y + x) % 65521;
        }
        (y << 16 | x) as u32
    });
}

#[test]
fn inflate_undoes_what_the_old_packer_packs() {
    for (i, sample) in samples().iter().enumerate() {
        for level in 0..=10 {
            let packed = miniz_oxide::deflate::compress_to_vec(sample, level);
            let (out, used) = inflate::inflate(&packed, sample.len())
                .unwrap_or_else(|e| panic!("sample {i} level {level}: {e}"));
            assert!(out == *sample, "sample {i} level {level}");
            assert_eq!(used, packed.len(), "sample {i} level {level}");
            let z = miniz_oxide::deflate::compress_to_vec_zlib(sample, level);
            assert!(inflate::zlib(&z, sample.len()).as_ref() == Ok(sample));
        }
    }
}

#[test]
fn inflate_in_pieces_gives_the_same() {
    for sample in samples() {
        let packed = miniz_oxide::deflate::compress_to_vec(&sample, 6);
        let mut inf = inflate::Inflater::new(&packed);
        let mut got = Vec::new();
        let mut at = 0;
        let mut step = 1;
        loop {
            let done = inf.more(at + step).unwrap();
            got.extend_from_slice(&inf.out()[at..]);
            at = inf.out().len();
            at -= inf.forget(at);
            step = step * 3 % 4099 + 1;
            if done {
                break;
            }
        }
        assert!(got == sample);
        assert_eq!(inf.used(), packed.len());
    }
}

#[test]
fn streams_from_python() {
    let text = file("text.raw");
    assert!(inflate::gzip(&file("text.gz"), 1 << 20).unwrap() == text);
    assert!(inflate::gzip(&file("named.gz"), 1 << 20).unwrap() == text);
    assert!(inflate::zlib(&file("text.zlib"), 1 << 20).unwrap() == text);
    // Packed with the fixed codes only.
    let (out, used) = inflate::inflate(&file("fixed.deflate"), 1 << 20).unwrap();
    assert!(out == text);
    assert_eq!(used, file("fixed.deflate").len());
}

#[test]
fn limits_and_damage() {
    let text = file("text.raw");
    let gz = file("text.gz");
    assert_eq!(
        inflate::gzip(&gz, text.len() - 1).err(),
        Some(Error::TooLarge)
    );
    assert!(inflate::gzip(&gz, text.len()).is_ok());
    // A bomb: a megabyte of zeros in a kilobyte.
    let bomb = miniz_oxide::deflate::compress_to_vec(&vec![0; 1 << 20], 9);
    assert!(bomb.len() < 2000);
    assert_eq!(inflate::inflate(&bomb, 4096).err(), Some(Error::TooLarge));
    // Cut anywhere, it is an error and never a panic.
    for n in 0..gz.len() {
        assert!(inflate::gzip(&gz[..n], 1 << 20).is_err(), "cut at {n}");
    }
    // A wrong checksum, a wrong length.
    let n = gz.len();
    for at in [n - 1, n - 5] {
        let mut bad = gz.clone();
        bad[at] ^= 1;
        assert!(matches!(
            inflate::gzip(&bad, 1 << 20),
            Err(Error::Damaged(_))
        ));
    }
    let mut z = file("text.zlib");
    *z.last_mut().unwrap() ^= 0x80;
    assert!(matches!(inflate::zlib(&z, 1 << 20), Err(Error::Damaged(_))));
    // Any byte changed: an error or some output, never a panic, and
    // never more than the limit.
    let mut rng = Rng(11);
    for source in [&gz, &file("fixed.deflate"), &file("text.zlib")] {
        for _ in 0..4000 {
            let mut bad = source.clone();
            for _ in 0..1 + rng.below(3) {
                let at = rng.below(bad.len());
                bad[at] = rng.next() as u8;
            }
            if let Ok((out, _)) = inflate::inflate(&bad, 50_000) {
                assert!(out.len() <= 50_000);
            }
            let _ = inflate::gzip(&bad, 50_000);
            let _ = inflate::zlib(&bad, 50_000);
        }
    }
    // A copy from before the start, a block of kind 3, stored lengths
    // that differ.
    assert!(inflate::inflate(&[0x4B, 0x04, 0x03, 0x00], 100).is_ok());
    assert!(matches!(
        inflate::inflate(&[0x03, 0x02, 0x00], 100),
        Err(Error::Damaged(_))
    ));
    assert!(matches!(
        inflate::inflate(&[0x07, 0, 0], 100),
        Err(Error::Damaged(_))
    ));
    assert!(matches!(
        inflate::inflate(&[0x01, 0x01, 0x00, 0x00, 0x00, 0x41], 100),
        Err(Error::Damaged(_))
    ));
}

// ---- PNG ----

/// What a test picture is stored as.
#[derive(Clone, Copy, Debug)]
struct Kind {
    colour: u8,
    depth: u8,
    interlaced: bool,
    /// Add a `tRNS` part.
    clear: bool,
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(crc32(0, name), body).to_be_bytes());
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Writes a PNG of random samples, the rows filtered each of the five
/// ways in turn, the data cut into `parts` IDAT parts.
fn make_png(kind: Kind, w: usize, h: usize, parts: usize, rng: &mut Rng) -> Vec<u8> {
    let samples = match kind.colour {
        2 => 3,
        4 => 2,
        6 => 4,
        _ => 1,
    };
    let bits = samples * usize::from(kind.depth);
    let step = bits.div_ceil(8);
    // Few distinct values, so that the see-through key is met often.
    let few = rng.below(2) == 0;
    let mut raw = Vec::new();
    let mut filter = rng.below(5);
    let passes: &[(usize, usize, usize, usize)] = if kind.interlaced {
        &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
    } else {
        &[(0, 0, 1, 1)]
    };
    for &(x0, y0, dx, dy) in passes {
        if x0 >= w || y0 >= h {
            continue;
        }
        let bytes = ((w - x0).div_ceil(dx) * bits).div_ceil(8);
        let mut prev = vec![0u8; bytes];
        for _ in (y0..h).step_by(dy) {
            let row: Vec<u8> = (0..bytes)
                .map(|_| {
                    if few {
                        [0u8, 1, 0x55, 0xFF][rng.below(4)]
                    } else {
                        rng.next() as u8
                    }
                })
                .collect();
            raw.push(filter as u8);
            for i in 0..bytes {
                let a = if i >= step { row[i - step] } else { 0 };
                let c = if i >= step { prev[i - step] } else { 0 };
                let b = prev[i];
                raw.push(row[i].wrapping_sub(match filter {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                    _ => paeth(a, b, c),
                }));
            }
            prev = row;
            filter = (filter + 1) % 5;
        }
    }
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut head = Vec::new();
    head.extend_from_slice(&(w as u32).to_be_bytes());
    head.extend_from_slice(&(h as u32).to_be_bytes());
    head.extend_from_slice(&[kind.colour, 0, 0, u8::from(kind.interlaced)]);
    head.insert(8, kind.depth);
    chunk(&mut out, b"IHDR", &head);
    chunk(&mut out, b"gAMA", &[0, 0, 0xB1, 0x8F]);
    if kind.colour == 3 {
        // A palette shorter than the indexes may ask for at 8 bits.
        let n = if kind.depth == 8 {
            200
        } else {
            1 << kind.depth
        };
        let table: Vec<u8> = (0..n * 3).map(|_| rng.next() as u8).collect();
        chunk(&mut out, b"PLTE", &table);
        if kind.clear {
            let alphas: Vec<u8> = (0..n / 2 + 1).map(|_| rng.next() as u8).collect();
            chunk(&mut out, b"tRNS", &alphas);
        }
    } else if kind.clear {
        let mask = if kind.depth == 16 {
            0xFFFF
        } else {
            (1u16 << kind.depth) - 1
        };
        let one = |rng: &mut Rng| {
            let v = if few {
                [0u16, 1, 0x55, 0xFF, 0x5555, 0x0101][rng.below(6)]
            } else {
                rng.next() as u16
            };
            (v & mask).to_be_bytes()
        };
        let key: Vec<u8> = (0..samples).flat_map(|_| one(rng)).collect();
        chunk(&mut out, b"tRNS", &key);
    }
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, rng.below(10) as u8);
    for part in z.chunks(z.len().div_ceil(parts)) {
        chunk(&mut out, b"IDAT", part);
    }
    chunk(&mut out, b"tEXt", b"Comment\0made by the test");
    chunk(&mut out, b"IEND", &[]);
    out
}

/// The picture as the old decoder gives it: 0xAARRGGBB.
fn old_png(data: &[u8]) -> (u32, u32, Vec<u32>) {
    let mut d = ::png::Decoder::new(std::io::Cursor::new(data));
    d.set_transformations(::png::Transformations::EXPAND | ::png::Transformations::STRIP_16);
    let mut r = d.read_info().unwrap();
    let mut buf = vec![0; r.output_buffer_size().unwrap()];
    let f = r.next_frame(&mut buf).unwrap();
    let buf = &buf[..f.buffer_size()];
    let px = |r: u8, g: u8, b: u8, a: u8| {
        u32::from(a) << 24 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
    };
    let pixels = match f.color_type {
        ::png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| px(p[0], p[1], p[2], 255))
            .collect(),
        ::png::ColorType::Rgba => buf
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| px(p[0], p[1], p[2], p[3]))
            .collect(),
        ::png::ColorType::Grayscale => buf.iter().map(|&g| px(g, g, g, 255)).collect(),
        ::png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| px(p[0], p[0], p[0], p[1]))
            .collect(),
        ::png::ColorType::Indexed => panic!("not expanded"),
    };
    (f.width, f.height, pixels)
}

fn same_as_old_png(data: &[u8], what: &str) {
    let (w, h, pixels) = old_png(data);
    let got = png::decode(data, 1 << 24).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!((got.width, got.height), (w, h), "{what}");
    if let Some(at) = got.pixels.iter().zip(&pixels).position(|(a, b)| a != b) {
        panic!(
            "{what}: pixel {} of row {}: {:08x}, the old decoder {:08x}",
            at % w as usize,
            at / w as usize,
            got.pixels[at],
            pixels[at]
        );
    }
    assert_eq!(got.opaque, pixels.iter().all(|p| p >> 24 == 255), "{what}");
    assert_eq!(png::size(data), Some((w, h)));
}

fn kinds() -> Vec<Kind> {
    let mut all = Vec::new();
    for (colour, depths) in [
        (0u8, &[1u8, 2, 4, 8, 16][..]),
        (2, &[8, 16]),
        (3, &[1, 2, 4, 8]),
        (4, &[8, 16]),
        (6, &[8, 16]),
    ] {
        for &depth in depths {
            for interlaced in [false, true] {
                for clear in [false, true] {
                    if clear && matches!(colour, 4 | 6) {
                        continue;
                    }
                    all.push(Kind {
                        colour,
                        depth,
                        interlaced,
                        clear,
                    });
                }
            }
        }
    }
    all
}

#[test]
fn png_of_every_kind_matches_the_old_decoder() {
    let mut rng = Rng(42);
    let sizes = [
        (1, 1),
        (2, 3),
        (5, 1),
        (1, 9),
        (8, 8),
        (9, 7),
        (33, 17),
        (64, 5),
        (70, 70),
    ];
    let mut made = 0;
    for kind in kinds() {
        for (w, h) in sizes {
            let data = make_png(kind, w, h, 1 + rng.below(4), &mut rng);
            same_as_old_png(&data, &format!("{kind:?} {w}x{h}"));
            made += 1;
        }
    }
    println!("{made} pictures made and compared");
    assert_eq!(made, 52 * sizes.len());
}

#[test]
fn png_from_pillow() {
    for name in [
        "rgb.png",
        "grey.png",
        "palette.png",
        "bilevel.png",
        "rgba.png",
        "grey-alpha.png",
        "palette-clear.png",
        "grey16.png",
        // By ImageMagick, in seven passes.
        "interlaced.png",
    ] {
        same_as_old_png(&file(name), name);
    }
    // A large one, so that output is forgotten on the way (over 1 MiB of
    // rows), in each layout.
    let mut rng = Rng(3);
    for interlaced in [false, true] {
        let kind = Kind {
            colour: 6,
            depth: 8,
            interlaced,
            clear: false,
        };
        same_as_old_png(&make_png(kind, 900, 700, 5, &mut rng), "large");
    }
}

#[test]
fn png_limits_and_damage() {
    let data = file("rgba.png");
    assert_eq!(png::decode(&data, 37 * 29 - 1).err(), Some(Error::TooLarge));
    assert!(png::decode(&data, 37 * 29).is_ok());
    for n in 0..data.len() - 12 {
        assert!(png::decode(&data[..n], 1 << 20).is_err(), "cut at {n}");
    }
    // Without its last part the picture is whole all the same.
    assert!(png::decode(&data[..data.len() - 12], 1 << 20).is_ok());
    // One bit wrong anywhere in the parts that matter is noticed (by the
    // part's CRC).
    let first = data.windows(4).position(|w| w == b"IDAT").unwrap();
    for at in [16, 20, 24, first + 6, first + 50, first + 300] {
        let mut bad = data.clone();
        bad[at] ^= 4;
        assert!(png::decode(&bad, 1 << 20).is_err(), "bit at {at}");
    }
    // Damage with the CRCs made right again: an error or a picture,
    // never a panic.
    let mut rng = Rng(5);
    let kinds = kinds();
    for round in 0..3000 {
        let kind = kinds[rng.below(kinds.len())];
        let (w, h) = (1 + rng.below(20), 1 + rng.below(20));
        let good = make_png(kind, w, h, 1 + rng.below(3), &mut rng);
        let mut bad = Vec::from(&good[..8]);
        let mut at = 8;
        while at + 12 <= good.len() {
            let len = u32::from_be_bytes(good[at..at + 4].try_into().unwrap()) as usize;
            let name: [u8; 4] = good[at + 4..at + 8].try_into().unwrap();
            let mut body = good[at + 8..at + 8 + len].to_vec();
            if !body.is_empty() && rng.below(3) == 0 {
                let i = rng.below(body.len());
                body[i] = rng.next() as u8;
            }
            if rng.below(40) == 0 {
                body.truncate(rng.below(body.len() + 1));
            }
            chunk(&mut bad, &name, &body);
            at += 12 + len;
        }
        if let Ok(p) = png::decode(&bad, 1 << 12) {
            assert_eq!(
                p.pixels.len() as u64,
                u64::from(p.width) * u64::from(p.height),
                "round {round}"
            );
        }
    }
}

// ---- JPEG ----

fn old_jpeg(data: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    use zune_jpeg::zune_core::{
        bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
    };
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), options);
    let out = d.decode().ok()?;
    let (w, h) = d.dimensions()?;
    Some((w, h, out))
}

/// Every JPEG in `tests/data`: its width and height as shown, and the
/// CRC-32 of the red, green and blue bytes that Pillow 13.0.0 with
/// libjpeg-turbo 3.2.0 reads from it (after `ImageOps.exif_transpose`).
const JPEGS: [(&str, u32, u32, u32); 36] = [
    ("base-420-opt.jpg", 61, 47, 0xFF17BB77),
    ("base-420.jpg", 61, 47, 0x97129F40),
    ("base-422.jpg", 61, 47, 0x5B62A7C6),
    ("base-444.jpg", 61, 47, 0x8B3B273F),
    ("big-420.jpg", 240, 180, 0xF2C72E2E),
    ("big-prog.jpg", 240, 180, 0x49AED258),
    ("cmyk.jpg", 48, 32, 0x63051AED),
    ("grey-prog.jpg", 53, 40, 0x14341F76),
    ("grey.jpg", 53, 40, 0x63A9C0CF),
    ("odd-1x2.jpg", 61, 47, 0x1DD302B3),
    ("odd-1x4-prog.jpg", 61, 47, 0x2A18F0D6),
    ("odd-2x1-1x1-2x1.jpg", 61, 47, 0xFBB84EA7),
    ("odd-3x1.jpg", 61, 47, 0x8274BEA4),
    ("odd-4x1.jpg", 61, 47, 0x1FC972AD),
    ("odd-mixed-prog.jpg", 61, 47, 0x6CE7082D),
    ("one.jpg", 1, 1, 0xFFFFFF00),
    ("prog-420.jpg", 61, 47, 0xC5854435),
    ("prog-422.jpg", 61, 47, 0x2E559A37),
    ("prog-444.jpg", 61, 47, 0x8B3B273F),
    ("q100.jpg", 16, 16, 0xF83E497F),
    ("q5.jpg", 40, 24, 0xCA1AFFDA),
    ("restart-420.jpg", 61, 47, 0x97129F40),
    ("restart-prog.jpg", 61, 47, 0x89F4497D),
    ("rgb-keep.jpg", 61, 47, 0xEC9D5B8D),
    ("tall.jpg", 3, 97, 0xEC7B0CDB),
    ("turn-1.jpg", 24, 16, 0x58933F79),
    ("turn-2.jpg", 24, 16, 0x8FF12180),
    ("turn-3.jpg", 24, 16, 0x1F5FAF34),
    ("turn-4.jpg", 24, 16, 0xF42E7816),
    ("turn-5.jpg", 16, 24, 0xEC74BE65),
    ("turn-6.jpg", 16, 24, 0xAD78EA22),
    ("turn-7.jpg", 16, 24, 0xB922F7B7),
    ("turn-8.jpg", 16, 24, 0xD3CCE8A3),
    ("wide.jpg", 130, 3, 0x01EABBE2),
    ("ycck-420.jpg", 48, 32, 0xCAC8A4E2),
    ("ycck.jpg", 48, 32, 0xA7DBE315),
];

fn rgb(p: &crate::Image) -> Vec<u8> {
    p.pixels
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
        .collect()
}

#[test]
fn jpeg_gives_the_pixels_libjpeg_gives() {
    for (name, w, h, sum) in JPEGS {
        let data = file(name);
        let got = jpeg::decode(&data, 1 << 24).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((got.width, got.height), (w, h), "{name}");
        assert!(got.opaque);
        assert_eq!(crc32(0, &rgb(&got)), sum, "{name}");
        if !name.starts_with("turn-") || name == "turn-1.jpg" {
            assert_eq!(jpeg::size(&data), Some((w, h)), "{name}");
        }
    }
}

#[test]
fn jpeg_is_close_to_the_old_decoder() {
    // The old decoder rounds its cosine transform and smooths halved
    // colour its own way, so the two differ a little; how much is printed
    // and held under a ceiling.
    let mut report = String::new();
    let (mut compared, mut worst_of_all, mut worst_mean) = (0, 0u32, 0f64);
    for (name, w, h, _) in JPEGS {
        let data = file(name);
        if name.starts_with("turn-") {
            continue;
        }
        // Colour two samples wide: libjpeg does not smooth it and the
        // old decoder does. This one goes with libjpeg (the test above).
        if name == "tall.jpg" {
            continue;
        }
        let Some((ow, oh, old)) = old_jpeg(&data) else {
            report += &format!("{name}: the old decoder does not read it\n");
            continue;
        };
        assert_eq!((ow as u32, oh as u32), (w, h), "{name}");
        let got = rgb(&jpeg::decode(&data, 1 << 24).unwrap());
        let worst = got
            .iter()
            .zip(&old)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        let sum: u64 = got
            .iter()
            .zip(&old)
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        let mean = sum as f64 / got.len() as f64;
        report += &format!("{name}: largest difference {worst}, mean {mean:.3}\n");
        worst_of_all = worst_of_all.max(u32::from(worst));
        worst_mean = worst_mean.max(mean);
        compared += 1;
    }
    println!(
        "{report}{compared} compared: largest difference {worst_of_all}, largest mean {worst_mean:.3}"
    );
    assert!(
        compared >= 20 && worst_of_all <= 16 && worst_mean < 0.6,
        "{report}"
    );
}

/// The largest difference in one colour value let through between this
/// decoder and the old one where they are compared pixel by pixel.
const TOLERANCE: u32 = 3;

#[test]
fn jpeg_turns_as_exif_says() {
    // The same camera turn done here by plain index juggling.
    for turn in 1..=8u8 {
        let data = file(&format!("turn-{turn}.jpg"));
        let (w, h, old) = old_jpeg(&data).unwrap();
        let got = jpeg::decode(&data, 1 << 20).unwrap();
        let (nw, nh) = if turn >= 5 { (h, w) } else { (w, h) };
        assert_eq!(
            (got.width as usize, got.height as usize),
            (nw, nh),
            "turn {turn}"
        );
        for y in 0..nh {
            for x in 0..nw {
                // Undo the turn: mirror, then quarter turns.
                let (mut sx, mut sy) = (x, y);
                if turn >= 5 {
                    (sx, sy) = (sy, sx);
                }
                // After the swap, turns 5 to 8 are 1, 4, 3, 2 mirrored.
                let flip = match turn {
                    1 | 5 => (false, false),
                    2 | 8 => (true, false),
                    3 | 7 => (true, true),
                    _ => (false, true),
                };
                if flip.0 {
                    sx = w - 1 - sx;
                }
                if flip.1 {
                    sy = h - 1 - sy;
                }
                let o = &old[(sy * w + sx) * 3..][..3];
                let p = got.pixels[y * nw + x];
                for (ours, theirs) in [(p >> 16 & 255, o[0]), (p >> 8 & 255, o[1]), (p & 255, o[2])]
                {
                    assert!(
                        ours.abs_diff(u32::from(theirs)) <= TOLERANCE,
                        "turn {turn} at {x},{y}"
                    );
                }
            }
        }
    }
}

#[test]
fn jpeg_limits_and_damage() {
    let data = file("base-420.jpg");
    assert_eq!(
        jpeg::decode(&data, 61 * 47 - 1).err(),
        Some(Error::TooLarge)
    );
    // Cut anywhere: an error before the picture data starts, the part
    // that was read after.
    let scan = data.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    for n in 0..data.len() {
        let got = jpeg::decode(&data[..n], 1 << 20);
        if n < scan + 14 {
            assert!(got.is_err(), "cut at {n}");
        } else {
            let p = got.unwrap_or_else(|e| panic!("cut at {n}: {e}"));
            assert_eq!(p.pixels.len(), 61 * 47);
        }
    }
    // Half a file gives the top of the picture as the whole file does.
    let whole = jpeg::decode(&data, 1 << 20).unwrap();
    let half = jpeg::decode(&data[..scan + (data.len() - scan) / 2], 1 << 20).unwrap();
    assert!(whole.pixels[..61 * 8] == half.pixels[..61 * 8]);
    assert!(whole.pixels != half.pixels);
    // Any bytes changed, in any of the files: an error or a picture of
    // the size its header gives, never a panic.
    let mut rng = Rng(77);
    for (name, ..) in JPEGS {
        let good = file(name);
        for _ in 0..300 {
            let mut bad = good.clone();
            for _ in 0..1 + rng.below(4) {
                let at = rng.below(bad.len());
                bad[at] = rng.next() as u8;
            }
            if rng.below(8) == 0 {
                bad.truncate(rng.below(bad.len()));
            }
            if let Ok(p) = jpeg::decode(&bad, 1 << 16) {
                assert_eq!(
                    p.pixels.len() as u64,
                    u64::from(p.width) * u64::from(p.height)
                );
                assert!(p.pixels.len() <= 1 << 16);
            }
        }
    }
    // A restart marker brings the picture back after damage: the last
    // rows are as in the whole file.
    let good = file("restart-420.jpg");
    let whole = jpeg::decode(&good, 1 << 20).unwrap();
    let scan = good.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let mut bad = good.clone();
    let from = scan + 14 + 40;
    // The next restart marker after `from`; what lies between is lost.
    let next = from
        + good[from..]
            .windows(2)
            .position(|w| w[0] == 0xFF && (0xD0..=0xD7).contains(&w[1]))
            .unwrap();
    bad.drain(from..next);
    let mended = jpeg::decode(&bad, 1 << 20).unwrap();
    let tail = 61 * 40..61 * 47;
    assert!(whole.pixels[tail.clone()] == mended.pixels[tail]);
}

#[test]
fn pictures_by_their_first_bytes() {
    assert!(crate::picture(&file("rgb.png"), 1 << 20).unwrap().is_ok());
    assert!(crate::picture(&file("grey.jpg"), 1 << 20).unwrap().is_ok());
    assert!(crate::picture(b"GIF89a", 1 << 20).is_none());
    let mut p = png::decode(&file("rgba.png"), 1 << 20).unwrap();
    assert!(!p.opaque);
    let rgba = p.rgba();
    assert_eq!(rgba.len(), 37 * 29 * 4);
    p.premultiply();
    for (px, b) in p.pixels.iter().zip(rgba.as_chunks::<4>().0) {
        let a = u32::from(b[3]);
        let m = |c: u8| (u32::from(c) * a + 127) / 255;
        assert_eq!(*px, a << 24 | m(b[0]) << 16 | m(b[1]) << 8 | m(b[2]));
    }
}

#[test]
#[ignore = "writes our pixels of every JPEG in VROS_CODEC_FROM to VROS_CODEC_DUMP, for a look from outside"]
fn dump() {
    let (from, to) = (
        std::env::var("VROS_CODEC_FROM").unwrap(),
        std::env::var("VROS_CODEC_DUMP").unwrap(),
    );
    for entry in std::fs::read_dir(&from).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "jpg") {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        match jpeg::decode(&std::fs::read(&path).unwrap(), 1 << 24) {
            Ok(p) => {
                let rgb: Vec<u8> = p
                    .pixels
                    .iter()
                    .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
                    .collect();
                std::fs::write(format!("{to}/{name}.rgb"), rgb).unwrap();
            }
            Err(e) => println!("{name}: {e}"),
        }
    }
}

#[test]
#[ignore = "timing against the old decoders; run with --release -- --ignored speed --nocapture"]
fn speed() {
    use std::time::Instant;
    let time = |f: &mut dyn FnMut()| {
        let start = Instant::now();
        let mut n = 0u32;
        while start.elapsed().as_millis() < 400 {
            f();
            n += 1;
        }
        start.elapsed().as_secs_f64() * 1000.0 / f64::from(n)
    };
    // A photo-sized JPEG from the small one, tiled by Pillow, would be
    // better; these are what the tree has.
    for name in ["big-420.jpg", "big-prog.jpg", "base-444.jpg"] {
        let data = file(name);
        let ours = time(&mut || drop(jpeg::decode(&data, 1 << 24).unwrap()));
        let old = time(&mut || drop(old_jpeg(&data).unwrap()));
        println!("{name}: ours {ours:.3} ms, zune-jpeg {old:.3} ms");
    }
    let mut rng = Rng(9);
    let kind = Kind {
        colour: 6,
        depth: 8,
        interlaced: false,
        clear: false,
    };
    // Smooth rows, as pictures have, not noise.
    let big = {
        let noisy = make_png(kind, 1200, 900, 1, &mut rng);
        let p = png::decode(&noisy, 1 << 24).unwrap();
        let mut raw = Vec::new();
        for y in 0..900usize {
            raw.push(1);
            let mut prev = [0u8; 4];
            for x in 0..1200usize {
                let n = (p.pixels[y * 1200 + x] & 3) as u8;
                let px = [(x / 5) as u8, (y / 4) as u8, ((x + y) / 9) as u8 ^ n, 255];
                for i in 0..4 {
                    raw.push(px[i].wrapping_sub(prev[i]));
                }
                prev = px;
            }
        }
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut head = Vec::new();
        head.extend_from_slice(&1200u32.to_be_bytes());
        head.extend_from_slice(&900u32.to_be_bytes());
        head.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &head);
        chunk(
            &mut out,
            b"IDAT",
            &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6),
        );
        chunk(&mut out, b"IEND", &[]);
        out
    };
    same_as_old_png(&big, "the timed picture");
    let ours = time(&mut || drop(png::decode(&big, 1 << 24).unwrap()));
    let old = time(&mut || drop(old_png(&big)));
    println!(
        "PNG 1200 by 900, {} bytes: ours {ours:.2} ms, the png crate {old:.2} ms",
        big.len()
    );
    for (what, sample) in ["text", "noise", "a mix"]
        .iter()
        .zip(samples().into_iter().skip(4))
    {
        let packed = miniz_oxide::deflate::compress_to_vec(&sample, 6);
        let ours = time(&mut || drop(inflate::inflate(&packed, sample.len()).unwrap()));
        let old = time(&mut || drop(miniz_oxide::inflate::decompress_to_vec(&packed).unwrap()));
        let mb = sample.len() as f64 / 1e6;
        println!(
            "inflate {what} ({} bytes): ours {:.0} MB/s, miniz_oxide {:.0} MB/s",
            sample.len(),
            mb / ours * 1000.0,
            mb / old * 1000.0
        );
    }
}
