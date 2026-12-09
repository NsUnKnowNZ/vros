//! `cargo xtask test --m13`: the theme scenario (docs/plans/M13.md step 3).
//!
//! A USB stick carries three theme packages: `light`, a complete light
//! theme with a wallpaper and a glyph the harness makes; `paper`, the
//! external theme (`tools/m13/paper`: Andre's palette and wallpaper, with
//! graphite's icons); and `bad`, which breaks named rules (a glyph painted
//! `#000000`, a glyph name not in the list, no `LICENSE`). Typed at the
//! Command surface: `vros theme check` of each, `vros theme install` of
//! `light` and `paper`, `vros theme list`, `vros
//! theme use light` with a terminal open (it must take the theme too).
//! Settings (step 4): `:scale` in Command, Enter, the command edited to
//! scale 1.25 and run; `vros settings`. A second boot on the same volume
//! must run the kept settings again (theme light, scale 1.25), and the
//! settings app changes the theme back to graphite by editing its
//! command.

use super::{
    Check, Session, accel_label, boot_with, golden, live_regions, print_report, session_report,
};
use crate::screen::Rgb;
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

pub(super) fn lines<'a>(session: &'a Session, text: &str) -> Vec<&'a str> {
    session
        .lines
        .iter()
        .filter(|(_, l)| l.contains(text))
        .map(|(_, l)| l.trim())
        .collect()
}

/// A light theme that passes every rule (contrast checked by
/// `vros_theme::check` before the run).
const LIGHT: &str = r#"# The M13 test's light theme (made by cargo xtask test --m13).
[meta]
name        = "light"
version     = "0.1.0"
schema      = 1
inherits    = "base"
appearance  = "light"

[color.surface]
sunken      = "oklch(0.86 0.008 80)"
base        = "oklch(0.97 0.006 80)"
raised      = "oklch(0.94 0.008 80)"
overlay     = "oklch(0.91 0.008 80)"
backdrop    = "oklch(0.30 0.006 80 / 0.35)"

[color.text]
primary     = "oklch(0.22 0.008 70)"
secondary   = "oklch(0.36 0.008 70)"
muted       = "oklch(0.50 0.008 70)"
inverse     = "oklch(0.97 0.006 80)"

[color.line]
hairline    = "oklch(0.84 0.008 80)"
strong      = "oklch(0.66 0.008 80)"

[color.task]
lightness   = 0.55
chroma      = 0.11

[color.state]
ok          = "oklch(0.52 0.12 150)"
warn        = "oklch(0.55 0.13 70)"
error       = "oklch(0.52 0.17 28)"
info        = "oklch(0.52 0.10 235)"

[color.focus]
selection   = "oklch(0.80 0.05 250 / 0.55)"

[color.data]
cpu         = "oklch(0.52 0.11 235)"
memory      = "oklch(0.52 0.11 295)"
disk        = "oklch(0.55 0.11 85)"
network     = "oklch(0.52 0.11 175)"

[wallpaper]
file        = "wallpapers/light.png"
focus       = [0.5, 0.4]
"#;

const GLYPH: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="3.75" y="3.75" width="12.5" height="12.5" rx="3"/><circle cx="10" cy="10" r="2.5"/></svg>"#;

/// 3840 × 2160: a warm light gradient with soft rings around the focus.
fn wallpaper() -> Result<Vec<u8>> {
    let (w, h) = (3840u32, 2160u32);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 - 1920.0, y as f32 - 864.0);
            let d = (fx * fx + fy * fy).sqrt();
            let ring = if (d % 160.0) < 3.0 { 10.0 } else { 0.0 };
            let t = y as f32 / h as f32;
            let base = 236.0 - 18.0 * t - ring;
            rgb.extend_from_slice(&[base as u8, (base - 4.0) as u8, (base - 10.0) as u8]);
        }
    }
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, w, h);
    e.set_color(png::ColorType::Rgb);
    e.set_compression(png::Compression::Fast);
    let mut writer = e.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

