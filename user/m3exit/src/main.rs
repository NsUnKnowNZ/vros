//! M3 exit criterion (ROADMAP.md): a std program using 64 threads, `mpsc`,
//! `Instant` and `std::fs` reads. Each thread reads `data/pattern.bin`
//! several times (whole and in pieces), checks every byte, and reports to
//! the main thread over a channel; prints `m3exit: ok` if all agree.
#![forbid(unsafe_code)]

use std::io::{Read, Seek, SeekFrom};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const THREADS: usize = 64;
const ROUNDS: usize = 4;
const FILE: &str = "/data/pattern.bin";

fn pattern(i: usize) -> u8 {
    (i % 251) as u8
}

/// What a thread sends back.
struct Report {
    thread: usize,
    bytes: usize,
    elapsed: Duration,
    error: Option<String>,
}

fn work(thread: usize) -> Result<usize, String> {
    let e = |e: std::io::Error| format!("thread {thread}: {e}");
    let mut total = 0;
    for round in 0..ROUNDS {
        let data = std::fs::read(FILE).map_err(e)?;
        if let Some(i) = (0..data.len()).find(|&i| data[i] != pattern(i)) {
            return Err(format!("thread {thread}: byte {i} differs (round {round})"));
        }
        total += data.len();
        // A piece at an offset that differs per thread.
        let mut f = std::fs::File::open(FILE).map_err(e)?;
        let at = (thread * 4099 + round * 977) % (data.len() - 5000);
        f.seek(SeekFrom::Start(at as u64)).map_err(e)?;
        let mut piece = [0u8; 5000];
        f.read_exact(&mut piece).map_err(e)?;
        if piece.iter().enumerate().any(|(i, &b)| b != pattern(at + i)) {
            return Err(format!("thread {thread}: piece at {at} differs"));
        }
        total += piece.len();
    }
    Ok(total)
}

fn main() {
    let start = Instant::now();
    let (tx, rx) = mpsc::channel::<Report>();
    let mut handles = Vec::with_capacity(THREADS);
    for thread in 0..THREADS {
        let tx = tx.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("worker-{thread}"))
            .spawn(move || {
                let t = Instant::now();
                let result = work(thread);
                let report = Report {
                    thread,
                    bytes: *result.as_ref().unwrap_or(&0),
                    elapsed: t.elapsed(),
                    error: result.err(),
                };
                tx.send(report).expect("main thread gone");
            });
        match spawned {
            Ok(h) => handles.push(h),
            Err(e) => {
                println!("m3exit: FAILED: cannot start thread {thread}: {e}");
                std::process::exit(1);
            }
        }
    }
    drop(tx);
    let mut seen = [false; THREADS];
    let mut failures = Vec::new();
    let (mut bytes, mut slowest) = (0, Duration::ZERO);
    // Every thread must report within a minute.
    let deadline = Instant::now() + Duration::from_secs(60);
    while seen.iter().any(|s| !s) {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(r) => {
                if std::mem::replace(&mut seen[r.thread], true) {
                    failures.push(format!("thread {} reported twice", r.thread));
                }
                failures.extend(r.error);
                bytes += r.bytes;
                slowest = slowest.max(r.elapsed);
            }
            Err(e) => {
                let missing = seen.iter().filter(|s| !**s).count();
                failures.push(format!("{missing} threads did not report: {e}"));
                break;
            }
        }
    }
    for h in handles {
        if h.join().is_err() {
            failures.push("a thread panicked".into());
        }
    }
    println!(
        "m3exit: {THREADS} threads read {} KiB in {:?} (slowest thread {:?})",
        bytes / 1024,
        start.elapsed(),
        slowest
    );
    println!(
        "measure: user::m3exit_ms {} ({THREADS} threads, {} KiB read)",
        start.elapsed().as_millis(),
        bytes / 1024
    );
    if failures.is_empty() {
        println!("m3exit: ok");
    } else {
        for f in &failures {
            println!("m3exit: FAILED: {f}");
        }
        std::process::exit(1);
    }
}
