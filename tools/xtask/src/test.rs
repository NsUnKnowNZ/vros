//! `cargo xtask test`: the exit criteria of Milestones 1 and 2 (ROADMAP.md).
//!
//! Milestone 2: the kernel and user test suites pass on 1 and 4 vCPUs, the
//! IPC round trip stays within its ceiling and the idle system wakes at most
//! 5 times a second (both enforced only with hardware acceleration), and a
//! footprint report goes to `build/footprint.md` and the CI job summary.
//!
//! Milestone 1:
//! Boots the test image headless and checks, within the timeout:
//! 1. boot markers appear on serial in order;
//! 2. `init` runs at CPL 3 and prints a process table containing `1  init  running`;
//! 3. kernel time advances at the right rate: `init` waits one second of kernel
//!    time, and the host measures 0.8–1.6 s between its two serial lines;
//!    the timer interrupt count matches 100 Hz within 25%;
//! 4. the framebuffer region showing the process table matches the golden image;
//! 5. QEMU exits through `isa-debug-exit` with the success status.

mod apps;
mod browser;
mod default;
mod m10;
mod m11;
mod m12;
mod m13;
mod m14;
mod m15;
mod m16;
mod m17;
mod m18;
mod m7;
mod m8;
mod m9;
mod metrics;
mod random;
mod soak;

/// `cargo xtask test --all` (M13 step 7): every exit test, M1 to M13, and
/// the metrics run, one after another in one invocation, with one report
/// (`build/acceptance.txt`; each part keeps its own report too).
pub fn run_all() -> Result<()> {
    type Part = (&'static str, fn() -> Result<()>);
    let parts: [Part; 15] = [
        ("M1, M2 (suite, idle), std, default", || run(false)),
        ("M3", run_m3),
        ("M4", run_m4),
        ("M5", || run_m5(false)),
        ("M6", || run_m6(false)),
        ("M7", || run_m7(false)),
        ("M8", run_m8),
        ("M9", run_m9),
        ("M10", run_m10),
        ("M11", || run_m11(false)),
        ("M12", || run_m12(false)),
        ("M13", || run_m13(false)),
        ("M14", run_m14),
        ("M15", run_m15),
        ("metrics", run_metrics),
    ];
    let started = std::time::Instant::now();
    let mut report = format!(
        "VROS acceptance run ({}), {}\n\n",
        accel_label(),
        build::image(build::Kind::Normal, None)
            .map(|i| i.summary())
            .unwrap_or_else(|e| format!("default image: {e}"))
    );
    let mut failed = Vec::new();
    for (name, part) in parts {
        println!("== acceptance: {name}");
        let t = std::time::Instant::now();
        let result = part();
        let minutes = t.elapsed().as_secs_f64() / 60.0;
        match &result {
            Ok(()) => report.push_str(&format!("[PASS] {name} ({minutes:.1} min)\n")),
            Err(e) => {
                report.push_str(&format!("[FAIL] {name} ({minutes:.1} min): {e}\n"));
                failed.push(name);
            }
        }
        let _ = std::fs::write(root().join("build").join("acceptance.txt"), &report);
    }
    report.push_str(&format!(
        "\n{} of {} parts passed in {:.1} min; each part's report is in build/ (*-report.txt)\n",
        parts.len() - failed.len(),
        parts.len(),
        started.elapsed().as_secs_f64() / 60.0
    ));
    let _ = std::fs::write(root().join("build").join("acceptance.txt"), &report);
    println!("{report}");
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("acceptance FAILED: {}", failed.join(", ")))
    }
}

/// `cargo xtask soak [--hours H | --minutes M]` (M13 step 7).
pub fn soak(args: &[String]) -> Result<()> {
    soak::run(args)
}

use crate::screen::{Rgb, screendump};
use crate::{Result, build, qemu, root};
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MARKERS: [&str; 5] = [
    "boot: loaded",
    "kernel: paging on",
    "kernel: idt on",
    "kernel: timer on",
    "kernel: init spawned",
];
const WAITING: &str = "kernel: test image: waiting for the harness";
/// Console geometry (kernel `console.rs`): margin and line height in pixels.
const MARGIN: usize = 24;
const LINE_HEIGHT: usize = 20;
const GOLDEN_W: usize = 360;
const GOLDEN_H: usize = 2 * LINE_HEIGHT;
const QEMU_SUCCESS: i32 = 33;
/// ARCHITECTURE.md §12 targets and ceilings checked by the harness.
const IPC_TARGET_NS: f64 = 2_000.0;
const IPC_CEILING_NS: f64 = 5_000.0;
const IDLE_WAKEUPS_PER_S: f64 = 5.0;

/// Removes ANSI escape sequences and carriage returns.
fn clean(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

struct Check {
    name: &'static str,
    ok: bool,
    detail: String,
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_or(4444, |a| a.port())
}

/// One headless boot of a test image.
struct Session {
    /// Timestamped serial lines.
    lines: Vec<(Instant, String)>,
    /// Framebuffer at the "waiting for the harness" point, if requested.
    screen: Option<Rgb>,
    status: Option<std::process::ExitStatus>,
    /// Why the run ended early (fatal error, timeout, screenshot failure).
    failure: Option<String>,
    qemu_errors: String,
    command: String,
    elapsed: f64,
    /// The timeout this run had, in seconds.
    limit: f64,
}

fn timeout() -> Duration {
    Duration::from_secs(
        std::env::var("VROS_TEST_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30),
    )
}

/// Boots `image` with `smp` CPUs and collects serial output until the kernel
/// waits for the harness (taking a screenshot first if `screenshot`), the
/// machine exits, or the timeout (plus `extra` for long runs) passes.
fn boot(image: &std::path::Path, smp: u32, screenshot: bool, extra: Duration) -> Result<Session> {
    boot_with(image, smp, screenshot, extra, &mut |_| Vec::new())
}

/// [`boot`], and for each serial line, runs the QMP commands `hook`
/// returns for it (to type keys when the guest asks for them), with the
/// pseudo-commands `sleep:<ms>` and `kill` (ends QEMU's process).
fn boot_with(
    image: &std::path::Path,
    smp: u32,
    screenshot: bool,
    extra: Duration,
    hook: &mut dyn FnMut(&str) -> Vec<String>,
) -> Result<Session> {
    boot_driven(image, smp, screenshot, extra, hook, &mut Vec::new)
}

/// Runs harness commands: QMP commands in batches split by the
/// pseudo-commands `sleep:<ms>`, `vnc:WxH` (head 1's host window; 0x0
/// unplugs) and `kill` (ends QEMU's process).
fn run_commands(
    commands: Vec<String>,
    port: u16,
    child: &mut std::process::Child,
    failure: &mut Option<String>,
) {
    let mut batch: Vec<String> = Vec::new();
    for c in commands.into_iter().chain([String::from("sleep:0")]) {
        if let Some(size) = c.strip_prefix("vnc:") {
            // After the QMP commands before it (a screendump of that
            // head must see it first).
            if !batch.is_empty()
                && let Err(e) = crate::screen::qmp(port, &batch)
            {
                failure.get_or_insert(format!("QMP failed: {e}"));
            }
            batch.clear();
            let (w, h) = size.split_once('x').unwrap_or(("0", "0"));
            let result = crate::qemu::vnc_port()
                .ok_or_else(|| "no second output".to_string())
                .and_then(|p| {
                    crate::vnc::resize(p, w.parse().unwrap_or(0), h.parse().unwrap_or(0))
                });
            if let Err(e) = result {
                failure.get_or_insert(e);
            }
            continue;
        }
        if c == "kill" {
            // Ends QEMU at once (SIGKILL / TerminateProcess): requests in
            // flight never complete.
            let _ = child.kill();
            continue;
        }
        let Some(ms) = c.strip_prefix("sleep:") else {
            batch.push(c);
            continue;
        };
        let quits = batch.iter().any(|c| c.contains("\"quit\""));
        if !batch.is_empty()
            && let Err(e) = crate::screen::qmp(port, &batch)
            && !quits
        {
            failure.get_or_insert(format!("QMP failed: {e}"));
        }
        batch.clear();
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap_or(0)));
    }
}