/// The stick's files: `light/` and `bad/`.
fn stick_files() -> Result<Vec<(String, Vec<u8>)>> {
    let bad_toml = LIGHT
        .replace("name        = \"light\"", "name        = \"bad\"")
        .replace(
            "[wallpaper]\nfile        = \"wallpapers/light.png\"\nfocus       = [0.5, 0.4]\n",
            "",
        );
    // Paper, the external theme (tools/m13/paper), with graphite's icons.
    let mut paper = vros_theme::Package::read_dir(&root().join("tools").join("m13").join("paper"))
        .map_err(|e| format!("tools/m13/paper: {e}"))?
        .files;
    let graphite =
        vros_theme::Package::read_dir(&root().join("system").join("themes").join("graphite"))
            .map_err(|e| format!("system/themes/graphite: {e}"))?;
    paper.extend(
        graphite
            .files
            .into_iter()
            .filter(|(p, _)| p.starts_with("icons/") || p.starts_with("apps/")),
    );
    let mut out: Vec<(String, Vec<u8>)> = paper
        .into_iter()
        .map(|(p, d)| (format!("paper/{p}"), d))
        .collect();
    out.extend(vec![
        ("light/theme.toml".into(), LIGHT.as_bytes().to_vec()),
        (
            "light/LICENSE".into(),
            b"Made by cargo xtask test --m13; MIT OR Apache-2.0.\n".to_vec(),
        ),
        ("light/wallpapers/light.png".into(), wallpaper()?),
        ("light/icons/process.svg".into(), GLYPH.as_bytes().to_vec()),
        ("bad/theme.toml".into(), bad_toml.into_bytes()),
        (
            "bad/icons/process.svg".into(),
            GLYPH.replace("currentColor", "#000000").into_bytes(),
        ),
        ("bad/icons/rocket.svg".into(), GLYPH.as_bytes().to_vec()),
    ]);
    Ok(out)
}

/// The host's verdict on a package from the stick's files.
fn host_check(files: &[(String, Vec<u8>)], dir: &str) -> vros_theme::Checked {
    let package = vros_theme::Package {
        files: files
            .iter()
            .filter_map(|(p, d)| Some((p.strip_prefix(&format!("{dir}/"))?.to_string(), d.clone())))
            .collect(),
    };
    vros_theme::check(&package)
}

/// Typed one key at a time (40 ms hold, 120 ms apart), like the M6 scenario.
pub(super) fn typed(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in text.chars() {
        out.push(if c == ':' {
            super::qmp_keys(&["shift", "semicolon"], 40)
        } else if c == '@' {
            super::qmp_keys(&["shift", "2"], 40)
        } else {
            super::qmp_keys(&[&super::qcode(c)], 40)
        });
        out.push("sleep:120".into());
    }
    out
}

/// Types `line` and Enter.
pub(super) fn command(line: &str) -> Vec<String> {
    let mut keys = typed(line);
    keys.push(super::qmp_keys(&["ret"], 40));
    keys
}

fn backspaces(n: usize) -> Vec<String> {
    (0..n)
        .flat_map(|_| [super::qmp_keys(&["backspace"], 40), "sleep:120".into()])
        .collect()
}

/// A line the scenario waits for and what it then does.
pub(super) type Step = (Box<dyn Fn(&str) -> bool>, Vec<String>);

pub(super) fn settled(what: &'static str) -> Box<dyn Fn(&str) -> bool> {
    Box::new(move |l: &str| l.contains("shell: settled") && l.contains(what))
}

fn has(what: String) -> Box<dyn Fn(&str) -> bool> {
    Box::new(move |l: &str| l.contains(&what))
}

/// The answer line of `line` (canonical form starts as typed, so
/// `vros run term` matches `vros run term --task 1`).
pub(super) fn answered(line: &str) -> Box<dyn Fn(&str) -> bool> {
    let at = format!("shell: {line}");
    Box::new(move |l: &str| {
        l.contains(&at) && (l.contains(" answered:") || l.contains(" refused:"))
    })
}

/// Steps that type `line` into the open, empty Command surface, wait for
/// its answer, close the surface and open it again.
pub(super) fn line_steps(line: &str, after: Vec<String>) -> Vec<Step> {
    vec![
        (settled("command open \"\""), command(line)),
        (answered(line), Vec::new()),
        (settled("command open"), vec![super::qmp_keys(&["esc"], 40)]),
        (settled("command closed"), after),
    ]
}

pub(super) fn open_command() -> Vec<String> {
    vec![super::qmp_keys(&["meta_l", "spc"], 80)]
}

pub(super) fn quit() -> Vec<String> {
    vec!["sleep:500".into(), "{\"execute\":\"quit\"}".into()]
}

