//! `cargo xtask test --metrics`: ARCHITECTURE.md §12 measured on the
//! default desktop (docs/plans/M13.md step 1). The metrics image is the
//! default system with the idle flag: `init` starts the supervisor, waits
//! 30 s for the desktop to settle, measures 60 s idle (wake-ups, CPU, RAM)
//! and the kernel's own RAM. The boot to the desktop adds up the
//! bootloader, the kernel up to `init` and the time to the shell's first
//! frame. The image size is the disk image file's.
//!
//! The rows measured elsewhere (IPC round trip, frame times, missed
//! presents, key to glyph, audio under-runs, `keel` size) come from their
//! own tests; this one reports what only the desktop shows.
//!
//! Targets are reported; until the footprint work (M13 step 6) is done
//! only the hard ceilings fail the test.

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

/// Whether missing a target fails the test (M13 step 7), not only a
/// ceiling.
const TARGETS_ENFORCED: bool = false;

fn measure_text<'a>(session: &'a Session, name: &str) -> Option<&'a str> {
    session.lines.iter().find_map(|(_, l)| {
        l.split("measure: ")
            .nth(1)?
            .strip_prefix(name)?
            .strip_prefix(' ')
    })
}

fn measure(session: &Session, name: &str) -> Option<f64> {
    measure_text(session, name)?.split(' ').next()?.parse().ok()
}

/// The number after `key ` in `text` (`"bootloader 39 ms"` → 39).
fn after(text: &str, key: &str) -> Option<f64> {
    text.split(key)
        .nth(1)?
        .trim_start()
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .next()?
        .parse()
        .ok()
}

/// One §12 row: name, value and unit, target, ceiling, lower is better.
struct Row {
    name: &'static str,
    value: Option<f64>,
    unit: &'static str,
    target: f64,
    ceiling: f64,
    timing: bool,
}

