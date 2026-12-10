//! `cargo xtask soak [--hours H | --minutes M]`: the M13 soak (docs/plans/
//! M13.md, design and step 7). The default desktop with a second output,
//! a volume and a sound card runs a scripted session over and over: term,
//! monitor and settings opened in two tasks (a new third one), the tasks and outputs
//! switched, a file copied to the volume, `vros ps`, the apps stopped and
//! that task closed. The image's `soak` service plays a short sound
//! each minute and prints the system's memory and every process's.
//!
//! Checks: every cycle completes and the run ends when asked; no service
//! or driver restarts or goes away (the same pids at the end as at the
//! first report); system RAM at the end within 1% of the RAM after the
//! first third of the run (hour 1 of 3).

use super::m13::{Step, line_steps, lines, open_command, quit};
use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu, root, volume};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The lines of one cycle, typed at the Command surface.
const CYCLE: [&str; 9] = [
    "vros run term",
    "vros run monitor",
    "vros task new",
    "vros run settings --task 3",
    "vros task switch 1",
    "vros copy /etc/manifest.toml /volume/soak.toml",
    "vros ps",
    "vros proc stop task1/term",
    "vros proc stop task1/monitor",
];
/// Closes the task the cycle made (task 2 is the second output's).
const CLOSE: &str = "vros task stop 3";

/// Programs the shell starts and stops on purpose.
const APPS: [&str; 5] = ["term", "monitor", "settings", "theme", "vros"];

/// The duration from the arguments: `--hours H` or `--minutes M`
/// (default 3 hours).
fn duration(args: &[String]) -> Result<Duration> {
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .map(|v| {
                v.parse::<f64>()
                    .map_err(|_| format!("{flag} wants a number"))
            })
    };
    let minutes = match (value("--hours"), value("--minutes")) {
        (Some(h), None) => h? * 60.0,
        (None, Some(m)) => m?,
        (None, None) => 180.0,
        _ => return Err("give --hours or --minutes, not both".into()),
    };
    if minutes < 3.0 {
        return Err("the soak needs at least 3 minutes".into());
    }
    Ok(Duration::from_secs_f64(minutes * 60.0))
}

/// One cycle's steps; the last opens the Command surface again.
fn cycle() -> Vec<Step> {
    let mut steps = Vec::new();
    for line in CYCLE {
        steps.extend(line_steps(line, open_command()));
        if line == "vros task switch 1" {
            // To the second output and back (Super+O), then Command.
            let last = steps.len() - 1;
            let mut keys = Vec::new();
            for _ in 0..2 {
                keys.push(super::qmp_keys(&["meta_l", "o"], 80));
                keys.push("sleep:800".into());
            }
            keys.extend(open_command());
            steps[last].1 = keys;
        }
    }
    steps.extend(line_steps(CLOSE, Vec::new()));
    steps
}

/// The `soak: mem N ...` entries of minute `n`: name and pid to KiB.
pub(super) fn memory(session: &Session, n: u64) -> BTreeMap<(String, u64), u64> {
    let mut out = BTreeMap::new();
    for l in lines(session, &format!("soak: mem {n} ")) {
        for entry in l.split_whitespace().skip(3) {
            let Some((who, kib)) = entry.split_once('=') else {
                continue;
            };
            let Some((name, pid)) = who.rsplit_once('/') else {
                continue;
            };
            if let (Ok(pid), Ok(kib)) = (pid.parse(), kib.parse()) {
                out.insert((name.to_string(), pid), kib);
            }
        }
    }
    out
}

/// `used_kib` of minute `n`.
pub(super) fn used(session: &Session, n: u64) -> Option<u64> {
    let l = lines(session, &format!("soak: minute {n} used_kib "))
        .into_iter()
        .next()?;
    l.split_whitespace().nth(4)?.parse().ok()
}

pub fn run(args: &[String]) -> Result<()> {
    let length = duration(args)?;
    let image = build::image(build::Kind::Soak, None)?;
    println!("soak image: {}", image.summary());
    println!(
        "soak: {:.0} minute(s), {}",
        length.as_secs_f64() / 60.0,
        accel_label()
    );
    let disk = root().join("build").join("soak-volume.img");
    volume::mkfs(&disk, Some(64))?;
    if qemu::set_two_outputs(true).is_none() {
        return Err("no free port for QEMU's VNC server".into());
    }
    qemu::set_disks(vec![disk]);
    qemu::set_audio_silent(true);
    let result = soak(&image, length);
    qemu::set_audio_silent(false);
    qemu::set_disks(Vec::new());
    qemu::set_two_outputs(false);
    if result? {
        println!("soak checks: PASSED (build/soak-report.txt)");
        Ok(())
    } else {
        Err("soak checks FAILED (build/soak-report.txt)".into())
    }
}

