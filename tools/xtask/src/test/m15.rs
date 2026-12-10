//! `cargo xtask test --m15`: whole-system generations (docs/plans/M15.md
//! step 5).
//!
//! The machine boots the M14 test image (its boot partition is
//! generation 0, the rescue) with a volume and a USB stick holding
//! a signed repository of base packages built from the same system,
//! `repo`: vros-base 0.1.0 and 0.2.0, 0.3.0 (its init cannot start),
//! 0.3.1 (its shell never reports a good start), and hello 1.0.0. The firmware's variables are kept
//! across the boots (the bootloader counts failed starts there).
//!
//! - Boot 1 (boot partition): install vros-base 0.1 and hello, approve:
//!   generation 1, "restart to start it".
//! - Boot 2: the kernel is vros-base 0.1.0 from generation 1; hello
//!   runs; upgrade to 0.2.0 (generation 2, made at once).
//! - Boot 3: 0.2.0; `vros rollback` makes 1 current.
//! - Boots 4, 5: 0.1.0 twice; then `vros rollback 2`.
//! - Boot 6: 0.2.0; install vros-base@0.3.0 (generation 3).
//! - Boots 7, 8: init cannot start; boot 9 falls back to 2.
//! - Boot 9 also installs vros-base@0.3.1 (generation 4); boots 10, 11
//!   never become good; boot 12 falls back to 2.
//! - Boot 13: Space held: the menu; 0 starts the boot partition's system
//!   for this boot; boot 14 is back on generation 2.
//! - Boot 15: one byte of the stored 0.2.0 package changed on the host:
//!   the boot partition's system starts, with the reason; restored after.
//! - Kills: 30 boots (`VROS_M15_KILLS`), each killed at a random point
//!   during `vros install vros-base@0.1` or `@0.2`; after each the volume
//!   holds the old or the new generation, complete, and the next boot
//!   starts that generation.

use super::m13::{quit, settled};
use super::m14::{answer, drive, has, line_steps, one_boot, plug_stick, volume_state};
use super::{Check, Session, accel_label, print_report, session_report};
use crate::{Result, build, package, qemu, root, volume};
use std::path::Path;

type Step = super::m13::Step;

const INSTALL: &str = "vros install vros-base@0.1 hello --from /media/stick/repo";
const TO_02: &str = "vros install vros-base@0.2";
const BROKEN: &str = "vros install vros-base@0.3.0";
const NEVERGOOD: &str = "vros install vros-base@0.3.1";

/// The repositories on the stick: (path, bytes).
fn repositories() -> Result<Vec<(String, Vec<u8>)>> {
    let out = root().join("build").join("m15-packages");
    let _ = std::fs::remove_dir_all(&out);
    let version = |v: &'static str| {
        move |t: &str| t.replace("version = \"0.1.0\"", &format!("version = \"{v}\""))
    };
    let same = |t: &str| t.to_string();
    let base1 = package::build_base(build::Kind::M14, &out.join("b1"), &same, None)?;
    let base2 = package::build_base(build::Kind::M14, &out.join("b2"), &version("0.2.0"), None)?;
    // Not an ELF file: the kernel cannot start init.
    let base3 = package::build_base(
        build::Kind::M14,
        &out.join("b3"),
        &version("0.3.0"),
        Some(b"this init cannot start"),
    )?;
    let base31 = package::build_base(
        build::Kind::M14NeverGood,
        &out.join("b31"),
        &version("0.3.1"),
        None,
    )?;
    let hello = package::build_in(Path::new("packages/hello"), &out.join("h"), &same)?;
    for b in [&base1, &base2, &base3, &base31] {
        println!(
            "m15: {} {}: {} KiB, blake3 {}",
            b.name,
            b.version,
            b.size / 1024,
            b.hash
        );
    }
    let key = root().join(package::TEST_KEY);
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let mut files = Vec::new();
    // One repository: each base is ~26 MB (the boot archive carries the
    // themes), so the stick holds each once.
    let dir = out.join("repo");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{e}"))?;
    for p in [&base1, &base2, &base3, &base31, &hello] {
        let file = p.path.file_name().unwrap_or_default();
        std::fs::copy(&p.path, dir.join(file)).map_err(|e| format!("{e}"))?;
    }
    package::sign_index(&dir, &key)?;
    for e in std::fs::read_dir(&dir)
        .map_err(|e| format!("{e}"))?
        .flatten()
    {
        let n = e.file_name().to_string_lossy().into_owned();
        files.push((format!("repo/{n}"), read(&e.path())?));
    }
    files.sort();
    Ok(files)
}

