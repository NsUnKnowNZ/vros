//! `cargo xtask test --m18` (docs/plans/M18.md step 8): friendly.
//!
//! A fresh volume's first start shows the welcome lines in Command.
//! Holding `Super` over them shows the peek with every key (golden: the
//! keys card) and does not put them away; the first letter typed does,
//! and starts a search that finds actions and settings by name. `vros
//! welcome` shows the lines again, and the action "keys" shows the peek.
//!
//! Limits: task 2 may hold one process; a second `term` there does not
//! start, and the shell's notice says whose limit it was and the command
//! that raises it. `vros proc limit ... --memory` answers the app's
//! counts beside the new limit.
//!
//! Resolution and refresh rate: `vros display 0 mode 1280x720@30` sets
//! the mode, `vros display` lists every size with its rates, and the
//! mode is kept.
//!
//! A second boot on the same volume shows no welcome and sets the kept
//! mode again.
//!
//! A third boot, on a new volume as `cargo xtask run` makes it (the
//! everyday apps come with it): every app is started by its name typed
//! into Command, and closed with the key that closes it everywhere:
//! `Ctrl+Q` in the everyday apps, `Super+W` for the system's tools.

use super::m13::{Step, answered, command, lines, open_command, quit, settled, typed};
use super::m14::{answer, drive, has, line_steps};
use super::m16::{dump, keep_png};
use super::{Check, golden, live_regions, print_report, qmp_keys, session_report};
use crate::{Result, build, package, qemu, root, volume};

const TASK_LIMIT: &str = "vros task limit 2 --processes 1";
const TERM: &str = "vros run term --task 2";
const MEMORY: &str = "vros proc limit task2/term --memory 64M";
const MODE: &str = "vros display 0 mode 1280x720@30";
const MODE_SET: &str = "display: output 0: 1280x720 at scale 1.000, 30.000 Hz";

/// A settled line with the welcome lines up and no peek over them.
fn welcome_alone() -> Box<dyn Fn(&str) -> bool> {
    Box::new(|l: &str| {
        l.contains("shell: settled") && l.contains(", welcome") && !l.contains(", peek")
    })
}

pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M13, None)?;
    println!("M18 image: {}", image.summary());
    let disk = root().join("build").join("m18-volume.img");
    volume::mkfs(&disk, Some(32))?;
    qemu::set_disks(vec![disk]);
    let result = first_boot(&image, bless).and_then(|(report, ok)| {
        let (again, ok2) = second_boot(&image)?;
        Ok((format!("{report}\n{again}"), ok && ok2))
    });
    let result = result.and_then(|(report, ok)| {
        let disk = root().join("build").join("m18-apps-volume.img");
        volume::mkfs(&disk, Some(128))?;
        volume::bundle(&disk, &package::bundled()?)?;
        qemu::set_disks(vec![disk]);
        let (apps, ok3) = apps_boot(&image)?;
        Ok((format!("{report}\n{apps}"), ok && ok3))
    });
    qemu::set_disks(Vec::new());
    let (report, ok) = result?;
    print_report("m18-report.txt", &report, ok);
    if ok {
        println!("M18 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M18 checks FAILED (reports in build/)".into())
    }
}

