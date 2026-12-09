//! `cargo xtask test --m14`: installing software (docs/plans/M14.md step 7).
//!
//! A USB stick carries package repositories the harness builds from
//! `packages/`: `repo` (hello 1.0.0, notes 0.3.2, signed with the test
//! key), `repo2` (adds hello 1.1.0, which also asks for `network`),
//! `badsig` (repo's index with one changed byte in its signature) and
//! `tampered` (repo2's index, hello 1.1.0's file with one changed byte).
//!
//! - Boot 1: install hello and notes (notes asks for `home`); `vros
//!   approve` typed in a terminal (a program's line, no key press for the
//!   shell) is refused; typed in Command it makes generation 1. Both run
//!   from the store (`why` names package, version and generation); notes
//!   keeps a note in the home directory; `hello net` is refused the
//!   network and the refusal is in its denials ring. The bad signature
//!   and the tampered file are refused, changing nothing. An upgrade to
//!   hello 1.1.0 waits for approval (new permission `network`), then
//!   makes generation 2.
//! - Boot 2: generation 2 is current and is marked good once the shell
//!   is shown; `vros rollback` makes 1 current; hello runs as 1.0.0.
//! - Boot 3: still generation 1; `vros rollback 2`.
//! - Boots 4 and 5: an image whose shell never reports a good start.
//! - Boot 6: the store falls back to the last good generation.
//! - Kills: 30 boots, each killed at a random point during a `vros
//!   remove notes` or `vros install notes` + `vros approve`; after each,
//!   the volume's current generation is complete (its lock parses and
//!   every package it pins is in the store, bytes matching).

use super::m13::{answered, command, lines, open_command, quit, settled};
use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, package, qemu, root, volume};
use std::path::Path;
use std::time::Duration;

type Step = super::m13::Step;

/// The repositories on the stick: (folder, files).
fn repositories() -> Result<Vec<(String, Vec<u8>)>> {
    let out = root().join("build").join("m14-packages");
    let _ = std::fs::remove_dir_all(&out);
    let same = |t: &str| t.to_string();
    let hello = package::build_in(Path::new("packages/hello"), &out, &same)?;
    let notes = package::build_in(Path::new("packages/notes"), &out, &same)?;
    let out2 = out.join("v2");
    let hello2 = package::build_in(Path::new("packages/hello"), &out2, &|t: &str| {
        t.replace("version = \"1.0.0\"", "version = \"1.1.0\"")
            .replace("permissions = []", "permissions = [\"network\"]")
    })?;
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let key = root().join(package::TEST_KEY);
    let mut files = Vec::new();
    let repo = |name: &str, pkgs: &[&package::Built]| -> Result<Vec<(String, Vec<u8>)>> {
        let dir = out.join(name);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{e}"))?;
        for p in pkgs {
            let file = p.path.file_name().unwrap_or_default();
            std::fs::copy(&p.path, dir.join(file)).map_err(|e| format!("{e}"))?;
        }
        package::sign_index(&dir, &key)?;
        let mut out = Vec::new();
        for e in std::fs::read_dir(&dir)
            .map_err(|e| format!("{e}"))?
            .flatten()
        {
            let n = e.file_name().to_string_lossy().into_owned();
            out.push((format!("{name}/{n}"), read(&e.path())?));
        }
        Ok(out)
    };
    files.extend(repo("repo", &[&hello, &notes])?);
    let repo2 = repo("repo2", &[&hello, &hello2, &notes])?;
    // badsig: repo's files, one bit of the signature flipped.
    for (path, data) in files.clone() {
        let mut data = data;
        if path.ends_with("index.sig") {
            data[7] ^= 0x10;
        }
        files.push((path.replacen("repo/", "badsig/", 1), data));
    }
    // tampered: repo2's signed index, hello 1.1.0 with one byte changed.
    for (path, data) in &repo2 {
        let mut data = data.clone();
        if path.ends_with("hello-1.1.0.vpkg") {
            let at = data.len() - 100;
            data[at] ^= 1;
        }
        files.push((path.replacen("repo2/", "tampered/", 1), data));
    }
    files.extend(repo2);
    files.sort();
    Ok(files)
}

pub(super) fn has(what: &str) -> Box<dyn Fn(&str) -> bool> {
    let what = what.to_string();
    Box::new(move |l: &str| l.contains(&what))
}

