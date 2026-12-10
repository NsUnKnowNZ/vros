//! Decodes a VP9 stream in an IVF file to raw 4:2:0 pictures, for
//! comparing with another decoder:
//!
//! ```text
//! cargo run --release -p vros-vp9 --example ivf -- clip.ivf out.yuv
//! ```
//!
//! With no output file it only decodes and prints how long that took.

use std::io::Write;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(input) = args.next() else {
        eprintln!("use: ivf <clip.ivf> [out.yuv]");
        std::process::exit(2);
    };
    let output = args.next();
    let data = std::fs::read(&input).expect("reading the clip");
    assert!(data.len() >= 32 && &data[..4] == b"DKIF", "not an IVF file");
    let header = usize::from(u16::from_le_bytes([data[6], data[7]]));
    let mut at = header;
    let mut decoder = vros_vp9::Decoder::new();
    let mut shown = Vec::new();
    let mut out = output.map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("creating the output")));
    let (mut chunks, mut frames) = (0usize, 0usize);
    let start = std::time::Instant::now();
    while at + 12 <= data.len() {
        let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        at += 12;
        let chunk = &data[at..(at + size).min(data.len())];
        at += size;
        if let Err(e) = decoder.decode(chunk, &mut shown) {
            eprintln!("chunk {chunks}: {e}");
            std::process::exit(1);
        }
        chunks += 1;
        for frame in shown.drain(..) {
            frames += 1;
            if let Some(out) = &mut out {
                for plane in &frame.planes {
                    for y in 0..plane.height {
                        out.write_all(plane.row(y)).expect("writing");
                    }
                }
            }
        }
    }
    let took = start.elapsed();
    let seen = decoder.seen();
    let names: Vec<&str> = (0..32).filter(|i| seen >> i & 1 == 1).map(|i| vros_vp9::seen::NAMES[i]).collect();
    eprintln!("used: {}", names.join(", "));
    eprintln!("seen: {seen:#010x}");
    eprintln!(
        "{chunks} chunks, {frames} pictures in {:.3} s ({:.1} per second)",
        took.as_secs_f64(),
        frames as f64 / took.as_secs_f64()
    );
}