fn first_boot(image: &build::Image, bless: bool) -> Result<(String, bool)> {
    let esc = || qmp_keys(&["esc"], 40);
    let (welcome_ppm, welcome_dump) = dump("m18-welcome");
    let (keys_ppm, keys_dump) = dump("m18-keys");
    let mut steps: Vec<Step> = vec![
        // The welcome lines; then Super held for two seconds over them.
        (
            welcome_alone(),
            vec![
                "sleep:500".into(),
                welcome_dump,
                "sleep:300".into(),
                qmp_keys(&["meta_l"], 2000),
            ],
        ),
        (settled(", peek"), vec!["sleep:400".into(), keys_dump]),
        // Super released: the lines are still there. Two letters search.
        (welcome_alone(), {
            let mut k = vec!["sleep:300".into()];
            k.extend(typed("lo"));
            k
        }),
        (
            settled("command open \"lo\""),
            vec![
                "sleep:300".into(),
                qmp_keys(&["backspace"], 30),
                "sleep:100".into(),
                qmp_keys(&["backspace"], 30),
            ],
        ),
    ];
    steps.extend(line_steps("vros welcome"));
    // The action "keys": the peek, until the next key.
    steps.push((settled("command open \"\""), command("keys")));
    steps.push((settled(", peek"), vec!["sleep:300".into(), esc()]));
    steps.push((settled("command closed"), open_command()));
    // Task 2 may hold one process: the second term does not start.
    steps.extend(line_steps("vros task new"));
    steps.extend(line_steps(TASK_LIMIT));
    let mut run = line_steps(TERM);
    run.pop();
    steps.extend(run);
    steps.push((has("term: started"), {
        let mut k = vec!["sleep:1500".into()];
        k.extend(open_command());
        k
    }));
    steps.push((settled("command open \"\""), command(TERM)));
    steps.push((answered(TERM), Vec::new()));
    steps.push((has("shell: limit: task 2 refused"), Vec::new()));
    steps.push((settled("notification shown"), Vec::new()));
    // The settled line after the answer has Command open on the answer:
    // a key clears it.
    steps.push((settled("command open"), vec![esc()]));
    steps.push((settled("command closed"), open_command()));
    steps.extend(line_steps(MEMORY));
    steps.extend(line_steps("vros notifications"));
    steps.extend(line_steps(MODE));
    steps.extend(line_steps("vros display"));
    steps.push((settled("command open \"\""), quit()));
    let (s, reached, n) = drive(image, steps, 240)?;
    keep_png(&welcome_ppm, "m18-welcome");
    let text = lines(&s, "");
    let find = |what: &str| text.iter().find(|l| l.contains(what)).copied();
    let mut checks = Vec::new();

    let shown = find("shell: first start: the welcome lines are shown");
    checks.push(Check {
        name: "a fresh volume's first start shows the welcome lines in Command",
        ok: shown.is_some() && text.iter().any(|l| welcome_alone()(l)),
        detail: shown.unwrap_or("no 'first start' line").to_string(),
    });
    let peek = text
        .iter()
        .find(|l| l.contains("shell: settled") && l.contains(", peek"))
        .copied();
    let still = peek.is_some_and(|l| l.contains(", welcome"));
    let (same, how) = match peek {
        Some(line) => golden("m18-keys", &keys_ppm, &live_regions(line), bless)?,
        None => (false, "the peek never showed".into()),
    };
    checks.push(Check {
        name: "holding Super shows every key (golden: the keys card) and leaves the welcome up",
        ok: same && still,
        detail: format!("{how}; welcome still up: {still}"),
    });
    let found = find("command open \"lo\"").unwrap_or("no settled line for \"lo\"");
    let kept = find("shell: settings kept in /volume/etc/settings.toml");
    checks.push(Check {
        name: "a letter puts the welcome away for good and searches: actions and settings by name",
        ok: found.contains("actions [\"lock\", \"password\"]")
            && found.contains("settings [\"lock after\"]")
            && !found.contains(", welcome")
            && kept.is_some(),
        detail: format!(
            "{}; {}",
            found.split("command ").nth(1).unwrap_or(found),
            kept.unwrap_or("settings not kept")
        ),
    });
    let again = answer(&s, "vros welcome");
    checks.push(Check {
        name: "vros welcome shows the lines again",
        ok: again.contains("Welcome to VROS")
            && again.contains("Super+Space")
            && again.contains("Super+Escape"),
        detail: again.lines().next().unwrap_or("no answer").to_string(),
    });
    let peeks = text
        .iter()
        .filter(|l| l.contains("shell: settled") && l.contains(", peek"))
        .count();
    checks.push(Check {
        name: "the action \"keys\" shows the peek; the next key puts it away",
        ok: peeks >= 2 && reached > 7,
        detail: format!("{peeks} settled line(s) with the peek"),
    });
    let limited = answer(&s, TASK_LIMIT);
    checks.push(Check {
        name: "vros task limit 2 --processes 1 answers the task's counts beside the limit",
        ok: limited.contains("processes 0 of 1"),
        detail: limited,
    });
    let second = text
        .iter()
        .filter(|l| l.contains(&format!("shell: {TERM} ")))
        .nth(1)
        .copied()
        .unwrap_or("no second answer");
    let notice = find("shell: limit: task 2 refused");
    checks.push(Check {
        name: "a second term in task 2 does not start, and the notice names the limit and its command",
        ok: second.contains("refused:")
            && notice.is_some_and(|l| {
                l.contains("its limit of processes is 1")
                    && l.contains("More: vros task limit 2 --processes 2")
            }),
        detail: format!("{second} / {}", notice.unwrap_or("no notice")),
    });
    let memory = answer(&s, MEMORY);
    checks.push(Check {
        name: "vros proc limit --memory answers the app's memory beside the new limit",
        ok: memory.contains(" of 64.0 MiB") && memory.contains("handles "),
        detail: memory,
    });
    let notes = answer(&s, "vros notifications");
    checks.push(Check {
        name: "vros notifications keeps the refusal",
        ok: notes.contains("its limit of processes is 1"),
        detail: notes.lines().last().unwrap_or("").to_string(),
    });
    let mode = answer(&s, MODE);
    checks.push(Check {
        name: "vros display 0 mode 1280x720@30 sets the size and the rate",
        ok: mode.contains("answered: output 0: 1280x720 at 30 Hz") && find(MODE_SET).is_some(),
        detail: format!(
            "{mode}; {}",
            find(MODE_SET).unwrap_or("no line from the display")
        ),
    });
    let display = answer(&s, "vros display");
    checks.push(Check {
        name: "vros display says the mode in use and lists every size with its rates",
        ok: display.contains("output 0: 1280x720 at 30 Hz")
            && display.contains("mode 1920x1080 at 144, 120, 60, 30 Hz")
            && display.contains("mode 1280x720 at 144, 120, 60, 30 Hz"),
        detail: display.chars().take(300).collect(),
    });
    let faults = text
        .iter()
        .filter(|l| l.contains("fault") || l.contains("panicked"))
        .count();
    checks.push(Check {
        name: "boot 1 ends (QMP quit), every step reached, no fault or panic",
        ok: s.failure.is_none() && reached == n && faults == 0,
        detail: format!(
            "{:.1} s, {reached} of {n} steps, {faults} fault line(s){}",
            s.elapsed,
            s.failure
                .as_ref()
                .map_or(String::new(), |f| format!("; {f}"))
        ),
    });
    let ok = checks.iter().all(|c| c.ok);
    Ok((
        session_report("M18 boot 1: welcome, keys, search, limits", &s, &checks),
        ok,
    ))
}