/// Steps that type `line` in the open, empty Command surface and wait
/// for its answer, then close and reopen the surface.
pub(super) fn line_steps(line: &str) -> Vec<Step> {
    super::m13::line_steps(line, open_command())
}

/// Boots, then for each step in turn waits for its line and does its
/// actions; the session and how many steps were reached.
pub(super) fn drive(
    image: &build::Image,
    steps: Vec<Step>,
    extra: u64,
) -> Result<(Session, usize, usize)> {
    let mut at = 0;
    let n = steps.len();
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(extra),
        &mut |line: &str| match steps.get(at) {
            Some((wait, acts)) if wait(line) => {
                at += 1;
                acts.clone()
            }
            _ => Vec::new(),
        },
    )?;
    Ok((session, at, n))
}

pub(super) fn plug_stick() -> String {
    "{\"execute\":\"device_add\",\"arguments\":{\"driver\":\"usb-storage\",\"bus\":\"xhci.0\",\"port\":\"2\",\"drive\":\"stick\",\"id\":\"stick\"}}".into()
}

/// The answer to `line` in a session.
pub(super) fn answer(s: &Session, line: &str) -> String {
    let (ok, no) = (
        format!("shell: {line} answered:"),
        format!("shell: {line} refused:"),
    );
    lines(s, "shell: ")
        .into_iter()
        .find(|x| x.contains(&ok) || x.contains(&no))
        .map_or_else(|| format!("no answer to {line}"), str::to_string)
}

const INSTALL: &str = "vros install hello notes --from /media/stick/repo";
const BADSIG: &str = "vros install hello --from /media/stick/badsig";
const TAMPERED: &str = "vros upgrade --from /media/stick/tampered";
const UPGRADE: &str = "vros upgrade --from /media/stick/repo2";

pub fn run() -> Result<()> {
    let image = build::image(build::Kind::M14, None)?;
    println!("M14 image: {}", image.summary());
    // The bootloader counts failed starts in a firmware variable: keep
    // the firmware's variables across the boots of this test.
    qemu::keep_firmware_vars(std::env::var("VROS_M14_ONLY").as_deref() != Ok("kills"));
    let build_dir = root().join("build");
    let disk = build_dir.join("m14-volume.img");
    let stick = build_dir.join("m14-stick.img");
    // VROS_M14_ONLY=kills: the kills alone, on the volume the last run
    // left (for working on them).
    let kills_only = std::env::var("VROS_M14_ONLY").as_deref() == Ok("kills");
    if !kills_only {
        volume::mkfs(&disk, Some(96))?;
    }
    let files = repositories()?;
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 64, b"STICK      ", &refs)?;
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb {
        stick: Some(stick.clone()),
    }));
    let result = scenario(&image, &disk);
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    qemu::fresh_firmware_vars();
    if result? {
        println!("M14 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M14 checks FAILED (reports in build/)".into())
    }
}