/// Lines of the session containing `what`.
fn lines<'a>(s: &'a Session, what: &str) -> Vec<&'a str> {
    super::m13::lines(s, what)
}

/// The kernel's line naming what started, or "" if none.
fn started(s: &Session) -> String {
    lines(s, "kernel: vros-base")
        .into_iter()
        .chain(lines(s, "kernel: the boot partition's base"))
        .next()
        .map(str::to_string)
        .unwrap_or_default()
}

/// A boot with the stick plugged once Command is open, typing `typed`.
fn with_stick(
    title: &str,
    image: &build::Image,
    typed: &[&str],
    checks: &dyn Fn(&Session) -> Vec<Check>,
) -> Result<(String, bool)> {
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec!["sleep:500".into(), plug_stick()],
    )];
    for (i, l) in typed.iter().enumerate() {
        let mut s = line_steps(l);
        if i == 0 {
            s[0].0 = has("fs: FAT32 on usb-storage");
        }
        steps.extend(s);
    }
    steps.push((settled("command open \"\""), quit()));
    let (session, at, n) = drive(image, steps, 300)?;
    let mut c = checks(&session);
    c.push(Check {
        name: "the boot reached every step",
        ok: at == n,
        detail: format!("{at} of {n} steps"),
    });
    let ok = c.iter().all(|c| c.ok);
    Ok((format!("\n{}", session_report(title, &session, &c)), ok))
}

/// A boot that never reaches the shell (QEMU ends when init cannot
/// start).
fn failing_boot(
    title: &str,
    image: &build::Image,
    checks: &dyn Fn(&Session) -> Vec<Check>,
) -> Result<(String, bool)> {
    let (session, _, _) = drive(image, Vec::new(), 60)?;
    let c = checks(&session);
    let ok = c.iter().all(|c| c.ok);
    Ok((format!("\n{}", session_report(title, &session, &c)), ok))
}

fn check(name: &'static str, ok: bool, detail: String) -> Check {
    Check { name, ok, detail }
}

pub fn run() -> Result<()> {
    let image = build::image(build::Kind::M14, None)?;
    println!(
        "M15 image (boot partition = generation 0): {}",
        image.summary()
    );
    let build_dir = root().join("build");
    let disk = build_dir.join("m15-volume.img");
    let stick = build_dir.join("m15-stick.img");
    let kills_only = std::env::var("VROS_M15_ONLY").as_deref() == Ok("kills");
    if !kills_only {
        volume::mkfs(&disk, Some(256))?;
    }
    let files = repositories()?;
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 160, b"STICK      ", &refs)?;
    qemu::keep_firmware_vars(!kills_only);
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb {
        stick: Some(stick.clone()),
    }));
    let result = if kills_only {
        kills(&image, &disk).map(|(r, ok)| {
            print_report("m15-report.txt", &r, ok);
            ok
        })
    } else {
        scenario(&image, &disk)
    };
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    qemu::fresh_firmware_vars();
    if result? {
        println!("M15 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M15 checks FAILED (reports in build/)".into())
    }
}

