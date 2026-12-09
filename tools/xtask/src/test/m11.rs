//! `cargo xtask test --m11`: the M11 exit criterion (docs/plans/M11.md
//! step 7).

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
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

/// The stick's file: 4 MiB of bytes from a fixed generator.
fn stick_file() -> Vec<u8> {
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..4 << 20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M11, None)?;
    println!("M11 image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("m11-volume.img");
    let stick = build_dir.join("m11-stick.img");
    volume::mkfs(&disk, Some(64))?;
    let data = stick_file();
    volume::fat_media(&stick, 64, b"STICK      ", &[("data.bin", data.clone())])?;
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb {
        stick: Some(stick.clone()),
    }));
    let only = std::env::var("VROS_M11_ONLY").unwrap_or_default();
    let input = if only.is_empty() || only == "input" {
        super::m6_exit_check(&image, 4, bless, 2)
    } else {
        Ok(true)
    };
    let storage = if only.is_empty() || only == "storage" {
        storage(&image, &disk, &data)
    } else {
        Ok(true)
    };
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    if input? & storage? {
        println!("M11 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M11 checks FAILED (reports in build/)".into())
    }
}

const COPY_TARGET: &str = "/volume/data.bin";

/// Typed one key at a time (40 ms hold, 120 ms apart), like the M6 scenario.
fn typed(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in text.chars() {
        out.push(super::qmp_keys(&[&super::qcode(c)], 40));
        out.push("sleep:120".into());
    }
    out
}

/// Plugs the stick in, browses it from the Command surface, copies its
/// file to the volume with a typed `vros copy`, unplugs it, then checks
/// the copy on the host.
fn storage(image: &build::Image, disk: &std::path::Path, data: &[u8]) -> Result<bool> {
    const STEPS: usize = 9;
    let mut step = 0;
    let mut listing = String::new();
    let copy = format!("vros copy /media/stick/data.bin {COPY_TARGET}");
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(240),
        &mut |line: &str| {
            let settled = |what: &str| line.contains("shell: settled") && line.contains(what);
            let acts: Vec<String> = match step {
            0 if settled("command closed") => vec![
                "sleep:2000".into(),
                "{\"execute\":\"device_add\",\"arguments\":{\"driver\":\"usb-storage\",\"bus\":\"xhci.0\",\"port\":\"2\",\"drive\":\"stick\",\"id\":\"stick\"}}".into(),
            ],
            1 if line.contains("fs: FAT32 on usb-storage") => {
                vec!["sleep:1000".into(), super::qmp_keys(&["meta_l", "spc"], 80)]
            }
            2 if settled("command open \"\"") => typed("/media/"),
            3 if settled("command open \"/media/\"") && line.contains("\"/media/stick/\"") => {
                typed("stick/")
            }
            4 if settled("command open \"/media/stick/\"") && line.contains("data.bin") => {
                listing = line.to_string();
                vec![super::qmp_keys(&["esc"], 80)]
            }
            5 if settled("command closed") => vec![super::qmp_keys(&["meta_l", "spc"], 80)],
            6 if settled("command open \"\"") => {
                let mut keys = typed(&copy);
                keys.push(super::qmp_keys(&["ret"], 40));
                keys
            }
            7 if line.contains("shell: command: vros copy")
                || line.contains("shell: command failed: vros copy") =>
            {
                vec![
                    "sleep:3000".into(),
                    "{\"execute\":\"device_del\",\"arguments\":{\"id\":\"stick\"}}".into(),
                ]
            }
            8 if line.contains("fs: media/") && line.contains("removed") => {
                vec!["sleep:3000".into(), "{\"execute\":\"quit\"}".into()]
            }
            _ => return Vec::new(),
        };
            step += 1;
            acts
        },
    )?;
    let mut checks = Vec::new();
    let found = |s: &str| lines(&session, s).first().map(|l| l.to_string());
    checks.push(Check {
        name: "the plugged stick is found by usb-xhci and usb-storage",
        ok: found("usb-storage@").is_some(),
        detail: lines(&session, "usb-storage@").join(" | "),
    });
    checks.push(Check {
        name: "fs mounts its FAT32 volume as media/stick",
        ok: found("media/stick").is_some(),
        detail: found("fs: FAT32 on").unwrap_or_else(|| "no fs: FAT32 line".into()),
    });
    checks.push(Check {
        name: "the Command surface lists /media/stick/data.bin (4.0 MiB)",
        ok: listing.contains("\"/media/stick/data.bin\""),
        detail: if listing.is_empty() {
            "no listing seen".into()
        } else {
            listing.clone()
        },
    });
    let copied = found("shell: command: vros copy");
    checks.push(Check {
        name: "a typed `vros copy` copies it to the volume",
        ok: copied.is_some(),
        detail: copied
            .or_else(|| found("command failed: vros copy"))
            .unwrap_or_else(|| "no copy command seen".into()),
    });
    checks.push(Check {
        name: "device_del while idle: removed without errors",
        ok: found("fs: media/stick removed (its device left)").is_some(),
        detail: [found("left"), found("gone"), found("fs: media/")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" | "),
    });
    let errors: Vec<&str> = session
        .lines
        .iter()
        .map(|(_, l)| l.trim())
        .filter(|l| {
            ["usb-xhci", "usb-storage", "fs:", "devmgr:"]
                .iter()
                .any(|p| l.starts_with(p))
                && ["error", "failed", "cannot", "faulted", "panicked", "(lost)"]
                    .iter()
                    .any(|w| l.contains(w))
        })
        .collect();
    checks.push(Check {
        name: "no errors from usb-xhci, usb-storage, fs or devmgr",
        ok: errors.is_empty(),
        detail: if errors.is_empty() {
            "none".into()
        } else {
            errors.join(" | ")
        },
    });
    checks.push(Check {
        name: "the scenario ends (QMP quit) within the timeout",
        ok: session.failure.is_none() && step == STEPS,
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.1} s, reached step {step} of {STEPS}", session.elapsed)),
    });
    let target: Vec<&str> = COPY_TARGET
        .trim_start_matches("/volume/")
        .split('/')
        .collect();
    let (ok, detail) = match volume::read_file(disk, &target) {
        Ok(copy) => {
            let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
            let want = hex(&vros_blake3::hash(data)[..16]);
            let got = hex(&vros_blake3::hash(&copy)[..16]);
            (
                copy.len() == data.len() && want == got,
                format!("{} bytes, BLAKE3 {} (stick file {})", copy.len(), got, want),
            )
        }
        Err(e) => (
            false,
            format!("cannot read {COPY_TARGET} from the volume image: {e}"),
        ),
    };
    checks.push(Check {
        name: "the copy on the volume image equals the stick's file (host check)",
        ok,
        detail,
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M11 USB storage ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("m11-storage-report.txt", &report, ok);
    Ok(ok)
}
