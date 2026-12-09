//! The M8 exit criterion in the guest (docs/plans/M8.md step 8), through
//! `std::fs` on the root volume (`/volume`). A std program.
//!
//! - `m8check stress [MiB] [threads]`: threads create, write, rewrite,
//!   rename and delete files in their own directories until `MiB` (1024 by
//!   default) have been written in all, keeping a model of what each file
//!   holds; then sync, compare every file and directory with the model,
//!   and run the volume check.
//! - `m8check crash`: first verifies what an earlier boot left (the
//!   volume check, then every round its log records as synced), then
//!   writes rounds until the harness kills the machine. Round `i` writes
//!   `tmp`, renames it to `r<i>`, syncs, appends `i seed len` to `log` and
//!   syncs again, then deletes `r<i-16>`.
//!
//! File contents come from a seed, so a file is checked without keeping
//! its bytes.
#![forbid(unsafe_code)]
#![feature(rustc_private)]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const ROOT: &str = "/volume";
/// Rounds of the crash writer kept on the volume.
const KEEP: u64 = 16;

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Fills `buf` with the bytes at `offset` (a multiple of 8) of the file
/// made from `seed`.
fn content(seed: u64, offset: u64, buf: &mut [u8]) {
    for (i, chunk) in buf.chunks_mut(8).enumerate() {
        let mut s = seed ^ (offset / 8 + i as u64).wrapping_mul(0x2545_f491_4f6c_dd1d);
        let v = splitmix(&mut s).to_le_bytes();
        chunk.copy_from_slice(&v[..chunk.len()]);
    }
}

/// Writes the file made from `seed`, `len` bytes, at `path`.
fn write_file(path: &Path, seed: u64, len: u64) -> std::io::Result<()> {
    let mut f = File::create(path)?;
    let mut buf = vec![0u8; 256 << 10];
    let mut at = 0u64;
    while at < len {
        let n = (len - at).min(buf.len() as u64) as usize;
        content(seed, at, &mut buf[..n]);
        f.write_all(&buf[..n])?;
        at += n as u64;
    }
    Ok(())
}

/// Whether the file at `path` is the one made from `seed`, `len` bytes;
/// a description of the first difference if not.
fn verify_file(path: &Path, seed: u64, len: u64) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let size = f
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if size != len {
        return Err(format!("{}: {size} bytes, not {len}", path.display()));
    }
    let mut buf = vec![0u8; 256 << 10];
    let mut want = vec![0u8; 256 << 10];
    let mut at = 0u64;
    while at < len {
        let n = (len - at).min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..n])
            .map_err(|e| format!("{}: {e} at {at}", path.display()))?;
        content(seed, at, &mut want[..n]);
        if buf[..n] != want[..n] {
            let i = (0..n).find(|&i| buf[i] != want[i]).unwrap_or(0);
            return Err(format!(
                "{}: differs at byte {}",
                path.display(),
                at + i as u64
            ));
        }
        at += n as u64;
    }
    Ok(())
}

/// The volume check's report (first line: counts, `problems N`).
fn check() -> Result<String, String> {
    let mut buf = vec![0u8; 65536];
    std::os::vros::rt::fs::check(&mut buf)
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .map_err(|e| format!("check: {e:?}"))
}

fn clean(report: &str) -> bool {
    report
        .lines()
        .next()
        .is_some_and(|l| l.ends_with(" problems 0"))
}

/// Sizes: mostly small, some up to 1 MiB, a few up to 8 MiB.
fn size(r: u64) -> u64 {
    match r % 100 {
        0..70 => (r >> 8) % (16 << 10) + 1,
        70..95 => (r >> 8) % (1 << 20) + 1,
        _ => (r >> 8) % (8 << 20) + 1,
    }
}

/// File name -> (seed, length).
type Model = BTreeMap<String, (u64, u64)>;