fn scenario(image: &build::Image, disk: &Path) -> Result<bool> {
    if std::env::var("VROS_M14_ONLY").as_deref() == Ok("kills") {
        let (report, ok) = kills(image, disk)?;
        print_report("m14-report.txt", &report, ok);
        return Ok(ok);
    }
    // Boot 1.
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec!["sleep:500".into(), plug_stick()],
    )];
    let mut first = line_steps(INSTALL);
    first[0].0 = has("fs: FAT32 on usb-storage");
    steps.extend(first);
    // A terminal; `vros approve` typed there reaches the shell as a
    // program's line, without the key press.
    steps.extend(line_steps("vros run term"));
    steps.pop();
    steps.push((settled("command closed"), {
        let mut k = vec![
            "sleep:1500".into(),
            super::qmp_keys(&["esc"], 40),
            "sleep:500".into(),
        ];
        k.extend(command("vros approve"));
        k
    }));
    steps.push((answered("vros approve"), {
        let mut k = vec!["sleep:500".into()];
        k.extend(open_command());
        k
    }));
    steps.extend(line_steps("vros approve"));
    for l in [
        "vros exec hello",
        "vros exec notes add buy milk",
        "vros exec notes",
        "vros exec hello net",
        BADSIG,
        TAMPERED,
        UPGRADE,
        "vros approve",
        "vros exec hello",
        "vros generations",
    ] {
        steps.extend(line_steps(l));
    }
    steps.push((settled("command open \"\""), quit()));
    let (one, at, n) = drive(image, steps, 600)?;
    let mut checks = Vec::new();
    let a = |l: &str| answer(&one, l);
    let install = a(INSTALL);
    checks.push(Check {
        name: "install from the signed USB repository plans hello 1.0.0 and notes 0.3.2 and asks to approve home",
        ok: install.contains("+ hello 1.0.0")
            && install.contains("+ notes 0.3.2")
            && install.contains("notes asks for: home")
            && install.contains("vros approve"),
        detail: install,
    });
    let approvals: Vec<&str> = lines(&one, "shell: vros approve ");
    checks.push(Check {
        name: "vros approve from a terminal (no key press for the shell) is refused; typed in Command it makes generation 1",
        ok: approvals.first().is_some_and(|l| l.contains("refused") && l.contains("key press"))
            && approvals.get(1).is_some_and(|l| l.contains("generation 1 is current")),
        detail: approvals.join(" / "),
    });
    let hello = a("vros exec hello");
    checks.push(Check {
        name: "hello runs from the store; why names package, version and generation",
        ok: hello.contains("hello from the store")
            && hello.contains("hello 1.0.0 from the store (generation 1)"),
        detail: hello,
    });
    let notes = a("vros exec notes");
    let added = a("vros exec notes add buy milk");
    checks.push(Check {
        name: "notes (permission home) keeps a note in the home directory",
        ok: added.contains("added note: buy milk")
            && notes.contains("1  buy milk")
            && notes.contains("notes 0.3.2 from the store (generation 1)"),
        detail: format!("{added} / {notes}"),
    });
    let net = a("vros exec hello net");
    checks.push(Check {
        name: "hello without the network permission is refused, and the refusal is in its denials ring",
        ok: net.contains("refused: call") && net.contains("without network"),
        detail: net,
    });
    let bad = a(BADSIG);
    checks.push(Check {
        name: "an index with a bad signature is refused",
        ok: bad.contains("refused") && bad.contains("not a trusted key's signature"),
        detail: bad,
    });
    let tampered = a(TAMPERED);
    checks.push(Check {
        name: "a package with one changed byte is refused",
        ok: tampered.contains("refused") && tampered.contains("does not match the index"),
        detail: tampered,
    });
    let upgrade = a(UPGRADE);
    let after = lines(&one, "shell: vros exec hello answered")
        .last()
        .map(|l| l.to_string())
        .unwrap_or_default();
    checks.push(Check {
        name: "an upgrade asking for a new permission (network) waits for approval, then makes generation 2",
        ok: upgrade.contains("~ hello 1.0.0 -> 1.1.0")
            && upgrade.contains("hello asks for: network")
            && approvals.get(2).is_some_and(|l| l.contains("generation 2 is current"))
            && after.contains("hello 1.1.0 from the store (generation 2)"),
        detail: format!("{upgrade} / {after}"),
    });
    let gens = a("vros generations");
    checks.push(Check {
        name: "vros generations lists 1 and 2, 2 current (not yet known to start well)",
        ok: gens.contains("1           hello@1.0.0 notes@0.3.2")
            && gens.contains("2  current? hello@1.1.0 notes@0.3.2"),
        detail: gens,
    });
    checks.push(Check {
        name: "boot 1 reached every step",
        ok: at == n,
        detail: format!("{at} of {n} steps"),
    });
    let mut report = session_report(&format!("M14 boot 1 ({})", accel_label()), &one, &checks);
    let mut passed = checks.iter().all(|c| c.ok);
    if std::env::var("VROS_M14_ONLY").as_deref() != Ok("1") {
        let (later, ok) = later_boots(image)?;
        report.push_str(&later);
        passed &= ok;
        let (kills, ok) = kills(image, disk)?;
        report.push_str(&kills);
        passed &= ok;
    }
    print_report("m14-report.txt", &report, passed);
    Ok(passed)
}

/// What the volume says is current: the generation and its lock, after
/// checking every package it pins is in the store with those bytes.
pub(super) fn volume_state(disk: &Path) -> Result<(u32, vros_pkg::Lock)> {
    let text = |names: &[&str]| -> Result<String> {
        String::from_utf8(volume::read_file(disk, names)?).map_err(|_| "not UTF-8".to_string())
    };
    let n = vros_pkg::parse_current(&text(&["system", "current"])?)
        .ok_or("system/current names no generation")?;
    let dir = n.to_string();
    let lock = vros_pkg::Lock::parse(&text(&["system", "generations", &dir, "system.lock"])?)
        .map_err(|p| format!("generation {n}: {p:?}"))?;
    for p in &lock.package {
        let entry = p.entry();
        let file = volume::read_file(disk, &["store", &entry, "package.vpkg"])?;
        if vros_pkg::package_hash(&file) != p.blake3 {
            return Err(format!("generation {n}: {entry} has other bytes"));
        }
    }
    Ok((n, lock))
}