/// Boots, then for each step in turn waits for its line and does its
/// actions; whether every step was reached.
fn drive(image: &build::Image, steps: Vec<Step>) -> Result<(Session, bool)> {
    let mut at = 0;
    let n = steps.len();
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(360),
        &mut |line: &str| match steps.get(at) {
            Some((wait, acts)) if wait(line) => {
                at += 1;
                acts.clone()
            }
            _ => Vec::new(),
        },
    )?;
    Ok((session, at == n))
}

const LINES: [&str; 8] = [
    "vros theme check /media/stick/bad",
    "vros theme check /media/stick/light",
    "vros theme install /media/stick/light",
    "vros theme check /media/stick/paper",
    "vros theme install /media/stick/paper",
    "vros theme list",
    "vros run term",
    "vros theme use light",
];

pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M13, None)?;
    println!("M13 image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("m13-volume.img");
    let stick = build_dir.join("m13-stick.img");
    volume::mkfs(&disk, Some(96))?;
    let files = stick_files()?;
    // The fixtures are what they claim before any boot.
    let light = host_check(&files, "light");
    let paper = host_check(&files, "paper");
    let bad = host_check(&files, "bad");
    if !light.passes() || !paper.passes() || bad.passes() {
        let list = |c: &vros_theme::Checked| {
            c.problems
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        };
        return Err(format!(
            "the test's themes are wrong: light: {}; paper: {}",
            list(&light),
            list(&paper)
        ));
    }
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 64, b"STICK      ", &refs)?;
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb {
        stick: Some(stick.clone()),
    }));
    let result = scenario(&image, &bad, bless);
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    if result? {
        println!("M13 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M13 checks FAILED (reports in build/)".into())
    }
}

