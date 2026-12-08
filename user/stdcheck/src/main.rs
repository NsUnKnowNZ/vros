//! The first std program on VROS (M3 steps 5-7). `runner` starts it from
//! the boot archive of `build/vros-std.img`; each check prints
//! `stdcheck: FAILED: ...` on failure, and `stdcheck: ok` comes last if
//! all passed. `bin/stdcheck child ...` is the child the process checks
//! start.
#![forbid(unsafe_code)]
// With key-based TLS (VROS, like Motor OS) clippy misreads `const {}`
// initializers in `thread_local!` as missing.
#![allow(clippy::missing_const_for_thread_local)]

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

type Outcome = Result<(), String>;

fn threads_and_mutex() -> Outcome {
    let total = Arc::new(Mutex::new(0u64));
    let handles: Vec<_> = (0..16u64)
        .map(|i| {
            let total = Arc::clone(&total);
            std::thread::spawn(move || {
                for _ in 0..1000 {
                    *total.lock().unwrap() += i;
                }
                i * 2
            })
        })
        .collect();
    let returned: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
    let sum = *total.lock().unwrap();
    if sum != 120_000 || returned != 240 {
        return Err(format!(
            "sum {sum} (want 120000), returned {returned} (want 240)"
        ));
    }
    Ok(())
}

fn channels() -> Outcome {
    let (tx, rx) = mpsc::channel();
    for t in 0..8u64 {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for i in 0..500 {
                tx.send(t * 1000 + i).unwrap();
            }
        });
    }
    drop(tx);
    let got: Vec<u64> = rx.iter().collect();
    let want: u64 = (0..8u64)
        .map(|t| (0..500).map(|i| t * 1000 + i).sum::<u64>())
        .sum();
    if got.len() != 4000 || got.iter().sum::<u64>() != want {
        return Err(format!("received {} messages", got.len()));
    }
    // A bounded channel blocks the sender until the receiver catches up.
    let (tx, rx) = mpsc::sync_channel(1);
    let producer = std::thread::spawn(move || (0..100).for_each(|i| tx.send(i).unwrap()));
    let n = rx.iter().count();
    producer.join().unwrap();
    if n != 100 {
        return Err(format!("sync_channel delivered {n} of 100"));
    }
    Ok(())
}

fn condvar_rwlock_barrier() -> Outcome {
    let pair = Arc::new((Mutex::new(false), Condvar::new()));
    let p2 = Arc::clone(&pair);
    let waker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        *p2.0.lock().unwrap() = true;
        p2.1.notify_all();
    });
    let mut ready = pair.0.lock().unwrap();
    while !*ready {
        ready = pair.1.wait(ready).unwrap();
    }
    drop(ready);
    waker.join().unwrap();
    // A wait with a timeout and no notification times out.
    let (g, t) = pair
        .1
        .wait_timeout(pair.0.lock().unwrap(), Duration::from_millis(5))
        .unwrap();
    drop(g);
    if !t.timed_out() {
        return Err("Condvar::wait_timeout did not time out".into());
    }
    let lock = Arc::new(RwLock::new(0));
    let barrier = Arc::new(Barrier::new(4));
    let hs: Vec<_> = (0..4)
        .map(|_| {
            let (lock, barrier) = (Arc::clone(&lock), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                *lock.write().unwrap() += 1;
                let _r = lock.read().unwrap();
            })
        })
        .collect();
    hs.into_iter().for_each(|h| h.join().unwrap());
    if *lock.read().unwrap() != 4 {
        return Err("RwLock lost an update".into());
    }
    Ok(())
}

thread_local! {
    static LOCAL: Cell<u32> = const { Cell::new(7) };
}

