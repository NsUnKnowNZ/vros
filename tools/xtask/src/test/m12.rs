//! `cargo xtask test --m12`: the M12 exit criterion (docs/plans/M12.md
//! step 6). Two outputs: QEMU's virtio-gpu head 0 at 1920×1080, and head 1,
//! which the harness plugs at 2560×1440 through QEMU's VNC server
//! (`crate::vnc`).
//!
//! Two runs. The animation (`tools/m12/anim.toml`): `m5check --outputs`
//! animates on both outputs at once for 60 s; per-output frame times and
//! missed presents. The desktop (`tools/m12/manifest.toml`): the real
//! shell; the harness plugs output 1 at scale 1.5 (golden screens of both
//! heads), opens the monitor from Command on output 0, and in its display
//! view (`d`, Down) presses `-` five times, which takes output 1 to 1.25
//! through `vros display 1 scale ...`: each change is re-laid out within
//! one vblank (the display's own measurement), and the result matches its
//! golden screen. Then output 1 is unplugged.

use super::{
    Check, Region, Session, accel_label, boot_with, golden, live_regions, print_report, qcode,
    qmp_keys, session_report,
};
use crate::{Result, build, qemu, root, screen};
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

pub fn run(bless: bool) -> Result<()> {
    if qemu::set_two_outputs(true).is_none() {
        return Err("no free port for QEMU's VNC server".into());
    }
    let only = std::env::var("VROS_M12_ONLY").unwrap_or_default();
    let desk = if only.is_empty() || only == "desktop" {
        desktop(bless)
    } else {
        Ok(true)
    };
    let anim = if only.is_empty() || only == "anim" {
        animation()
    } else {
        Ok(true)
    };
    qemu::set_two_outputs(false);
    if desk? & anim? {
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

fn shot(name: &str) -> std::path::PathBuf {
    root().join("build").join(format!("m12-{name}.ppm"))
}

fn settled(line: &str, what: &str) -> bool {
    line.contains("shell: settled") && line.contains(what)
}

/// QMP commands: `keys` pressed together, then a pause.
fn press(keys: &[&str], out: &mut Vec<String>) {
    out.push(qmp_keys(keys, 80));
    out.push("sleep:300".into());
}

/// QMP commands: a screendump of `head` to `shot(name)`, after the screen
/// has had time to settle.
fn dump(head: u32, name: &str, out: &mut Vec<String>) {
    out.push("sleep:1500".into());
    out.push(screen::screendump_head_command(&shot(name), head));
}

/// QMP commands that type `text` (letters).
fn type_text(text: &str, out: &mut Vec<String>) {
    for c in text.chars() {
        out.push(qmp_keys(&[&qcode(c)], 40));
        out.push("sleep:120".into());
    }
}

/// The live regions of a `shell: settled` line that are on output `head`
/// (output 0 is 1920 wide, output 1 right of it), in that head's pixels.
fn live_on(line: &str, head: u32) -> Vec<Region> {
    let (x0, width) = if head == 0 {
        (0, 1920)
    } else {
        (1920, SECOND.0 as usize)
    };
    live_regions(line)
        .into_iter()
        .filter(|&(x, ..)| x >= x0 && x < x0 + width)
        .map(|(x, y, w, h)| (x - x0, y, w, h))
        .collect()
}

/// The scales `-` steps output 1 through, from 1.5 to 1.25.
const STEPS: [&str; 5] = ["1.450", "1.400", "1.350", "1.300", "1.250"];

/// The shell on two outputs: hot-plug, goldens, scale change through the
/// monitor, unplug.
fn desktop(bless: bool) -> Result<bool> {
    let image = build::image(build::Kind::M12, None)?;
    println!("M12 desktop image: {}", image.summary());
    let names = ["out0-1.0", "out1-1.5", "out1-1.25"];
    for n in names {
        let _ = std::fs::remove_file(shot(n));
    }
    let mut step = 0usize;
    let mut live: Vec<(&str, Vec<Region>)> = Vec::new();
    let mut last_settled = String::new();
    let mut relaid_125 = false;
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("shell: settled") {
            last_settled = line.to_string();
        }
        relaid_125 |= line.contains("display: output 1 re-laid out at scale 1.250");
        let mut out = Vec::new();
        match step {
            0 if settled(line, "command closed") => {
                out.push(format!("vnc:{}x{}", SECOND.0, SECOND.1));
            }
            // Term in task 2 on output 1: Super+O, then Command.
            1 if settled(line, "outputs [0*: task 1 1920x1080 at 1, 1: task 2 ") => {
                press(&["meta_l", "o"], &mut out)
            }
            2 if settled(line, ", 1*: task 2 ") && line.contains("command closed") => {
                press(&["meta_l", "spc"], &mut out)
            }
            3 if settled(line, "command open \"\"") => type_text("term", &mut out),
            4 if settled(line, "command open \"term\"") => press(&["ret"], &mut out),
            5 if settled(line, "task 2 of 2, 1 window(s), command closed") => {
                live.push((names[0], live_on(line, 0)));
                dump(0, names[0], &mut out);
                live.push((names[1], live_on(line, 1)));
                dump(1, names[1], &mut out);
                press(&["meta_l", "o"], &mut out);
            }
            // The monitor in task 1 on output 0.
            6 if settled(line, "outputs [0*: task 1 ") && line.contains("command closed") => {
                press(&["meta_l", "spc"], &mut out)
            }
            7 if settled(line, "command open \"\"") => type_text("monitor", &mut out),
            8 if settled(line, "command open \"monitor\"") => press(&["ret"], &mut out),
            9 if settled(line, "task 1 of 2, 1 window(s), command closed") => {
                out.push("sleep:1000".into());
                press(&["o"], &mut out);
                press(&["down"], &mut out);
                press(&["minus"], &mut out);
            }
            10..=13
                if line.contains(&format!(
                    "display: output 1 re-laid out at scale {}",
                    STEPS[step - 10]
                )) =>
            {
                out.push("sleep:500".into());
                press(&["minus"], &mut out);
            }
            // Both the display's line for 1.25 and the shell's settled
            // line at 1.25 (whose live regions the screenshot blanks),
            // which come in either order.
            14 if relaid_125 && last_settled.contains("at 1.25]") => {
                // Term redraws at the new scale after the shell's frames;
                // the live regions are the last settled line's.
                live.push((names[2], live_on(&last_settled, 1)));
                out.push("sleep:1500".into());
                dump(1, names[2], &mut out);
                out.push("vnc:0x0".into());
            }
            15 if line.contains("display: output 1 left") => {}
            16 if line.contains("shell: outputs now ") && !line.contains(", 1 ") => {
                out.push("sleep:1000".into());
                out.push("{\"execute\":\"quit\"}".into());
            }
            _ => return Vec::new(),
        }
        step += 1;
        out
    };
    let session = boot_with(&image.path, 4, false, Duration::from_secs(300), &mut hook)?;
    let mut checks = Vec::new();
    let plugged = lines(&session, "shell: outputs now ");
    checks.push(Check {
        name: "the shell puts a task on the plugged output (task 2 at scale 1.5)",
        ok: !lines(
            &session,
            "outputs [0*: task 1 1920x1080 at 1, 1: task 2 2560x1440 at 1.5]",
        )
        .is_empty(),
        detail: plugged.join(" | "),
    });
    for (name, what) in [
        (names[0], "output 0 at scale 1.0 matches its golden screen"),
        (names[1], "output 1 at scale 1.5 matches its golden screen"),
        (
            names[2],
            "output 1 at scale 1.25 (after the change) matches its golden screen",
        ),
    ] {
        let regions = live
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, r)| r.clone())
            .unwrap_or_default();
        let (ok, detail) = golden(&format!("m12-{name}"), &shot(name), &regions, bless)?;
        checks.push(Check {
            name: what,
            ok,
            detail,
        });
    }
    let commands = lines(&session, "monitor: vros display 1 scale ");
    checks.push(Check {
        name: "the monitor's display view changes the scale with vros display (5 steps)",
        ok: commands.len() == STEPS.len(),
        detail: commands.join(" | "),
    });
    let relaid: Vec<&str> = lines(&session, "display: output 1 re-laid out at scale ")
        .into_iter()
        .chain(lines(&session, "display: output 1 not re-laid out"))
        .collect();
    let accel = qemu::accelerated();
    // Frames after the vblank each change took effect at (0: that
    // vblank's own frame, 1: the next).
    let frames: Vec<Option<u64>> = relaid
        .iter()
        .map(|l| l.split("shown ").nth(1)?.split(' ').next()?.parse().ok())
        .collect();
    let each_one =
        relaid.len() == STEPS.len() && frames.iter().all(|f| f.is_some_and(|f| !accel || f <= 1));
    checks.push(Check {
        name: "each scale change is shown within one frame of the vblank it takes effect at (KVM only)",
        ok: each_one,
        detail: format!(
            "{}{}",
            relaid.join(" | "),
            if accel {
                ""
            } else {
                " (TCG: frames reported, not checked)"
            }
        ),
    });
    let left = lines(&session, "display: output 1 left");
    checks.push(Check {
        name: "unplugging output 1 removes it; the shell keeps one output",
        ok: !left.is_empty() && step == 17,
        detail: format!("{} | reached step {step} of 17", left.join(" | ")),
    });
    let errors: Vec<&str> = session
        .lines
        .iter()
        .map(|(_, l)| l.trim())
        .filter(|l| {
            l.contains("panicked")
                || l.contains("shell: command failed")
                || l.contains("display: present on output")
                || l.contains("display: outputs: ")
        })
        .collect();
    checks.push(Check {
        name: "no errors from the display or the shell",
        ok: errors.is_empty(),
        detail: if errors.is_empty() {
            "none".into()
        } else {
            errors.join(" | ")
        },
    });
    checks.push(Check {
        name: "the run ends (QMP quit) within the timeout",
        ok: session.failure.is_none(),
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s", session.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M12 desktop on two outputs ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("m12-desktop-report.txt", &report, ok);
    Ok(ok)
}
