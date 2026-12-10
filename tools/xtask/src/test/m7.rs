//! `cargo xtask test --m7`: the M7 exit criterion (docs/plans/M7.md step
//! 10) on the real shell with the CPU hog app (`tools/m7/manifest.toml`,
//! `tools/m7/apps.toml`), driven by keys through QMP.
//!
//! First boot: `term` in task 1 from Command; `Super+N`; `hog` in task 2
//! from Command; `Super+I`, the hog's letter, `m`, `10`, `Enter` limits it;
//! `Super+1`, then `vros ps` twice 10 s apart in term measure its CPU
//! share; `Super+2`, `` Super+` `` opens the log drawer on its output
//! (golden screenshot, live lines blanked); `Super+I`, task 2's letter,
//! `k` stops the task; a last `vros ps`.
//!
//! Second boot: `term` from Command again, then every command line the
//! first boot logged (`shell: command: ...`) typed into term as `vros`
//! lines, `a; b; c` at a time, each group ending where the first boot came
//! back to task 1, with a `vros ps` after each group. The states the two
//! boots' `vros ps` show must match.

use super::{
    Act, Check, Region, Session, accel_label, boot_with, golden, live_regions, print_report, qcode,
    qmp_keys, session_report,
};
use crate::{Result, build, qemu, root};
use std::time::Duration;