/// [`boot_with`], and whenever the machine has printed nothing for half
/// a second, runs the commands `idle` returns (for a test that sends
/// input on its own time, not in answer to a line).
fn boot_driven(
    image: &std::path::Path,
    smp: u32,
    screenshot: bool,
    extra: Duration,
    hook: &mut dyn FnMut(&str) -> Vec<String>,
    idle: &mut dyn FnMut() -> Vec<String>,
) -> Result<Session> {
    let timeout = timeout() + extra;
    let port = free_port();
    let serial_port = free_port();
    let start = Instant::now();
    let (mut child, command) = qemu::spawn(
        image,
        &qemu::Mode::Test {
            qmp: port,
            serial: serial_port,
            smp,
        },
    )?;
    let mut stderr = child.stderr.take().ok_or("no QEMU stderr")?;
    let (err_tx, err_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        let _ = err_tx.send(text);
    });
    let qemu_stderr =
        |rx: &mpsc::Receiver<String>| rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();

    // QEMU holds the machine until the serial socket is connected.
    let mut serial = None;
    while serial.is_none() && start.elapsed() < timeout {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "QEMU exited before the machine started ({status})\ncommand: {command}\n{}",
                qemu_stderr(&err_rx)
            ));
        }
        match std::net::TcpStream::connect(("127.0.0.1", serial_port)) {
            Ok(stream) => serial = Some(stream),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let Some(mut stdin) = serial else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "QEMU did not open its serial port within {} s\ncommand: {command}\n{}",
            timeout.as_secs(),
            qemu_stderr(&err_rx)
        ));
    };
    let mut stdout = stdin
        .try_clone()
        .map_err(|e| format!("serial socket: {e}"))?;

    // Timestamped serial lines.
    let (tx, rx) = mpsc::channel::<(Instant, String)>();
    std::thread::spawn(move || {
        let mut pending = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == b'\n' {
                    let line = clean(&String::from_utf8_lossy(&pending));
                    pending.clear();
                    if tx.send((Instant::now(), line)).is_err() {
                        return;
                    }
                } else {
                    pending.push(b);
                }
            }
        }
    });

    let mut lines: Vec<(Instant, String)> = Vec::new();
    let mut screen = None;
    let mut failure = None;
    loop {
        let remaining = timeout.saturating_sub(start.elapsed());
        match rx.recv_timeout(remaining.min(Duration::from_millis(500))) {
            Ok(entry) => {
                let waiting = entry.1.contains(WAITING);
                let fatal = entry.1.contains("FATAL") || entry.1.contains("PANIC");
                run_commands(hook(&entry.1), port, &mut child, &mut failure);
                lines.push(entry);
                if fatal {
                    failure = Some("the kernel reported a fatal error".to_string());
                }
                if waiting {
                    if screenshot {
                        let shot = root().join("build").join("screen.ppm");
                        match screendump(port, &shot) {
                            Ok(rgb) => screen = Some(rgb),
                            Err(e) => failure = Some(format!("screenshot failed: {e}")),
                        }
                    }
                    let _ = stdin.write_all(b"x");
                    let _ = stdin.flush();
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                run_commands(idle(), port, &mut child, &mut failure);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if start.elapsed() >= timeout {
            failure.get_or_insert(format!("timed out after {} s", timeout.as_secs()));
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
    }

    crate::vnc::close();
    // Wait for QEMU to exit.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break Some(status);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    while let Ok(entry) = rx.try_recv() {
        lines.push(entry);
    }
    Ok(Session {
        lines,
        screen,
        status,
        failure,
        qemu_errors: qemu_stderr(&err_rx),
        command,
        elapsed: start.elapsed().as_secs_f64(),
        limit: timeout.as_secs_f64(),
    })
}

/// Runs every exit test: the M1 boot test on one CPU, the kernel and user
/// test suites on 1 and 4 CPUs, and the idle measurement on 1 and 4 CPUs.
/// Writes the footprint report. `bless` replaces the golden image.
pub fn run(bless: bool) -> Result<()> {
    let m1 = m1(bless);
    let mut footprint = Footprint::default();
    let suite = build::image(build::Kind::Suite, None).and_then(|image| {
        println!("suite image: {}", image.summary());
        let mut ok = true;
        for smp in [1, 4] {
            ok &= suite(&image, smp, &mut footprint)?;
        }
        Ok(ok)
    });
    let idle = build::image(build::Kind::Idle, None).and_then(|image| {
        println!("idle image: {}", image.summary());
        let mut ok = true;
        for smp in [1, 4] {
            ok &= idle(&image, smp, &mut footprint)?;
        }
        Ok(ok)
    });
    let std = std_checks();
    footprint.write();
    let default = default::run(4);
    match (m1, suite, idle, std, default) {
        (Ok(true), Ok(true), Ok(true), Ok(true), Ok(true)) => {
            println!("exit tests: PASSED (reports in build/)");
            Ok(())
        }
        (Err(e), _, _, _, _)
        | (_, Err(e), _, _, _)
        | (_, _, Err(e), _, _)
        | (_, _, _, Err(e), _)
        | (_, _, _, _, Err(e)) => Err(e),
        _ => Err("exit tests FAILED (reports in build/)".into()),
    }
}

fn std_checks() -> Result<bool> {
    let image = build::image(build::Kind::Std, None)?;
    println!("std image: {}", image.summary());
    let mut ok = true;
    for smp in [1, 4] {
        ok &= std_check(&image, smp)?;
    }
    Ok(ok)
}

/// `cargo xtask test --std`: only the std checks.
pub fn run_std() -> Result<()> {
    if std_checks()? {
        println!("std checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("std checks FAILED (reports in build/)".into())
    }
}

/// M3: the std program `stdcheck` runs as the first process and prints
/// `stdcheck: ok` after its own checks.
fn std_check(image: &build::Image, smp: u32) -> Result<bool> {
    let session = boot(&image.path, smp, false, Duration::ZERO)?;
    let mut checks = Vec::new();
    let failed: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.split("stdcheck: FAILED: ").nth(1))
        .collect();
    let ok = session
        .lines
        .iter()
        .any(|(_, l)| l.contains("stdcheck: ok"));
    checks.push(Check {
        name: "std programs run from the boot archive (stdcheck)",
        ok: ok && failed.is_empty(),
        detail: if failed.is_empty() {
            if ok {
                "ok".into()
            } else {
                "no \"stdcheck: ok\" line".into()
            }
        } else {
            failed.join("; ")
        },
    });
    runner_check(&session, &mut checks);
    exit_checks(&session, &mut checks);
    let passed = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS std check, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("std-smp{smp}-report.txt"), &report, passed);
    Ok(passed)
}

/// `runner` (the std images' first process) ran every program of its
/// `etc/run` and each exited with 0.
fn runner_check(session: &Session, checks: &mut Vec<Check>) {
    let summary = session.lines.iter().find_map(|(_, l)| {
        l.split("runner: ")
            .nth(1)
            .filter(|r| r.contains(" programs, "))
    });
    let failed: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.split("runner: FAILED: ").nth(1))
        .collect();
    checks.push(Check {
        name: "every program in etc/run exits with 0",
        ok: summary.is_some_and(|s| s.ends_with(" 0 failed")) && failed.is_empty(),
        detail: match (summary, failed.is_empty()) {
            (None, _) => "no \"runner: N programs\" line".into(),
            (Some(s), true) => s.to_string(),
            (Some(s), false) => format!("{s}: {}", failed.join("; ")),
        },
    });
}

/// `cargo xtask test --m3`: the M3 exit criterion (ROADMAP.md) on 1 and 4
/// CPUs: `m3exit` (64 threads, mpsc, Instant, std::fs) and the unit and
/// integration tests of regex, serde_json, hashbrown and crossbeam-channel.
pub fn run_m3() -> Result<()> {
    let image = build::image(build::Kind::Exit, None)?;
    println!("M3 image: {}", image.summary());
    let mut ok = true;
    for smp in [4, 1] {
        ok &= m3_check(&image, smp)?;
    }
    if ok {
        println!("M3 exit criterion: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M3 exit criterion FAILED (reports in build/)".into())
    }
}

/// Extra time for the M3 run (the test suites start thousands of
/// processes), in seconds; `VROS_M3_TIMEOUT` overrides it.
fn m3_extra() -> Duration {
    Duration::from_secs(
        std::env::var("VROS_M3_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1800),
    )
}

fn m3_check(image: &build::Image, smp: u32) -> Result<bool> {
    let session = boot(&image.path, smp, false, m3_extra())?;
    let mut checks = Vec::new();
    let threads = session.lines.iter().any(|(_, l)| l.contains("m3exit: ok"));
    let thread_failures: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.split("m3exit: FAILED: ").nth(1))
        .collect();
    checks.push(Check {
        name: "64 threads with mpsc, Instant and std::fs reads (m3exit)",
        ok: threads && thread_failures.is_empty(),
        detail: if thread_failures.is_empty() {
            measure_text(&session, "user::m3exit_ms").map_or_else(
                || {
                    if threads {
                        "ok".into()
                    } else {
                        "no \"m3exit: ok\" line".into()
                    }
                },
                |m| format!("ok, {m} ms"),
            )
        } else {
            thread_failures.join("; ")
        },
    });
    // Each test binary ends with libtest's summary line; `runner` says
    // which binary it was.
    let mut results = Vec::new();
    let mut last_result = None;
    for (_, l) in &session.lines {
        if let Some(r) = l.split("test result: ").nth(1) {
            last_result = Some(r.to_string());
        } else if l.contains("runner: RETRY: ") {
            // The first attempt's result is superseded by the retry's.
            last_result = None;
        } else if let Some(done) = l.split("runner: ").nth(1) {
            let program = done.split(" exited with ").next().unwrap_or(done);
            let program = program.strip_prefix("FAILED: ").unwrap_or(program);
            if program.starts_with("tests/") {
                let result = last_result
                    .take()
                    .unwrap_or_else(|| "no test result line".into());
                results.push(format!("{program}: {result}"));
            }
        }
    }
    // "ok. 61 passed; 0 failed; 2 ignored; 0 measured; ..."
    let count = |what: &str| -> u64 {
        results
            .iter()
            .flat_map(|r| r.split(';'))
            .filter_map(|part| {
                let n = part.trim().strip_suffix(what)?.trim_end();
                n.rsplit(' ').next()?.parse::<u64>().ok()
            })
            .sum()
    };
    let (passed, failed, ignored) = (count("passed"), count("failed"), count("ignored"));
    // Skipped with `--skip` (tools/crate-tests/README.md says why).
    let skipped = count("filtered out");
    let retries: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.split("runner: RETRY: ").nth(1))
        .collect();
    checks.push(Check {
        name: "a crate test binary passes at the first attempt (retried once under emulation only)",
        ok: retries.is_empty() || !qemu::accelerated(),
        detail: if retries.is_empty() {
            "no retries".into()
        } else {
            format!("retried: {}", retries.join("; "))
        },
    });
    checks.push(Check {
        name: "crate test suites (regex, serde_json, hashbrown, crossbeam-channel)",
        ok: !results.is_empty() && failed == 0 && results.iter().all(|r| r.contains(": ok.")),
        detail: format!(
            "{} test binaries: {passed} passed, {failed} failed, {ignored} ignored, {skipped} skipped",
            results.len()
        ),
    });
    runner_check(&session, &mut checks);
    exit_checks(&session, &mut checks);
    let ok = checks.iter().all(|c| c.ok);
    let mut report = session_report(
        &format!(
            "VROS M3 exit criterion, {smp} CPU(s) ({})\nimage sha256 {}\n\ntest binaries:\n{}",
            accel_label(),
            image.sha256,
            results.join("\n")
        ),
        &session,
        &checks,
    );
    report.push('\n');
    print_report(&format!("m3-smp{smp}-report.txt"), &report, ok);
    for r in &results {
        println!("  {smp} CPU: {r}");
    }
    print_measures(&session, smp);
    Ok(ok)
}

