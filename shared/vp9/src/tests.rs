//! The decoder against the reference decoder's pictures.
//!
//! `tests/data/expected.txt` lists each clip of `tests/data` with the
//! number of pictures the reference decoder (libvpx) shows for it and a
//! checksum of their samples; `cargo xtask media-check --bless` writes it
//! from that decoder's output (tests/data/README.md).

extern crate std;

use alloc::vec::Vec;
use std::path::PathBuf;
use std::string::String;

use crate::{Decoder, Error, ivf, seen};

/// FNV-1a, 64 bits.
fn checksum(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

/// Each line of expected.txt: name, pictures, checksum.
fn expected() -> Vec<(String, usize, u64)> {
    let text = std::fs::read_to_string(data_dir().join("expected.txt")).expect("expected.txt");
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut parts = l.split_whitespace();
            let name = parts.next().expect("a name").into();
            let pictures = parts.next().and_then(|p| p.parse().ok()).expect("a count");
            let sum = parts
                .next()
                .and_then(|p| u64::from_str_radix(p, 16).ok())
                .expect("a checksum");
            (name, pictures, sum)
        })
        .collect()
}

/// Decodes a whole IVF file: the pictures as raw 4:2:0, how many, and
/// which parts of the format were used.
fn decode(file: &[u8]) -> Result<(Vec<u8>, usize, u32), Error> {
    let mut decoder = Decoder::new();
    let mut shown = Vec::new();
    let mut raw = Vec::new();
    let mut pictures = 0;
    for chunk in ivf::chunks(file).expect("an IVF file") {
        decoder.decode(chunk, &mut shown)?;
        pictures += shown.len();
        for picture in shown.drain(..) {
            picture.write_to(&mut raw);
        }
    }
    Ok((raw, pictures, decoder.seen()))
}

#[test]
fn every_clip_decodes_as_the_reference_decoder_does() {
    let expected = expected();
    assert!(expected.len() >= 20, "expected.txt lists the clips");
    let mut all = 0u32;
    for (name, pictures, sum) in expected {
        let file = std::fs::read(data_dir().join(&name)).expect("the clip");
        let (raw, count, used) = decode(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(count, pictures, "{name}: number of pictures");
        assert_eq!(checksum(&raw), sum, "{name}: the pictures differ");
        all |= used;
    }
    // Together the clips reach every part of the format the decoder
    // tells apart.
    let missed: Vec<&str> = (0..32)
        .filter(|i| all >> i & 1 == 0)
        .map(|i| seen::NAMES[i])
        .collect();
    assert!(missed.is_empty(), "no clip uses: {missed:?}");
}

/// A changed or cut clip may be refused or show other pictures; it must
/// not panic, and must not show a picture larger than the limit.
#[test]
fn damaged_clips_are_refused_or_decoded() {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as usize
    };
    let limit = 1 << 20;
    for (name, _, _) in expected() {
        let file = std::fs::read(data_dir().join(&name)).expect("the clip");
        let chunks: Vec<Vec<u8>> = ivf::chunks(&file)
            .expect("an IVF file")
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect();
        for _ in 0..6 {
            let mut decoder = Decoder::with_limit(limit);
            let mut shown = Vec::new();
            for chunk in chunks.iter().take(12) {
                let mut chunk = chunk.clone();
                match next() % 4 {
                    0 => {}
                    1 => chunk.truncate(next() % (chunk.len() + 1)),
                    _ => {
                        for _ in 0..1 + next() % 3 {
                            let at = next() % chunk.len().max(1);
                            if let Some(b) = chunk.get_mut(at) {
                                *b ^= 1 << (next() % 8);
                            }
                        }
                    }
                }
                let _ = decoder.decode(&chunk, &mut shown);
                for picture in shown.drain(..) {
                    assert!(picture.width * picture.height <= limit);
                }
            }
        }
    }
}