fn scenario(image: &build::Image, disk: &Path) -> Result<bool> {
    let mut report = format!(
        "VROS M15 (whole-system generations), 4 CPU(s) ({})\nimage sha256 {}\n",
        accel_label(),
        image.sha256
    );
    let mut all = true;
    let mut add = |(r, ok): (String, bool)| {
        report.push_str(&r);
        all &= ok;
        println!("{r}");
    };

    add(with_stick(
        "M15 boot 1: the boot partition's system installs vros-base 0.1.0",
        image,
        &[INSTALL, "vros approve"],
        &|s| {
            let plan = answer(s, INSTALL);
            let made = answer(s, "vros approve");
            vec![
                check(
                    "the plan adds vros-base 0.1.0 and hello 1.0.0",
                    plan.contains("+ vros-base 0.1.0") && plan.contains("+ hello 1.0.0"),
                    plan,
                ),
                check(
                    "approved, generation 1 is current and takes effect at the restart",
                    made.contains("generation 1 is current; restart to start it (vros-base boot partition -> 0.1.0)"),
                    made,
                ),
                check(
                    "this boot ran the boot partition's system",
                    started(s).is_empty()
                        && lines(s, "store: running the boot partition's system").len() == 1,
                    lines(s, "store: running").join(" / "),
                ),
            ]
        },
    )?);

    // Boot 2: the base from the store.
    let (two, ok2) = {
        let typed = ["vros exec hello", TO_02, "vros generations"];
        let mut steps: Vec<Step> = vec![(
            settled("command open"),
            vec!["sleep:500".into(), plug_stick()],
        )];
        let mut first = line_steps(typed[0]);
        first[0].0 = has("fs: FAT32 on usb-storage");
        steps.extend(first);
        for l in &typed[1..] {
            steps.extend(line_steps(l));
        }
        steps.push((settled("command open \"\""), quit()));
        let (s, at, n) = drive(image, steps, 300)?;
        let (desktop_ms, _) = super::metrics::boot_ms(&s);
        let hello = answer(&s, "vros exec hello");
        let up = answer(&s, TO_02);
        let gens = answer(&s, "vros generations");
        let boot_s = desktop_ms.map_or(f64::NAN, |m| m / 1000.0);
        let kvm = qemu::accelerated();
        let c = vec![
            check(
                "the bootloader starts generation 1's vros-base 0.1.0 from the store",
                lines(&s, "boot: generation 1: vros-base 0.1.0 from the store").len() == 1
                    && started(&s).contains("kernel: vros-base 0.1.0, generation 1"),
                format!(
                    "{} / {}",
                    lines(&s, "boot: generation 1").join(" / "),
                    started(&s)
                ),
            ),
            check(
                "hello runs from the store under it",
                hello.contains("hello 1.0.0 from the store (generation 1)"),
                hello,
            ),
            check(
                "the upgrade to 0.2.0 (nothing new to approve) makes generation 2 at once, for the restart",
                up.contains("~ vros-base 0.1.0 -> 0.2.0")
                    && up.contains(
                        "generation 2 is current; restart to start it (vros-base 0.1.0 -> 0.2.0)",
                    ),
                up,
            ),
            check(
                "vros generations says what runs now",
                gens.contains("(running now: generation 1, vros-base 0.1.0)"),
                gens,
            ),
            check(
                "boot to the first frame with the base from the store: within 1 s on KVM (reported under TCG)",
                if kvm {
                    boot_s <= 1.0
                } else {
                    boot_s.is_finite()
                },
                format!(
                    "{boot_s:.3} s ({})",
                    if kvm {
                        "target enforced"
                    } else {
                        "TCG, reported only"
                    }
                ),
            ),
            check(
                "the boot reached every step",
                at == n,
                format!("{at} of {n} steps"),
            ),
        ];
        let ok = c.iter().all(|c| c.ok);
        (
            format!(
                "\n{}",
                session_report("M15 boot 2: generation 1 from the store", &s, &c)
            ),
            ok,
        )
    };
    add((two, ok2));

    add(one_boot(
        "M15 boot 3: vros-base 0.2.0; roll back to generation 1",
        image,
        &["vros rollback"],
        &|s| {
            let r = answer(s, "vros rollback");
            vec![
                check(
                    "generation 2's vros-base 0.2.0 starts",
                    started(s).contains("kernel: vros-base 0.2.0, generation 2"),
                    started(s),
                ),
                check(
                    "vros rollback makes 1 current, for the restart",
                    r.contains("generation 1 is current (was 2); restart to start it (vros-base 0.2.0 -> 0.1.0)"),
                    r,
                ),
            ]
        },
    )?);
    for (n, typed) in [(4, vec![]), (5, vec!["vros rollback 2"])] {
        add(one_boot(
            &format!("M15 boot {n}: the rollback holds (vros-base 0.1.0)"),
            image,
            &typed,
            &|s| {
                let mut c = vec![check(
                    "generation 1's vros-base 0.1.0 starts",
                    started(s).contains("kernel: vros-base 0.1.0, generation 1"),
                    started(s),
                )];
                if !typed.is_empty() {
                    let r = answer(s, "vros rollback 2");
                    c.push(check(
                        "vros rollback 2 goes forward again",
                        r.contains("generation 2 is current (was 1)"),
                        r,
                    ));
                }
                c
            },
        )?);
    }
    add(with_stick(
        "M15 boot 6: vros-base 0.2.0; upgrade to 0.3.0 (its init cannot start)",
        image,
        &[BROKEN],
        &|s| {
            let up = answer(s, BROKEN);
            vec![
                check(
                    "generation 2's vros-base 0.2.0 starts again",
                    started(s).contains("kernel: vros-base 0.2.0, generation 2"),
                    started(s),
                ),
                check(
                    "the upgrade makes generation 3",
                    up.contains(
                        "generation 3 is current; restart to start it (vros-base 0.2.0 -> 0.3.0)",
                    ),
                    up,
                ),
            ]
        },
    )?);
    for (n, k) in [(7, 1), (8, 2)] {
        add(failing_boot(
            &format!("M15 boot {n}: vros-base 0.3.0 cannot start init ({k} of 2)"),
            image,
            &|s| {
                vec![check(
                    "the bootloader counts the start and starts generation 3; init cannot start",
                    lines(
                        s,
                        &format!("boot: generation 3: start {k} (not yet known to start well)"),
                    )
                    .len()
                        == 1
                        && started(s).contains("kernel: vros-base 0.3.0, generation 3")
                        && !lines(s, "cannot start init").is_empty(),
                    format!(
                        "{} / {} / {}",
                        lines(s, "boot: generation 3").join(" / "),
                        started(s),
                        lines(s, "cannot start init").join(" / ")
                    ),
                )]
            },
        )?);
    }
    let fell_back = |from: u32| {
        move |s: &Session| {
            let boot = lines(
                s,
                &format!("boot: generation {from} did not start twice; starting generation 2"),
            )
            .join(" / ");
            let store = lines(
                s,
                &format!("store: generation {from} did not start twice; back to generation 2"),
            )
            .join(" / ");
            vec![check(
                "after two failed starts the bootloader starts generation 2 and the store makes it current",
                !boot.is_empty()
                    && !store.is_empty()
                    && started(s).contains("kernel: vros-base 0.2.0, generation 2")
                    && !lines(
                        s,
                        &format!("kernel: the bootloader fell back from generation {from}"),
                    )
                    .is_empty(),
                format!("{boot} / {store} / {}", started(s)),
            )]
        }
    };
    add(with_stick(
        "M15 boot 9: back on generation 2; upgrade to 0.3.1 (its shell never becomes good)",
        image,
        &[NEVERGOOD],
        &|s| {
            let mut c = fell_back(3)(s);
            let up = answer(s, NEVERGOOD);
            c.push(check(
                "the upgrade makes generation 4",
                up.contains(
                    "generation 4 is current; restart to start it (vros-base 0.2.0 -> 0.3.1)",
                ),
                up,
            ));
            c
        },
    )?);
    for (n, k) in [(10, 1), (11, 2)] {
        add(one_boot(
            &format!(
                "M15 boot {n}: vros-base 0.3.1, the shell never reports a good start ({k} of 2)"
            ),
            image,
            &[],
            &|s| {
                vec![check(
                    "the bootloader counts the start of generation 4",
                    lines(
                        s,
                        &format!("boot: generation 4: start {k} (not yet known to start well)"),
                    )
                    .len()
                        == 1
                        && started(s).contains("kernel: vros-base 0.3.1, generation 4"),
                    format!(
                        "{} / {}",
                        lines(s, "boot: generation 4").join(" / "),
                        started(s)
                    ),
                )]
            },
        )?);
    }
    add(one_boot(
        "M15 boot 12: back on generation 2",
        image,
        &["vros generations"],
        &|s| {
            let mut c = fell_back(4)(s);
            let gens = answer(s, "vros generations");
            c.push(check(
                "vros generations: 2 current and good, running",
                gens.contains("2  current  hello@1.0.0 vros-base@0.2.0")
                    && gens.contains("(running now: generation 2, vros-base 0.2.0)"),
                gens,
            ));
            c
        },
    )?);

    // Boot 13: Space held at power-on; 0 in the menu.
    {
        // From the firmware's first line on, as a held key repeats: under
        // KVM the bootloader looks a few milliseconds after "BdsDxe:
        // loading", sooner than presses that wait for that line arrive.
        // Spaces in the menu itself are ignored.
        let mut spaces = Vec::new();
        for _ in 0..150 {
            spaces.push(super::qmp_keys(&["spc"], 15));
            spaces.push("sleep:15".to_string());
        }
        let steps: Vec<Step> = vec![
            (has("BdsDxe"), spaces),
            (
                has("VROS boot menu"),
                vec![
                    "sleep:300".into(),
                    super::qmp_keys(&["0"], 40),
                    "sleep:200".into(),
                    super::qmp_keys(&["ret"], 40),
                ],
            ),
        ];
        let mut steps = steps;
        steps.extend(line_steps("vros generations"));
        steps[2].0 = settled("command open \"\"");
        steps.push((settled("command open \"\""), quit()));
        let (s, at, n) = drive(image, steps, 300)?;
        let gens = answer(&s, "vros generations");
        let c = vec![
            check(
                "Space held shows the menu with every generation and 0",
                !lines(&s, "VROS boot menu").is_empty()
                    && !lines(&s, "   4  ").is_empty()
                    && !lines(&s, "   0  ").is_empty(),
                lines(&s, "boot partition").join(" / "),
            ),
            check(
                "0 starts the boot partition's system for this boot",
                !lines(&s, "boot: menu: starting generation 0").is_empty()
                    && started(&s).is_empty()
                    && gens.contains("(running now: the boot partition's system)")
                    && gens.contains("2  current"),
                format!("{} / {gens}", lines(&s, "boot: menu").join(" / ")),
            ),
            check(
                "the boot reached every step",
                at == n,
                format!("{at} of {n} steps"),
            ),
        ];
        let ok = c.iter().all(|c| c.ok);
        add((
            format!(
                "\n{}",
                session_report("M15 boot 13: the boot menu, generation 0", &s, &c)
            ),
            ok,
        ));
    }
    add(one_boot(
        "M15 boot 14: the next start is generation 2 again",
        image,
        &[],
        &|s| {
            vec![check(
                "generation 2's vros-base 0.2.0 starts",
                started(s).contains("kernel: vros-base 0.2.0, generation 2"),
                started(s),
            )]
        },
    )?);

    // Boot 15: one changed byte in the stored base package.
    let (_, lock) = volume_state(disk)?;
    let base = lock
        .get("vros-base")
        .ok_or("generation 2 has no vros-base")?;
    let names = ["store", &base.entry(), "package.vpkg"];
    let file = volume::read_file(disk, &names)?;
    let at = (file.len() - 100) as u64;
    let byte = file[at as usize];
    volume::patch_file(disk, &names, at, &[byte ^ 1])?;
    let tampered = one_boot(
        "M15 boot 15: one byte of the stored vros-base changed",
        image,
        &[],
        &|s| {
            let why = lines(s, "does not match its lock").join(" / ");
            vec![check(
                "the bootloader refuses it and starts the boot partition's system, saying why",
                why.contains("generation 2: vros-base 0.2.0 does not match its lock")
                    && why.contains("starting the boot partition's system")
                    && started(s).is_empty(),
                why,
            )]
        },
    );
    volume::patch_file(disk, &names, at, &[byte])?;
    add(tampered?);

    let (k, ok) = kills(image, disk)?;
    add((k, ok));
    print_report("m15-report.txt", &report, all);
    Ok(all)
}