/// One stress thread: until `budget` bytes are written. Returns its
/// model (name -> (seed, len)) and the bytes written.
fn stress_thread(t: usize, budget: u64) -> Result<(Model, u64, u64), String> {
    let dir = PathBuf::from(format!("{ROOT}/stress/t{t}"));
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut rng = 0x4d38_0000 + t as u64;
    let mut model = Model::new();
    let (mut written, mut ops, mut next) = (0u64, 0u64, 0u64);
    let err = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    while written < budget {
        let r = splitmix(&mut rng);
        ops += 1;
        let names: Vec<String> = model.keys().cloned().collect();
        let pick = |k: u64| names.get((k as usize) % names.len().max(1)).cloned();
        match r % 10 {
            // Create.
            0..4 => {
                let name = format!("f{next}");
                next += 1;
                let (seed, len) = (splitmix(&mut rng), size(splitmix(&mut rng)));
                let p = dir.join(&name);
                write_file(&p, seed, len).map_err(|e| err(&p, e))?;
                model.insert(name, (seed, len));
                written += len;
            }
            // Rewrite.
            4..6 => {
                if let Some(name) = pick(r >> 8) {
                    let (seed, len) = (splitmix(&mut rng), size(splitmix(&mut rng)));
                    let p = dir.join(&name);
                    write_file(&p, seed, len).map_err(|e| err(&p, e))?;
                    model.insert(name, (seed, len));
                    written += len;
                }
            }
            // Rename (sometimes over another file).
            6..8 => {
                if let Some(from) = pick(r >> 8) {
                    let to = if r & 0x100_0000 != 0 {
                        pick(r >> 32).unwrap_or_else(|| format!("f{next}"))
                    } else {
                        next += 1;
                        format!("f{}", next - 1)
                    };
                    if to == from {
                        continue;
                    }
                    let (a, b) = (dir.join(&from), dir.join(&to));
                    fs::rename(&a, &b).map_err(|e| err(&a, e))?;
                    if let Some(v) = model.remove(&from) {
                        model.insert(to, v);
                    }
                }
            }
            // Delete (more often once there are many).
            _ => {
                if names.len() > 8
                    && let Some(name) = pick(r >> 8)
                {
                    let p = dir.join(&name);
                    fs::remove_file(&p).map_err(|e| err(&p, e))?;
                    model.remove(&name);
                }
            }
        }
    }
    Ok((model, written, ops))
}

fn stress(mib: u64, threads: usize) -> bool {
    let start = Instant::now();
    let _ = fs::remove_dir_all(format!("{ROOT}/stress"));
    let budget = (mib << 20) / threads as u64;
    let handles: Vec<_> = (0..threads)
        .map(|t| std::thread::spawn(move || stress_thread(t, budget)))
        .collect();
    let mut ok = true;
    let mut models = Vec::new();
    let (mut written, mut ops) = (0, 0);
    for (t, h) in handles.into_iter().enumerate() {
        match h.join() {
            Ok(Ok((m, w, o))) => {
                written += w;
                ops += o;
                models.push((t, m));
            }
            Ok(Err(e)) => {
                println!("m8check: stress thread {t} FAILED: {e}");
                ok = false;
            }
            Err(_) => {
                println!("m8check: stress thread {t} panicked");
                ok = false;
            }
        }
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "m8check: stress wrote {} MiB in {ops} operations by {threads} threads in {secs:.1} s ({:.1} MiB/s)",
        written >> 20,
        (written as f64 / (1 << 20) as f64) / secs
    );
    // Durable, then compared with the model.
    if let Ok(f) = File::open(format!("{ROOT}/stress")) {
        let _ = f.sync_all();
    }
    let (mut files, mut bytes) = (0u64, 0u64);
    for (t, model) in &models {
        let dir = PathBuf::from(format!("{ROOT}/stress/t{t}"));
        let mut names: Vec<String> = match fs::read_dir(&dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect(),
            Err(e) => {
                println!("m8check: stress FAILED: {}: {e}", dir.display());
                ok = false;
                continue;
            }
        };
        names.sort();
        let want: Vec<&String> = model.keys().collect();
        if names.iter().collect::<Vec<_>>() != want {
            println!(
                "m8check: stress FAILED: {} lists {} names, the model {}",
                dir.display(),
                names.len(),
                want.len()
            );
            ok = false;
        }
        for (name, &(seed, len)) in model {
            if let Err(e) = verify_file(&dir.join(name), seed, len) {
                println!("m8check: stress FAILED: {e}");
                ok = false;
            }
            files += 1;
            bytes += len;
        }
    }
    println!(
        "m8check: stress verified {files} files, {} MiB",
        bytes >> 20
    );
    match check() {
        Ok(r) => {
            println!(
                "m8check: stress check: {}",
                r.trim_end().replace('\n', " | ")
            );
            ok &= clean(&r);
        }
        Err(e) => {
            println!("m8check: stress FAILED: {e}");
            ok = false;
        }
    }
    println!("m8check: stress {}", if ok { "PASSED" } else { "FAILED" });
    ok
}