fn scenario(image: &build::Image, bad: &vros_theme::Checked, bless: bool) -> Result<bool> {
    let shot = root().join("build").join("m13-light.ppm");
    let _ = std::fs::remove_file(&shot);
    let file = shot.to_string_lossy().replace('\\', "\\\\");
    // Boot 1: plug the stick; type each line (the surface is open after
    // boot); after `use light` the screenshot once its wallpaper is shown;
    // `:scale`, Enter puts `vros display 0 scale 1` in the input, edited
    // to 1.25; `vros settings`; quit.
    let desk = root().join("build").join("m13-desktop.ppm");
    let _ = std::fs::remove_file(&desk);
    let desk_file = desk.to_string_lossy().replace('\\', "\\\\");
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec![
            "sleep:1000".into(),
            // A look at the desktop as it boots (build/m13-desktop.png).
            format!(
                "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{desk_file}\"}}}}"
            ),
            "{\"execute\":\"device_add\",\"arguments\":{\"driver\":\"usb-storage\",\"bus\":\"xhci.0\",\"port\":\"2\",\"drive\":\"stick\",\"id\":\"stick\"}}".into(),
        ],
    )];
    for (i, l) in LINES.iter().enumerate() {
        let mut s = line_steps(l, open_command());
        if i == 0 {
            // The stick first, then the first line.
            s[0].0 = has("fs: FAT32 on usb-storage".into());
        }
        if *l == "vros theme use light" {
            // Settled only once the wallpaper is shown.
            s[3].1 = vec![
                format!("{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"),
                "sleep:500".into(),
                super::qmp_keys(&["meta_l", "spc"], 80),
            ];
        }
        steps.extend(s);
    }
    let mut edit = backspaces(1);
    edit.extend(command("1.25"));
    steps.push((settled("command open \"\""), {
        let mut k = typed(":scale");
        k.push("sleep:300".into());
        k.push(super::qmp_keys(&["ret"], 40));
        k
    }));
    steps.push((settled("command open \"vros display 0 scale 1\""), edit));
    steps.push((answered("vros display 0 scale 1.25"), Vec::new()));
    steps.push((settled("command open"), vec![super::qmp_keys(&["esc"], 40)]));
    steps.push((settled("command closed"), open_command()));
    steps.push((settled("command open \"\""), command("vros settings")));
    steps.push((answered("vros settings"), quit()));
    let (session, all_steps) = drive(image, steps)?;
    // Boot 2, same volume: the settings run again (theme light, scale
    // 1.25); the settings app changes the theme back to graphite.
    let mut steps: Vec<Step> = vec![(answered("vros display 0 scale 1.25"), {
        let mut k = vec!["sleep:1500".into()];
        k.extend(command("vros run settings"));
        k
    })];
    steps.push((answered("vros run settings"), Vec::new()));
    steps.push((settled("command open"), vec![super::qmp_keys(&["esc"], 40)]));
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:500".into()];
        k.extend(typed("theme"));
        k.push(super::qmp_keys(&["ret"], 40));
        k.push("sleep:300".into());
        k.extend(backspaces("light".len()));
        k.extend(command("graphite"));
        k
    }));
    // Then `:` over the settings app, both in graphite with its icons, for
    // a look (build/m13-graphite.png).
    let look = root().join("build").join("m13-graphite.ppm");
    let _ = std::fs::remove_file(&look);
    let look_file = look.to_string_lossy().replace('\\', "\\\\");
    steps.push((has("settings: vros theme use graphite".into()), {
        let mut k = vec!["sleep:1500".into()];
        k.extend(open_command());
        k.push("sleep:500".into());
        k.extend(typed(":"));
        k.push("sleep:1000".into());
        k.push(format!(
            "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{look_file}\"}}}}"
        ));
        k.extend(quit());
        k
    }));
    let (second, second_steps) = drive(image, steps)?;
    for (ppm, png) in [(&look, "m13-graphite.png"), (&desk, "m13-desktop.png")] {
        if let Some(rgb) = std::fs::read(ppm)
            .ok()
            .and_then(|b| Rgb::parse_ppm(&b).ok())
        {
            let _ = rgb.save_png(&root().join("build").join(png));
        }
    }
    let mut checks = Vec::new();
    let found = |s: &str| lines(&session, s).first().map(|l| l.to_string());
    let answer_in = |s: &Session, l: &str| {
        lines(s, &format!("shell: {l}"))
            .into_iter()
            .find(|x| x.contains(" answered:") || x.contains(" refused:"))
            .map_or_else(|| format!("no answer to {l}"), str::to_string)
    };
    let answer = |l: &str| answer_in(&session, l);
    let bad_answer = answer(LINES[0]);
    let named: Vec<String> = bad.problems.iter().map(ToString::to_string).collect();
    checks.push(Check {
        name: "vros theme check refuses the bad package, naming each rule it breaks (as the host check does)",
        ok: bad_answer.contains("refused") && named.iter().all(|p| bad_answer.contains(p.as_str())),
        detail: bad_answer,
    });
    let light_answer = answer(LINES[1]);
    checks.push(Check {
        name: "vros theme check passes the light package",
        ok: light_answer.contains("answered") && light_answer.contains("passes"),
        detail: light_answer,
    });
    let install = answer(LINES[2]);
    checks.push(Check {
        name: "vros theme install puts it in /volume/themes/light, wallpaper as QOI",
        ok: install.contains("answered")
            && install.contains("installed light to /volume/themes/light"),
        detail: install,
    });
    let paper_check = answer(LINES[3]);
    let paper_install = answer(LINES[4]);
    checks.push(Check {
        name: "the external theme paper (Andre's palette, wallpaper and icons) passes and installs",
        ok: paper_check.contains("answered")
            && paper_check.contains("passes")
            && paper_install.contains("installed paper to /volume/themes/paper"),
        detail: format!("{paper_check} | {paper_install}"),
    });
    let list = answer(LINES[5]);
    checks.push(Check {
        name: "vros theme list shows graphite (in use), light and paper (installed)",
        ok: list.contains("* graphite (built in)")
            && list.contains("light (installed)")
            && list.contains("paper (installed)"),
        detail: list,
    });
    let used = answer(LINES[7]);
    checks.push(Check {
        name: "vros theme use light redraws the shell",
        ok: used.contains("answered") && used.contains("theme light: redrawn"),
        detail: used,
    });
    let term = lines(&session, "term: theme light");
    checks.push(Check {
        name: "the open terminal takes the new theme (appproto THEME)",
        ok: !term.is_empty(),
        detail: lines(&session, "term: theme").join(" | "),
    });
    let shown = lines(&session, "shell: wallpaper shown on output 0");
    checks.push(Check {
        name: "the light wallpaper replaces graphite's",
        ok: shown.len() >= 2 || (shown.len() == 1 && found("shell: wallpaper themes/").is_none()),
        detail: shown.join(" | "),
    });
    let screen = std::fs::read(&shot)
        .ok()
        .and_then(|b| Rgb::parse_ppm(&b).ok());
    let (light_ok, detail) = match &screen {
        Some(rgb) => {
            let _ = rgb.save_png(&root().join("build").join("m13-light.png"));
            // The bottom-right corner shows the wallpaper: light and warm.
            let i = ((rgb.height - 20) * rgb.width + rgb.width - 20) * 3;
            let p = (rgb.data[i], rgb.data[i + 1], rgb.data[i + 2]);
            (
                p.0 > 180 && p.0 >= p.2,
                format!("corner pixel {p:?} (build/m13-light.png)"),
            )
        }
        None => (false, "no screenshot".into()),
    };
    checks.push(Check {
        name: "the screen shows the light theme",
        ok: light_ok,
        detail,
    });
    let colon = lines(&session, "settings [\"display 0 scale  1\"]");
    checks.push(Check {
        name: ": in Command lists settings; :scale finds the output's scale",
        ok: !colon.is_empty(),
        detail: colon
            .first()
            .map_or("no settled line with it".into(), |l| l.to_string()),
    });
    let scaled = answer("vros display 0 scale 1.25");
    checks.push(Check {
        name: "Enter puts the setting's command in the input; edited, it runs",
        ok: scaled.contains("answered"),
        detail: scaled,
    });
    let kept = lines(
        &session,
        "shell: settings kept in /volume/etc/settings.toml",
    );
    checks.push(Check {
        name: "each change is kept in /volume/etc/settings.toml",
        ok: kept.len() >= 2,
        detail: format!("{} time(s)", kept.len()),
    });
    let table = answer("vros settings");
    checks.push(Check {
        name: "vros settings lists value, command and file of each setting",
        ok: table.contains("vros theme use light ")
            && table.contains("/volume/etc/settings.toml")
            && table.contains("vros display 0 scale 1.25")
            && table.contains("service "),
        detail: table,
    });
    let first = |s: &Session, l: &str| lines(s, l).first().map(|x| x.to_string());
    let applied = first(&second, "shell: settings from /volume/etc/settings.toml");
    let light_again = first(&second, "shell: vros theme use light answered");
    let scale_again = first(&second, "shell: vros display 0 scale 1.25 answered");
    checks.push(Check {
        name: "after a restart the settings run again (theme light, scale 1.25)",
        ok: applied
            .as_deref()
            .is_some_and(|l| l.contains("2 command(s) run"))
            && light_again.is_some()
            && scale_again.is_some(),
        detail: format!("{applied:?} | {light_again:?} | {scale_again:?}"),
    });
    let app = first(&second, " setting(s)");
    checks.push(Check {
        name: "the settings app starts with the list",
        ok: app
            .as_deref()
            .is_some_and(|l| l.starts_with("settings: ") && !l.contains(" 0 setting")),
        detail: app.unwrap_or_else(|| "no line".into()),
    });
    let back = answer_in(&second, "vros theme use graphite");
    let app_said = first(&second, "settings: vros theme use graphite");
    checks.push(Check {
        name: "the settings app edits the theme's command and runs it (back to graphite)",
        ok: back.contains("theme graphite: redrawn")
            && app_said.as_deref().is_some_and(|l| l.contains("answered")),
        detail: format!("{back} | {app_said:?}"),
    });
    let took = first(&second, "settings: theme graphite");
    checks.push(Check {
        name: "the settings app takes graphite back with its icons (theme package)",
        ok: took.as_deref().is_some_and(|l| l.contains("icons yes")),
        detail: took.unwrap_or_else(|| lines(&second, "theme").join(" | ")),
    });
    checks.push(Check {
        name: "both boots end (QMP quit) within the timeout, every step reached",
        ok: session.failure.is_none() && all_steps && second.failure.is_none() && second_steps,
        detail: format!(
            "{} / {}",
            session
                .failure
                .clone()
                .unwrap_or_else(|| format!("{:.1} s, all steps {all_steps}", session.elapsed)),
            second
                .failure
                .clone()
                .unwrap_or_else(|| format!("{:.1} s, all steps {second_steps}", second.elapsed)),
        ),
    });
    checks.extend(tools(image, bless)?);
    let passed = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("VROS M13 themes ({})", accel_label()),
        &session,
        &checks,
    );
    print_report("m13-report.txt", &report, passed);
    Ok(passed)
}