/// `cargo xtask test --m7`. `bless` replaces its golden image.
pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M7, None)?;
    println!("M7 image: {}", image.summary());
    let (first, mut checks) = first_boot(&image, 4, bless)?;
    let logged = logged_commands(&first);
    let replay = replay_boot(&image, 4, &logged)?;
    compare(&first, &replay, &logged, &mut checks);
    let ok = checks.iter().all(|c| c.ok);
    let report = format!(
        "{}\n\n--- replay boot ---\n{}",
        session_report(
            &format!(
                "VROS M7 exit criterion (Lens, limit, drawer, task stop, replay), 4 CPU(s) ({})\nimage sha256 {}",
                accel_label(),
                image.sha256
            ),
            &first,
            &checks,
        ),
        replay
            .lines
            .iter()
            .map(|(_, l)| l.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    print_report("m7-exit-report.txt", &report, ok);
    if ok {
        println!("M7 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M7 checks FAILED (reports in build/)".into())
    }
}

/// The QMP commands of `acts`, with `line` (a `shell: settled` line) for
/// screenshots' live regions.
fn commands(
    acts: Vec<Act>,
    line: &str,
    live: &mut Vec<(&'static str, Vec<Region>)>,
) -> Vec<String> {
    let mut commands = Vec::new();
    for act in acts {
        match act {
            Act::Keys(keys) => {
                commands.push(qmp_keys(&keys, 80));
                commands.push("sleep:300".into());
            }
            Act::Type(text) => {
                for c in text.chars() {
                    let keys = keys_of(c);
                    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
                    commands.push(qmp_keys(&keys, 40));
                    commands.push("sleep:120".into());
                }
            }
            Act::Shot(name) => {
                commands.push("sleep:1500".into());
                live.push((name, live_regions(line)));
                let file = shot(name).to_string_lossy().replace('\\', "\\\\");
                commands.push(format!(
                    "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
                ));
            }
            Act::Quit => commands.push("{\"execute\":\"quit\"}".into()),
        }
    }
    commands
}

/// The QMP keys (qcodes) that type `c` on the US keymap.
fn keys_of(c: char) -> Vec<String> {
    let one = |k: &str| vec![k.to_string()];
    match c {
        ';' => one("semicolon"),
        '-' => one("minus"),
        '/' => one("slash"),
        '.' => one("dot"),
        '%' => vec!["shift".into(), "5".into()],
        c => vec![qcode(c)],
    }
}

fn shot(name: &str) -> std::path::PathBuf {
    root().join("build").join(format!("m7-{name}.ppm"))
}

fn settled(line: &str, what: &str) -> bool {
    line.contains("shell: settled") && line.contains(what)
}

const FIRST_STEPS: usize = 18;

fn first_boot(image: &build::Image, smp: u32, bless: bool) -> Result<(Session, Vec<Check>)> {
    let _ = std::fs::remove_file(shot("drawer"));
    let mut step = 0usize;
    let mut reports = 0;
    let mut live: Vec<(&'static str, Vec<Region>)> = Vec::new();
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("term: key-to-glyph") {
            reports += 1;
        }
        let acts: Vec<Act> = match step {
            0 if settled(line, "command closed") => vec![Act::Keys(vec!["meta_l", "spc"])],
            1 if settled(line, "command open \"\"") => vec![Act::Type("term".into())],
            2 if settled(line, "command open \"term\"") => vec![Act::Keys(vec!["ret"])],
            3 if settled(line, "task 1 of 1, 1 window(s), command closed") => {
                vec![Act::Keys(vec!["meta_l", "n"])]
            }
            4 if settled(line, "task 2 of 2, 0 window(s), command closed") => {
                vec![Act::Keys(vec!["meta_l", "spc"])]
            }
            5 if settled(line, "task 2 of 2, 0 window(s), command open \"\"") => {
                vec![Act::Type("hog".into())]
            }
            6 if settled(line, "command open \"hog\"") => vec![Act::Keys(vec!["ret"])],
            // The Lens: the hog is the first window (letter a); m, 10, Enter.
            7 if settled(line, "task 2 of 2, 1 window(s), command closed") => {
                vec![Act::Keys(vec!["meta_l", "i"]), Act::Type("am10\n".into())]
            }
            8 if line.contains("shell: command: vros proc limit task2/hog --cpu 10%") => {
                vec![Act::Keys(vec!["esc"]), Act::Keys(vec!["meta_l", "1"])]
            }
            9 if settled(line, "task 1 of 2, 1 window(s), command closed") => {
                vec![Act::Type("vros ps\n".into())]
            }
            10 if reports == 1 => vec![Act::Type("vros ps\n".into())],
            11 if reports == 2 => vec![Act::Keys(vec!["meta_l", "2"])],
            12 if settled(line, "task 2 of 2, 1 window(s), command closed")
                && !line.contains("drawer") =>
            {
                vec![Act::Keys(vec!["meta_l", "grave_accent"])]
            }
            13 if settled(line, "drawer ") => vec![
                Act::Shot("drawer"),
                Act::Keys(vec!["meta_l", "grave_accent"]),
            ],
            // The Lens again: task 2 is the third item (letter f); k.
            14 if settled(line, "task 2 of 2, 1 window(s), command closed")
                && !line.contains("drawer") =>
            {
                vec![Act::Keys(vec!["meta_l", "i"]), Act::Type("fk".into())]
            }
            15 if line.contains("shell: command: vros task stop 2") => {
                vec![Act::Keys(vec!["esc"]), Act::Keys(vec!["meta_l", "1"])]
            }
            // The stopped task left the rail: task 1 of 1.
            16 if settled(line, "task 1 of 1, 1 window(s), command closed") => {
                vec![Act::Type("vros ps\n".into())]
            }
            17 if reports == 3 => vec![Act::Quit],
            _ => return Vec::new(),
        };
        step += 1;
        let mut out = commands(acts, line, &mut live);
        if step == 11 {
            // Ten seconds between the two measurements.
            out.insert(0, "sleep:10000".into());
        }
        out
    };
    let session = boot_with(&image.path, smp, false, Duration::from_secs(300), &mut hook)?;
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.as_str()).collect();
    let find = |s: &str| {
        text.iter()
            .find(|l| l.contains(s))
            .map(|l| l.trim().to_string())
    };
    let mut checks = Vec::new();
    check(
        &mut checks,
        "hog starts in task 2 from Command, with its child",
        find("hog: started its child"),
        "hog: started its child",
    );
    check(
        &mut checks,
        "the Lens (Super+I, a, m, 10, Enter) limits it, logging the command",
        find("shell: command: vros proc limit task2/hog --cpu 10%"),
        "shell: command: vros proc limit task2/hog --cpu 10%",
    );
    // CPU share over the two `vros ps` in term.
    let samples = ps_outputs(&text);
    let hog = |table: &[String]| -> Option<(u64, u64)> {
        let row = table.iter().find(|r| r.starts_with("task2/hog "))?;
        let cpu = row.split_whitespace().nth(2)?.parse().ok()?;
        let at = table
            .last()?
            .strip_prefix("at ")?
            .strip_suffix(" ms")?
            .parse()
            .ok()?;
        Some((cpu, at))
    };
    let share = match (
        samples.first().and_then(|t| hog(t)),
        samples.get(1).and_then(|t| hog(t)),
    ) {
        (Some((c0, t0)), Some((c1, t1))) if t1 > t0 => {
            Some(((c1 - c0) as f64 * 100.0 / (t1 - t0) as f64, t1 - t0))
        }
        _ => None,
    };
    let accelerated = qemu::accelerated();
    checks.push(Check {
        name: "the hog uses 9-11% of a CPU over 10 s (checked with acceleration)",
        ok: share.is_some_and(|(p, _)| !accelerated || (9.0..=11.0).contains(&p)),
        detail: match share {
            Some((p, ms)) => format!(
                "{p:.1}% over {ms} ms (vros ps in term){}",
                if accelerated {
                    ""
                } else {
                    " (TCG: reported, not checked)"
                }
            ),
            None => format!(
                "no two vros ps samples of task2/hog ({} tables)",
                samples.len()
            ),
        },
    });
    let drawer = find("drawer ");
    check(
        &mut checks,
        "Super+` opens the log drawer on the hog's output",
        drawer.filter(|l| l.contains("hog: second")),
        "shell: settled ... drawer N line(s) last \"hog: second ...\"",
    );
    for (name, regions) in &live {
        let (ok, detail) = golden(&format!("m7-{name}"), &shot(name), regions, bless)?;
        checks.push(Check {
            name: "the drawer screen matches its golden image",
            ok,
            detail,
        });
    }
    if live.is_empty() {
        checks.push(Check {
            name: "the drawer screenshot was taken",
            ok: false,
            detail: format!("the scenario stopped at step {step}"),
        });
    }
    check(
        &mut checks,
        "the Lens's k on task 2 stops it, logging the command",
        find("shell: command: vros task stop 2"),
        "shell: command: vros task stop 2",
    );
    let after = text
        .iter()
        .position(|l| l.contains("shell: command: vros task stop 2"))
        .and_then(|i| {
            text[i..]
                .iter()
                .find(|l| l.contains("shell: settled") && l.contains("command closed"))
        });
    check(
        &mut checks,
        "the stopped task leaves the rail (task 1 of 1 after the stop)",
        after
            .filter(|l| l.contains("task 1 of 1,"))
            .map(|l| l.trim().to_string()),
        "shell: settled ...: task 1 of 1 after the stop",
    );
    // Every process the task started ended: the hog and its child (they
    // end only so; the stop is logged once they are gone).
    let after_stop = text
        .iter()
        .filter(|l| l.contains("kernel: hog (pid") && l.contains("exited"))
        .count();
    let last = samples.last().cloned().unwrap_or_default();
    let left = last.iter().filter(|r| r.starts_with("task2/")).count();
    checks.push(Check {
        name: "stopping the task ends every process it started (hog and its child)",
        ok: after_stop == 2 && samples.len() == 3 && left == 0,
        detail: format!(
            "{after_stop} hog process(es) exited after the stop; {left} task 2 row(s) in the last vros ps"
        ),
    });
    checks.push(Check {
        name: "the first boot's scenario ends (QMP quit) within the timeout",
        ok: session.failure.is_none() && step == FIRST_STEPS,
        detail: session.failure.clone().unwrap_or_else(|| {
            format!(
                "{:.1} s, reached step {step} of {FIRST_STEPS}",
                session.elapsed
            )
        }),
    });
    Ok((session, checks))
}

/// A check that a line was found.
fn check(checks: &mut Vec<Check>, name: &'static str, found: Option<String>, missing: &str) {
    checks.push(Check {
        name,
        ok: found.is_some(),
        detail: found.unwrap_or_else(|| format!("no line {missing:?}")),
    })
}

/// The tables `vros ps` printed in term, in order: the lines after the
/// header, up to and including `at N ms`.
fn ps_outputs(text: &[&str]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut table: Option<Vec<String>> = None;
    for l in text {
        let Some(t) = l.strip_prefix("term: ") else {
            continue;
        };
        if t.starts_with("TARGET ") {
            table = Some(Vec::new());
        } else if let Some(rows) = table.as_mut() {
            rows.push(t.trim().to_string());
            if t.starts_with("at ") && t.ends_with(" ms") {
                out.extend(table.take());
            }
        }
    }
    out
}

/// What `vros ps` says of the system, without the numbers that change by
/// themselves (pid, CPU time, the time): target, limit, CPUs, class, state.
fn state(table: &[String]) -> Vec<String> {
    table
        .iter()
        .filter(|r| !r.starts_with("at "))
        .map(|r| {
            let w: Vec<&str> = r.split_whitespace().collect();
            match w.as_slice() {
                [target, _pid, _cpu, rest @ ..] => format!("{target} {}", rest.join(" ")),
                _ => r.clone(),
            }
        })
        .collect()
}

/// The command lines the first boot logged, in order.
fn logged_commands(s: &Session) -> Vec<String> {
    s.lines
        .iter()
        .filter_map(|(_, l)| l.split("shell: command: ").nth(1))
        .map(|c| c.trim().to_string())
        .collect()
}

/// The groups the replay types: after the first command (`vros run term
/// --task 1`, which the replay does the same way, from Command), the
/// logged commands up to each return to task 1, then the rest; each group
/// ends with `vros ps`.
fn groups(logged: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut group: Vec<&str> = Vec::new();
    for c in logged.iter().skip(1) {
        group.push(c);
        if c == "vros task switch 1" {
            group.push("vros ps");
            out.push(group.join("; "));
            group.clear();
        }
    }
    if !group.is_empty() {
        group.push("vros ps");
        out.push(group.join("; "));
    }
    out
}

fn replay_boot(image: &build::Image, smp: u32, logged: &[String]) -> Result<Session> {
    let groups = groups(logged);
    let mut step = 0usize;
    let mut reports = 0;
    let mut live = Vec::new();
    let mut hook = |line: &str| -> Vec<String> {
        if line.contains("term: key-to-glyph") {
            reports += 1;
        }
        let acts: Vec<Act> = match step {
            0 if settled(line, "command closed") => vec![Act::Keys(vec!["meta_l", "spc"])],
            1 if settled(line, "command open \"\"") => vec![Act::Type("term".into())],
            2 if settled(line, "command open \"term\"") => vec![Act::Keys(vec!["ret"])],
            3 if settled(line, "task 1 of 1, 1 window(s), command closed") => {
                match groups.first() {
                    Some(g) => vec![Act::Type(format!("{g}\n"))],
                    None => vec![Act::Quit],
                }
            }
            n if n >= 4 && reports == n - 3 => match groups.get(n - 3) {
                Some(g) => vec![Act::Type(format!("{g}\n"))],
                None => vec![Act::Quit],
            },
            _ => return Vec::new(),
        };
        step += 1;
        commands(acts, line, &mut live)
    };
    boot_with(&image.path, smp, false, Duration::from_secs(300), &mut hook)
}

/// The replay's checks: it ran every logged command without failing, and
/// each `vros ps` matches the first boot's at the same point.
fn compare(first: &Session, replay: &Session, logged: &[String], checks: &mut Vec<Check>) {
    let groups = groups(logged);
    let first_text: Vec<&str> = first.lines.iter().map(|(_, l)| l.as_str()).collect();
    let replay_text: Vec<&str> = replay.lines.iter().map(|(_, l)| l.as_str()).collect();
    checks.push(Check {
        name: "every UI action logged its command form",
        ok: logged
            .first()
            .is_some_and(|c| c == "vros run term --task 1")
            && logged.iter().any(|c| c == "vros task new")
            && logged.iter().any(|c| c == "vros run hog --task 2")
            && logged.iter().any(|c| c.starts_with("vros proc limit"))
            && logged.iter().any(|c| c == "vros task stop 2"),
        detail: logged.join(" | "),
    });
    let replayed = logged_commands(replay);
    let failed: Vec<&str> = replay_text
        .iter()
        .filter(|l| l.contains("shell: command failed") || l.contains("term: vros:"))
        .copied()
        .collect();
    checks.push(Check {
        name: "the replay runs every logged command through vros in term",
        ok: failed.is_empty() && replayed == logged,
        detail: if failed.is_empty() {
            format!("{} group(s): {}", groups.len(), groups.join(" || "))
        } else {
            failed.join(" | ")
        },
    });
    // The first boot's states at the same points: its first measurement
    // (after the limit, back in task 1) and its last table.
    let ours = ps_outputs(&first_text);
    let theirs = ps_outputs(&replay_text);
    let expect: Vec<Vec<String>> = [ours.first(), ours.last()]
        .into_iter()
        .flatten()
        .map(|t| state(t))
        .collect();
    let got: Vec<Vec<String>> = theirs.iter().map(|t| state(t)).collect();
    checks.push(Check {
        name: "the replay reproduces the same states (task 2 with hog limited to 10%, then stopped)",
        ok: !expect.is_empty() && got == expect,
        detail: format!("first boot {expect:?}; replay {got:?}"),
    });
    checks.push(Check {
        name: "the replay boot ends (QMP quit) within the timeout",
        ok: replay.failure.is_none() && theirs.len() == groups.len(),
        detail: replay.failure.clone().unwrap_or_else(|| {
            format!(
                "{:.1} s, {} of {} groups",
                replay.elapsed,
                theirs.len(),
                groups.len()
            )
        }),
    });
}
