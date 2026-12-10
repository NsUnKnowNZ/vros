//! `cargo xtask test --m17` (docs/plans/M17.md step 5): everyday basics on
//! the default image.
//!
//! Layouts: `term` opens; a line is typed on `us`; `Super+Shift+Space`
//! goes to `ro` (the same keys now type ș, ă and, with AltGr, `[` and €),
//! then to `ru` (Cyrillic), then back to `us`. Each entered line is read
//! from `term`'s log, and the screen with all of them is compared with a
//! golden image (the fonts must have every letter).

use super::m13::{Step, settled};
use super::{
    Check, Session, accel_label, boot_with, golden, live_regions, print_report, qmp_keys,
    session_report,
};
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

/// One key (with others held), then a pause.
fn press(keys: &[&str]) -> Vec<String> {
    vec![qmp_keys(keys, 60), "sleep:150".into()]
}

/// Keys by QMP name, one after another, then Enter.
fn line(keys: &[&[&str]]) -> Vec<String> {
    let mut out: Vec<String> = keys.iter().flat_map(|k| press(k)).collect();
    out.extend(press(&["ret"]));
    out
}

fn has(what: &'static str) -> Box<dyn Fn(&str) -> bool> {
    Box::new(move |l: &str| l.contains(what))
}

const NEXT_LAYOUT: [&str; 3] = ["meta_l", "shift", "spc"];

/// The lines `term` must have been given, by layout.
const TYPED: [(&str, &str); 4] = [
    ("us", "term: $ echo [layout];'"),
    ("ro", "term: $ echo școală ȚĂ [€]"),
    ("ru", "term: $ Привет, ёж №1"),
    ("us again", "term: $ echo done"),
];

fn scenario(image: &build::Image) -> Result<(Session, usize, std::path::PathBuf)> {
    let shot = root().join("build").join("m17-layouts.ppm");
    let _ = std::fs::remove_file(&shot);
    let file = shot.to_string_lossy().replace('\\', "\\\\");
    let echo: [&[&str]; 5] = [&["e"], &["c"], &["h"], &["o"], &["spc"]];
    // us: echo [layout];'
    let mut us: Vec<&[&str]> = echo.to_vec();
    us.extend::<[&[&str]; 10]>([
        &["bracket_left"],
        &["l"],
        &["a"],
        &["y"],
        &["o"],
        &["u"],
        &["t"],
        &["bracket_right"],
        &["semicolon"],
        &["apostrophe"],
    ]);
    // ro: the keys of `echo ;coal[ ' [ AltGr+[ AltGr+e AltGr+]`, with
    // Shift on the second word.
    let mut ro: Vec<&[&str]> = echo.to_vec();
    ro.extend::<[&[&str]; 13]>([
        &["semicolon"],
        &["c"],
        &["o"],
        &["a"],
        &["l"],
        &["bracket_left"],
        &["spc"],
        &["shift", "apostrophe"],
        &["shift", "bracket_left"],
        &["spc"],
        &["alt_r", "bracket_left"],
        &["alt_r", "e"],
        &["alt_r", "bracket_right"],
    ]);
    // ru: Привет, ёж №1 (Shift+g h b d t n, Shift+/, `, ;, Shift+3, 1).
    let ru: Vec<&[&str]> = vec![
        &["shift", "g"],
        &["h"],
        &["b"],
        &["d"],
        &["t"],
        &["n"],
        &["shift", "slash"],
        &["spc"],
        &["grave_accent"],
        &["semicolon"],
        &["spc"],
        &["shift", "3"],
        &["1"],
    ];
    let mut done: Vec<&[&str]> = echo.to_vec();
    done.extend::<[&[&str]; 4]>([&["d"], &["o"], &["n"], &["e"]]);
    let steps: Vec<Step> = vec![
        // The surface is open after boot: start term from it.
        (settled("command open \"\""), super::m13::command("term")),
        (
            settled("1 window(s), command closed"),
            [vec!["sleep:1500".to_string()], line(&us)].concat(),
        ),
        (has(TYPED[0].1), press(&NEXT_LAYOUT)),
        (has("shell: command: vros keymap use ro"), line(&ro)),
        (has(TYPED[1].1), press(&NEXT_LAYOUT)),
        (has("shell: command: vros keymap use ru"), line(&ru)),
        (has("term: $ Привет"), press(&NEXT_LAYOUT)),
        (has("shell: command: vros keymap use us"), line(&done)),
        (
            has(TYPED[3].1),
            vec![
                "sleep:1500".into(),
                format!("{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"),
                "sleep:500".into(),
                "{\"execute\":\"quit\"}".into(),
            ],
        ),
    ];
    let mut at = 0;
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(300),
        &mut |l: &str| match steps.get(at) {
            Some((wait, acts)) if wait(l) => {
                at += 1;
                acts.clone()
            }
            _ => Vec::new(),
        },
    )?;
    Ok((session, at, shot))
}

pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::Normal, None)?;
    println!("M17 image: {}", image.summary());
    let disk = root().join("build").join("m17-volume.img");
    volume::mkfs(&disk, Some(64))?;
    qemu::set_disks(vec![disk]);
    let result = scenario(&image);
    qemu::set_disks(Vec::new());
    let (session, reached, shot) = result?;
    let text: Vec<&str> = session.lines.iter().map(|(_, l)| l.trim()).collect();
    let mut checks = Vec::new();
    let maps = text.iter().find(|l| l.starts_with("input: keymap "));
    checks.push(Check {
        name: "the input service has the us, ro and ru keymaps",
        ok: maps.is_some_and(|l| l.contains("(of ro ru us)")),
        detail: maps.map_or("no input: keymap line".into(), |l| l.to_string()),
    });
    for (layout, want) in TYPED {
        let got = text.iter().find(|l| l.contains(want));
        checks.push(Check {
            name: match layout {
                "us" => "us: the keys type their US characters",
                "ro" => "ro (after Super+Shift+Space): ș ț ă on their keys, [ € ] with AltGr",
                "ru" => "ru (after Super+Shift+Space): the keys type Cyrillic",
                _ => "us again after the third Super+Shift+Space",
            },
            ok: got.is_some(),
            detail: got.map_or_else(
                || {
                    let last = text.iter().rev().find(|l| l.starts_with("term: $ "));
                    format!("no line {want:?}; term's last: {last:?}")
                },
                |l| l.to_string(),
            ),
        });
    }
    let switches: Vec<&str> = text
        .iter()
        .filter(|l| l.starts_with("input: keymap ") && !l.contains("(of"))
        .copied()
        .collect();
    checks.push(Check {
        name: "each switch is a logged command the input service carries out",
        ok: switches == ["input: keymap ro", "input: keymap ru", "input: keymap us"],
        detail: switches.join(" / "),
    });
    let regions = text
        .iter()
        .rev()
        .find(|l| l.contains("shell: settled"))
        .map(|l| live_regions(l))
        .unwrap_or_default();
    let (ok, detail) = if shot.exists() {
        golden("m17-layouts", &shot, &regions, bless)?
    } else {
        (false, "no screenshot (the scenario stopped early)".into())
    };
    checks.push(Check {
        name: "term showing the three layouts' text matches its golden screen",
        ok,
        detail,
    });
    const STEPS: usize = 9;
    checks.push(Check {
        name: "the scenario ends (QMP quit) within the timeout",
        ok: session.failure.is_none() && reached == STEPS,
        detail: session.failure.clone().unwrap_or_else(|| {
            format!(
                "{:.1} s, reached step {reached} of {STEPS}",
                session.elapsed
            )
        }),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("VROS M17 everyday basics ({})", accel_label()),
        &session,
        &checks,
    );
    print_report("m17-report.txt", &report, ok);
    if ok {
        println!("M17 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M17 checks FAILED (reports in build/)".into())
    }
}