fn second_boot(image: &build::Image) -> Result<(String, bool)> {
    let steps: Vec<Step> = vec![(
        has("shell: settings from /volume/etc/settings.toml"),
        vec!["sleep:2000".into(), "{\"execute\":\"quit\"}".into()],
    )];
    let (s, reached, n) = drive(image, steps, 300)?;
    let text = lines(&s, "");
    let welcomed = text
        .iter()
        .any(|l| l.contains("first start") || l.contains(", welcome"));
    let again = answer(&s, MODE);
    let set = text.iter().find(|l| l.contains(MODE_SET)).copied();
    let checks = vec![
        Check {
            name: "the second start on the same volume shows no welcome",
            ok: !welcomed && reached == n && s.failure.is_none(),
            detail: format!("{reached} of {n} steps, welcome shown: {welcomed}"),
        },
        Check {
            name: "the kept mode (1280x720 at 30 Hz) is set again at start",
            ok: again.contains("answered: output 0: 1280x720 at 30 Hz") && set.is_some(),
            detail: format!("{again}; {}", set.unwrap_or("no line from the display")),
        },
    ];
    let ok = checks.iter().all(|c| c.ok);
    Ok((
        session_report("M18 boot 2: no welcome, the mode kept", &s, &checks),
        ok,
    ))
}

/// The apps with the keys that close them: `Ctrl+Q` in the everyday apps
/// (it is in each one's `F1` card; `cargo xtask lint` checks that), and
/// `Super+W`, the system's, for the tools that come in the boot archive.
const APPS: [(&str, [&str; 2]); 7] = [
    ("term", ["meta_l", "w"]),
    ("settings", ["meta_l", "w"]),
    ("monitor", ["meta_l", "w"]),
    ("edit", ["ctrl", "q"]),
    ("files", ["ctrl", "q"]),
    ("view", ["ctrl", "q"]),
    ("web", ["ctrl", "q"]),
];

fn apps_boot(image: &build::Image) -> Result<(String, bool)> {
    // The store has installed the apps and told the shell; then Esc puts
    // the welcome lines and Command away.
    let mut steps: Vec<Step> = vec![
        (
            has("shell: apps from the store:"),
            vec!["sleep:2000".into(), qmp_keys(&["esc"], 40)],
        ),
        (settled("command closed"), open_command()),
    ];
    for (app, close) in APPS {
        steps.push((settled("command open \"\""), command(app)));
        steps.push((
            has(&format!("shell: started {app} as window")),
            vec!["sleep:3000".into(), qmp_keys(&close, 60)],
        ));
        steps.push((
            settled("0 window(s), command closed"),
            if app == "web" { quit() } else { open_command() },
        ));
    }
    let (s, reached, n) = drive(image, steps, 300)?;
    let text = lines(&s, "");
    let started: Vec<&str> = APPS
        .iter()
        .map(|(app, _)| *app)
        .filter(|app| {
            text.iter()
                .any(|l| l.contains(&format!("shell: started {app} as window")))
        })
        .collect();
    let ended: Vec<&str> = APPS
        .iter()
        .map(|(app, _)| *app)
        .filter(|app| {
            text.iter().any(|l| {
                l.contains(&format!("kernel: {app} (pid")) && l.contains("exited (code 0)")
            })
        })
        .collect();
    let faults = text
        .iter()
        .filter(|l| l.contains("fault") || l.contains("panicked"))
        .count();
    let checks = vec![
        Check {
            name: "on a new volume every app starts by its name typed into Command",
            ok: started.len() == APPS.len(),
            detail: format!("started: {}", started.join(" ")),
        },
        Check {
            name: "Ctrl+Q closes each everyday app and Super+W each tool; all end with code 0",
            ok: ended.len() == APPS.len(),
            detail: format!("ended: {}", ended.join(" ")),
        },
        Check {
            name: "boot 3 ends (QMP quit), every step reached, no fault or panic",
            ok: s.failure.is_none() && reached == n && faults == 0,
            detail: format!(
                "{:.1} s, {reached} of {n} steps, {faults} fault line(s){}",
                s.elapsed,
                s.failure
                    .as_ref()
                    .map_or(String::new(), |f| format!("; {f}"))
            ),
        },
    ];
    let ok = checks.iter().all(|c| c.ok);
    Ok((
        session_report(
            "M18 boot 3: every app by name, closed by its key",
            &s,
            &checks,
        ),
        ok,
    ))
}
