//! Decodes a VP9 stream in an IVF file to raw 4:2:0 pictures, for
//! comparing with another decoder:
//!
//! ```text
//! cargo run --release -p vros-vp9 --example ivf -- clip.ivf out.yuv
//! ```
//!
//! With no output file it only decodes and prints how long that took.

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(input) = args.next() else {
        eprintln!("use: ivf <clip.ivf> [out.yuv]");
        std::process::exit(2);
    };
    let output = args.next();
    let data = std::fs::read(&input).expect("reading the clip");
    let chunks = vros_vp9::ivf::chunks(&data).expect("not an IVF file");
    let mut decoder = vros_vp9::Decoder::new();
    let mut shown = Vec::new();
    let mut yuv = Vec::new();
    let mut pictures = 0usize;
    let start = std::time::Instant::now();
    for (i, chunk) in chunks.iter().enumerate() {
        if let Err(e) = decoder.decode(chunk, &mut shown) {
            eprintln!("chunk {i}: {e}");
            std::process::exit(1);
        }
        pictures += shown.len();
        for picture in shown.drain(..) {
            if output.is_some() {
                picture.write_to(&mut yuv);
            }
        }
    }
    let took = start.elapsed();
    if let Some(output) = output {
        std::fs::write(output, yuv).expect("writing the pictures");
    }
    let seen = decoder.seen();
    let names: Vec<&str> = (0..32)
        .filter(|i| seen >> i & 1 == 1)
        .map(|i| vros_vp9::seen::NAMES[i])
        .collect();
    eprintln!("used: {}", names.join(", "));
    eprintln!("seen: {seen:#010x}");
    eprintln!(
        "{} chunks, {pictures} pictures in {:.3} s ({:.1} per second)",
        chunks.len(),
        took.as_secs_f64(),
        pictures as f64 / took.as_secs_f64()
    );
}
