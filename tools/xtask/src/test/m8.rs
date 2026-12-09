//! `cargo xtask test --m8`: the M8 exit criterion (docs/plans/M8.md step
//! 8) on a writable volume disk the harness owns (`build/m8-*.img`).
//!
//! 1. Stress: a blank 2 GiB disk; `mkfs --blank-only` formats it at boot,
//!    `fs` mounts it, and `m8check stress` writes 1 GiB in parallel
//!    (create, rewrite, rename, delete), compares every file with its
//!    model and runs the volume check. The harness then checks the volume
//!    file itself (`vros-vrfs` on the host, reading every block).
//! 2. Crash: a blank disk, then boot after boot of `m8check crash`, each
//!    killed at a random moment while it writes (QEMU's process is
//!    killed: no warning to the guest, requests in flight never complete). Every boot checks the volume and every round its
//!    log records as synced; the harness also checks that no round a boot
//!    reported synced is missing at the next boot, and checks the volume
//!    file between boots. 50 kills with hardware acceleration, fewer
//!    under TCG (`VROS_M8_KILLS` sets the number).

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn has(session: &Session, text: &str) -> bool {
    session.lines.iter().any(|(_, l)| l.contains(text))
}

fn line<'a>(session: &'a Session, text: &str) -> Option<&'a str> {
    session
        .lines
        .iter()
        .find(|(_, l)| l.contains(text))
        .map(|(_, l)| l.as_str())
}

/// `cargo xtask test --m8`.
pub fn run() -> Result<()> {
    // `VROS_M8_ONLY=stress` or `crash` runs one part (for local work).
    let only = std::env::var("VROS_M8_ONLY").unwrap_or_default();
    let stress = only == "crash" || stress()?;
    let crash = only == "stress" || crash()?;
    if stress && crash {
        println!("M8 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M8 checks FAILED (reports in build/)".into())
    }
}

