//! Writes a made-up VP9 stream that wanders through the whole format (see
//! `src/generate.rs`), as an IVF file, with the pictures this decoder
//! shows for it as raw 4:2:0:
//!
//! ```text
//! cargo run --release -p vros-vp9 --features generate --example generate -- <seed> <frames> out.ivf out.yuv
//! ```

use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        eprintln!("use: generate <seed> <frames> <out.ivf> <out.yuv>");
        std::process::exit(2);
    }
    let seed: u64 = args[0].parse().expect("the seed is a number");
    let frames: usize = args[1].parse().expect("the number of frames");
    let mut rng = vros_vp9::Rng::new(seed);
    let mut decoder = vros_vp9::Decoder::new();
    let mut shown = Vec::new();
    let mut yuv = std::io::BufWriter::new(std::fs::File::create(&args[3]).expect("creating the pictures file"));
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    // Hidden frames wait here to be packed with the next shown one, as
    // encoders do (a "superframe").
    let mut waiting: Vec<Vec<u8>> = Vec::new();
    let mut first_size = (0, 0);
    for _ in 0..frames {
        let frame = decoder.generate(&mut rng, &mut shown);
        let is_shown = !shown.is_empty();
        for picture in shown.drain(..) {
            if first_size == (0, 0) {
                first_size = (picture.width, picture.height);
            }
            for plane in &picture.planes {
                for y in 0..plane.height {
                    yuv.write_all(plane.row(y)).expect("writing");
                }
            }
        }
        waiting.push(frame);
        let pack = rng.chance(1, 2);
        if is_shown || waiting.len() == 8 || !pack {
            if waiting.len() == 1 || !is_shown || !pack {
                chunks.append(&mut waiting);
            } else {
                let largest = waiting.iter().map(Vec::len).max().unwrap_or(0);
                let bytes = (1..=4).find(|n| largest < 1usize << (8 * n)).unwrap_or(4);
                let marker = 0xc0 | ((bytes as u8 - 1) << 3) | (waiting.len() as u8 - 1);
                let mut chunk: Vec<u8> = waiting.concat();
                chunk.push(marker);
                for frame in &waiting {
                    chunk.extend_from_slice(&(frame.len() as u32).to_le_bytes()[..bytes]);
                }
                chunk.push(marker);
                chunks.push(chunk);
                waiting.clear();
            }
        }
    }
    chunks.append(&mut waiting);

    let mut ivf = Vec::new();
    ivf.extend_from_slice(b"DKIF");
    ivf.extend_from_slice(&0u16.to_le_bytes());
    ivf.extend_from_slice(&32u16.to_le_bytes());
    ivf.extend_from_slice(b"VP90");
    ivf.extend_from_slice(&(first_size.0 as u16).to_le_bytes());
    ivf.extend_from_slice(&(first_size.1 as u16).to_le_bytes());
    ivf.extend_from_slice(&30u32.to_le_bytes());
    ivf.extend_from_slice(&1u32.to_le_bytes());
    ivf.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
    ivf.extend_from_slice(&0u32.to_le_bytes());
    for (i, chunk) in chunks.iter().enumerate() {
        ivf.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        ivf.extend_from_slice(&(i as u64).to_le_bytes());
        ivf.extend_from_slice(chunk);
    }
    std::fs::write(&args[2], ivf).expect("writing the stream");
    let seen = decoder.seen();
    let names: Vec<&str> = (0..32).filter(|i| seen >> i & 1 == 1).map(|i| vros_vp9::seen::NAMES[i]).collect();
    eprintln!("used: {}", names.join(", "));
    eprintln!("seen: {seen:#010x}");
}