/// FAT32 media the harness attached (`media/m8media`): the host's files
/// read, ours written for the host to read.
fn fat() -> bool {
    let root = PathBuf::from("/media/m8media");
    let mut problems = Vec::new();
    match fs::read(root.join("hello.txt")) {
        Ok(b) if b == b"hello from the host\n" => {}
        other => problems.push(format!("hello.txt: {other:?}")),
    }
    if let Err(e) = verify_file(
        &root.join("long name folder/data from the host.bin"),
        77,
        300_000,
    ) {
        problems.push(e);
    }
    let dir = root.join("from vros");
    let step = fs::create_dir(&dir)
        .and_then(|()| fs::write(dir.join("report.txt"), b"written by VROS\n"))
        .and_then(|()| write_file(&dir.join("big.bin"), 78, 2_500_000))
        .and_then(|()| fs::rename(root.join("hello.txt"), root.join("hello renamed.txt")))
        .and_then(|()| File::open(&root)?.sync_all());
    if let Err(e) = step {
        problems.push(format!("writing: {e}"));
    }
    if let Err(e) = verify_file(&dir.join("big.bin"), 78, 2_500_000) {
        problems.push(e);
    }
    let names: Vec<String> = fs::read_dir(&root)
        .map(|rd| {
            rd.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    println!(
        "m8check: fat {} (media/m8media holds {names:?}){}",
        if problems.is_empty() {
            "PASSED"
        } else {
            "FAILED"
        },
        if problems.is_empty() {
            String::new()
        } else {
            format!(": {}", problems.join("; "))
        }
    );
    problems.is_empty()
}

/// The crash log: round -> (seed, len), from complete lines.
fn read_log(path: &Path) -> BTreeMap<u64, (u64, u64)> {
    let text = fs::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let mut out = BTreeMap::new();
    for line in text.split_inclusive('\n').filter(|l| l.ends_with('\n')) {
        let v: Vec<u64> = line
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        if let [i, seed, len] = v[..] {
            out.insert(i, (seed, len));
        }
    }
    out
}

fn crash() -> ! {
    turn_sleeper_off();
    let dir = PathBuf::from(format!("{ROOT}/crash"));
    let log = dir.join("log");
    // What the last boot left.
    let report = check().unwrap_or_else(|e| e);
    let mut ok = clean(&report);
    println!(
        "m8check: crash check: {}",
        report.trim_end().replace('\n', " | ")
    );
    let _ = fs::create_dir_all(&dir);
    let rounds = read_log(&log);
    let last = rounds.keys().next_back().copied();
    let mut verified = 0;
    if let Some(last) = last {
        for (&i, &(seed, len)) in rounds.range(last.saturating_sub(KEEP - 1)..) {
            match verify_file(&dir.join(format!("r{i}")), seed, len) {
                Ok(()) => verified += 1,
                Err(e) => {
                    println!("m8check: crash FAILED: round {i}: {e}");
                    ok = false;
                }
            }
        }
    }
    println!(
        "m8check: crash verified {verified} file(s), last synced round {}: {}",
        last.map_or("none".into(), |l| l.to_string()),
        if ok { "ok" } else { "FAILED" }
    );
    let _ = fs::remove_file(dir.join("tmp"));
    // Rounds whose delete a kill lost.
    if let (Some(last), Ok(entries)) = (last, fs::read_dir(&dir)) {
        for e in entries.flatten() {
            let name = e.file_name().into_string().unwrap_or_default();
            if let Some(j) = name.strip_prefix('r').and_then(|n| n.parse::<u64>().ok())
                && j + KEEP <= last
            {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let mut log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .unwrap_or_else(|e| {
            println!("m8check: crash FAILED: {}: {e}", log.display());
            std::process::exit(1)
        });
    let mut rng = 0x4d38_c000 ^ std::os::vros::rt::clock_ns();
    let mut i = last.map_or(0, |l| l + 1);
    println!("m8check: crash writing from round {i}");
    loop {
        let (seed, len) = (
            splitmix(&mut rng),
            size(splitmix(&mut rng)) % (512 << 10) + 1,
        );
        let tmp = dir.join("tmp");
        let file = dir.join(format!("r{i}"));
        let step = write_file(&tmp, seed, len)
            .and_then(|()| fs::rename(&tmp, &file))
            .and_then(|()| File::open(&file)?.sync_all())
            .and_then(|()| log_file.write_all(format!("{i} {seed} {len}\n").as_bytes()))
            .and_then(|()| log_file.sync_all());
        if let Err(e) = step {
            println!("m8check: crash FAILED: round {i}: {e}");
            std::process::exit(1)
        }
        println!("m8check: round {i} synced");
        if i >= KEEP {
            let _ = fs::remove_file(dir.join(format!("r{}", i - KEEP)));
        }
        i += 1;
    }
}

/// Waits (up to 30 s) for `fs` to mount the volume.
fn wait_volume() {
    let start = Instant::now();
    while fs::metadata(ROOT).is_err() {
        if start.elapsed().as_secs() >= 30 {
            println!("m8check: FAILED: no volume at {ROOT} after 30 s");
            std::process::exit(1)
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A request to the supervisor; its answer.
fn supervisor(request: &str) -> Result<String, String> {
    use std::os::vros::rt::{env, fsproto, sys};
    let ch = env::capability("supervisor").ok_or("no supervisor capability")?;
    let mut buf = vec![0u8; 16384];
    buf[..request.len()].copy_from_slice(request.as_bytes());
    let got = sys::channel_call(ch, &mut buf, request.len(), &mut [], 0, 0)
        .map_err(|e| format!("{e:?}"))?;
    fsproto::reply_status(&buf[..got.bytes])
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .map_err(|e| format!("{request}: {e:?}"))
}

/// First boot of the crash test: turns `sleeper` off (the supervisor
/// saves that on the volume).
fn turn_sleeper_off() {
    match supervisor("services") {
        Ok(list) if list.lines().any(|l| l.starts_with("sleeper running")) => {
            match supervisor("off sleeper") {
                Ok(a) => println!("m8check: turned sleeper off ({a})"),
                Err(e) => println!("m8check: FAILED: off sleeper: {e}"),
            }
        }
        Ok(list) => println!(
            "m8check: sleeper is {}",
            list.lines()
                .find(|l| l.starts_with("sleeper "))
                .and_then(|l| l.split(' ').nth(1))
                .unwrap_or("missing")
        ),
        Err(e) => println!("m8check: FAILED: services: {e}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("sleep") {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    wait_volume();
    match args.first().map(String::as_str) {
        Some("stress") => {
            let mib = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(1024);
            let threads = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(4);
            let stress = stress(mib, threads);
            let fat = fs::metadata("/media/m8media").is_err() || fat();
            std::process::exit(if stress && fat { 0 } else { 1 })
        }
        Some("crash") => crash(),
        _ => {
            eprintln!("usage: m8check stress [MiB] [threads] | crash");
            std::process::exit(2)
        }
    }
}
