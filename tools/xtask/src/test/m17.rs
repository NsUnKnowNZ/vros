//! `cargo xtask test --m17` (docs/plans/M17.md step 5): everyday basics.
//!
//! The clipboard: `edit` and `web` are installed from a USB stick (as in
//! M16). An address is typed in `edit` and copied with `yy`; `vros clip`
//! shows it; `Ctrl+V` in `web`'s address line pastes it and Enter loads
//! that page from a server on the host; `Ctrl+Shift+V` in `term` and
//! `Ctrl+V` in Command paste it too. That an app is refused the
//! clipboard without a key press in its focused window is checked on
//! the host (`vros-shell`'s tests).

use super::m13::{Step, command, lines, open_command, quit, settled, typed};
use super::m14::{answer, drive, has, line_steps, plug_stick};
use super::m16::{dump, keep_png, repository, web_server};
use super::{Check, accel_label, print_report, qmp_keys, session_report};
use crate::{Result, build, qemu, root, volume};

const INSTALL: &str = "vros install edit web --from /media/stick/repo";

pub fn run(_bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M14, None)?;
    println!("M17 image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("m17-volume.img");
    let stick = build_dir.join("m17-stick.img");
    volume::mkfs(&disk, Some(96))?;
    let files = repository()?;
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 64, b"STICK      ", &refs)?;
    qemu::set_disks(vec![disk]);
    qemu::set_usb(Some(qemu::Usb { stick: Some(stick) }));
    let result = web_server().and_then(|port| clipboard(&image, port));
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    let (report, ok) = result?;
    print_report("m17-report.txt", &report, ok);
    if ok {
        println!("M17 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M17 checks FAILED (reports in build/)".into())
    }
}

fn clipboard(image: &build::Image, port: u16) -> Result<(String, bool)> {
    let address = format!("http://10.0.2.2:{port}/page2.html");
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec!["sleep:500".into(), plug_stick()],
    )];
    let mut first = line_steps(INSTALL);
    first[0].0 = has("fs: FAT32 on usb-storage");
    steps.extend(first);
    steps.extend(line_steps("vros approve"));
    // edit: type the address, copy the line (yy).
    let mut run = line_steps("vros run edit");
    run.pop();
    steps.extend(run);
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:2000".into()];
        k.extend(typed("i"));
        k.extend(typed(&address));
        k.push(qmp_keys(&["esc"], 40));
        k.push("sleep:300".into());
        k.extend(typed("yy"));
        k
    }));
    // The shell has it: `vros clip` says so.
    steps.push((has("copied "), {
        let mut k = vec!["sleep:500".into()];
        k.extend(open_command());
        k
    }));
    steps.extend(line_steps("vros clip"));
    // Ctrl+V in Command puts it in the input.
    steps.push((
        settled("command open \"\""),
        vec![qmp_keys(&["ctrl", "v"], 60)],
    ));
    steps.push((settled("command open \"http://"), {
        let mut k: Vec<String> = (0..address.len())
            .flat_map(|_| [qmp_keys(&["backspace"], 30), "sleep:60".into()])
            .collect();
        k.push("sleep:300".into());
        k
    }));
    // web without an address starts in its address line: Ctrl+V, Enter.
    steps.push((settled("command open \"\""), command("vros run web")));
    steps.push((
        has("web: started"),
        vec!["sleep:1500".into(), qmp_keys(&["esc"], 40)],
    ));
    steps.push((
        settled("command closed"),
        vec!["sleep:2000".into(), qmp_keys(&["ctrl", "v"], 60)],
    ));
    steps.push((
        has("web: pasted "),
        vec!["sleep:500".into(), qmp_keys(&["ret"], 40)],
    ));
    let (web_ppm, web_dump) = dump("m17-web");
    steps.push((has(&format!("web: loaded {address} (")), {
        // `y` copies the page's address back (the same text).
        let mut k = vec!["sleep:1500".into(), web_dump];
        k.extend(typed("y"));
        k
    }));
    steps.push((has("web: copied "), open_command()));
    // term: Ctrl+Shift+V pastes into its line; Enter shows the line.
    steps.push((settled("command open \"\""), command("vros run term")));
    steps.push((
        has("term: started"),
        vec!["sleep:1500".into(), qmp_keys(&["esc"], 40)],
    ));
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:2000".into()];
        k.extend(typed("echo "));
        k.push(qmp_keys(&["ctrl", "shift", "v"], 60));
        k
    }));
    steps.push((
        has("term: pasted "),
        vec!["sleep:500".into(), qmp_keys(&["ret"], 40)],
    ));
    steps.push((has("term: $ echo http://"), quit()));
    let (s, reached, n) = drive(image, steps, 600)?;
    keep_png(&web_ppm, "m17-web");
    let text = lines(&s, "");
    let find = |what: &str| text.iter().find(|l| l.contains(what)).copied();
    let mut checks = Vec::new();
    let installed = answer(&s, "vros approve");
    checks.push(Check {
        name: "edit and web are installed from the stick",
        ok: installed.contains("generation 1 is current"),
        detail: installed,
    });
    let copied = find("shell: window ").filter(|l| l.contains(" copied "));
    checks.push(Check {
        name: "yy in edit gives the shell the line (the address and a line break)",
        ok: copied.is_some_and(|l| l.contains(&format!("copied {} byte(s)", address.len() + 1))),
        detail: copied
            .unwrap_or("no 'copied' line from the shell")
            .to_string(),
    });
    let clip = answer(&s, "vros clip");
    checks.push(Check {
        name: "vros clip shows what the clipboard holds",
        ok: clip.contains(&address),
        detail: clip,
    });
    let in_command = text
        .iter()
        .find(|l| l.contains(&format!("command open \"{address}\"")));
    checks.push(Check {
        name: "Ctrl+V in Command puts the address in the input",
        ok: in_command.is_some(),
        detail: in_command.map_or("no such settled line".into(), |l| {
            l.chars().take(120).collect()
        }),
    });
    let pasted = find("web: pasted ");
    let loaded = find(&format!("web: loaded {address} ("));
    checks.push(Check {
        name: "Ctrl+V in web's address line pastes it; Enter loads the page from the host",
        ok: pasted.is_some() && loaded.is_some_and(|l| l.contains("title Second page")),
        detail: format!(
            "{} / {}",
            pasted.unwrap_or("no 'web: pasted' line"),
            loaded.unwrap_or("no 'web: loaded' line")
        ),
    });
    let back = find("web: copied ");
    checks.push(Check {
        name: "y in web copies the page's address",
        ok: back.is_some_and(|l| l.ends_with(&address)),
        detail: back.unwrap_or("no 'web: copied' line").to_string(),
    });
    let term = find("term: $ echo ");
    checks.push(Check {
        name: "Ctrl+Shift+V in term pastes it into the line",
        ok: term.is_some_and(|l| l.ends_with(&format!("echo {address}"))),
        detail: term.unwrap_or("no 'term: $ echo' line").to_string(),
    });
    let refused: Vec<&str> = text
        .iter()
        .filter(|l| l.contains("was refused the clipboard"))
        .copied()
        .collect();
    checks.push(Check {
        name: "no paste was refused (each followed a key press in the focused window)",
        ok: refused.is_empty(),
        detail: if refused.is_empty() {
            "none".into()
        } else {
            refused.join(" | ")
        },
    });
    checks.push(Check {
        name: "the scenario ends (QMP quit) within the timeout",
        ok: s.failure.is_none() && reached == n,
        detail: s
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s, reached step {reached} of {n}", s.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("VROS M17 everyday basics ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}