#[test]
fn nothing_and_nonsense_are_refused() {
    let mut decoder = Decoder::new();
    let mut shown = Vec::new();
    assert_eq!(decoder.decode(&[], &mut shown), Err(Error::Truncated));
    assert!(decoder.decode(&[0x00, 0x01, 0x02], &mut shown).is_err());
    // An inter frame before any key frame.
    assert!(
        decoder
            .decode(&[0x86, 0x00, 0x40, 0x92, 0x9c, 0x10, 0x00], &mut shown)
            .is_err()
    );
    // A picture over the limit: the header of a 4096 x 4096 key frame,
    // field by field (value, bits).
    let fields: [(u32, u32); 20] = [
        (2, 2), // frame_marker
        (0, 2), // profile
        (0, 1), // show_existing_frame
        (0, 1), // frame_type: key
        (1, 1), // show_frame
        (0, 1), // error_resilient_mode
        (0x49_83_42, 24),
        (2, 3), // color_space
        (0, 1), // color_range
        (4095, 16),
        (4095, 16),
        (0, 1),  // render size as the frame's
        (0, 2),  // refresh_frame_context, frame_parallel
        (0, 2),  // frame_context_idx
        (0, 10), // loop filter level, sharpness, deltas off
        (60, 8), // base_q_idx
        (0, 3),  // no quantiser deltas
        (0, 1),  // no segmentation
        (0, 2),  // tiles: one column (4096 wide may have more), one row
        (9, 16), // header_size_in_bytes
    ];
    let mut key = Vec::new();
    let mut used = 0;
    for (value, bits) in fields {
        for i in (0..bits).rev() {
            if used % 8 == 0 {
                key.push(0u8);
            }
            *key.last_mut().expect("a byte") |= ((value >> i & 1) as u8) << (7 - used % 8);
            used += 1;
        }
    }
    key.extend_from_slice(&[0; 16]);
    let mut small = Decoder::with_limit(64 * 64);
    assert_eq!(small.decode(&key, &mut shown), Err(Error::TooLarge));
    // The same header is taken by a decoder with the usual limit, and
    // then fails on its made-up contents or decodes them.
    let _ = Decoder::new().decode(&key, &mut shown);
    shown.clear();
    assert!(shown.is_empty());
}

/// The stream writer and the decoder agree: a stream made from a seed
/// decodes to the pictures it was made with. (That another decoder shows
/// the same pictures is what `cargo xtask media-check --made` checks.)
#[cfg(feature = "generate")]
#[test]
fn made_streams_decode_to_the_pictures_they_were_made_with() {
    for seed in 0..24 {
        let (chunks, pictures, _) = crate::made_stream(seed, 40);
        let mut decoder = Decoder::new();
        let mut shown = Vec::new();
        for chunk in &chunks {
            decoder
                .decode(chunk, &mut shown)
                .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        }
        assert_eq!(shown.len(), pictures.len(), "seed {seed}");
        for (i, (a, b)) in shown.iter().zip(&pictures).enumerate() {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            a.write_to(&mut x);
            b.write_to(&mut y);
            assert!(x == y, "seed {seed}, picture {i}");
        }
    }
}

/// The Boolean encoder writes what the Boolean decoder reads.
#[cfg(feature = "generate")]
#[test]
fn boolean_encoder_and_decoder_agree() {
    use crate::bits::{BoolDecoder, Rng, encode};
    let mut rng = Rng::new(7);
    for round in 0..200 {
        let n = rng.below(if round % 10 == 0 { 5000 } else { 60 }) as usize;
        let log: Vec<(u8, bool)> = (0..n)
            .map(|_| {
                let p = match rng.below(4) {
                    0 => 1,
                    1 => 255,
                    2 => 128,
                    _ => rng.range(1, 255) as u8,
                };
                (p, rng.chance(256 - u32::from(p), 256) ^ rng.chance(1, 8))
            })
            .collect();
        let data = encode(&log);
        let mut d = BoolDecoder::new(&data).expect("the marker bit");
        for (i, (p, bit)) in log.iter().enumerate() {
            assert_eq!(d.read(*p), *bit, "round {round}, bit {i}");
        }
    }
}