fn stress() -> Result<bool> {
    let image = build::image(build::Kind::M8Stress, None)?;
    println!("M8 stress image: {}", image.summary());
    let disk = root().join("build").join("m8-stress.img");
    volume::blank(&disk, 2048)?;
    qemu::set_volume(Some(disk.clone()));
    let extra = Duration::from_secs(env_u64("VROS_M8_STRESS_S", 1800));
    let session = boot_with(&image.path, 4, false, extra, &mut |_| Vec::new());
    qemu::set_volume(None);
    let session = session?;
    let mut checks = Vec::new();
    checks.push(Check {
        name: "mkfs formats the blank disk at boot",
        ok: has(&session, "mkfs: blk-virtio@"),
        detail: line(&session, "mkfs: ").unwrap_or("no mkfs line").to_string(),
    });
    checks.push(Check {
        name: "fs mounts the volume",
        ok: has(&session, "fs: volume on blk-virtio@"),
        detail: line(&session, "fs: volume on").unwrap_or("no mount line").to_string(),
    });
    checks.push(Check {
        name: "1 GiB of parallel create/write/rename/delete",
        ok: line(&session, "m8check: stress wrote ")
            .and_then(|l| l.split("stress wrote ").nth(1)?.split(' ').next()?.parse::<u64>().ok())
            .is_some_and(|mib| mib >= 1024),
        detail: line(&session, "m8check: stress wrote")
            .unwrap_or("no stress line")
            .to_string(),
    });
    checks.push(Check {
        name: "every file matches its model",
        ok: has(&session, "m8check: stress verified") && !has(&session, "stress FAILED"),
        detail: line(&session, "m8check: stress verified")
            .unwrap_or("not verified")
            .to_string(),
    });
    checks.push(Check {
        name: "the guest's volume check is clean",
        ok: line(&session, "m8check: stress check:").is_some_and(|l| l.contains(" problems 0")),
        detail: line(&session, "m8check: stress check:")
            .unwrap_or("no check line")
            .to_string(),
    });
    checks.push(Check {
        name: "m8check stress passes",
        ok: has(&session, "m8check: stress PASSED") && session.failure.is_none(),
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.0} s", session.elapsed)),
    });
    let (text, clean) = volume::fsck(&disk).unwrap_or_else(|e| (e, false));
    checks.push(Check {
        name: "the volume file checks clean on the host",
        ok: clean,
        detail: text,
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M8 stress (1 GiB parallel), 4 CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("m8-stress-report.txt", &report, ok);
    Ok(ok)
}

/// The last round a boot reported synced.
fn last_synced(session: &Session) -> Option<u64> {
    session.lines.iter().rev().find_map(|(_, l)| {
        l.split("m8check: round ")
            .nth(1)?
            .strip_suffix(" synced")?
            .parse()
            .ok()
    })
}

/// The last synced round the verifier found at boot (`None`: none).
fn verified_last(session: &Session) -> Option<Option<u64>> {
    let l = line(session, "last synced round ")?;
    let word = l.split("last synced round ").nth(1)?.split(':').next()?;
    Some(word.parse().ok())
}

fn crash() -> Result<bool> {
    let image = build::image(build::Kind::M8Crash, None)?;
    println!("M8 crash image: {}", image.summary());
    let kills = env_u64(
        "VROS_M8_KILLS",
        if qemu::accelerated() { 50 } else { 10 },
    );
    let seed = env_u64(
        "VROS_M8_SEED",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64),
    );
    let mut rng = seed;
    let disk = root().join("build").join("m8-crash.img");
    volume::blank(&disk, 512)?;
    qemu::set_volume(Some(disk.clone()));
    let mut checks: Vec<Check> = Vec::new();
    let mut log = format!(
        "VROS M8 crash test: {kills} kills ({}), seed {seed}\nimage sha256 {}\n",
        accel_label(),
        image.sha256
    );
    let mut previous: Option<u64> = None;
    let mut problems: Vec<String> = Vec::new();
    let mut rounds_total = 0u64;
    let mut last_session = None;
    // `kills` killed boots, then one more that only verifies.
    for boot in 0..=kills {
        let delay = 300 + splitmix(&mut rng) % 4000;
        let final_boot = boot == kills;
        let session = boot_with(
            &image.path,
            4,
            false,
            Duration::from_secs(30),
            &mut |l: &str| {
                if l.contains("m8check: crash writing from round") {
                    // The last boot is stopped at once, after verifying.
                    let wait = if final_boot { 0 } else { delay };
                    vec![format!("sleep:{wait}"), "kill".to_string()]
                } else {
                    Vec::new()
                }
            },
        );
        let session = match session {
            Ok(s) => s,
            Err(e) => {
                problems.push(format!("boot {boot}: {e}"));
                break;
            }
        };
        let verified = verified_last(&session);
        let synced = last_synced(&session);
        let check_line = line(&session, "m8check: crash check:").unwrap_or("no check line");
        let mut trouble = Vec::new();
        if has(&session, "crash FAILED") || has(&session, "m8check: FAILED") {
            trouble.push("the verifier failed".to_string());
        }
        if boot > 0 && !check_line.contains(" problems 0") {
            trouble.push(format!("guest check: {check_line}"));
        }
        match verified {
            None => trouble.push("no verification line".into()),
            Some(found) => {
                if let Some(p) = previous
                    && found.is_none_or(|f| f < p)
                {
                    trouble.push(format!(
                        "round {p} was reported synced, but the log ends at {found:?}"
                    ));
                }
            }
        }
        if session.failure.is_some() {
            trouble.push(format!("run: {}", session.failure.clone().unwrap_or_default()));
        }
        let (fsck, clean) = volume::fsck(&disk).unwrap_or_else(|e| (e, false));
        if !clean {
            trouble.push(format!("host check: {fsck}"));
        }
        let start = verified.flatten().map_or(0, |v| v + 1);
        if let Some(s) = synced {
            rounds_total += (s + 1).saturating_sub(start);
        }
        log.push_str(&format!(
            "boot {boot}: verified up to {}, killed {} ms after writing began, last synced {}; {}{}\n",
            verified.flatten().map_or("none".into(), |v| v.to_string()),
            if final_boot { 0 } else { delay },
            synced.map_or("none".into(), |v| v.to_string()),
            fsck.lines().next().unwrap_or(""),
            if trouble.is_empty() {
                String::new()
            } else {
                format!("\n  PROBLEMS: {}", trouble.join("; "))
            }
        ));
        for t in trouble {
            problems.push(format!("boot {boot}: {t}"));
        }
        previous = synced.or(verified.flatten()).or(previous);
        println!(
            "m8 crash: boot {boot}/{kills} done{}",
            if problems.is_empty() { "" } else { " (problems)" }
        );
        last_session = Some(session);
    }
    qemu::set_volume(None);
    checks.push(Check {
        name: "random kills during writes",
        ok: problems.is_empty(),
        detail: format!(
            "{kills} kills, {rounds_total} rounds synced and verified; {}",
            if problems.is_empty() {
                "every synced file intact, every volume check clean".to_string()
            } else {
                problems.join("; ")
            }
        ),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = match &last_session {
        Some(s) => format!(
            "{}\n\n{log}",
            session_report("VROS M8 crash test (last boot)", s, &checks)
        ),
        None => log,
    };
    print_report("m8-crash-report.txt", &report, ok);
    Ok(ok)
}