struct CountDrop;
static DROPS: AtomicUsize = AtomicUsize::new(0);
impl Drop for CountDrop {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
thread_local! {
    static OWNED: std::cell::RefCell<Option<CountDrop>> = const { std::cell::RefCell::new(None) };
}

fn thread_locals() -> Outcome {
    LOCAL.with(|l| l.set(1));
    let other = std::thread::spawn(|| {
        let first = LOCAL.with(Cell::get);
        LOCAL.with(|l| l.set(2));
        OWNED.with(|o| *o.borrow_mut() = Some(CountDrop));
        first
    })
    .join()
    .unwrap();
    if other != 7 || LOCAL.with(Cell::get) != 1 {
        return Err("thread_local! values are shared between threads".into());
    }
    if DROPS.load(Ordering::SeqCst) != 1 {
        return Err("a thread-local value was not dropped at thread exit".into());
    }
    let named = std::thread::Builder::new()
        .name("worker".into())
        .stack_size(256 << 10)
        .spawn(|| std::thread::current().name().map(str::to_owned))
        .unwrap()
        .join()
        .unwrap();
    if named.as_deref() != Some("worker") {
        return Err("thread name lost".into());
    }
    Ok(())
}

fn time() -> Outcome {
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_millis(20));
    let slept = t0.elapsed();
    if slept < Duration::from_millis(20) || slept > Duration::from_secs(2) {
        return Err(format!("sleep(20 ms) took {slept:?}"));
    }
    let a = std::time::SystemTime::now();
    if a.duration_since(std::time::UNIX_EPOCH).is_err() {
        return Err("SystemTime before the epoch".into());
    }
    Ok(())
}

fn memory_and_hashing() -> Outcome {
    // Hash maps seed themselves from `random_get`.
    let mut m = HashMap::new();
    for i in 0..10_000u32 {
        m.insert(i, i.wrapping_mul(2_654_435_761));
    }
    if m.len() != 10_000 || m[&1234] != 1234u32.wrapping_mul(2_654_435_761) {
        return Err("HashMap lost entries".into());
    }
    let s1 = std::hash::RandomState::new();
    let s2 = std::hash::RandomState::new();
    use std::hash::BuildHasher;
    if s1.hash_one(1u8) == s2.hash_one(1u8) && s1.hash_one(2u8) == s2.hash_one(2u8) {
        return Err("hash seeds repeat".into());
    }
    // A big allocation, touched, then freed and done again.
    for _ in 0..2 {
        let v = vec![1u8; 32 << 20];
        if v.iter().step_by(4096).map(|&b| b as usize).sum::<usize>() != (32 << 20) / 4096 {
            return Err("big Vec reads back wrong".into());
        }
    }
    let mut strings: Vec<String> = (0..20_000).map(|i| format!("item {i}")).collect();
    strings.retain(|s| s.ends_with('7'));
    if strings.len() != 2000 {
        return Err(format!("{} strings kept (want 2000)", strings.len()));
    }
    Ok(())
}

fn environment() -> Outcome {
    // `runner` starts us as `bin/stdcheck alpha beta` with VROS_RUNNER=1.
    let args: Vec<String> = std::env::args().collect();
    if args != ["bin/stdcheck", "alpha", "beta"] {
        return Err(format!("arguments {args:?}"));
    }
    if std::env::var("VROS_RUNNER").as_deref() != Ok("1") {
        return Err("VROS_RUNNER is not 1".into());
    }
    if std::env::vars().count() != 2 || std::env::var("HOME").is_ok() {
        return Err("variables beyond what runner passed".into());
    }
    let cpus = std::thread::available_parallelism().map_err(|e| e.to_string())?;
    println!("stdcheck: {cpus} CPU(s)");
    Ok(())
}