/// One boot that types `typed` (each in the Command surface) and quits;
/// its checks, plus whether every step was reached.
pub(super) fn one_boot(
    title: &str,
    image: &build::Image,
    typed: &[&str],
    checks: &dyn Fn(&Session) -> Vec<Check>,
) -> Result<(String, bool)> {
    let mut steps: Vec<Step> = Vec::new();
    for l in typed {
        steps.extend(line_steps(l));
    }
    steps.push((settled("command open \"\""), quit()));
    let (session, at, n) = drive(image, steps, 240)?;
    let mut c = checks(&session);
    c.push(Check {
        name: "the boot reached every step",
        ok: at == n,
        detail: format!("{at} of {n} steps"),
    });
    let ok = c.iter().all(|c| c.ok);
    Ok((format!("\n{}", session_report(title, &session, &c)), ok))
}

/// Boots 2-6: rollback across reboots, then the fall-back after two
/// starts that never became good.
fn later_boots(image: &build::Image) -> Result<(String, bool)> {
    let mut report = String::new();
    let mut all = true;
    let mut add = |(r, ok): (String, bool)| {
        report.push_str(&r);
        all &= ok;
    };
    add(one_boot(
        "M14 boot 2: generation 2 starts well; rollback to 1",
        image,
        &["vros generations", "vros rollback", "vros exec hello"],
        &|s| {
            let gens = answer(s, "vros generations");
            let back = answer(s, "vros rollback");
            let hello = answer(s, "vros exec hello");
            vec![
                Check {
                    name: "after the shell is shown, generation 2 is current and good",
                    ok: gens.contains("2  current  hello@1.1.0"),
                    detail: gens,
                },
                Check {
                    name: "vros rollback makes generation 1 current; hello runs as 1.0.0",
                    ok: back.contains("generation 1 is current (was 2)")
                        && hello.contains("hello 1.0.0 from the store (generation 1)"),
                    detail: format!("{back} / {hello}"),
                },
            ]
        },
    )?);
    add(one_boot(
        "M14 boot 3: the rollback survived the reboot; switch to 2 again",
        image,
        &["vros generations", "vros rollback 2"],
        &|s| {
            let gens = answer(s, "vros generations");
            let two = answer(s, "vros rollback 2");
            vec![
                Check {
                    name: "generation 1 is still current after a reboot",
                    ok: gens.contains("1  current  hello@1.0.0"),
                    detail: gens,
                },
                Check {
                    name: "vros rollback 2 makes 2 current again (1 stays the good one)",
                    ok: two.contains("generation 2 is current (was 1)"),
                    detail: two,
                },
            ]
        },
    )?);
    let failing = build::image(build::Kind::M14NeverGood, None)?;
    for (n, k) in [(4, 1), (5, 2)] {
        let title = format!("M14 boot {n}: the shell never reports a good start ({k} of 2)");
        let want = format!("generation 2: start {k} (not yet known to start well)");
        add(one_boot(&title, &failing, &[], &|s| {
            let line = lines(s, "boot: generation 2: start").join(" / ");
            vec![Check {
                name: "the bootloader counts a start of generation 2 that is not yet good",
                ok: line.contains(&want),
                detail: line,
            }]
        })?);
    }
    add(one_boot(
        "M14 boot 6: back to the last good generation",
        image,
        &["vros generations"],
        &|s| {
            let fell = [
                lines(s, "boot: generation 2 did not start twice"),
                lines(s, "store: generation 2 did not start twice"),
            ]
            .concat()
            .join(" / ");
            let gens = answer(s, "vros generations");
            vec![Check {
                name: "after two starts that never became good, the bootloader starts generation 1 and the store makes it current",
                ok: fell.contains("starting generation 1")
                    && fell.contains("back to generation 1")
                    && gens.contains("1  current  hello@1.0.0"),
                detail: format!("{fell} / {gens}"),
            }]
        },
    )?);
    Ok((report, all))
}