/// Everything after `name ` on a `measure:` line.
fn measure_text<'a>(session: &'a Session, name: &str) -> Option<&'a str> {
    session.lines.iter().find_map(|(_, l)| {
        l.split("measure: ")
            .nth(1)?
            .strip_prefix(name)?
            .strip_prefix(' ')
    })
}

/// The number after `name ` on a `measure:` line.
fn measure(session: &Session, name: &str) -> Option<f64> {
    measure_text(session, name)?.split(' ').next()?.parse().ok()
}

/// Prints a run's measured values: CI logs are the only place they can be
/// read from outside the runner.
fn print_measures(session: &Session, smp: u32) {
    for (_, l) in &session.lines {
        if let Some(m) = l.split("measure: ").nth(1) {
            println!("  measure ({smp} CPU): {m}");
        }
    }
}

/// Footprint figures (ROADMAP.md: from M2 on, every run records RAM,
/// wake-ups, boot time and `keel` size, for the CI summary).
#[derive(Default)]
struct Footprint {
    /// `(label, value)` rows in order.
    rows: Vec<(String, String)>,
}

impl Footprint {
    fn add(&mut self, label: impl Into<String>, value: impl Into<String>) {
        self.rows.push((label.into(), value.into()));
    }

    /// Writes `build/footprint.md`, prints it, and appends it to the GitHub
    /// Actions job summary when there is one.
    fn write(&mut self) {
        let (_, keel_lines) = crate::lint::count(&root().join("kernel").join("keel"));
        self.add(
            "`keel` size (non-blank lines; ceiling 10,000)",
            keel_lines.to_string(),
        );
        let mut text = format!(
            "### VROS footprint ({}, {})\n\n| Measure | Value |\n|---|---|\n",
            std::env::consts::OS,
            accel_label()
        );
        for (label, value) in &self.rows {
            text.push_str(&format!("| {label} | {value} |\n"));
        }
        let _ = std::fs::write(root().join("build").join("footprint.md"), &text);
        println!("{text}");
        if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
            let _ = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .and_then(|mut f| f.write_all(text.as_bytes()));
        }
    }
}

fn print_report(name: &str, report: &str, passed: bool) {
    let _ = std::fs::write(root().join("build").join(name), report);
    if passed {
        for line in report.lines().filter(|l| l.starts_with("[PASS]")) {
            println!("{line}");
        }
    } else {
        println!("{report}");
    }
}

fn session_report(title: &str, session: &Session, checks: &[Check]) -> String {
    let mut report = format!("{title}\nqemu: {}\n\n", session.command);
    for c in checks {
        report.push_str(&format!(
            "[{}] {}: {}\n",
            if c.ok { "PASS" } else { "FAIL" },
            c.name,
            c.detail
        ));
    }
    report.push_str("\nserial log:\n");
    for (_, line) in &session.lines {
        report.push_str(line);
        report.push('\n');
    }
    if !session.qemu_errors.trim().is_empty() {
        report.push_str("\nQEMU stderr:\n");
        report.push_str(&session.qemu_errors);
    }
    report
}

fn accel_label() -> &'static str {
    if qemu::accelerated() {
        "hardware acceleration"
    } else {
        "TCG (no hardware acceleration)"
    }
}

/// `cargo xtask test --m4`: the M4 image on 4 and 1 CPUs.
pub fn run_m4() -> Result<()> {
    let image = build::image(build::Kind::M4, None)?;
    println!("M4 image: {}", image.summary());
    let mut ok = true;
    for smp in [4, 1] {
        ok &= m4_check(&image, smp)?;
    }
    if ok {
        println!("M4 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M4 checks FAILED (reports in build/)".into())
    }
}

/// `cargo xtask test --m5`: the shell's golden screenshots at scale 1.0
/// and 1.5, then the M5 image on 4 CPUs (the exit criterion's machine,
/// docs/plans/M5.md step 10). `bless` replaces the golden images.
pub fn run_m5(bless: bool) -> Result<()> {
    let mut ok = true;
    for scale in [1000, 1500] {
        let image = build::image(build::Kind::M5Shell(scale), None)?;
        println!("M5 shell image: {}", image.summary());
        ok &= m5_shell_check(&image, scale, bless)?;
    }
    let image = build::image(build::Kind::M5, None)?;
    println!("M5 image: {}", image.summary());
    ok &= m5_check(&image, 4)?;
    if ok {
        println!("M5 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M5 checks FAILED (reports in build/)".into())
    }
}

/// The shell alone at `scale` (thousandths): its screen matches
/// `tests/golden/shell-<scale>.png` exactly.
fn m5_shell_check(image: &build::Image, scale: u32, bless: bool) -> Result<bool> {
    let label = format!("{}.{}", scale / 1000, scale % 1000 / 100);
    let shot = root().join("build").join(format!("m5-shell-{label}.ppm"));
    let _ = std::fs::remove_file(&shot);
    let file = shot.to_string_lossy().replace('\\', "\\\\");
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("shell: ready") {
            vec![format!(
                "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
            )]
        } else {
            Vec::new()
        }
    };
    let session = boot_with(&image.path, 4, false, Duration::from_secs(60), &mut hook)?;
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.as_str()).collect();
    let mut checks = Vec::new();
    let ready = text.iter().find(|l| l.contains("shell: ready"));
    checks.push(Check {
        name: "the shell shows its surfaces",
        ok: ready.is_some(),
        detail: ready.map_or_else(
            || {
                text.iter()
                    .find(|l| l.starts_with("shell: "))
                    .map_or("no line from the shell".into(), |l| l.to_string())
            },
            |l| l.to_string(),
        ),
    });
    let golden_path = root()
        .join("tests")
        .join("golden")
        .join(format!("shell-{label}.png"));
    let screen = std::fs::read(&shot)
        .map_err(|e| e.to_string())
        .and_then(|b| crate::screen::Rgb::parse_ppm(&b));
    let golden_check = match screen {
        Err(e) => Check {
            name: "shell screen matches its golden image",
            ok: false,
            detail: format!("no screenshot: {e}"),
        },
        Ok(actual) if bless => {
            actual.save_png(&golden_path)?;
            Check {
                name: "shell screen matches its golden image",
                ok: true,
                detail: format!("blessed {}", golden_path.display()),
            }
        }
        Ok(actual) => {
            let golden = crate::screen::Rgb::load_png(&golden_path);
            let ok = golden.as_ref().is_ok_and(|g| *g == actual);
            if !ok {
                let _ = actual.save_png(
                    &root()
                        .join("build")
                        .join(format!("shell-{label}-actual.png")),
                );
            }
            Check {
                name: "shell screen matches its golden image",
                ok,
                detail: match golden {
                    Ok(_) if ok => format!("tests/golden/shell-{label}.png, exact match"),
                    Ok(g) => {
                        let differ = g
                            .data
                            .chunks(3)
                            .zip(actual.data.chunks(3))
                            .filter(|(a, b)| a != b)
                            .count();
                        format!(
                            "{differ} pixels differ (actual saved as build/shell-{label}-actual.png)"
                        )
                    }
                    Err(e) => format!("cannot load the golden image: {e}"),
                },
            }
        }
    };
    checks.push(golden_check);
    exit_checks(&session, &mut checks);
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M5 shell at scale {label} ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("m5-shell-{label}-report.txt"), &report, ok);
    Ok(ok)
}

/// What `m5check` shows (user/m5check: the same numbers): size, place,
/// opacity and premultiplied colour of surfaces A, B and C.
const M5_A: (i32, i32, i32, i32, u32) = (200, 150, 480, 320, 0xFF30_60C0);
const M5_B: (i32, i32, i32, i32, u32) = (500, 300, 320, 240, 0x8080_8080);
const M5_C: (i32, i32, i32, i32, u32) = (100, 700, 160, 160, 0xFFE0_8020);
const M5_C_OPACITY: u8 = 192;