fn files() -> Outcome {
    use std::io::{ErrorKind, Read, Seek, SeekFrom};
    let text = std::fs::read_to_string("/data/hello.txt").map_err(|e| format!("read: {e}"))?;
    if text != "hello from the boot archive\n" {
        return Err(format!("hello.txt reads {text:?}"));
    }
    // Relative paths and `..` resolve from the namespace root.
    if std::fs::read("data/sub/../hello.txt").map_err(|e| e.to_string())? != text.as_bytes() {
        return Err("relative path read differs".into());
    }
    let pattern = std::fs::read("/data/pattern.bin").map_err(|e| e.to_string())?;
    if pattern.len() != 200 * 1024
        || pattern
            .iter()
            .enumerate()
            .any(|(i, &b)| b != (i % 251) as u8)
    {
        return Err("pattern.bin reads back wrong".into());
    }
    let mut f = std::fs::File::open("/data/pattern.bin").map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(100_000))
        .map_err(|e| e.to_string())?;
    let mut b = [0u8; 4];
    f.read_exact(&mut b).map_err(|e| e.to_string())?;
    if b != [
        (100_000 % 251) as u8,
        (100_001 % 251) as u8,
        (100_002 % 251) as u8,
        (100_003 % 251) as u8,
    ] {
        return Err("seek then read is wrong".into());
    }
    let m = std::fs::metadata("/data").map_err(|e| e.to_string())?;
    if !m.is_dir()
        || std::fs::metadata("/data/pattern.bin")
            .map_err(|e| e.to_string())?
            .len()
            != 200 * 1024
    {
        return Err("metadata wrong".into());
    }
    let mut names: Vec<String> = std::fs::read_dir("/data")
        .map_err(|e| e.to_string())?
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    if names != ["hello.txt", "pattern.bin", "sub"] {
        return Err(format!("read_dir lists {names:?}"));
    }
    let bin: Vec<_> = std::fs::read_dir("/bin")
        .map_err(|e| e.to_string())?
        .collect();
    if bin.len() != 2 {
        return Err(format!("/bin has {} entries", bin.len()));
    }
    match std::fs::read("/data/missing") {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        other => return Err(format!("missing file: {other:?}")),
    }
    match std::fs::write("/data/new", b"x") {
        Err(e) if e.kind() == ErrorKind::ReadOnlyFilesystem => {}
        other => return Err(format!("write: {other:?}")),
    }
    if !std::fs::read_to_string("/data/sub/empty")
        .map_err(|e| e.to_string())?
        .is_empty()
    {
        return Err("empty file is not empty".into());
    }
    if std::fs::canonicalize("data/./sub/../hello.txt").map_err(|e| e.to_string())?
        != std::path::Path::new("/data/hello.txt")
    {
        return Err("canonicalize".into());
    }
    // Many threads reading at once.
    let hs: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(|| std::fs::read("/data/pattern.bin").map(|v| v.len())))
        .collect();
    for h in hs {
        if h.join().unwrap().map_err(|e| e.to_string())? != 200 * 1024 {
            return Err("a concurrent read came back short".into());
        }
    }
    Ok(())
}

const EXE: &str = "bin/stdcheck";
const BIG: usize = 1 << 20;

fn pattern(i: usize) -> u8 {
    (i % 253) as u8
}

/// Child mode: `bin/stdcheck child <what> [arg]`.
fn child(what: &str, arg: Option<&str>) -> i32 {
    match what {
        "exit" => arg.and_then(|a| a.parse().ok()).unwrap_or(99),
        "echo" => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_err() {
                return 98;
            }
            print!("{}", input.to_uppercase());
            eprint!("err:{}", input.len());
            0
        }
        "big" => {
            let data: Vec<u8> = (0..BIG).map(pattern).collect();
            i32::from(std::io::stdout().write_all(&data).is_err())
        }
        "count" => {
            let mut data = Vec::new();
            if std::io::stdin().read_to_end(&mut data).is_err() {
                return 98;
            }
            let ok = data.iter().enumerate().all(|(i, &b)| b == pattern(i));
            print!("{} {ok}", data.len());
            0
        }
        "env" => {
            let var = std::env::var("STDCHECK_VAR").unwrap_or_default();
            let runner = std::env::var("VROS_RUNNER").is_ok();
            print!("{var} {runner} {}", std::env::args().count());
            0
        }
        "sleep" => {
            std::thread::sleep(Duration::from_secs(600));
            0
        }
        "spawn" => match Command::new(EXE).args(["child", "exit", "7"]).status() {
            Ok(s) => s.code().unwrap_or(97),
            Err(_) => 96,
        },
        _ => 95,
    }
}