/// 30 boots (`VROS_M14_KILLS`), each killed at a random point while `vros remove notes` or
/// `vros install notes` + `vros approve` runs; after each the volume's
/// current generation is the old or the new one, complete.
fn kills(image: &build::Image, disk: &Path) -> Result<(String, bool)> {
    let count: usize = std::env::var("VROS_M14_KILLS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        | 1;
    let first_seed = seed;
    let mut random = move |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    let mut rows = Vec::new();
    let mut ok = true;
    let (mut old, mut old_lock) = volume_state(disk)?;
    // A change makes the generation after the highest there is (no gc
    // here, so they run 1..=highest).
    let highest = |disk: &Path| {
        (1..)
            .take_while(|n: &u32| {
                volume::read_file(
                    disk,
                    &["system", "generations", &n.to_string(), "system.lock"],
                )
                .is_ok()
            })
            .last()
            .unwrap_or(0)
    };
    let (mut olds, mut news) = (0, 0);
    for i in 1..=count {
        let installed = old_lock.get("notes").is_some();
        let next = highest(disk) + 1;
        // The M14 image's store commits and pauses 150 ms at each of the
        // ~7 steps of a change (about 1 s from the Enter), so most kills
        // land mid-change; some later.
        let delay = if i % 3 == 0 {
            random(2500)
        } else {
            random(1300)
        };
        let kill = [format!("sleep:{delay}"), "{\"execute\":\"quit\"}".into()];
        let steps: Vec<Step> = if installed {
            let mut k = command("vros remove notes");
            k.extend(kill);
            vec![(settled("command open \"\""), k)]
        } else {
            vec![
                (
                    settled("command open"),
                    vec!["sleep:500".into(), plug_stick()],
                ),
                (
                    has("fs: FAT32 on usb-storage"),
                    command("vros install notes"),
                ),
                (
                    answered("vros install notes"),
                    vec![super::qmp_keys(&["esc"], 40)],
                ),
                (settled("command closed"), open_command()),
                (settled("command open \"\""), {
                    let mut k = command("vros approve");
                    k.extend(kill);
                    k
                }),
            ]
        };
        let what = if installed {
            "remove notes"
        } else {
            "install notes + approve"
        };
        let (session, at, n) = drive(image, steps, 180)?;
        // A refusal means a change left the store unable to make the next
        // one (it must not, whenever the kill came).
        let typed: &[&str] = if installed {
            &["vros remove notes"]
        } else {
            &["vros install notes", "vros approve"]
        };
        let refused: Vec<String> = typed
            .iter()
            .map(|l| answer(&session, l))
            .filter(|a| a.contains(" refused:"))
            .collect();
        let (fsck_text, clean) = volume::fsck(disk)?;
        let row = match volume_state(disk) {
            Ok((now, _)) if !refused.is_empty() => {
                ok = false;
                format!(
                    "kill {i:>2}: {what}: FAIL: generation {now}: {}",
                    refused.join(" / ")
                )
            }
            Ok((now, lock)) if clean && (now == old || now == next) => {
                let new = now != old;
                if new {
                    news += 1;
                } else {
                    olds += 1;
                }
                let line = format!(
                    "kill {i:>2}: {what}, killed {delay} ms after Enter: generation {now} ({}), {} package(s), complete",
                    if new { "new" } else { "old" },
                    lock.package.len()
                );
                old = now;
                old_lock = lock;
                line
            }
            Ok((now, _)) => {
                ok = false;
                format!(
                    "kill {i:>2}: {what}: FAIL: generation {now}, expected {old} or {next} (clean: {clean}) {fsck_text}"
                )
            }
            Err(e) => {
                ok = false;
                format!("kill {i:>2}: {what}: FAIL: {e} (clean: {clean})")
            }
        };
        let row = if at < n {
            format!("{row} [{at} of {n} steps]")
        } else {
            row
        };
        println!("m14: {row}");
        rows.push(row);
        if !ok {
            break;
        }
    }
    let mut report = format!(
        "\nM14 kills (seed {first_seed:#x}): {count} boots killed during vros remove / install + approve; {olds} old, {news} new generation\n"
    );
    report.push_str(&format!(
        "[{}] every kill leaves the old or the new generation, complete: {} of {count}\n",
        if ok && rows.len() == count {
            "PASS"
        } else {
            "FAIL"
        },
        rows.iter().filter(|r| r.contains("complete")).count()
    ));
    for r in rows {
        report.push_str(&r);
        report.push('\n');
    }
    Ok((report, ok))
}