fn m5_check(image: &build::Image, smp: u32) -> Result<bool> {
    let shot = root().join("build").join("m5-static.ppm");
    let _ = std::fs::remove_file(&shot);
    let file = shot.to_string_lossy().replace('\\', "\\\\");
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("m5check: ") && line.contains("static frame ready") {
            vec![format!(
                "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
            )]
        } else {
            Vec::new()
        }
    };
    let extra = Duration::from_secs(
        std::env::var("VROS_M5_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(180),
    );
    let session = boot_with(&image.path, smp, false, extra, &mut hook)?;
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.as_str()).collect();
    let has = |s: &str| text.iter().any(|l| l.contains(s));
    let mut checks = Vec::new();
    checks.push(Check {
        name: "display drives virtio-gpu at 1920x1080 in its CPU reservation",
        ok: has("display: 1920x1080 at scale 1.000, 60 Hz, virtio-gpu 2D, reserved CPU time"),
        detail: text
            .iter()
            .find(|l| l.contains("display: "))
            .map_or("no display line".into(), |l| l.to_string()),
    });
    let screen = std::fs::read(&shot)
        .map_err(|e| e.to_string())
        .and_then(|b| crate::screen::Rgb::parse_ppm(&b));
    let (ok, detail) = match &screen {
        Ok(rgb) => m5_pixels(rgb),
        Err(e) => (false, format!("no screenshot: {e}")),
    };
    checks.push(Check {
        name: "surfaces composed with alpha and opacity over surface.sunken (screenshot)",
        ok,
        detail,
    });
    let shown = text
        .iter()
        .find_map(|l| l.split("m5check: second buffer shown ").nth(1));
    checks.push(Check {
        name: "a commit into the second buffer is shown and signalled",
        ok: shown.is_some(),
        detail: shown.map_or("no commit line from m5check".into(), |s| s.to_string()),
    });
    let anim = text.iter().find_map(|l| {
        let rest = l.split("m5check: animation: ").nth(1)?;
        let num = |key: &str| -> Option<u64> {
            let before = rest.split(key).next()?;
            before
                .rsplit(|c: char| !c.is_ascii_digit())
                .find(|t| !t.is_empty())?
                .parse()
                .ok()
        };
        Some((
            rest.to_string(),
            num(" frames")?,
            num(" missed")?,
            num(" us, max")?,
        ))
    });
    // ARCHITECTURE.md §12: frame time and presents are enforced with
    // hardware acceleration only; under TCG they are reported.
    let enforce = qemu::accelerated();
    checks.push(Check {
        name: "60 s animation: p99 frame time <= 4 ms, no missed presents (KVM only)",
        ok: anim.as_ref().is_some_and(|(_, frames, missed, p99)| {
            *frames > 0 && (!enforce || (*missed == 0 && *p99 <= 4000 && *frames >= 3000))
        }),
        detail: anim
            .as_ref()
            .map_or("no animation line from m5check".into(), |(t, ..)| {
                format!(
                    "{t}{}",
                    if enforce {
                        ""
                    } else {
                        " (reported only under TCG)"
                    }
                )
            }),
    });
    checks.push(Check {
        name: "m5check passes",
        ok: has("m5check: all checks passed"),
        detail: text
            .iter()
            .find(|l| l.contains("m5check: FAILED"))
            .map_or(String::new(), |l| l.to_string()),
    });
    exit_checks(&session, &mut checks);
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M5 checks, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("m5-smp{smp}-report.txt"), &report, ok);
    Ok(ok)
}

/// Compares sample pixels of the static frame with what `vros-ui`'s
/// blending gives for m5check's surfaces.
fn m5_pixels(rgb: &crate::screen::Rgb) -> (bool, String) {
    use vros_ui::canvas::{Paint, over, scale};
    let bg = Paint::from(&vros_tokens::Tokens::base().surface.sunken).0;
    let (a, b, c) = (M5_A.4, M5_B.4, scale(M5_C.4, M5_C_OPACITY));
    let samples = [
        ("background", 10, 10, bg),
        ("A", M5_A.0 + 20, M5_A.1 + 20, over(a, bg)),
        (
            "B over background",
            M5_B.0 + M5_B.2 - 20,
            M5_B.1 + M5_B.3 - 20,
            over(b, bg),
        ),
        ("B over A", M5_B.0 + 20, M5_B.1 + 20, over(b, over(a, bg))),
        ("C at 75% opacity", M5_C.0 + 20, M5_C.1 + 20, over(c, bg)),
    ];
    let mut ok = rgb.width == 1920 && rgb.height == 1080;
    let mut detail = format!("{}x{}", rgb.width, rgb.height);
    for (name, x, y, want) in samples {
        let at = (y as usize * rgb.width + x as usize) * 3;
        let got = rgb.data.get(at..at + 3).map(|p| (p[0], p[1], p[2]));
        let want = ((want >> 16) as u8, (want >> 8) as u8, want as u8);
        let hit = got == Some(want);
        ok &= hit;
        detail.push_str(&format!(
            "; {name} {}",
            if hit {
                "ok".to_string()
            } else {
                format!("{got:?}, expected {want:?}")
            }
        ));
    }
    (ok, detail)
}

/// Extra time for the M4 run (256 MiB read and hashed, twice), in
/// seconds; `VROS_M4_TIMEOUT` overrides it.
fn m4_extra() -> Duration {
    Duration::from_secs(
        std::env::var("VROS_M4_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(300),
    )
}

fn m4_check(image: &build::Image, smp: u32) -> Result<bool> {
    // m4check asks for keys on each keyboard in turn.
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("m4check: ready for pointer on") {
            let abs = |axis: &str, value: u32| {
                format!("{{\"type\":\"abs\",\"data\":{{\"axis\":\"{axis}\",\"value\":{value}}}}}")
            };
            let btn = |down: bool| {
                format!(
                    "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{{\"type\":\"btn\",\"data\":{{\"button\":\"left\",\"down\":{down}}}}}]}}}}"
                )
            };
            return vec![
                format!(
                    "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{},{}]}}}}",
                    abs("x", 16384),
                    abs("y", 8192)
                ),
                btn(true),
                btn(false),
            ];
        }
        let keys: &[&str] = if line.contains("m4check: ready for keys on input-virtio") {
            &["a", "b", "c"]
        } else if line.contains("m4check: ready for keys on input-ps2") {
            &["x", "y", "z"]
        } else {
            &[]
        };
        keys.iter()
            .map(|k| {
                format!(
                    "{{\"execute\":\"send-key\",\"arguments\":{{\"keys\":[{{\"type\":\"qcode\",\"data\":\"{k}\"}}]}}}}"
                )
            })
            .collect()
    };
    let session = boot_with(&image.path, smp, false, m4_extra(), &mut hook)?;
    let mut checks = Vec::new();
    supervisor_checks(&session, &mut checks);
    block_checks(&session, &mut checks)?;
    exit_checks(&session, &mut checks);
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M4 checks, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("m4-smp{smp}-report.txt"), &report, ok);
    Ok(ok)
}

/// Devices the harness attaches (qemu.rs), as (vendor, device), plus the
/// i8042 every q35 has.
const PRESENT_PCI: [(u16, u16); 3] = [(0x1AF4, 0x1042), (0x1AF4, 0x1052), (0x1AF4, 0x1044)];

/// The running processes under the supervisor are exactly the M4
/// manifest's services and the drivers for present devices. Services that
/// end by design (`once`, and `crash` and `flaky` between restarts) may
/// be missing.
fn process_table_check(text: &[&str], checks: &mut Vec<Check>) {
    let manifest = std::fs::read_to_string(root().join("tools").join("m4").join("manifest.toml"))
        .ok()
        .and_then(|t| vros_manifest::Manifest::parse(&t).ok());
    let Some(manifest) = manifest else {
        checks.push(Check {
            name: "process table = manifest services + drivers for present devices",
            ok: false,
            detail: "cannot read tools/m4/manifest.toml".into(),
        });
        return;
    };
    let ending = ["once", "crash", "flaky"];
    let services = manifest.service.iter().map(|s| s.name.as_str());
    let drivers = manifest.driver.iter().filter(|d| {
        d.enabled
            && (d.legacy.as_deref() == Some("i8042")
                || d.pci
                    .is_some_and(|m| PRESENT_PCI.contains(&(m.vendor, m.device))))
    });
    let allowed: std::collections::BTreeSet<&str> = std::iter::once("supervisor")
        .chain(services)
        .chain(drivers.map(|d| d.name.as_str()))
        .collect();
    let line = text
        .iter()
        .find_map(|l| l.split("m4check: running processes: ").nth(1));
    let running: std::collections::BTreeSet<&str> = line
        .map(|l| l.split_whitespace().collect())
        .unwrap_or_default();
    let unexpected: Vec<&&str> = running.difference(&allowed).collect();
    let missing: Vec<&&str> = allowed
        .difference(&running)
        .filter(|n| !ending.contains(n))
        .collect();
    checks.push(Check {
        name: "process table = manifest services + drivers for present devices",
        ok: line.is_some() && unexpected.is_empty() && missing.is_empty(),
        detail: match line {
            None => "no process line from m4check".into(),
            Some(l) => format!(
                "{} (unexpected {unexpected:?}, missing {missing:?}; init runs above them)",
                l.trim()
            ),
        },
    });
}

/// blk-virtio: the whole data disk read through it hashes as the harness
/// wrote it.
fn block_checks(session: &Session, checks: &mut Vec<Check>) -> Result<()> {
    let (_, want) = crate::disk::data_disk()?;
    let line = session.lines.iter().find_map(|(_, l)| {
        l.split("m4check: read ")
            .nth(1)
            .filter(|r| r.contains("through blk-virtio"))
    });
    let got = line.and_then(|l| l.rsplit("blake3 ").next());
    checks.push(Check {
        name: "the 256 MiB data disk read through blk-virtio matches (BLAKE3)",
        ok: got.is_some_and(|g| g.trim() == want),
        detail: line.map_or("no read line from m4check".into(), |l| {
            format!("{} (harness {want})", l.trim())
        }),
    });
    // Killed halfway through a second read: restarted within 500 ms (host
    // time between devmgr's kill and its restart lines), same hash.
    let at = |needle: &str| {
        session
            .lines
            .iter()
            .find(|(_, l)| l.contains(needle))
            .map(|(t, _)| *t)
    };
    let kill = at("devmgr: killing blk-virtio");
    let restart_ms = kill.and_then(|k| {
        session
            .lines
            .iter()
            .find(|(t, l)| *t >= k && l.contains("devmgr: started blk-virtio (pid"))
            .map(|(t, _)| t.duration_since(k).as_millis())
    });
    let same = session.lines.iter().any(|(_, l)| {
        l.contains("m4check: read again with blk-virtio killed at") && l.ends_with("same blake3")
    });
    checks.push(Check {
        name: "blk-virtio killed mid-read: back within 500 ms, client reconnects, same BLAKE3",
        ok: same && restart_ms.is_some_and(|ms| ms <= 500),
        detail: format!(
            "restart {} (host time), hash {}",
            restart_ms.map_or("not seen".into(), |ms| format!("{ms} ms")),
            if same { "same" } else { "not confirmed" }
        ),
    });
    Ok(())
}

