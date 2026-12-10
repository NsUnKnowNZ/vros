//! `cargo xtask test --m17` (docs/plans/M17.md step 5): everyday basics.
//!
//! The clipboard: `edit` and `web` are installed from a USB stick (as in
//! M16). An address is typed in `edit` and copied with `yy`; `vros clip`
//! shows it; `Ctrl+V` in `web`'s address line pastes it and Enter loads
//! that page from a server on the host; `Ctrl+Shift+V` in `term` and
//! `Ctrl+V` in Command paste it too. That an app is refused the
//! clipboard without a key press in its focused window is checked on
//! the host (`vros-shell`'s tests).
//!
//! The clock: `vros clock offset +02:00`, then `vros clock` must say the
//! host's time two hours on. Notifications: `vros notify` shows a card
//! that goes after five seconds; `web` says when a slow page has loaded.
//! The lock: `vros password` sets one (typed twice, never in the log),
//! `Super+Escape` locks, a wrong password stays locked (golden screen),
//! the right one unlocks; a minute without a key locks again. A second
//! boot on the same volume starts locked and keeps the clock's offset.

use super::m13::{Step, answered, command, lines, open_command, quit, settled, typed};
use super::m14::{answer, drive, has, line_steps, plug_stick};
use super::m16::{dump, keep_png, repository, web_server};
use super::{
    Check, Session, accel_label, golden, live_regions, print_report, qmp_keys, session_report,
};
use crate::{Result, build, qemu, root, volume};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const INSTALL: &str = "vros install edit web --from /media/stick/repo";
const OFFSET: &str = "vros clock offset +02:00";
const NOTIFY: &str = "vros notify hello from the test";
/// The password set in the test and a wrong one (neither may show in the
/// log).
const PASSWORD: &str = "hunter22";
const WRONG: &str = "wrongpass";

/// A settled line once a notification's card has gone (it stays unread).
fn card_gone() -> Box<dyn Fn(&str) -> bool> {
    Box::new(|l: &str| {
        l.contains("shell: settled") && l.contains(" unread") && !l.contains("notification shown")
    })
}

/// A settled line of an unlocked screen.
fn unlocked() -> Box<dyn Fn(&str) -> bool> {
    Box::new(|l: &str| l.contains("shell: settled") && !l.contains("locked ("))
}

/// The first line holding `what`, with when it came.
fn line_at<'a>(s: &'a Session, what: &str) -> Option<(Instant, &'a str)> {
    s.lines
        .iter()
        .find(|(_, l)| l.contains(what))
        .map(|(t, l)| (*t, l.trim()))
}

/// `HH:MM` two hours east of UTC at `secs` since 1970.
fn hh_mm(secs: u64) -> String {
    let local = secs + 2 * 3600;
    format!("{:02}:{:02}", local / 3600 % 24, local / 60 % 60)
}

pub fn run(bless: bool) -> Result<()> {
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
    // VROS_M17_ONLY=install: only the five apps' unsigned install, as a
    // person does it after `cargo xtask run --apps` (for timing it).
    if std::env::var("VROS_M17_ONLY").as_deref() == Ok("install") {
        let result = install_only(&image);
        qemu::set_disks(Vec::new());
        qemu::set_usb(None);
        return result;
    }
    let result = web_server()
        .and_then(|port| first_boot(&image, port, bless))
        .and_then(|(report, ok)| {
            let (again, ok2) = second_boot(&image)?;
            Ok((format!("{report}\n{again}"), ok && ok2))
        });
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

fn install_only(image: &build::Image) -> Result<()> {
    const ALL: &str = "vros install edit files tools view web --from /media/stick/repo --unsigned";
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec!["sleep:500".into(), plug_stick()],
    )];
    let mut first = line_steps(ALL);
    first[0].0 = has("fs: FAT32 on usb-storage");
    steps.extend(first);
    steps.extend(line_steps("vros approve"));
    steps.push((settled("command open \"\""), quit()));
    let (s, reached, n) = drive(image, steps, 900)?;
    let typed_at = line_at(
        &s,
        "command open \"vros install edit files tools view web --from /media/stick/repo --unsigned\"",
    );
    let answered_at = line_at(&s, &format!("shell: {ALL} answered:"));
    for l in lines(&s, "store: ") {
        println!("{l}");
    }
    println!("{}", answer(&s, ALL));
    println!("{}", answer(&s, "vros approve"));
    if let (Some((a, _)), Some((b, _))) = (typed_at, answered_at) {
        println!(
            "the install answered {:.1} s after it was typed",
            b.duration_since(a).as_secs_f64()
        );
    }
    if reached == n {
        Ok(())
    } else {
        Err(format!("reached step {reached} of {n}: {:?}", s.failure))
    }
}

