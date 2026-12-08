//! `cargo xtask test`: Milestone 1 exit criterion (ROADMAP.md, M1).
//!
//! Boots the test image headless and checks, within the timeout:
//! 1. boot markers appear on serial in order;
//! 2. `init` runs at CPL 3 and prints a process table containing `1  init  running`;
//! 3. kernel time advances at the right rate: `init` waits one second of kernel
//!    time, and the host measures 0.8–1.6 s between its two serial lines;
//!    the timer interrupt count matches 100 Hz within 25%;
//! 4. the framebuffer region showing the process table matches the golden image;
//! 5. QEMU exits through `isa-debug-exit` with the success status.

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

/// Runs the test; `bless` replaces the golden image with this run's screen.
pub fn run(bless: bool) -> Result<()> {
    let image = build::image(true, None)?;
    println!("test image: {}", image.summary());
    let timeout = Duration::from_secs(
        std::env::var("VROS_TEST_TIMEOUT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30),
    );
    let port = free_port();
    let serial_port = free_port();
    let start = Instant::now();
    let (mut child, command) = qemu::spawn(
        &image.path,
        &qemu::Mode::Test {
            qmp: port,
            serial: serial_port,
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
                lines.push(entry);
                if fatal {
                    failure = Some("the kernel reported a fatal error".to_string());
                }
                if waiting {
                    let shot = root().join("build").join("screen.ppm");
                    match screendump(port, &shot) {
                        Ok(rgb) => screen = Some(rgb),
                        Err(e) => failure = Some(format!("screenshot failed: {e}")),
                    }
                    let _ = stdin.write_all(b"x");
                    let _ = stdin.flush();
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if start.elapsed() >= timeout {
            failure = Some(format!("timed out after {} s", timeout.as_secs()));
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
    }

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
    let qemu_errors = qemu_stderr(&err_rx);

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

    // 3. Time: host-measured interval and timer tick rate.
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
    let ticks = text.iter().find_map(|l| {
        let rest = l.split("kernel: timer ticks=").nth(1)?;
        let (n, rest) = rest.split_once(" in ")?;
        let ms = rest.strip_suffix(" ms")?;
        Some((n.parse::<f64>().ok()?, ms.parse::<f64>().ok()?))
    });
    // Under TCG, QEMU drops periodic timer interrupts when the host falls
    // behind (75-100 per second seen on Windows), so the rate is reported but
    // only enforced with hardware acceleration (ARCHITECTURE.md §12); without
    // it the check only requires that the timer fired.
    let enforce_rate = qemu::accelerated();
    checks.push(Check {
        name: "timer interrupts at 100 Hz (+-25%)",
        ok: ticks.is_some_and(|(n, ms)| {
            ms > 0.0
                && if enforce_rate {
                    (0.75..=1.25).contains(&(n / (ms / 10.0)))
                } else {
                    n > 0.0
                }
        }),
        detail: ticks.map_or("tick report missing".into(), |(n, ms)| {
            if enforce_rate {
                format!("{n} ticks in {ms} ms")
            } else {
                format!("{n} ticks in {ms} ms (rate not enforced under TCG)")
            }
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
    let code = status.and_then(|s| s.code());
    checks.push(Check {
        name: "QEMU exits via isa-debug-exit (success)",
        ok: code == Some(QEMU_SUCCESS),
        detail: code.map_or("did not exit".into(), |c| format!("exit status {c}")),
    });
    let elapsed = start.elapsed().as_secs_f64();
    checks.push(Check {
        name: "within the timeout",
        ok: failure.is_none() && elapsed <= timeout.as_secs_f64() + 10.0,
        detail: failure
            .clone()
            .unwrap_or_else(|| format!("{elapsed:.1} s (limit {} s)", timeout.as_secs())),
    });

    let accel = if qemu::accelerated() {
        "hardware acceleration"
    } else {
        "TCG (no hardware acceleration)"
    };
    let mut report = format!(
        "VROS Milestone 1 exit test ({accel})\nimage sha256 {}\nqemu: {command}\n\n",
        image.sha256
    );
    for c in &checks {
        report.push_str(&format!(
            "[{}] {}: {}\n",
            if c.ok { "PASS" } else { "FAIL" },
            c.name,
            c.detail
        ));
    }
    report.push_str("\nserial log:\n");
    for line in &text {
        report.push_str(line);
        report.push('\n');
    }
    if !qemu_errors.trim().is_empty() {
        report.push_str("\nQEMU stderr:\n");
        report.push_str(&qemu_errors);
    }
    let _ = std::fs::write(root().join("build").join("test-report.txt"), &report);
    let passed = checks.iter().all(|c| c.ok);
    if passed {
        for c in &checks {
            println!("[PASS] {}: {}", c.name, c.detail);
        }
        println!("M1 exit test: PASSED (report: build/test-report.txt)");
        Ok(())
    } else {
        println!("{report}");
        Err("M1 exit test FAILED".into())
    }
}
