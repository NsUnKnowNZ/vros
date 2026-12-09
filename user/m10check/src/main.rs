//! `m10check`: the guest side of `cargo xtask test --m10` (docs/plans/M10.md
//! step 6). A std program using `audio` through `connect:audio`.
//!
//! - `m10check tone <seconds>`: plays 1 kHz at half scale, both channels,
//!   for `seconds`, lets it play out, and prints the frames played and the
//!   stream's under-runs.
//! - `m10check volume <after> <stream> <percent>`: once `stream` plays,
//!   waits `after` seconds and sets its volume; when it has ended, prints
//!   the audio panel (run as the client named `shell`, it sees it all).
#![forbid(unsafe_code)]
#![feature(rustc_private)]

use std::os::vros::rt::audio::{self, Stream};
use std::os::vros::rt::env;
use std::time::{Duration, Instant};

/// Frames per second.
const RATE: u64 = 48_000;
/// The tone's amplitude: half of full scale.
const AMPLITUDE: f64 = 16384.0;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("tone") if args.len() == 3 => tone(&args[2]),
        Some("volume") if args.len() == 5 => volume(&args[2], &args[3], &args[4]),
        _ => {
            eprintln!("usage: m10check tone <seconds> | volume <after> <stream> <percent>");
            2
        }
    };
    std::process::exit(code);
}

fn channel() -> Option<u32> {
    let ch = env::capability("connect:audio");
    if ch.is_none() {
        println!("m10check: no connect:audio capability");
    }
    ch
}

fn tone(seconds: &str) -> i32 {
    let Ok(seconds) = seconds.parse::<u64>() else {
        println!("m10check: bad duration {seconds}");
        return 2;
    };
    let Some(ch) = channel() else { return 1 };
    let mut stream = None;
    let start = Instant::now();
    while stream.is_none() {
        match Stream::open(ch, "tone") {
            Ok(s) => stream = Some(s),
            Err(e) if start.elapsed() > Duration::from_secs(20) => {
                println!("m10check: cannot open a stream: {e:?}");
                return 1;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let Some(mut stream) = stream else { return 1 };
    // One cycle of 1 kHz is exactly 48 frames.
    let cycle: Vec<u32> = (0..48)
        .map(|i| {
            let v = (AMPLITUDE * (2.0 * std::f64::consts::PI * i as f64 / 48.0).sin()).round()
                as i16 as u16 as u32;
            v | (v << 16)
        })
        .collect();
    let total = seconds * RATE;
    println!("m10check: playing 1 kHz for {seconds} s ({total} frames)");
    let started = Instant::now();
    let mut n: u64 = 0;
    let mut chunk = Vec::with_capacity(4096);
    while n < total {
        let room = stream.room().min((total - n) as usize);
        if room == 0 {
            let _ = stream.wait(std::os::vros::rt::clock_ns() + 1_000_000_000);
            continue;
        }
        chunk.clear();
        chunk.extend((0..room as u64).map(|i| cycle[((n + i) % 48) as usize]));
        n += stream.write(&chunk) as u64;
    }
    let underruns = stream.underruns();
    let taken = stream.taken();
    if let Err(e) = stream.close() {
        println!("m10check: close: {e:?}");
        return 1;
    }
    println!(
        "m10check: tone played {total} frames ({:.1} s of sound) in {:.1} s, {underruns} stream under-run(s) while playing ({taken} taken before closing)",
        total as f64 / RATE as f64,
        started.elapsed().as_secs_f64()
    );
    0
}

fn panel(ch: u32) -> String {
    let mut out = vec![0u8; 4096];
    match audio::status(ch, &mut out) {
        Ok(n) => String::from_utf8_lossy(&out[..n]).into_owned(),
        Err(e) => format!("(no panel: {e:?})"),
    }
}

fn volume(after: &str, target: &str, percent: &str) -> i32 {
    let (Ok(after), Ok(percent)) = (after.parse::<u64>(), percent.parse::<u32>()) else {
        println!("m10check: bad arguments");
        return 2;
    };
    let Some(ch) = channel() else { return 1 };
    let line = format!("stream {target} ");
    let start = Instant::now();
    while !panel(ch).contains(&line) {
        if start.elapsed() > Duration::from_secs(60) {
            println!("m10check: {target} never started playing");
            return 1;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("m10check: {target} is playing");
    std::thread::sleep(Duration::from_secs(after));
    match audio::set_volume(ch, target, percent) {
        Ok(()) => println!("m10check: volume of {target} set to {percent}% after {after} s"),
        Err(e) => {
            println!("m10check: cannot set the volume of {target}: {e:?}");
            return 1;
        }
    }
    for l in panel(ch).lines() {
        println!("m10check: panel: {l}");
    }
    while panel(ch).contains(&line) {
        std::thread::sleep(Duration::from_millis(500));
    }
    // The device stops a second after the last stream.
    std::thread::sleep(Duration::from_millis(1500));
    println!("m10check: {target} has ended");
    for l in panel(ch).lines() {
        println!("m10check: panel: {l}");
    }
    0
}