fn soak(image: &build::Image, length: Duration) -> Result<bool> {
    let steps = cycle();
    let n = steps.len();
    // Before the first cycle: the second output, then Command.
    let mut started = false;
    let mut at = 0usize;
    let mut cycles = 0u64;
    let mut quitting = false;
    let mut begin = Instant::now();
    let session = boot_with(
        &image.path,
        4,
        false,
        length + Duration::from_secs(900),
        &mut |line: &str| {
            if !started {
                if line.contains("shell: settled") && line.contains("command open") {
                    started = true;
                    begin = Instant::now();
                    // The second output (the Command surface stays open).
                    return vec!["sleep:2000".into(), format!("vnc:{}x{}", 1280, 800)];
                }
                return Vec::new();
            }
            if quitting {
                return Vec::new();
            }
            let Some((wait, acts)) = steps.get(at) else {
                return Vec::new();
            };
            if !wait(line) {
                return Vec::new();
            }
            at += 1;
            let mut out = acts.clone();
            if at == n {
                at = 0;
                cycles += 1;
                if begin.elapsed() >= length {
                    quitting = true;
                    return quit();
                }
                out.extend(open_command());
            }
            out
        },
    )?;
    let mut checks = Vec::new();
    checks.push(Check {
        name: "the run lasts as long as asked and ends (QMP quit), every cycle complete",
        ok: session.failure.is_none() && quitting && cycles > 0,
        detail: format!(
            "{}{cycles} cycle(s) of {} lines in {:.1} min, at step {at} of {n}",
            session
                .failure
                .as_ref()
                .map(|f| format!("{f}; "))
                .unwrap_or_default(),
            CYCLE.len() + 1,
            session.elapsed / 60.0
        ),
    });
    let refused: Vec<&str> = CYCLE
        .iter()
        .chain([&CLOSE])
        .flat_map(|l| lines(&session, &format!("shell: {l}")))
        .filter(|l| l.contains(" refused:"))
        .collect();
    checks.push(Check {
        name: "every line of every cycle is answered, none refused",
        ok: refused.is_empty(),
        detail: refused
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(" | "),
    });
    let restarts: Vec<&str> = session
        .lines
        .iter()
        .map(|(_, l)| l.trim())
        .filter(|l| l.contains(", restart ") || l.contains("could not start"))
        .collect();
    checks.push(Check {
        name: "no service or driver restarts",
        ok: restarts.is_empty(),
        detail: restarts
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(" | "),
    });
    let last_of = |prefix: &str| {
        lines(&session, prefix)
            .last()
            .and_then(|l| l.split_whitespace().nth(2)?.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let (last, last_mem) = (last_of("soak: minute "), last_of("soak: mem "));
    let first = memory(&session, 0);
    let end = memory(&session, last_mem);
    let system: Vec<&(String, u64)> = first
        .keys()
        .filter(|(name, _)| !APPS.contains(&name.as_str()))
        .collect();
    let gone: Vec<String> = system
        .iter()
        .filter(|k| !end.contains_key(*k))
        .map(|(name, pid)| format!("{name}/{pid}"))
        .collect();
    checks.push(Check {
        name: "every service and driver of the first report is there at the end, same pid",
        ok: !system.is_empty() && last_mem > 0 && gone.is_empty(),
        detail: if gone.is_empty() {
            format!(
                "{} process(es), minute 0 and minute {last_mem}",
                system.len()
            )
        } else {
            format!("gone: {}", gone.join(" "))
        },
    });
    let base_minute = (length.as_secs() / 60 / 3).max(1);
    let (base, end_used) = (used(&session, base_minute), used(&session, last));
    let ram_ok = matches!((base, end_used), (Some(b), Some(e)) if e * 100 <= b * 101);
    let growth: Vec<String> = {
        let at_base = memory(&session, base_minute);
        let mut g: Vec<(i64, String)> = end
            .iter()
            .filter_map(|(k, &kib)| {
                let b = *at_base.get(k)?;
                let d = kib as i64 - b as i64;
                (d != 0).then(|| (d, format!("{}/{} {:+} KiB", k.0, k.1, d)))
            })
            .collect();
        g.sort_by_key(|(d, _)| -d.abs());
        g.into_iter().take(5).map(|(_, s)| s).collect()
    };
    checks.push(Check {
        name: "system RAM at the end within 1% of the RAM after the first third",
        ok: ram_ok,
        detail: format!(
            "minute {base_minute}: {base:?} KiB, minute {last}: {end_used:?} KiB; per process since minute {base_minute}: {}",
            if growth.is_empty() {
                "no change".to_string()
            } else {
                growth.join(", ")
            }
        ),
    });
    let sound = lines(&session, "soak: sound ")
        .last()
        .map(|l| l.to_string())
        .unwrap_or_default();
    let sound_errors = lines(&session, "soak: sound:");
    checks.push(Check {
        name: "a sound each minute (under-runs reported, not checked)",
        ok: sound_errors.is_empty(),
        detail: format!(
            "{} | {}",
            sound,
            sound_errors
                .iter()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    });
    let passed = checks.iter().all(|c| c.ok);
    let title = format!(
        "VROS soak, {:.0} minute(s), 4 CPU(s) ({})",
        length.as_secs_f64() / 60.0,
        accel_label()
    );
    print_report(
        "soak-report.txt",
        &session_report(&title, &session, &checks),
        passed,
    );
    Ok(passed)
}
