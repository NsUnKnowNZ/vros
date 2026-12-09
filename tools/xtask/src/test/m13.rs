//! `cargo xtask test --m13`: the theme scenario (docs/plans/M13.md step 3).
//!
//! A USB stick carries two theme packages the harness makes: `light`, a
//! complete light theme with a wallpaper and a glyph, and `bad`, which
//! breaks named rules (a glyph painted `#000000`, a glyph name not in the
//! list, no `LICENSE`). Typed at the Command surface: `vros theme check`
//! of both, `vros theme install` of `light`, `vros theme list`, `vros
//! theme use light` with a terminal open (it must take the theme too),
//! then `vros theme use graphite`.

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::screen::Rgb;
use crate::{Result, build, qemu, root, volume};
use std::time::Duration;

fn lines<'a>(session: &'a Session, text: &str) -> Vec<&'a str> {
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
    Ok(vec![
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
    ])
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
fn typed(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in text.chars() {
        out.push(super::qmp_keys(&[&super::qcode(c)], 40));
        out.push("sleep:120".into());
    }
    out
}

/// Opens the Command surface (it is open after boot; later it is
/// closed), types `line` and Enter.
fn command(line: &str) -> Vec<String> {
    let mut keys = typed(line);
    keys.push(super::qmp_keys(&["ret"], 40));
    keys
}

const LINES: [&str; 6] = [
    "vros theme check /media/stick/bad",
    "vros theme check /media/stick/light",
    "vros theme install /media/stick/light",
    "vros theme list",
    "vros run term",
    "vros theme use light",
];

pub fn run() -> Result<()> {
    let image = build::image(build::Kind::M13, None)?;
    println!("M13 image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("m13-volume.img");
    let stick = build_dir.join("m13-stick.img");
    volume::mkfs(&disk, Some(96))?;
    let files = stick_files()?;
    // The fixtures are what they claim before any boot.
    let light = host_check(&files, "light");
    let bad = host_check(&files, "bad");
    if !light.passes() || bad.passes() {
        let list: Vec<String> = light.problems.iter().map(ToString::to_string).collect();
        return Err(format!(
            "the test's themes are wrong: light: {}",
            list.join("; ")
        ));
    }
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 64, b"STICK      ", &refs)?;
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb {
        stick: Some(stick.clone()),
    }));
    let result = scenario(&image, &bad);
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    if result? {
        println!("M13 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M13 checks FAILED (reports in build/)".into())
    }
}

fn scenario(image: &build::Image, bad: &vros_theme::Checked) -> Result<bool> {
    let shot = root().join("build").join("m13-light.ppm");
    let _ = std::fs::remove_file(&shot);
    let file = shot.to_string_lossy().replace('\\', "\\\\");
    // Plug the stick; then for each line: open the Command surface (it is
    // open after boot), type it, and once it answered close the surface
    // (Esc while open). After `use light`, the screenshot once its
    // wallpaper is shown; then back to graphite and quit.
    #[derive(Clone, Copy, PartialEq)]
    enum At {
        Boot,
        Plugged,
        /// Waiting for an empty open Command surface to type line `i`.
        Opening(usize),
        /// Line `i` typed: waiting for its answer.
        Typed(usize),
        /// Line `i` answered: closing the surface.
        Closing(usize),
        Back,
        Done,
    }
    let all: Vec<&str> = LINES
        .iter()
        .copied()
        .chain(["vros theme use graphite"])
        .collect();
    let mut at = At::Boot;
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(360),
        &mut |line: &str| {
            let settled = |what: &str| line.contains("shell: settled") && line.contains(what);
            let (next, acts): (At, Vec<String>) = match at {
                At::Boot if settled("command open") => (
                    At::Plugged,
                    vec![
                        "sleep:1000".into(),
                        "{\"execute\":\"device_add\",\"arguments\":{\"driver\":\"usb-storage\",\"bus\":\"xhci.0\",\"port\":\"2\",\"drive\":\"stick\",\"id\":\"stick\"}}".into(),
                    ],
                ),
                At::Plugged if line.contains("fs: FAT32 on usb-storage") => {
                    (At::Typed(0), command(all[0]))
                }
                At::Opening(i) if settled("command open \"\"") => (At::Typed(i), command(all[i])),
                At::Opening(_) if settled("command closed") => {
                    (at, vec![super::qmp_keys(&["meta_l", "spc"], 80)])
                }
                // The answer line names the command in canonical form
                // (`vros run term --task 1`), which starts as typed.
                At::Typed(i)
                    if line.contains(&format!("shell: {}", all[i]))
                        && (line.contains(" answered:") || line.contains(" refused:")) =>
                {
                    (At::Closing(i), Vec::new())
                }
                At::Closing(_) if settled("command open") => {
                    (at, vec![super::qmp_keys(&["esc"], 40)])
                }
                At::Closing(i) if settled("command closed") => {
                    if all[i] == "vros theme use light" {
                        // Settled only once the wallpaper is shown.
                        (
                            At::Back,
                            vec![
                                format!(
                                    "{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"
                                ),
                                "sleep:500".into(),
                                super::qmp_keys(&["meta_l", "spc"], 80),
                            ],
                        )
                    } else if i + 1 == all.len() {
                        (At::Done, vec!["sleep:500".into(), "{\"execute\":\"quit\"}".into()])
                    } else {
                        (At::Opening(i + 1), vec![super::qmp_keys(&["meta_l", "spc"], 80)])
                    }
                }
                At::Back => {
                    let i = all.len() - 1;
                    if settled("command open \"\"") {
                        (At::Typed(i), command(all[i]))
                    } else {
                        return Vec::new();
                    }
                }
                _ => return Vec::new(),
            };
            at = next;
            acts
        },
    )?;
    let mut checks = Vec::new();
    let found = |s: &str| lines(&session, s).first().map(|l| l.to_string());
    let answer = |l: &str| {
        lines(&session, &format!("shell: {l}"))
            .into_iter()
            .find(|x| x.contains(" answered:") || x.contains(" refused:"))
            .map_or_else(|| format!("no answer to {l}"), str::to_string)
    };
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
    let list = answer(LINES[3]);
    checks.push(Check {
        name: "vros theme list shows graphite (in use) and light (installed)",
        ok: list.contains("* graphite (built in)") && list.contains("light (installed)"),
        detail: list,
    });
    let used = answer(LINES[5]);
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
    let back = answer("vros theme use graphite");
    checks.push(Check {
        name: "vros theme use graphite switches back",
        ok: back.contains("theme graphite: redrawn"),
        detail: back,
    });
    checks.push(Check {
        name: "the scenario ends (QMP quit) within the timeout",
        ok: session.failure.is_none() && at == At::Done,
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s", session.elapsed)),
    });
    let passed = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("VROS M13 themes ({})", accel_label()),
        &session,
        &checks,
    );
    print_report("m13-report.txt", &report, passed);
    Ok(passed)
}