/// The supervisor and the services of `tools/m4/manifest.toml`.
fn supervisor_checks(session: &Session, checks: &mut Vec<Check>) {
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.as_str()).collect();
    let find = |needle: &str| text.iter().position(|l| l.contains(needle));
    let has = |needle: &str| find(needle).is_some();
    let (fs, check) = (
        find("supervisor: started fs (pid"),
        find("supervisor: started m4check (pid"),
    );
    checks.push(Check {
        name: "services start in dependency order (fs before m4check)",
        ok: matches!((fs, check), (Some(a), Some(b)) if a < b),
        detail: format!("fs at line {fs:?}, m4check at line {check:?}"),
    });
    let failures: Vec<&str> = text
        .iter()
        .filter_map(|l| l.split("m4check: FAILED: ").nth(1))
        .collect();
    checks.push(Check {
        name: "a service gets exactly its capabilities and account limits (m4check)",
        ok: has("m4check: all checks passed") && failures.is_empty(),
        detail: if failures.is_empty() {
            "connect:fs works, no other handles, 8 MiB limit holds".into()
        } else {
            failures.join("; ")
        },
    });
    checks.push(Check {
        name: "service output reaches the log (stdout channel)",
        ok: has("flaky: VROS_RESTARTS=0") && has("chatty: line 63"),
        detail: "flaky and chatty lines on the console".into(),
    });
    checks.push(Check {
        name: "a failed service restarts at once (flaky)",
        ok: has("exited with 1 after") && has("flaky: VROS_RESTARTS=1"),
        detail: text
            .iter()
            .find(|l| l.contains("supervisor: flaky (pid"))
            .map_or("no exit line for flaky".into(), |l| l.trim().to_string()),
    });
    let delays: Vec<u64> = text
        .iter()
        .filter(|l| l.contains("supervisor: crash (pid"))
        .filter_map(|l| {
            l.split("restarting in ")
                .nth(1)?
                .strip_suffix(" ms")?
                .parse()
                .ok()
        })
        .collect();
    checks.push(Check {
        name: "repeated failures back off (0, 100, 200, 400 ms)",
        ok: delays.starts_with(&[0, 100, 200, 400]),
        detail: format!("delays {delays:?}"),
    });
    checks.push(Check {
        name: "on-failure leaves a clean exit stopped (once)",
        ok: text
            .iter()
            .any(|l| l.contains("supervisor: once (pid") && l.contains("not restarted")),
        detail: "once exited with 0".into(),
    });
    let kept = text
        .iter()
        .find_map(|l| l.split("supervisor: log chatty: ").nth(1));
    checks.push(Check {
        name: "the log ring keeps at most log_kib (chatty: 1 KiB)",
        ok: kept.is_some_and(|k| k.starts_with("1024 bytes kept")),
        detail: kept.unwrap_or("no log report for chatty").to_string(),
    });
    let restarted = text.iter().find_map(|l| {
        l.split("m4check: test-driver killed, reset, restarted and answered again in ")
            .nth(1)
    });
    checks.push(Check {
        name: "devmgr starts a driver per matching device, resets and restarts it after a kill, clients reconnect",
        ok: has("devmgr: started test-driver (pid")
            && has("was killed after")
            && has("function reset; restarting in 0 ms")
            && has("test-driver: driving 1af4:1044 (VROS_RESTARTS=1)")
            && restarted.is_some(),
        detail: restarted.map_or("no restart line from m4check".into(), |r| format!("back in {r}")),
    });
    checks.push(Check {
        name: "keys typed through QMP arrive from input-virtio, then from input-ps2 (HID usages)",
        ok: has("m4check: keys arrived: a b c from input-virtio, x y z from input-ps2"),
        detail: if has("m4check: keys arrived") {
            let again = text
                .iter()
                .filter(|l| l.contains("m4check: no key events after 3 s"))
                .count();
            format!(
                "a b c via virtio-input, x y z via the i8042 after input-virtio was stopped{}",
                if again > 0 {
                    format!(" (keys typed again {again} time(s): QEMU dropped them)")
                } else {
                    String::new()
                }
            )
        } else {
            "no keys line from m4check".into()
        },
    });
    let pointer = text
        .iter()
        .find_map(|l| l.split("m4check: pointer at ").nth(1));
    checks.push(Check {
        name: "a tablet move and click through QMP arrive from input-virtio (pointer and button events)",
        ok: pointer.is_some(),
        detail: pointer.map_or_else(
            || {
                text.iter()
                    .find(|l| l.contains("m4check: FAILED: pointer"))
                    .map_or("no pointer line from m4check".into(), |l| l.trim().to_string())
            },
            |p| format!("at {p}"),
        ),
    });
    process_table_check(&text, checks);
    // A driver's stray DMA: blocked, logged with the pid of the driver
    // that owns the domain, and the system goes on.
    // Kernel lines reach the console before the driver's own output
    // (which goes through devmgr's and the supervisor's logs), so look at
    // the whole log; the driver is the test-driver instance started last
    // before m4check saw its request done.
    let done = find("m4check: the test driver's stray DMA is done; still running");
    let driver_pid = done.and_then(|d| {
        text[..d]
            .iter()
            .rev()
            .find_map(|l| l.split("devmgr: started test-driver (pid ").nth(1))
            .and_then(|r| r.split(')').next())
    });
    let blocked = text
        .iter()
        .find(|l| l.contains("kernel: iommu: blocked DMA write to 0x70000000"));
    checks.push(Check {
        name: "DMA outside a driver's domain is blocked, logged with its pid, system keeps running",
        ok: blocked
            .is_some_and(|l| driver_pid.is_some_and(|p| l.ends_with(&format!("of pid {p}"))))
            && done.is_some(),
        detail: blocked.map_or("no blocked-DMA line after the request".into(), |l| {
            format!(
                "{} (test-driver pid {})",
                l.trim(),
                driver_pid.unwrap_or("?")
            )
        }),
    });
    checks.push(Check {
        name: "init starts the supervisor and ends with it",
        ok: has("init: supervisor exited with 0"),
        detail: text
            .iter()
            .find(|l| l.contains("init: supervisor exited"))
            .map_or("no line from init".into(), |l| l.trim().to_string()),
    });
}

fn exit_checks(session: &Session, checks: &mut Vec<Check>) {
    let code = session.status.and_then(|s| s.code());
    checks.push(Check {
        name: "QEMU exits via isa-debug-exit (success)",
        ok: code == Some(QEMU_SUCCESS),
        detail: code.map_or("did not exit".into(), |c| format!("exit status {c}")),
    });
    let limit = session.limit;
    checks.push(Check {
        name: "within the timeout",
        ok: session.failure.is_none() && session.elapsed <= limit + 10.0,
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s (limit {limit} s)", session.elapsed)),
    });
}