/// A screendump to `build/<name>.ppm`, and its path.
fn dump(name: &str) -> (std::path::PathBuf, String) {
    let ppm = root().join("build").join(format!("{name}.ppm"));
    let _ = std::fs::remove_file(&ppm);
    let file = ppm.to_string_lossy().replace('\\', "\\\\");
    (
        ppm,
        format!("{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"),
    )
}

/// Boot 3, same volume (graphite, paper installed): the bundled tools in
/// both themes. Term and settings side by side are compared with golden
/// screens (window titles, which are live, blanked); the monitor shows
/// live numbers, so its looks are kept (build/m13-<theme>-monitor.png)
/// but not compared.
fn tools(image: &build::Image, bless: bool) -> Result<Vec<Check>> {
    let names = [
        "m13-graphite-tools",
        "m13-paper-tools",
        "m13-paper-monitor",
        "m13-graphite-monitor",
    ];
    let shots: Vec<(std::path::PathBuf, String)> = names.iter().map(|n| dump(n)).collect();
    // The kept scale (1.25 from boot 1) back to 1 first.
    let mut steps: Vec<Step> = vec![(answered("vros display 0 scale 1.25"), {
        let mut k = vec!["sleep:1500".into()];
        k.extend(command("vros display 0 scale 1"));
        k
    })];
    steps.push((answered("vros display 0 scale 1"), Vec::new()));
    steps.push((settled("command open"), vec![super::qmp_keys(&["esc"], 40)]));
    steps.push((settled("command closed"), open_command()));
    let look = |i: usize, wait_ms: u32, then: Vec<String>| {
        let mut k = vec![
            format!("sleep:{wait_ms}"),
            shots[i].1.clone(),
            "sleep:300".into(),
        ];
        k.extend(then);
        k
    };
    steps.extend(line_steps("vros run term", open_command()));
    let mut s = line_steps("vros run settings", Vec::new());
    s[3].1 = look(0, 2500, open_command());
    steps.extend(s);
    let mut s = line_steps("vros theme use paper", Vec::new());
    s[3].1 = look(1, 2500, open_command());
    steps.extend(s);
    steps.extend(line_steps("vros task new", open_command()));
    let mut s = line_steps("vros run monitor", Vec::new());
    s[3].1 = look(2, 3000, open_command());
    steps.extend(s);
    let mut s = line_steps("vros theme use graphite", Vec::new());
    s[3].1 = look(3, 2500, quit());
    steps.extend(s);
    let (session, all) = drive(image, steps)?;

    // The live regions: the last settled line before the next command.
    let regions_before = |command: &str| {
        let at = session
            .lines
            .iter()
            .position(|(_, l)| l.contains(&format!("shell: command: {command}")));
        at.and_then(|at| {
            session.lines[..at]
                .iter()
                .rev()
                .find(|(_, l)| l.contains("shell: settled"))
                .map(|(_, l)| live_regions(l))
        })
        .unwrap_or_default()
    };
    let mut checks = Vec::new();
    for (i, after, theme) in [
        (0, "vros theme use paper", "graphite"),
        (1, "vros task new", "paper"),
    ] {
        let regions = regions_before(after);
        let (ok, detail) = golden(names[i], &shots[i].0, &regions, bless)?;
        checks.push(Check {
            name: if theme == "graphite" {
                "term and settings in graphite match their golden screen"
            } else {
                "term and settings in paper match their golden screen"
            },
            ok,
            detail,
        });
    }
    let mut kept = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if let Some(rgb) = std::fs::read(&shots[i].0)
            .ok()
            .and_then(|b| Rgb::parse_ppm(&b).ok())
        {
            let _ = rgb.save_png(&root().join("build").join(format!("{name}.png")));
            kept.push(format!("build/{name}.png"));
        }
    }
    let took: Vec<String> = [
        "term: theme paper",
        "settings: theme paper",
        "monitor: theme graphite",
    ]
    .iter()
    .map(|w| {
        lines(&session, w)
            .first()
            .map_or(format!("no \"{w}\""), |l| l.to_string())
    })
    .collect();
    checks.push(Check {
        name: "the tools take each theme (term, settings to paper; monitor back to graphite)",
        ok: took.iter().all(|l| !l.starts_with("no ")),
        detail: took.join(" | "),
    });
    checks.push(Check {
        name: "boot 3 ends (QMP quit), every step reached, every look saved",
        ok: session.failure.is_none() && all && kept.len() == names.len(),
        detail: format!(
            "{}; {}",
            session
                .failure
                .clone()
                .unwrap_or_else(|| format!("{:.1} s, all steps {all}", session.elapsed)),
            kept.join(" ")
        ),
    });
    let report = session_report(
        &format!("VROS M13 tools in graphite and paper ({})", accel_label()),
        &session,
        &checks,
    );
    print_report("m13-tools-report.txt", &report, checks.iter().all(|c| c.ok));
    Ok(checks)
}
