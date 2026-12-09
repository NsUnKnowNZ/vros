//! `cargo xtask test --m12`: the M12 exit criterion (docs/plans/M12.md
//! step 6). Two outputs: QEMU's virtio-gpu head 0 at 1920×1080, and head 1,
//! which the harness plugs at 2560×1440 through QEMU's VNC server
//! (`crate::vnc`).

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu};
use std::time::Duration;

fn lines<'a>(session: &'a Session, text: &str) -> Vec<&'a str> {
    session
        .lines
        .iter()
        .filter(|(_, l)| l.contains(text))
        .map(|(_, l)| l.trim())
        .collect()
}

/// The second output's size, as the harness's host window reports it.
pub const SECOND: (u32, u32) = (2560, 1440);

pub fn run(_bless: bool) -> Result<()> {
    if qemu::set_two_outputs(true).is_none() {
        return Err("no free port for QEMU's VNC server".into());
    }
    let only = std::env::var("VROS_M12_ONLY").unwrap_or_default();
    let anim = if only.is_empty() || only == "anim" {
        animation()
    } else {
        Ok(true)
    };
    qemu::set_two_outputs(false);
    if anim? {
        println!("M12 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M12 checks FAILED (reports in build/)".into())
    }
}

/// One output's animation record, from `m5check`'s line.
struct Record {
    frames: u64,
    missed: u64,
    p99_us: u64,
    line: String,
}

fn record(line: &str) -> Option<Record> {
    let rest = line.split(" animation: ").nth(1)?;
    let num = |after: &str| -> Option<u64> {
        let tail = rest.split(after).nth(1)?;
        tail.trim_start()
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    };
    Some(Record {
        frames: rest.split(' ').next()?.parse().ok()?,
        missed: num("frames, ")?,
        p99_us: num("p99 ")?,
        line: line.to_string(),
    })
}

/// The 60 s animation on both outputs at once.
fn animation() -> Result<bool> {
    let image = build::image(build::Kind::M12Anim, None)?;
    println!("M12 animation image: {}", image.summary());
    let mut plugged = false;
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(240),
        &mut |line: &str| {
            if !plugged && line.contains("m5check: waiting for 2 outputs") {
                plugged = true;
                return vec![format!("vnc:{}x{}", SECOND.0, SECOND.1)];
            }
            Vec::new()
        },
    )?;
    let mut checks = Vec::new();
    let second = lines(&session, "display: output 1: ");
    checks.push(Check {
        name: "the second output comes when the host reports its window (hot-plug)",
        ok: second
            .iter()
            .any(|l| l.contains(&format!("{}x{}", SECOND.0, SECOND.1))),
        detail: if second.is_empty() {
            "no \"display: output 1\" line".into()
        } else {
            second.join(" | ")
        },
    });
    let records: Vec<Record> = lines(&session, "animation: ")
        .into_iter()
        .filter(|l| l.contains("m5check: output "))
        .filter_map(record)
        .collect();
    let accel = qemu::accelerated();
    for (i, name) in [
        (
            0,
            "output 0 (1920x1080): p99 frame time <= 4 ms, 0 missed presents (KVM only)",
        ),
        (
            1,
            "output 1 (2560x1440): p99 frame time <= 4 ms, 0 missed presents (KVM only)",
        ),
    ] {
        let r = records
            .iter()
            .find(|r| r.line.contains(&format!("m5check: output {i} animation")));
        checks.push(Check {
            name,
            ok: r.is_some_and(|r| r.frames > 0 && (!accel || (r.p99_us <= 4000 && r.missed == 0))),
            detail: r.map_or("no animation line from m5check".into(), |r| {
                format!(
                    "{}{}",
                    r.line,
                    if accel {
                        ""
                    } else {
                        " (reported only under TCG)"
                    }
                )
            }),
        });
    }
    checks.push(Check {
        name: "m5check passes",
        ok: !lines(&session, "m5check: all checks passed").is_empty(),
        detail: lines(&session, "m5check: FAILED").join(" | "),
    });
    checks.push(Check {
        name: "the run ends within the timeout",
        ok: session.failure.is_none(),
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s", session.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M12 animation on two outputs ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("m12-anim-report.txt", &report, ok);
    Ok(ok)
}