/// The kernel (and later user) test suite: every `test:` line must say `ok`
/// and the summary must report no failures.
fn suite(image: &build::Image, smp: u32, footprint: &mut Footprint) -> Result<bool> {
    let session = boot(&image.path, smp, false, Duration::ZERO)?;
    let mut checks = Vec::new();
    let tests: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.strip_prefix("test: "))
        .collect();
    let failed: Vec<&str> = tests
        .iter()
        .copied()
        .filter(|t| !t.ends_with("... ok"))
        .collect();
    let summaries: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.strip_prefix("tests: "))
        .collect();
    let has = |suite: &str| summaries.iter().any(|s| s.starts_with(suite));
    checks.push(Check {
        name: "kernel and user test suites",
        ok: !tests.is_empty()
            && failed.is_empty()
            && has("kernel:")
            && has("user:")
            && summaries.iter().all(|s| s.ends_with(" 0 failed")),
        detail: if failed.is_empty() {
            if summaries.is_empty() {
                "no summary line".to_string()
            } else {
                summaries.join("; ")
            }
        } else {
            format!("failed: {}", failed.join("; "))
        },
    });
    let online = session.lines.iter().find_map(|(_, l)| {
        let rest = l.split("kernel: smp: ").nth(1)?;
        rest.split_once(" of ")?.0.parse::<u32>().ok()
    });
    checks.push(Check {
        name: "every vCPU started",
        ok: online == Some(smp),
        detail: online.map_or("no smp line".into(), |n| format!("{n} of {smp} online")),
    });
    // M4: the kernel maps PCIe configuration space and sees the IOMMU.
    let found = |prefix: &str| {
        session
            .lines
            .iter()
            .find_map(|(_, l)| l.split(prefix).nth(1).map(str::to_string))
    };
    let (ecam, dmar) = (
        found("kernel: pci: segment "),
        found("kernel: iommu: DMAR "),
    );
    checks.push(Check {
        name: "PCIe ECAM mapped and VT-d unit listed (MCFG, DMAR)",
        ok: ecam.is_some() && dmar.is_some(),
        detail: format!(
            "ECAM: {}; DMAR: {}",
            ecam.as_deref().unwrap_or("missing"),
            dmar.as_deref().unwrap_or("missing")
        ),
    });
    // ARCHITECTURE.md §12: target 2 µs, hard ceiling 5 µs; timing limits are
    // enforced only with hardware acceleration.
    let ipc = measure(&session, "user::ipc_round_trip_ns");
    let enforce = qemu::accelerated();
    checks.push(Check {
        name: "IPC round trip within the 5 us ceiling (target 2 us)",
        ok: ipc.is_some_and(|ns| !enforce || ns <= IPC_CEILING_NS),
        detail: ipc.map_or("not measured".into(), |ns| {
            format!(
                "{ns} ns; target {}; {}",
                if ns <= IPC_TARGET_NS {
                    "met"
                } else {
                    "not met"
                },
                if enforce {
                    "ceiling enforced"
                } else {
                    "reported only under TCG"
                }
            )
        }),
    });
    // ARCHITECTURE.md §5.2-5.3: a reserved thread runs as soon as it wakes.
    // One of its 30 wake-ups may be late: on shared CI hosts the whole
    // virtual machine stalls now and then (the Fair thread's wake-ups were
    // late by as much at the same time).
    let late = measure(&session, "user::reserved_wake_late_max_us");
    let over = measure_text(&session, "user::reserved_wake_late_worst_us").and_then(|t| {
        let (_, rest) = t.split_once("] (")?;
        rest.split(" of 30").next()?.parse::<u32>().ok()
    });
    checks.push(Check {
        name: "a reserved thread wakes within 1 ms next to 4 Fair spinners (29 of 30 wake-ups)",
        ok: late.is_some() && (!enforce || over.is_some_and(|n| n <= 1)),
        detail: measure_text(&session, "user::reserved_wake_late_max_us").map_or_else(
            || "not measured".into(),
            |t| {
                format!(
                    "worst {t} us late, {} of 30 over 1 ms; {}",
                    over.map_or("?".into(), |n| n.to_string()),
                    if enforce {
                        "limit enforced"
                    } else {
                        "reported only under TCG"
                    }
                )
            },
        ),
    });
    if let Some(text) = measure_text(&session, "user::ipc_round_trip_ns") {
        footprint.add(
            format!("IPC round trip, {smp} vCPU(s), ns (target 2,000)"),
            text,
        );
    }
    exit_checks(&session, &mut checks);
    let passed = checks.iter().all(|c| c.ok);
    let mut report = session_report(
        &format!(
            "VROS test suite, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    report.push('\n');
    print_report(&format!("suite-smp{smp}-report.txt"), &report, passed);
    print_measures(&session, smp);
    Ok(passed)
}

/// ROADMAP.md M2: with only `init` running, asleep, whole-system wake-ups at
/// most 5/s over 60 s (enforced with hardware acceleration).
fn idle(image: &build::Image, smp: u32, footprint: &mut Footprint) -> Result<bool> {
    let session = boot(&image.path, smp, false, Duration::from_secs(75))?;
    let mut checks = Vec::new();
    let rate = measure(&session, "idle::wakeups_per_s");
    let enforce = qemu::accelerated();
    checks.push(Check {
        name: "idle wake-ups at most 5/s over 60 s",
        ok: rate.is_some_and(|r| !enforce || r <= IDLE_WAKEUPS_PER_S),
        detail: rate.map_or("not measured".into(), |r| {
            format!(
                "{r:.2}/s ({})",
                if enforce {
                    "limit 5/s"
                } else {
                    "reported only under TCG"
                }
            )
        }),
    });
    exit_checks(&session, &mut checks);
    let passed = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS idle measurement, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("idle-smp{smp}-report.txt"), &report, passed);
    print_measures(&session, smp);
    for (name, label) in [
        ("idle::wakeups_per_s", "Idle wake-ups per s"),
        ("idle::cpu_use_pct", "Idle CPU use, %"),
        ("footprint::memory_used_kib", "RAM in use after boot, KiB"),
    ] {
        if let Some(text) = measure_text(&session, name) {
            footprint.add(format!("{label}, {smp} vCPU(s)"), text);
        }
    }
    let timeline = session
        .lines
        .iter()
        .find_map(|(_, l)| l.split("boot timeline: ").nth(1).map(str::to_string));
    if let Some(t) = timeline {
        footprint.add(
            format!("Boot timeline, {smp} vCPU(s) (kernel part includes the 10 ms timer check)"),
            t,
        );
    }
    Ok(passed)
}

/// Milestone 1 exit criterion (ROADMAP.md, M1).
fn m1(bless: bool) -> Result<bool> {
    let image = build::image(build::Kind::Test, None)?;
    println!("test image: {}", image.summary());
    let session = boot(&image.path, 1, true, Duration::ZERO)?;
    let Session { lines, screen, .. } = &session;
    let text: Vec<&str> = lines.iter().map(|(_, l)| l.as_str()).collect();
    let find = |needle: &str| text.iter().position(|l| l.contains(needle));
    let mut checks = Vec::new();

    // 1. Boot markers in order.
    let positions: Vec<Option<usize>> = MARKERS.iter().map(|m| find(m)).collect();
    let in_order =
        positions.iter().all(Option::is_some) && positions.windows(2).all(|w| w[0] < w[1]);
    let missing: Vec<&str> = MARKERS
        .iter()
        .zip(&positions)
        .filter(|(_, p)| p.is_none())
        .map(|(m, _)| *m)
        .collect();
    checks.push(Check {
        name: "boot markers in order",
        ok: in_order,
        detail: if missing.is_empty() {
            MARKERS.join(" > ")
        } else {
            format!("missing: {}", missing.join(", "))
        },
    });

    // 2. CPL 3 and the process table.
    let cpl3 = find("init: running at CPL 3").is_some();
    let header = find("PID  NAME  STATE");
    let row = text
        .iter()
        .find(|l| l.contains("1  init  running"))
        .map(|l| l.trim().to_string());
    checks.push(Check {
        name: "init runs at CPL 3",
        ok: cpl3,
        detail: "init: running at CPL 3".into(),
    });
    checks.push(Check {
        name: "process table printed",
        ok: header.is_some() && row.is_some(),
        detail: row.unwrap_or_else(|| "no row matching `1  init  running`".into()),
    });

    // 3. Time: host-measured interval and the one-shot timer.
    let at = |needle: &str| {
        lines
            .iter()
            .find(|(_, l)| l.contains(needle))
            .map(|(t, _)| *t)
    };
    let interval = match (at("init: clock start"), at("init: clock end")) {
        (Some(a), Some(b)) => Some(b.duration_since(a).as_secs_f64()),
        _ => None,
    };
    checks.push(Check {
        name: "1 s of kernel time = 0.8-1.6 s host time",
        ok: interval.is_some_and(|s| (0.8..=1.6).contains(&s)),
        detail: interval.map_or("clock lines missing".into(), |s| format!("{s:.3} s")),
    });
    // The timer is one-shot (tickless) since Milestone 2: a test image sleeps
    // 10 ms on it at boot. Wake-ups may be up to 1 ms late by design (timer
    // slack, ARCHITECTURE.md §5.3); 2 ms more is allowed for the emulator.
    // Under TCG the guest's notion of time is too coarse to hold that bound,
    // so there the check only requires that the sleep ended and was not early
    // (ARCHITECTURE.md §12).
    let sleep = text.iter().find_map(|l| {
        let rest = l.split("kernel: timer check: 10 ms sleep took ").nth(1)?;
        let (us, rest) = rest.split_once(" us (")?;
        let n = rest.strip_suffix(" interrupts)")?;
        Some((us.parse::<u64>().ok()?, n.parse::<u64>().ok()?))
    });
    let enforce_bound = qemu::accelerated();
    let upper = if enforce_bound { 13_000 } else { 100_000 };
    checks.push(Check {
        name: "one-shot timer ends a 10 ms sleep on time",
        ok: sleep.is_some_and(|(us, n)| (10_000..=upper).contains(&us) && n > 0),
        detail: sleep.map_or("timer check missing".into(), |(us, n)| {
            let bound = if enforce_bound {
                "limit 13000 us"
            } else {
                "limit 100000 us under TCG"
            };
            format!("{us} us, {n} timer interrupts ({bound})")
        }),
    });

    // 4. Golden screenshot of the process table.
    let golden_path = root()
        .join("tests")
        .join("golden")
        .join("process-table.png");
    let first_console_line = find("kernel: VROS");
    let crop = match (screen.as_ref(), first_console_line, header) {
        (Some(screen), Some(first), Some(header)) => screen.crop(
            MARGIN,
            MARGIN + (header - first) * LINE_HEIGHT,
            GOLDEN_W,
            GOLDEN_H,
        ),
        _ => None,
    };
    let golden_check = match &crop {
        None => Check {
            name: "screen matches golden image",
            ok: false,
            detail: "no screenshot of the table".into(),
        },
        Some(actual) if bless => {
            actual.save_png(&golden_path)?;
            Check {
                name: "screen matches golden image",
                ok: true,
                detail: "blessed new golden image".into(),
            }
        }
        Some(actual) => {
            let golden = Rgb::load_png(&golden_path);
            let ok = golden.as_ref().is_ok_and(|g| g == actual);
            if !ok {
                actual.save_png(&root().join("build").join("process-table.actual.png"))?;
            }
            Check {
                name: "screen matches golden image",
                ok,
                detail: match golden {
                    Err(e) => e,
                    Ok(_) if ok => "tests/golden/process-table.png, exact match".into(),
                    Ok(_) => "differs; see build/process-table.actual.png".into(),
                },
            }
        }
    };
    checks.push(golden_check);
    if let Some(screen) = &screen {
        let _ = screen.save_png(&root().join("build").join("screen.png"));
    }

    // 5. Exit status.
    exit_checks(&session, &mut checks);
    let passed = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS Milestone 1 exit test ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("test-report.txt", &report, passed);
    println!(
        "M1 exit test: {} (report: build/test-report.txt)",
        if passed { "PASSED" } else { "FAILED" }
    );
    Ok(passed)
}

/// QMP: press `keys` (qcodes) together, held for `hold_ms`.
pub(super) fn qmp_keys(keys: &[&str], hold_ms: u32) -> String {
    let keys: Vec<String> = keys
        .iter()
        .map(|k| format!("{{\"type\":\"qcode\",\"data\":\"{k}\"}}"))
        .collect();
    format!(
        "{{\"execute\":\"send-key\",\"arguments\":{{\"keys\":[{}],\"hold-time\":{hold_ms}}}}}",
        keys.join(",")
    )
}

