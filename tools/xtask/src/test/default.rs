//! The default image (`build/vros.img`, `system/manifest.toml`) boots with
//! every device `cargo xtask run` gives it (the data disk, a root volume,
//! both virtio input devices, the network card and the sound card): every
//! service in the manifest starts, `devmgr` starts a driver for every
//! device it matched, nothing reports a failure to start, and the shell
//! settles. The milestone images each run a few services; this is the one
//! check that the whole system fits together (the shell's start-up handles
//! in M8, `devmgr`'s process limit in M10 were found by people instead).
//! The output is 2560x1440, and the Lens, the drawer and four windows are
//! opened (the display's memory ran out on a large output, 2026-12-10).

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

/// How long after the shell settles the harness waits for late drivers and
/// services (restarts after a failed start come within this).
const SETTLE_MS: u32 = 8000;

/// The apps the scenario opens in task 1.
const APPS: [&str; 4] = ["term", "term", "term", "monitor"];

fn lines<'a>(session: &'a Session, text: &str) -> Vec<&'a str> {
    session
        .lines
        .iter()
        .filter(|(_, l)| l.contains(text))
        .map(|(_, l)| l.trim())
        .collect()
}

pub fn run(smp: u32) -> Result<bool> {
    let image = build::image(build::Kind::Normal, None)?;
    println!("default image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("default-volume.img");
    volume::mkfs(&disk, Some(64))?;
    let wav = build_dir.join("default.wav");
    qemu::set_disks(vec![disk]);
    qemu::set_audio_wav(Some(&wav));
    qemu::set_resolution(Some((2560, 1440)));
    let mut settled = false;
    let session = boot_with(
        &image.path,
        smp,
        false,
        Duration::from_secs(300),
        &mut |line: &str| {
            if !settled && line.contains("shell: settled") {
                settled = true;
                // The Lens, the drawer, then three terms and the monitor
                // in one task: the display's memory must hold them at
                // 2560x1440 (in 2026-12-10's report it held one).
                let mut c = vec!["sleep:3000".to_string()];
                for keys in [
                    &["meta_l", "i"][..],
                    &["esc"],
                    &["meta_l", "grave_accent"],
                    &["meta_l", "grave_accent"],
                ] {
                    c.push(super::qmp_keys(keys, 80));
                    c.push("sleep:2500".into());
                }
                for app in APPS {
                    c.push(super::qmp_keys(&["meta_l", "spc"], 80));
                    c.push("sleep:1500".into());
                    for ch in format!("vros run {app} --task 1").chars() {
                        let q = match ch {
                            ' ' => "spc".to_string(),
                            '-' => "minus".to_string(),
                            ch => super::qcode(ch),
                        };
                        c.push(super::qmp_keys(&[q.as_str()], 40));
                        c.push("sleep:120".into());
                    }
                    c.push(super::qmp_keys(&["ret"], 40));
                    c.push("sleep:6000".into());
                    // Command closed whether the line left it open or not
                    // (Escape then reaches the new window, which ignores it).
                    for keys in [&["meta_l", "spc"][..], &["meta_l", "spc"], &["esc"]] {
                        c.push(super::qmp_keys(keys, 80));
                        c.push("sleep:400".into());
                    }
                }
                c.extend([
                    format!("sleep:{SETTLE_MS}"),
                    "{\"execute\":\"quit\"}".into(),
                ]);
                c
            } else {
                Vec::new()
            }
        },
    );
    qemu::set_disks(Vec::new());
    qemu::set_audio_wav(None);
    qemu::set_resolution(None);
    let _ = std::fs::remove_file(&wav);
    let session = session?;
    let mut checks = Vec::new();
    // Services: every one in the manifest started.
    let manifest = std::fs::read_to_string(root().join("system").join("manifest.toml"))
        .map_err(|e| format!("cannot read system/manifest.toml: {e}"))?;
    let services: Vec<String> = manifest
        .split("[[service]]")
        .skip(1)
        .filter_map(|s| {
            s.lines()
                .find_map(|l| l.trim().strip_prefix("name = "))
                .map(|n| n.trim_matches('"').to_string())
        })
        .collect();
    let missing: Vec<&String> = services
        .iter()
        .filter(|s| lines(&session, &format!("supervisor: started {s} (pid")).is_empty())
        .collect();
    checks.push(Check {
        name: "every service in the manifest starts",
        ok: !services.is_empty() && missing.is_empty(),
        detail: if missing.is_empty() {
            format!("{} services: {}", services.len(), services.join(", "))
        } else {
            format!("not started: {missing:?}")
        },
    });
    // Drivers: as many first starts as devices devmgr matched.
    let matched: Option<usize> = lines(&session, "driver(s) for present devices")
        .first()
        .and_then(|l| l.split("devmgr: ").nth(1)?.split(' ').next()?.parse().ok());
    let started: Vec<&str> = lines(&session, "devmgr: started ")
        .into_iter()
        .filter(|l| !l.contains(", restart "))
        .collect();
    checks.push(Check {
        name: "devmgr starts a driver for every device it matched",
        ok: matched.is_some_and(|m| m >= 8 && started.len() == m),
        detail: format!(
            "{} matched (8 expected at least: 2 disks, 2 virtio input, i8042, display, network, sound), {} started: {}",
            matched.map_or("?".into(), |m| m.to_string()),
            started.len(),
            started
                .iter()
                .filter_map(|l| l.split("started ").nth(1)?.split(' ').next())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    });
    let failures: Vec<&str> = session
        .lines
        .iter()
        .map(|(_, l)| l.trim())
        .filter(|l| {
            l.contains("cannot start")
                || l.contains("LimitReached")
                || l.contains("could not start")
                || l.contains("faulted")
                || l.contains("panicked")
        })
        .collect();
    checks.push(Check {
        name: "nothing fails to start, faults or panics",
        ok: failures.is_empty(),
        detail: if failures.is_empty() {
            "none".into()
        } else {
            failures
                .iter()
                .take(5)
                .copied()
                .collect::<Vec<_>>()
                .join(" | ")
        },
    });
    // Windows: each app started and stayed (none refused a surface).
    let started = lines(&session, "shell: started ").len();
    let refused = lines(&session, "the display refused");
    let ended: Vec<&str> = lines(&session, ") exited (code")
        .into_iter()
        .filter(|l| {
            APPS.iter()
                .any(|a| l.contains(&format!("kernel: {a} (pid")))
        })
        .collect();
    checks.push(Check {
        name: "at 2560x1440, after the Lens and the drawer, three terms and the monitor open in one task and stay",
        ok: started == APPS.len() && refused.is_empty() && ended.is_empty(),
        detail: format!(
            "{started} of {} started; {}",
            APPS.len(),
            refused
                .iter()
                .chain(&ended)
                .copied()
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    });
    checks.push(Check {
        name: "the shell settles; the session ends (QMP quit) within the timeout",
        ok: settled && session.failure.is_none(),
        detail: session.failure.clone().unwrap_or_else(|| {
            format!("{:.1} s, QEMU status {:?}", session.elapsed, session.status)
        }),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS default image boot, {smp} CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report(&format!("default-smp{smp}-report.txt"), &report, ok);
    Ok(ok)
}