pub fn run() -> Result<bool> {
    let image = build::image(build::Kind::Metrics, None)?;
    println!("metrics image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("metrics-volume.img");
    volume::mkfs(&disk, Some(64))?;
    let wav = build_dir.join("metrics.wav");
    qemu::set_disks(vec![disk]);
    qemu::set_audio_wav(Some(&wav));
    let mut done = false;
    let mut shot_taken = false;
    let shot = build_dir.join("metrics-desktop.ppm");
    let _ = std::fs::remove_file(&shot);
    let file = shot.to_string_lossy().replace('\\', "\\\\");
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(240),
        &mut |line: &str| {
            if !done && line.contains("init: desktop check done") {
                done = true;
                vec!["{\"execute\":\"quit\"}".into()]
            } else if !shot_taken && line.contains("shell: settled") {
                // The idle desktop as it looks (build/metrics-desktop.png).
                shot_taken = true;
                vec![format!(
                    "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
                )]
            } else {
                Vec::new()
            }
        },
    );
    qemu::set_disks(Vec::new());
    qemu::set_audio_wav(None);
    let _ = std::fs::remove_file(&wav);
    let session = session?;
    let accel = qemu::accelerated();
    if let Ok(bytes) = std::fs::read(&shot)
        && let Ok(rgb) = crate::screen::Rgb::parse_ppm(&bytes)
    {
        let png = build_dir.join("metrics-desktop.png");
        if rgb.save_png(&png).is_ok() {
            println!("desktop screenshot: {}", png.display());
        }
        let _ = std::fs::remove_file(&shot);
    }

    if let Some((_, l)) = session
        .lines
        .iter()
        .find(|(_, l)| l.contains("boot phases"))
    {
        println!("{}", l.trim());
    }
    let (desktop_ms, kernel) = boot_ms(&session);
    let image_mib = std::fs::metadata(&image.path).map_or(0.0, |m| m.len() as f64) / 1048576.0;

    let rows = [
        Row {
            name: "RAM used after boot to idle desktop",
            value: measure(&session, "footprint::memory_used_kib").map(|k| k / 1024.0),
            unit: "MiB",
            target: 96.0,
            ceiling: 128.0,
            timing: false,
        },
        Row {
            name: "Kernel RAM",
            value: measure(&session, "footprint::kernel_kib").map(|k| k / 1024.0),
            unit: "MiB",
            target: 16.0,
            ceiling: 24.0,
            timing: false,
        },
        Row {
            name: "Boot: bootloader entry to the desktop's first frame",
            value: desktop_ms.map(|m| m / 1000.0),
            unit: "s",
            target: 1.0,
            ceiling: 2.0,
            timing: true,
        },
        Row {
            name: "Boot: kernel entry to init running",
            value: kernel,
            unit: "ms",
            target: 50.0,
            ceiling: 150.0,
            timing: true,
        },
        Row {
            name: "Idle wake-ups, desktop idle",
            value: measure(&session, "idle::wakeups_per_s"),
            unit: "/s",
            target: 5.0,
            ceiling: 20.0,
            timing: true,
        },
        Row {
            name: "Idle CPU use, desktop idle",
            value: measure(&session, "idle::cpu_use_pct"),
            unit: "%",
            target: 0.1,
            ceiling: 0.5,
            timing: true,
        },
        Row {
            name: "Boot disk image",
            value: Some(image_mib),
            unit: "MiB",
            target: 64.0,
            ceiling: 128.0,
            timing: false,
        },
    ];
    let mut checks = Vec::new();
    let mut table = String::from("| Metric | Value | Target | Ceiling |\n|---|---|---|---|\n");
    for r in &rows {
        let checked = accel || !r.timing;
        let (ok, verdict) = match r.value {
            None => (false, "not measured".to_string()),
            Some(v) if v <= r.target => (true, "target met".into()),
            Some(v) if v <= r.ceiling => (
                !(checked && TARGETS_ENFORCED),
                "target NOT met, within the ceiling".into(),
            ),
            Some(_) => (!checked, "over the ceiling".into()),
        };
        let value = r
            .value
            .map_or("?".to_string(), |v| format!("{v:.3} {}", r.unit));
        table.push_str(&format!(
            "| {} | {value} | {} {} | {} {} |\n",
            r.name, r.target, r.unit, r.ceiling, r.unit
        ));
        checks.push(Check {
            name: r.name,
            ok,
            detail: format!(
                "{value} (target {} {}, ceiling {} {}): {verdict}{}",
                r.target,
                r.unit,
                r.ceiling,
                r.unit,
                if checked {
                    ""
                } else {
                    " (TCG: reported, not checked)"
                }
            ),
        });
    }
    checks.push(Check {
        name: "the desktop check ends (QMP quit) within the timeout",
        ok: done && session.failure.is_none(),
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s", session.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    println!("{table}");
    let report = session_report(
        &format!(
            "VROS desktop metrics, 4 CPU(s) ({})\nimage sha256 {}\n\n{table}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("metrics-report.txt", &report, ok);
    Ok(ok)
}

/// From a session's log: bootloader entry to the shell's first frame, and
/// kernel entry to init running (less the test images' timer check), ms.
pub(super) fn boot_ms(session: &super::Session) -> (Option<f64>, Option<f64>) {
    let timeline = session
        .lines
        .iter()
        .find_map(|(_, l)| l.split("boot timeline: ").nth(1).map(str::to_string))
        .unwrap_or_default();
    let ready = session
        .lines
        .iter()
        .find(|(_, l)| l.contains("shell: ready"))
        .map(|(_, l)| l.to_string())
        .unwrap_or_default();
    let loader = after(&timeline, "bootloader ");
    // Less the 10 ms timer check that only test images (this one too) run
    // before init: the default image does not.
    let check_ms = session
        .lines
        .iter()
        .find(|(_, l)| l.contains("boot phases"))
        .and_then(|(_, l)| after(l, "timer-check "))
        .unwrap_or(0.0);
    let kernel = after(&timeline, "kernel ").map(|k| k - check_ms);
    let init_clock_us = after(&timeline, "clock ");
    let shell_clock_us = after(&ready, "clock ");
    let desktop_ms = match (loader, kernel, init_clock_us, shell_clock_us) {
        (Some(l), Some(k), Some(i), Some(s)) => Some(l + k + (s - i) / 1000.0),
        _ => None,
    };
    (desktop_ms, kernel)
}