/// QMP: move the tablet to (`x`, `y`) (0-32767).
fn qmp_move(x: u32, y: u32) -> String {
    format!(
        "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{{\"type\":\"abs\",\"data\":{{\"axis\":\"x\",\"value\":{x}}}}},{{\"type\":\"abs\",\"data\":{{\"axis\":\"y\",\"value\":{y}}}}}]}}}}"
    )
}

/// QMP: the left button down or up.
fn qmp_button(down: bool) -> String {
    format!(
        "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{{\"type\":\"btn\",\"data\":{{\"button\":\"left\",\"down\":{down}}}}}]}}}}"
    )
}

/// `cargo xtask test --m6`: the input, window-manager and term checks
/// (`m6check`), then the exit criterion on the real shell
/// (docs/plans/M6.md step 9). `bless` replaces its golden images.
pub fn run_m6(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M6, None)?;
    println!("M6 image: {}", image.summary());
    let mut ok = m6_input_check(&image, 4)?;
    let image = build::image(build::Kind::M6Shell, None)?;
    println!("M6 shell image: {}", image.summary());
    ok &= m6_exit_check(&image, 4, bless, 0)?;
    if ok {
        println!("M6 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M6 checks FAILED (reports in build/)".into())
    }
}

/// `cargo xtask test --m7`: the M7 exit criterion (docs/plans/M7.md step
/// 10). `bless` replaces its golden image.
pub fn run_m7(bless: bool) -> Result<()> {
    m7::run(bless)
}

/// `cargo xtask test --m8`: the M8 exit criterion (docs/plans/M8.md step
/// 8): the 1 GiB stress test and the crash test.
pub fn run_m8() -> Result<()> {
    m8::run()
}

/// `cargo xtask test --m9` (docs/plans/M9.md step 7).
pub fn run_m9() -> Result<()> {
    m9::run()
}

/// `cargo xtask test --default`: only the default image's boot check.
pub fn run_default() -> Result<()> {
    if default::run(4)? {
        println!("default image check: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("default image check FAILED (reports in build/)".into())
    }
}

/// `cargo xtask test --metrics` (docs/plans/M13.md step 1).
pub fn run_metrics() -> Result<()> {
    if metrics::run()? {
        println!("metrics: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("metrics FAILED (reports in build/)".into())
    }
}

/// `cargo xtask test --m12` (docs/plans/M12.md step 6). `bless` writes
/// the golden images from this run.
pub fn run_m12(bless: bool) -> Result<()> {
    m12::run(bless)
}

/// `cargo xtask test --m13`: the M13 theme scenario (docs/plans/M13.md
/// step 3).
pub fn run_m13(bless: bool) -> Result<()> {
    m13::run(bless)
}

/// `cargo xtask test --m14` (docs/plans/M14.md step 7).
pub fn run_m14() -> Result<()> {
    m14::run()
}

/// `cargo xtask test --m15` (docs/plans/M15.md step 5).
pub fn run_m15() -> Result<()> {
    m15::run()
}

/// `cargo xtask test --m17` (docs/plans/M17.md step 5). `bless` replaces
/// golden images.
pub fn run_m17(bless: bool) -> Result<()> {
    m17::run(bless)
}

/// `cargo xtask test --m18` (docs/plans/M18.md step 8). `bless` replaces
/// the golden image.
pub fn run_m18(bless: bool) -> Result<()> {
    m18::run(bless)
}

/// `cargo xtask test --random [--seed S] [--minutes N]` (docs/plans/
/// M18.md §8): the desktop used at random, then checked.
pub fn run_random(args: &[String]) -> Result<()> {
    random::run(args)
}

/// `cargo xtask test --m16` (docs/plans/M16.md step 7).
pub fn run_m16() -> Result<()> {
    m16::run()
}

/// `cargo xtask test --apps` (docs/plans/apps-friendly.md).
pub fn run_apps() -> Result<()> {
    apps::run()
}

/// `cargo xtask test --browser` (docs/plans/browser.md, stage B1).
/// `bless` replaces its golden images.
pub fn run_browser(bless: bool) -> Result<()> {
    browser::run(bless)
}

/// `cargo xtask test --m11` (docs/plans/M11.md step 7). `bless`
/// replaces golden images.
pub fn run_m11(bless: bool) -> Result<()> {
    m11::run(bless)
}

/// `cargo xtask test --m10` (docs/plans/M10.md step 6).
pub fn run_m10() -> Result<()> {
    m10::run()
}

/// The input service: keymap and modifiers, auto-repeat, intents (m6check).
fn m6_input_check(image: &build::Image, smp: u32) -> Result<bool> {
    let mut hook = |line: &str| -> Vec<String> {
        let keys = |keys: &[&str], hold_ms: u32| vec![qmp_keys(keys, hold_ms)];
        if line.contains("m6check: ready for shift-a") {
            keys(&["shift", "a"], 100)
        } else if line.contains("m6check: ready for held b") {
            keys(&["b"], 1500)
        } else if line.contains("m6check: ready for click") {
            vec![qmp_move(8000, 9000), qmp_button(true), qmp_button(false)]
        } else {
            Vec::new()
        }
    };
    let session = boot_with(&image.path, smp, false, Duration::from_secs(120), &mut hook)?;
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.as_str()).collect();
    let line = |s: &str| {
        text.iter()
            .find(|l| l.contains(s))
            .map(|l| l.trim().to_string())
    };
    let failed = line("m6check: FAILED").unwrap_or_default();
    let mut checks = Vec::new();
    let mut check = |name: &'static str, key: &str| {
        let found = line(key);
        checks.push(Check {
            name,
            ok: found.is_some(),
            detail: found.unwrap_or_else(|| format!("no line \"{key}\"; {failed}")),
        });
    };
    check(
        "the input service opens every input driver",
        "input: keymap us, drivers",
    );
    check(
        "Shift+A through QMP types 'A' with Shift held, with an intent",
        "m6check: typed 'A' with Shift",
    );
    check(
        "the key's intent makes a spawn UserIntent",
        "m6check: child started with the key's intent: cause UserIntent",
    );
    check(
        "a held key repeats (after 500 ms, 30/s), without intents",
        "m6check: held b repeated",
    );
    check("a tablet click brings an intent", "m6check: click at");
    check(
        "one window manager (client shell) places and moves any surface; apps cannot place",
        "m6check: window manager: claimed once",
    );
    check(
        "term runs echo, ps and why (its own provenance) from typed keys",
        "m6check: term ran echo, ps and why",
    );
    check("m6check passes", "m6check: all checks passed");
    let again = text.iter().filter(|l| l.contains("(asked again:")).count();
    if again > 0
        && let Some(c) = checks.iter_mut().find(|c| c.name == "m6check passes")
    {
        c.detail += &format!(" (input asked for again {again} time(s): QEMU dropped it)");
    }
    exit_checks(&session, &mut checks);
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M6 input checks, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("m6-input-smp{smp}-report.txt"), &report, ok);
    Ok(ok)
}

/// The QMP qcode of a character the M6 scenario types.
pub(super) fn qcode(c: char) -> String {
    match c {
        ' ' => "spc".into(),
        '\n' => "ret".into(),
        '/' => "slash".into(),
        '.' => "dot".into(),
        '-' => "minus".into(),
        '=' => "equal".into(),
        ',' => "comma".into(),
        ';' => "semicolon".into(),
        '\'' => "apostrophe".into(),
        '[' => "bracket_left".into(),
        ']' => "bracket_right".into(),
        '\\' => "backslash".into(),
        '`' => "grave_accent".into(),
        c => c.to_string(),
    }
}

/// The QMP keys for `c` on a US keyboard: Shift and a key for capitals
/// and shifted symbols, else [`qcode`].
pub(super) fn keys_for(c: char) -> Vec<String> {
    const SHIFTED: [(char, char); 21] = [
        ('!', '1'),
        ('@', '2'),
        ('#', '3'),
        ('$', '4'),
        ('%', '5'),
        ('^', '6'),
        ('&', '7'),
        ('*', '8'),
        ('(', '9'),
        (')', '0'),
        ('_', '-'),
        ('+', '='),
        ('{', '['),
        ('}', ']'),
        (':', ';'),
        ('"', '\''),
        ('<', ','),
        ('>', '.'),
        ('?', '/'),
        ('|', '\\'),
        ('~', '`'),
    ];
    if c.is_ascii_uppercase() {
        return vec!["shift".into(), c.to_ascii_lowercase().to_string()];
    }
    match SHIFTED.iter().find(|(s, _)| *s == c) {
        Some((_, base)) => vec!["shift".into(), qcode(*base)],
        None => vec![qcode(c)],
    }
}

