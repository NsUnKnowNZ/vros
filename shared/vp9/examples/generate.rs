//! Writes a made-up VP9 stream that wanders through the whole format (see
//! `src/generate.rs`) as an IVF file, and the pictures this decoder shows
//! for it as raw 4:2:0:
//!
//! ```text
//! cargo run --release -p vros-vp9 --features generate --example generate -- <seed> <frames> out.ivf out.yuv
//! ```

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 4 {
        eprintln!("use: generate <seed> <frames> <out.ivf> <out.yuv>");
        std::process::exit(2);
    }
    let seed: u64 = args[0].parse().expect("the seed is a number");
    let frames: usize = args[1].parse().expect("the number of frames");
    let (chunks, shown, seen) = vros_vp9::made_stream(seed, frames);
    let size = shown.first().map_or((0, 0), |f| (f.width, f.height));
    std::fs::write(&args[2], vros_vp9::ivf::write(size.0, size.1, &chunks))
        .expect("writing the stream");
    let mut yuv = Vec::new();
    for picture in &shown {
        picture.write_to(&mut yuv);
    }
    std::fs::write(&args[3], yuv).expect("writing the pictures");
    let names: Vec<&str> = (0..32)
        .filter(|i| seen >> i & 1 == 1)
        .map(|i| vros_vp9::seen::NAMES[i])
        .collect();
    eprintln!("used: {}", names.join(", "));
    eprintln!("seen: {seen:#010x}");
}