/// 30 boots (`VROS_M15_KILLS`), each killed during a base change; after
/// each the volume holds the old or the new generation, complete, and
/// the next boot starts it.
fn kills(image: &build::Image, disk: &Path) -> Result<(String, bool)> {
    let count: usize = std::env::var("VROS_M15_KILLS")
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
    let base_of = |lock: &vros_pkg::Lock| {
        lock.get("vros-base")
            .map_or_else(|| "boot partition".to_string(), |p| p.version.clone())
    };
    let (mut old, mut old_lock) = volume_state(disk)?;
    let mut rows = Vec::new();
    let mut ok = true;
    let (mut olds, mut news) = (0, 0);
    for i in 1..=count {
        let next = highest(disk) + 1;
        let to = if base_of(&old_lock) == "0.2.0" {
            "0.1"
        } else {
            "0.2"
        };
        let line = format!("vros install vros-base@{to}");
        let delay = if i % 3 == 0 {
            random(2500)
        } else {
            random(1300)
        };
        let steps: Vec<Step> = vec![
            (
                settled("command open"),
                vec!["sleep:500".into(), plug_stick()],
            ),
            (has("fs: FAT32 on usb-storage"), {
                let mut k = super::m13::command(&line);
                k.push(format!("sleep:{delay}"));
                k.push("{\"execute\":\"quit\"}".into());
                k
            }),
        ];
        let (session, at, n) = drive(image, steps, 180)?;
        // This boot started what the last one left current.
        let want = format!("kernel: vros-base {}, generation {old}", base_of(&old_lock));
        let started_ok = started(&session).contains(&want);
        let refused = answer(&session, &line);
        let (fsck_text, clean) = volume::fsck(disk)?;
        let row = match volume_state(disk) {
            _ if !started_ok => {
                ok = false;
                format!(
                    "kill {i:>2}: FAIL: started \"{}\", expected \"{want}\"",
                    started(&session)
                )
            }
            _ if refused.contains(" refused:") => {
                ok = false;
                format!("kill {i:>2}: {line}: FAIL: {refused}")
            }
            Ok((now, lock)) if clean && (now == old || now == next) => {
                let new = now != old;
                if new {
                    news += 1;
                } else {
                    olds += 1;
                }
                let r = format!(
                    "kill {i:>2}: {line}, killed {delay} ms after Enter: generation {now} ({}, vros-base {}), complete; started {}",
                    if new { "new" } else { "old" },
                    base_of(&lock),
                    want.trim_start_matches("kernel: ")
                );
                old = now;
                old_lock = lock;
                r
            }
            Ok((now, _)) => {
                ok = false;
                format!(
                    "kill {i:>2}: {line}: FAIL: generation {now}, expected {old} or {next} (clean: {clean}) {fsck_text}"
                )
            }
            Err(e) => {
                ok = false;
                format!("kill {i:>2}: {line}: FAIL: {e} (clean: {clean})")
            }
        };
        let row = if at < n {
            format!("{row} [{at} of {n} steps]")
        } else {
            row
        };
        println!("m15: {row}");
        rows.push(row);
        if !ok {
            break;
        }
    }
    // The last change's generation starts too.
    if ok {
        let (s, _, _) = drive(image, vec![(settled("command open \"\""), quit())], 120)?;
        let want = format!("kernel: vros-base {}, generation {old}", base_of(&old_lock));
        let r = if started(&s).contains(&want) {
            format!(
                "after the last kill: started {}",
                want.trim_start_matches("kernel: ")
            )
        } else {
            ok = false;
            format!(
                "after the last kill: FAIL: started \"{}\", expected \"{want}\"",
                started(&s)
            )
        };
        println!("m15: {r}");
        rows.push(r);
    }
    let mut report = format!(
        "\nM15 kills (seed {first_seed:#x}): {count} boots killed during vros install vros-base@0.1 / @0.2; {olds} old, {news} new generation\n"
    );
    for r in &rows {
        report.push_str(&format!("  {r}\n"));
    }
    report.push_str(&format!(
        "[{}] every kill leaves the old or the new generation, complete, and the next boot starts it: {} of {count}\n",
        if ok { "PASS" } else { "FAIL" },
        olds + news
    ));
    Ok((report, ok))
}
