//! Reads a WebM file and says what is in it; with a second name it also
//! decodes the first VP9 track to raw 4:2:0 pictures there:
//!
//! ```text
//! cargo run --release -p vros-media --example webm -- clip.webm [out.yuv] [--packets]
//! ```
//!
//! `--packets` lists every packet (track, time in nanoseconds, bytes, key).

use vros_media::webm::{Codec, Event, Kind, Reader};

fn main() {
    let mut names = Vec::new();
    let mut list = false;
    for arg in std::env::args().skip(1) {
        if arg == "--packets" {
            list = true;
        } else {
            names.push(arg);
        }
    }
    let Some(input) = names.first() else {
        eprintln!("use: webm <clip.webm> [out.yuv] [--packets]");
        std::process::exit(2);
    };
    let data = std::fs::read(input).expect("reading the file");
    let mut reader = Reader::new();
    let mut video = None;
    let mut decoder = vros_vp9::Decoder::new();
    let mut shown = Vec::new();
    let mut yuv = Vec::new();
    let (mut packets, mut pictures) = (0usize, 0usize);
    // In pieces, as a download would bring it.
    for piece in data.chunks(64 << 10) {
        reader.push(piece);
        loop {
            let event = match reader.pull() {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(e) => {
                    eprintln!("at byte {}: {e}", reader.position());
                    std::process::exit(1);
                }
            };
            match event {
                Event::Head(head) => {
                    match head.duration {
                        Some(d) => println!("plays for {:.3} s", d as f64 / 1e9),
                        None => println!("does not say how long it plays"),
                    }
                    for track in &head.tracks {
                        let what = match &track.kind {
                            Kind::Video(v) => format!("video {}x{}", v.width, v.height),
                            Kind::Audio(a) => {
                                format!("sound {} Hz, {} channels", a.rate, a.channels)
                            }
                            Kind::Other => "other".into(),
                        };
                        println!("track {}: {} {what}", track.number, track.codec_id);
                        if video.is_none() && track.codec == Codec::Vp9 {
                            video = Some(track.number);
                        }
                    }
                }
                Event::Cues(cues) => println!("{} places to jump to", cues.len()),
                Event::Packet(packet) => {
                    packets += 1;
                    if list {
                        println!(
                            "{} {} {} {}",
                            packet.track,
                            packet.time,
                            packet.data.len(),
                            if packet.key { "key" } else { "-" }
                        );
                    }
                    if Some(packet.track) == video && names.len() > 1 {
                        if let Err(e) = decoder.decode(&packet.data, &mut shown) {
                            eprintln!("packet at {} ns: {e}", packet.time);
                            std::process::exit(1);
                        }
                        pictures += shown.len();
                        for picture in shown.drain(..) {
                            picture.write_to(&mut yuv);
                        }
                    }
                }
            }
        }
    }
    println!("{packets} packets");
    if reader.held() > 0 {
        println!(
            "{} bytes at the end are part of an element cut short",
            reader.held()
        );
    }
    if let Some(output) = names.get(1) {
        std::fs::write(output, yuv).expect("writing the pictures");
        println!("{pictures} pictures written");
    }
}