/// What the M6 exit scenario waits for, and what it then does.
enum Act {
    Keys(Vec<&'static str>),
    Type(String),
    /// A screenshot named so, of the screen with the shell's live regions
    /// (from the line that triggered it) blanked.
    Shot(&'static str),
    Quit,
}

/// A screen rectangle: x, y, width, height.
type Region = (usize, usize, usize, usize);

/// The shell's live regions in a `shell: settled` line.
pub(super) fn live_regions(line: &str) -> Vec<Region> {
    let Some(rest) = line.split("(live").nth(1) else {
        return Vec::new();
    };
    rest.trim_end_matches(')')
        .split_whitespace()
        .filter_map(|r| {
            let v: Vec<usize> = r.split(',').filter_map(|n| n.parse().ok()).collect();
            (v.len() == 4).then(|| (v[0], v[1], v[2], v[3]))
        })
        .collect()
}

fn blank(img: &mut Rgb, regions: &[Region]) {
    for &(x, y, w, h) in regions {
        for row in y..(y + h).min(img.height) {
            for col in x..(x + w).min(img.width) {
                let i = (row * img.width + col) * 3;
                img.data[i..i + 3].fill(0);
            }
        }
    }
}

/// Compares the screenshot at `shot` (PPM), with `regions` blanked, to
/// `tests/golden/<name>.png` (or replaces the golden image if `bless`):
/// whether it matches, and how.
pub(super) fn golden(
    name: &str,
    shot: &std::path::Path,
    regions: &[Region],
    bless: bool,
) -> Result<(bool, String)> {
    let golden_path = root()
        .join("tests")
        .join("golden")
        .join(format!("{name}.png"));
    let screen = std::fs::read(shot)
        .map_err(|e| e.to_string())
        .and_then(|b| crate::screen::Rgb::parse_ppm(&b));
    let mut actual = match screen {
        Err(e) => return Ok((false, format!("no screenshot: {e}"))),
        Ok(a) => a,
    };
    blank(&mut actual, regions);
    if bless {
        actual.save_png(&golden_path)?;
        return Ok((true, format!("blessed {}", golden_path.display())));
    }
    Ok(match crate::screen::Rgb::load_png(&golden_path) {
        Ok(g) if g == actual => (
            true,
            format!(
                "tests/golden/{name}.png, exact match ({} live region(s) blanked)",
                regions.len()
            ),
        ),
        Ok(g) => {
            let differ = g
                .data
                .chunks(3)
                .zip(actual.data.chunks(3))
                .filter(|(a, b)| a != b)
                .count();
            let out = root().join("build").join(format!("{name}-actual.png"));
            let _ = actual.save_png(&out);
            (
                false,
                format!("{differ} pixels differ (actual saved as {})", out.display()),
            )
        }
        Err(e) => (false, format!("cannot load the golden image: {e}")),
    })
}

/// The M6 exit criterion on the real shell, driven by keys through QMP:
/// `Super+Space`, type `term`, `Enter`: a terminal in the current task;
/// `ps`, `why <its pid>` (`UserIntent`), `clear`; `Super+N` makes task 2,
/// `Super+1`, `Super+Shift+2` moves the window there, `Super+2` shows it.
/// Golden screenshots (live statistics blanked) after typing `term`, once
/// the terminal is up, and after the move. Key-to-glyph latency (median)
/// at most 1 frame + 2 ms on hardware acceleration; reported under TCG.
/// `drivers`: how many `input: new driver` lines to wait for before the
/// first key (USB devices may be found after the shell settles).
pub(super) fn m6_exit_check(
    image: &build::Image,
    smp: u32,
    bless: bool,
    drivers: usize,
) -> Result<bool> {
    let shots_dir = root().join("build");
    let shot_path = |name: &str| shots_dir.join(format!("m6-{name}.ppm"));
    for name in ["command", "term", "moved"] {
        let _ = std::fs::remove_file(shot_path(name));
    }
    let mut step = 0usize;
    let mut pid = String::new();
    let mut glyph_reports = 0;
    let mut drivers_seen = 0;
    let mut closed_seen = false;
    let mut live: Vec<(&'static str, Vec<Region>)> = Vec::new();
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("input: new driver") {
            drivers_seen += 1;
        }
        if let Some(p) = line
            .split("shell: started term as window 1 in task 1 (pid ")
            .nth(1)
        {
            pid = p.trim_end_matches(')').to_string();
        }
        if line.contains("term: key-to-glyph") {
            glyph_reports += 1;
        }
        let settled = |what: &str| line.contains("shell: settled") && line.contains(what);
        closed_seen |= step == 0 && settled("command closed");
        let acts: Vec<Act> = match step {
            0 if closed_seen && drivers_seen >= drivers => {
                vec![Act::Keys(vec!["meta_l", "spc"])]
            }
            1 if settled("command open \"\"") => vec![Act::Type("term".into())],
            2 if settled("command open \"term\"") => {
                vec![Act::Shot("command"), Act::Keys(vec!["ret"])]
            }
            3 if settled("task 1 of 1, 1 window(s), command closed") => {
                vec![Act::Shot("term"), Act::Type("ps\n".into())]
            }
            4 if glyph_reports == 1 => vec![Act::Type(format!("why {pid}\n"))],
            5 if glyph_reports == 2 => vec![Act::Type("clear\n".into())],
            6 if glyph_reports == 3 => vec![Act::Keys(vec!["meta_l", "n"])],
            7 if settled("task 2 of 2, 0 window(s)") => vec![Act::Keys(vec!["meta_l", "1"])],
            8 if settled("task 1 of 2, 1 window(s)") => {
                vec![Act::Keys(vec!["meta_l", "shift", "2"])]
            }
            9 if settled("task 1 of 2, 0 window(s)") => vec![Act::Keys(vec!["meta_l", "2"])],
            10 if settled("task 2 of 2, 1 window(s)") => vec![Act::Shot("moved"), Act::Quit],
            _ => return Vec::new(),
        };
        step += 1;
        let mut commands = Vec::new();
        for act in acts {
            match act {
                Act::Keys(keys) => commands.push(qmp_keys(&keys, 80)),
                Act::Type(text) => {
                    // One key at a time, as fast as a quick typist, so
                    // QEMU never holds two at once.
                    for c in text.chars() {
                        commands.push(qmp_keys(&[&qcode(c)], 40));
                        commands.push("sleep:120".into());
                    }
                }
                Act::Shot(name) => {
                    // Let apps draw what the shell placed.
                    commands.push("sleep:1500".into());
                    live.push((name, live_regions(line)));
                    let file = shot_path(name).to_string_lossy().replace('\\', "\\\\");
                    commands.push(format!(
                        "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
                    ));
                }
                Act::Quit => commands.push("{\"execute\":\"quit\"}".into()),
            }
        }
        commands
    };
    let session = boot_with(&image.path, smp, false, Duration::from_secs(180), &mut hook)?;
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.as_str()).collect();
    let find = |s: &str| {
        text.iter()
            .find(|l| l.contains(s))
            .map(|l| l.trim().to_string())
    };
    let mut checks = Vec::new();
    let mut check = |name: &'static str, found: Option<String>, missing: &str| {
        checks.push(Check {
            name,
            ok: found.is_some(),
            detail: found.unwrap_or_else(|| format!("no line {missing:?}")),
        })
    };
    check(
        "Super+Space opens the Command surface; typing \"term\" lists it",
        find("command open \"term\""),
        "shell: settled ... command open \"term\"",
    );
    check(
        "Enter starts term in the current task",
        find("shell: started term as window 1 in task 1"),
        "shell: started term as window 1 in task 1",
    );
    let ps_lists_term = text
        .iter()
        .skip_while(|l| !l.contains("term: $ ps"))
        .take_while(|l| !l.contains("key-to-glyph"))
        .find(|l| l.starts_with("term:") && l.contains(" term ") && l.contains("UserIntent"))
        .map(|l| l.trim().to_string());
    check(
        "ps lists term, started by a user intent",
        ps_lists_term,
        "term: <pid> term UserIntent ... after term: $ ps",
    );
    check(
        "term's provenance (why on its own pid) shows UserIntent",
        find("term: cause UserIntent"),
        "term: cause UserIntent",
    );
    check(
        "Super+N makes task 2 and Super+Shift+2 moves the window there",
        find("task 2 of 2, 1 window(s)"),
        "shell: settled ... task 2 of 2, 1 window(s)",
    );
    // Golden screenshots.
    for (name, regions) in &live {
        let (ok, detail) = golden(&format!("m6-{name}"), &shot_path(name), regions, bless)?;
        checks.push(Check {
            name: match *name {
                "command" => "screen with \"term\" typed matches its golden image",
                "term" => "screen with the terminal up matches its golden image",
                _ => "screen after the move to task 2 matches its golden image",
            },
            ok,
            detail,
        });
    }
    if live.len() < 3 {
        checks.push(Check {
            name: "all three golden screenshots taken",
            ok: false,
            detail: format!("{} taken (the scenario stopped at step {step})", live.len()),
        });
    }
    // Key-to-glyph latency: the median of every key typed into term (the
    // samples of all its reports; a line of two keys alone has no
    // meaningful median), with each line's median for the report.
    let reports: Vec<&str> = text
        .iter()
        .filter(|l| l.contains("term: key-to-glyph"))
        .copied()
        .collect();
    let medians: Vec<u64> = reports
        .iter()
        .filter_map(|l| l.split("median ").nth(1))
        .filter_map(|r| r.split(" us").next()?.parse().ok())
        .collect();
    let mut samples: Vec<u64> = reports
        .iter()
        .filter_map(|l| l.split("samples ").nth(1))
        .flat_map(|r| r.trim().split(',').filter_map(|n| n.parse().ok()))
        .collect();
    samples.sort_unstable();
    let median = samples.get(samples.len() / 2).copied();
    let accelerated = qemu::accelerated();
    checks.push(Check {
        name: "key-to-glyph latency at most 1 frame + 2 ms (18.7 ms) with acceleration (median of all keys)",
        ok: median.is_some_and(|m| !accelerated || m <= 18_700),
        detail: match median {
            Some(m) => format!(
                "median {m} us over {} keys, worst {} us; per line {medians:?} us{}",
                samples.len(),
                samples.last().copied().unwrap_or(0),
                if accelerated {
                    ""
                } else {
                    " (TCG: reported, not checked)"
                }
            ),
            None => "term reported no key-to-glyph line".into(),
        },
    });
    checks.push(Check {
        name: "the scenario ends (QMP quit) within the timeout",
        ok: session.failure.is_none() && step == 11,
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s, reached step {step} of 11", session.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M6 exit criterion (shell, term, tasks), {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("m6-exit-smp{smp}-report.txt"), &report, ok);
    Ok(ok)
}