fn processes() -> Outcome {
    let e = |e: std::io::Error| e.to_string();
    // Exit status through `status` (stdio inherited).
    let s = Command::new(EXE)
        .args(["child", "exit", "3"])
        .status()
        .map_err(e)?;
    if s.code() != Some(3) || s.success() {
        return Err(format!("exit 3 gave {s}"));
    }
    // stdin, stdout and stderr as pipes.
    let mut c = Command::new(EXE)
        .args(["child", "echo"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(e)?;
    c.stdin
        .take()
        .unwrap()
        .write_all(b"hello pipes")
        .map_err(e)?;
    let out = c.wait_with_output().map_err(e)?;
    if !out.status.success() || out.stdout != b"HELLO PIPES" || out.stderr != b"err:11" {
        return Err(format!("echo gave {out:?}"));
    }
    // 1 MiB through a pipe (the writer waits while the reader is behind).
    let out = Command::new(EXE)
        .args(["child", "big"])
        .output()
        .map_err(e)?;
    let good =
        out.stdout.len() == BIG && out.stdout.iter().enumerate().all(|(i, &b)| b == pattern(i));
    if !out.status.success() || !good {
        return Err(format!(
            "big output: {} bytes, {}",
            out.stdout.len(),
            out.status
        ));
    }
    // One child's stdout as another's stdin.
    let mut producer = Command::new(EXE)
        .args(["child", "big"])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(e)?;
    let out = Command::new(EXE)
        .args(["child", "count"])
        .stdin(producer.stdout.take().unwrap())
        .output()
        .map_err(e)?;
    producer.wait().map_err(e)?;
    if out.stdout != format!("{BIG} true").as_bytes() {
        return Err(format!(
            "chained pipes: {:?}",
            String::from_utf8_lossy(&out.stdout)
        ));
    }
    // Environment: set, removed, inherited.
    let out = Command::new(EXE)
        .args(["child", "env"])
        .env("STDCHECK_VAR", "x y")
        .env_remove("VROS_RUNNER")
        .output()
        .map_err(e)?;
    if out.stdout != b"x y false 3" {
        return Err(format!(
            "env child said {:?}",
            String::from_utf8_lossy(&out.stdout)
        ));
    }
    // Discarded output.
    let s = Command::new(EXE)
        .args(["child", "big"])
        .stdout(Stdio::null())
        .status()
        .map_err(e)?;
    if !s.success() {
        return Err(format!("big to null: {s}"));
    }
    // kill and try_wait.
    let mut c = Command::new(EXE)
        .args(["child", "sleep"])
        .spawn()
        .map_err(e)?;
    if c.try_wait().map_err(e)?.is_some() {
        return Err("sleeping child already ended".into());
    }
    if c.id() == 0 || c.id() == std::process::id() {
        return Err(format!("child id {} (ours {})", c.id(), std::process::id()));
    }
    c.kill().map_err(e)?;
    let s = c.wait().map_err(e)?;
    if s.success() {
        return Err(format!("killed child: {s}"));
    }
    // A child that starts a child.
    let s = Command::new(EXE)
        .args(["child", "spawn"])
        .status()
        .map_err(e)?;
    if s.code() != Some(7) {
        return Err(format!("grandchild: {s}"));
    }
    // Errors.
    let kind = |p: &str| Command::new(p).status().err().map(|e| e.kind());
    if kind("bin/nope") != Some(std::io::ErrorKind::NotFound) {
        return Err(format!("missing program: {:?}", kind("bin/nope")));
    }
    if kind("data/hello.txt") != Some(std::io::ErrorKind::PermissionDenied) {
        return Err(format!(
            "data file as program: {:?}",
            kind("data/hello.txt")
        ));
    }
    // An anonymous pipe within the process.
    let (mut r, mut w) = std::io::pipe().map_err(e)?;
    let writer = std::thread::spawn(move || w.write_all(&[7u8; 100_000]));
    let mut got = Vec::new();
    r.read_to_end(&mut got).map_err(e)?;
    writer
        .join()
        .map_err(|_| "pipe writer panicked")?
        .map_err(e)?;
    if got.len() != 100_000 || got.iter().any(|&b| b != 7) {
        return Err(format!("io::pipe gave {} bytes", got.len()));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("child") {
        let what = args.get(2).map(String::as_str).unwrap_or("");
        std::process::exit(child(what, args.get(3).map(String::as_str)));
    }
    println!("stdcheck: hello from std");
    eprintln!("stdcheck: stderr works too");
    type Check = (&'static str, fn() -> Outcome);
    let checks: [Check; 9] = [
        ("threads and Mutex", threads_and_mutex),
        ("mpsc channels", channels),
        ("Condvar, RwLock, Barrier", condvar_rwlock_barrier),
        ("thread_local!", thread_locals),
        ("Instant, sleep, SystemTime", time),
        ("heap and HashMap", memory_and_hashing),
        ("environment", environment),
        ("std::fs on the boot archive", files),
        ("std::process and pipes", processes),
    ];
    let start = Instant::now();
    let mut failed = 0;
    for (name, check) in checks {
        match check() {
            Ok(()) => println!("stdcheck: {name} ... ok"),
            Err(why) => {
                failed += 1;
                println!("stdcheck: FAILED: {name}: {why}");
            }
        }
    }
    println!("stdcheck: {:?} in all", start.elapsed());
    if failed == 0 {
        println!("stdcheck: ok");
    }
    std::process::exit(i32::from(failed != 0));
}