fn first_boot(image: &build::Image, port: u16, bless: bool) -> Result<(String, bool)> {
    let address = format!("http://10.0.2.2:{port}/page2.html");
    let slow = format!("http://10.0.2.2:{port}/slow.html");
    let esc = || qmp_keys(&["esc"], 40);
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
    steps.push((has("term: $ echo http://"), open_command()));
    // The clock: two hours east of UTC, then what it says.
    steps.extend(line_steps(OFFSET));
    steps.extend(line_steps("vros clock"));
    // A notification: its card shows, and goes after five seconds.
    steps.push((settled("command open \"\""), command(NOTIFY)));
    steps.push((answered(NOTIFY), Vec::new()));
    steps.push((settled("notification shown"), vec![esc()]));
    let (note_ppm, note_dump) = dump("m17-note");
    steps.push((
        settled("command closed"),
        vec!["sleep:300".into(), note_dump],
    ));
    steps.push((card_gone(), open_command()));
    // web on a slow server: it says when the page is there.
    steps.push((
        settled("command open \"\""),
        command(&format!("vros run web -- {slow}")),
    ));
    steps.push((has("web: started"), vec!["sleep:1500".into(), esc()]));
    steps.push((has("notified: Loaded: Slow page"), {
        let mut k = vec!["sleep:1000".into()];
        k.extend(open_command());
        k
    }));
    steps.extend(line_steps("vros notifications"));
    // A password: asked twice in the Command surface.
    steps.push((settled("command open \"\""), command("vros password")));
    steps.push((
        settled("asking \"New password\" (0 typed)"),
        command(PASSWORD),
    ));
    steps.push((
        settled("asking \"New password again\" (0 typed)"),
        command(PASSWORD),
    ));
    steps.push((has("shell: password kept in"), Vec::new()));
    steps.push((settled("command open"), vec![esc()]));
    // Super+Escape locks; a wrong password stays locked.
    steps.push((
        settled("command closed"),
        vec!["sleep:500".into(), qmp_keys(&["meta_l", "esc"], 80)],
    ));
    steps.push((settled("locked (0 typed, 0 wrong)"), command(WRONG)));
    let (lock_ppm, lock_dump) = dump("m17-lock");
    steps.push((settled("locked (0 typed, 1 wrong)"), {
        // The right one after the one-second wait.
        let mut k = vec!["sleep:300".into(), lock_dump, "sleep:1500".into()];
        k.extend(command(PASSWORD));
        k
    }));
    steps.push((unlocked(), open_command()));
    // A minute without a key locks again.
    let mut idle = line_steps("vros lock after 1");
    idle.pop();
    steps.extend(idle);
    steps.push((has("shell: no key for the set time: locking"), Vec::new()));
    steps.push((settled("locked (0 typed"), command(PASSWORD)));
    steps.push((unlocked(), open_command()));
    steps.extend(line_steps("vros lock after 0"));
    steps.push((settled("command open \"\""), quit()));
    let (s, reached, n) = drive(image, steps, 900)?;
    let ended = (SystemTime::now(), Instant::now());
    keep_png(&web_ppm, "m17-web");
    keep_png(&note_ppm, "m17-note");
    keep_png(&lock_ppm, "m17-lock");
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
    // The clock: the host's time when the answer came, two hours on.
    let set = answer(&s, OFFSET);
    let clock = line_at(&s, "shell: vros clock answered:");
    let said = clock.map_or("no answer to vros clock", |(_, l)| l);
    let near = clock.is_some_and(|(at, l)| {
        let host = ended.0 - ended.1.duration_since(at);
        let secs = host.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        (0..=6).any(|k| l.contains(&format!("answered: {} ", hh_mm(secs + k * 30 - 90))))
    });
    checks.push(Check {
        name: "vros clock says the host's time two hours east of UTC (within 90 s)",
        ok: set.contains("local time is UTC+02:00") && near && said.contains("UTC+02:00"),
        detail: format!("{said} (after: {set})"),
    });
    // From the command's line on: the card shows, then goes.
    let mut after = s
        .lines
        .iter()
        .skip_while(|(_, l)| !l.contains(&format!("shell: command: {NOTIFY}")));
    let shown = after.find(|(_, l)| l.contains("notification shown"));
    let gone = after.find(|(_, l)| card_gone()(l));
    let lasted = match (shown, gone) {
        (Some((a, _)), Some((b, _))) => Some(b.duration_since(*a)),
        _ => None,
    };
    let store_note = find("notification shown (1 unread)");
    checks.push(Check {
        name: "the store's install and vros notify each show a card; it goes after five seconds",
        ok: lasted
            .is_some_and(|d| d >= Duration::from_millis(4500) && d <= Duration::from_secs(15))
            && store_note.is_some(),
        detail: match lasted {
            Some(d) => format!(
                "shown for {:.1} s; the store's: {}",
                d.as_secs_f64(),
                if store_note.is_some() {
                    "shown"
                } else {
                    "never"
                }
            ),
            None => "no card shown, or it never went".into(),
        },
    });
    let slow_note = find("notified: Loaded: Slow page");
    let kept = answer(&s, "vros notifications");
    checks.push(Check {
        name: "web says when a slow page has loaded; vros notifications lists both",
        ok: slow_note.is_some_and(|l| !l.contains("not shown"))
            && kept.contains("Loaded: Slow page")
            && kept.contains("hello from the test"),
        detail: format!(
            "{} / {kept}",
            slow_note.unwrap_or("no notification from web")
        ),
    });
    let kept_pw = find("shell: password kept in ");
    checks.push(Check {
        name: "vros password keeps a salted Argon2id hash on the volume",
        ok: kept_pw.is_some_and(|l| l.contains("/volume/etc/password (Argon2id")),
        detail: kept_pw.unwrap_or("no 'password kept' line").to_string(),
    });
    let wrong = find("shell: password checked in ");
    let stays = find("locked (0 typed, 1 wrong)");
    checks.push(Check {
        name: "Super+Escape locks; a wrong password does not unlock",
        ok: find("shell: command: vros lock").is_some()
            && wrong.is_some_and(|l| l.ends_with("wrong"))
            && stays.is_some(),
        detail: format!(
            "{} / {}",
            wrong.unwrap_or("no password check"),
            stays.map_or("never 'locked (0 typed, 1 wrong)'".into(), |l| {
                l.chars().take(110).collect::<String>()
            })
        ),
    });
    let (lock_ok, lock_detail) = golden(
        "m17-lock",
        &lock_ppm,
        &stays.map(live_regions).unwrap_or_default(),
        bless,
    )?;
    checks.push(Check {
        name: "the locked screen (no window, the card, the wrong-password line) matches its golden screen",
        ok: lock_ok,
        detail: lock_detail,
    });
    let right: Vec<&str> = text
        .iter()
        .filter(|l| l.contains("shell: password checked in ") && l.ends_with("right"))
        .copied()
        .collect();
    let after_right = s
        .lines
        .iter()
        .skip_while(|(_, l)| !(l.contains("password checked") && l.trim().ends_with("right")))
        .find(|(_, l)| l.contains("shell: settled"));
    checks.push(Check {
        name: "the right password unlocks",
        ok: after_right.is_some_and(|(_, l)| !l.contains("locked (")),
        detail: right
            .first()
            .copied()
            .unwrap_or("no right password")
            .to_string(),
    });
    let armed = line_at(&s, "shell: command: vros lock after 1");
    let idle_lock = line_at(&s, "shell: no key for the set time: locking");
    let waited = match (armed, idle_lock) {
        (Some((a, _)), Some((b, _))) => Some(b.duration_since(a)),
        _ => None,
    };
    checks.push(Check {
        name: "vros lock after 1: a minute without a key locks, and the password unlocks again",
        ok: waited.is_some_and(|d| d >= Duration::from_secs(55)) && right.len() == 2,
        detail: match waited {
            Some(d) => format!(
                "locked {:.0} s after it was set; {} unlock(s)",
                d.as_secs_f64(),
                right.len()
            ),
            None => "the idle lock never came".into(),
        },
    });
    let leaked: Vec<&str> = text
        .iter()
        .filter(|l| l.contains(PASSWORD) || l.contains(WRONG))
        .copied()
        .collect();
    checks.push(Check {
        name: "no password typed shows in the log, and none reached an app",
        ok: leaked.is_empty(),
        detail: if leaked.is_empty() {
            "none".into()
        } else {
            format!("{} line(s) hold one", leaked.len())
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
        &format!("VROS M17 everyday basics, boot 1 ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}

/// The same volume again: the machine starts locked, a wrong password
/// stays locked, the right one shows the desktop, and the clock's offset
/// was kept.
fn second_boot(image: &build::Image) -> Result<(String, bool)> {
    let mut steps: Vec<Step> = vec![(settled("locked (0 typed, 0 wrong)"), command(WRONG))];
    steps.push((settled("locked (0 typed, 1 wrong)"), {
        let mut k = vec!["sleep:1800".into()];
        k.extend(command(PASSWORD));
        k
    }));
    steps.push((unlocked(), open_command()));
    steps.extend(line_steps("vros clock"));
    steps.push((settled("command open \"\""), quit()));
    let (s, reached, n) = drive(image, steps, 300)?;
    let text = lines(&s, "");
    let find = |what: &str| text.iter().find(|l| l.contains(what)).copied();
    let mut checks = Vec::new();
    let first = find("shell: settled");
    let why = find("shell: a password is set");
    checks.push(Check {
        name: "with a password set, the machine starts locked (the first settled screen is the lock)",
        ok: first.is_some_and(|l| l.contains("locked (0 typed, 0 wrong)")) && why.is_some(),
        detail: format!(
            "{} / {}",
            why.unwrap_or("no 'a password is set' line"),
            first.map_or("never settled".into(), |l| l.chars().take(110).collect::<String>())
        ),
    });
    let checked: Vec<&str> = text
        .iter()
        .filter(|l| l.contains("shell: password checked in "))
        .copied()
        .collect();
    checks.push(Check {
        name: "a wrong password stays locked; the right one shows the desktop",
        ok: checked.len() == 2
            && checked[0].ends_with("wrong")
            && checked[1].ends_with("right")
            && find("locked (0 typed, 1 wrong)").is_some(),
        detail: checked.join(" / "),
    });
    let clock = answer(&s, "vros clock");
    checks.push(Check {
        name: "the clock's offset was kept (settings run again at start)",
        ok: clock.contains("UTC+02:00"),
        detail: clock,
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
        &format!("VROS M17 everyday basics, boot 2 ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}
