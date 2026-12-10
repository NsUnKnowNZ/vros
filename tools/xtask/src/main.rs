//! `cargo xtask`: builds the VROS disk image and runs it in QEMU.
//!
//! Runs the same way on Windows and Linux (ROADMAP.md, test infrastructure).
//!
//! ```text
//! cargo xtask build [--test|--suite|--std|--m3]  build build/vros.img (or vros-test.img, ...)
//! cargo xtask run                build and boot in a QEMU window
//! cargo xtask test [--bless | --std]     the exit tests: M1 boot test, then the test suite on 1 and 4 CPUs
//! cargo xtask test --std         only the std checks
//! cargo xtask test --all         every exit test (M1-M13) and the metrics run, one report (build/acceptance.txt)
//! cargo xtask test --m3          the M3 exit criterion (crate test suites, 64 threads) on 1 and 4 CPUs
//! cargo xtask repro              build twice from clean target dirs and compare images
//! cargo xtask lint               unsafe-code gate + clippy on every target
//! cargo xtask sysroot            prepare the patched std sources (target/vros-std)
//! cargo xtask theme-check [DIR]  validate a theme (default system/themes/graphite; DESIGN.md §9.4)
//! cargo xtask soak [--hours H | --minutes M]  the M13 soak (default 3 hours)
//! cargo xtask package <dir>...   build a package (packages/<name>) into build/packages
//! cargo xtask package-base      build the base system package (system/base.toml) into build/packages
//! cargo xtask roots <pem>        the trusted roots of web and play (ui/fetch/roots.bin) from Mozilla's list as PEM
//! cargo xtask sign-index <dir> [--key F]  write index.toml + index.sig for the packages in <dir>
//! cargo xtask serve <dir> [--port N]  plain HTTP for a package repository
//! ```
#![forbid(unsafe_code)]

mod build;
mod crates;
mod disk;
mod fuzz;
mod image;
mod keys;
mod lint;
mod media;
mod package;
mod qemu;
mod roots;
mod screen;
mod sysroot;
mod test;
mod vnc;
mod volume;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Result type for xtask commands: errors are human-readable messages.
pub type Result<T> = std::result::Result<T, String>;

/// Workspace root (the directory holding the top-level Cargo.toml).
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// `cargo xtask shell-host [--scale S] [--size WxH]`: the shell in a
/// window on this machine (`platform-host`).
fn shell_host() -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = std::process::Command::new(cargo)
        .current_dir(root())
        .args(["run", "--release", "--locked", "-p", "shell-host", "--"])
        .args(std::env::args().skip(2))
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("shell-host failed".into())
    }
}

/// `cargo xtask theme-check [DIR]`: applies the rules of DESIGN.md §9.4
/// and §10 to the theme package in `DIR` (the same check as `vros theme
/// check`).
fn theme_check(dir: Option<String>) -> Result<()> {
    let dir = dir.map_or_else(|| root().join("system/themes/graphite"), PathBuf::from);
    let package = vros_theme::Package::read_dir(&dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let checked = vros_theme::check(&package);
    for f in &checked.found {
        println!("theme-check: {f}");
    }
    for p in &checked.problems {
        println!("theme-check: {p}");
    }
    if checked.passes() {
        println!("theme-check: {} passes", dir.display());
        Ok(())
    } else {
        Err(format!(
            "{} problem(s) in {}",
            checked.problems.len(),
            dir.display()
        ))
    }
}

fn main() -> ExitCode {
    if std::env::var_os(build::WRAPPER_ENV).is_some() {
        return build::rustc_wrapper();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let result = match args.first().map(String::as_str) {
        Some("build") => {
            let kind = if flag("--test") {
                build::Kind::Test
            } else if flag("--suite") {
                build::Kind::Suite
            } else if flag("--std") {
                build::Kind::Std
            } else if flag("--m3") {
                build::Kind::Exit
            } else if flag("--m4") {
                build::Kind::M4
            } else if flag("--m5") {
                build::Kind::M5
            } else if flag("--m6") {
                build::Kind::M6
            } else if flag("--m7") {
                build::Kind::M7
            } else if flag("--m8") {
                build::Kind::M8Stress
            } else if flag("--m8-crash") {
                build::Kind::M8Crash
            } else if flag("--m9") {
                build::Kind::M9
            } else if flag("--m10") {
                build::Kind::M10
            } else if flag("--m11") {
                build::Kind::M11
            } else if flag("--m12") {
                build::Kind::M12
            } else if flag("--m13") {
                build::Kind::M13
            } else if flag("--m14") {
                build::Kind::M14
            } else {
                build::Kind::Normal
            };
            build::image(kind, None).map(|img| println!("{}", img.summary()))
        }
        Some("run") => build::image(build::Kind::Normal, None).and_then(|img| {
            let disk = volume::interactive()?;
            // The everyday apps come with the system: the store installs
            // them at its start (docs/plans/apps-friendly.md).
            if !flag("--no-apps") && volume::bundle(&disk, &package::bundled()?)? {
                println!(
                    "apps: {} are on the volume; VROS installs them as it starts",
                    package::APPS.join(", ")
                );
            }
            qemu::set_disks(vec![disk]);
            // `--size WxH`: the size the window (the display VROS sees)
            // starts at; 1920x1080 without it.
            if let Some(at) = args.iter().position(|a| a == "--size") {
                let size = args
                    .get(at + 1)
                    .and_then(|v| v.split_once('x'))
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h): &(u32, u32)| {
                        (640..=7680).contains(&w) && (480..=4320).contains(&h)
                    })
                    .ok_or("usage: cargo xtask run --size WxH (such as 2560x1440)")?;
                qemu::set_resolution(Some(size));
            }
            if flag("--apps") {
                let stick = package::apps_stick()?;
                qemu::set_usb(Some(qemu::Usb { stick: Some(stick) }));
                println!(
                    "apps: a USB stick with them is attached; in VROS run\n  \
                     vros install {} --from /media/stick/repo --unsigned\n  \
                     vros approve\n(once: they stay on the volume, build/volume.img)",
                    package::APPS.join(" ")
                );
            }
            qemu::run_interactive(&img.path)
        }),
        Some("soak") => test::soak(&args),
        Some("mkfs") => match args.get(1) {
            Some(path) => {
                let mib = args
                    .iter()
                    .position(|a| a == "--size")
                    .and_then(|i| args.get(i + 1))
                    .and_then(|s| s.parse().ok());
                volume::mkfs(Path::new(path), mib)
            }
            None => Err("usage: cargo xtask mkfs <file> [--size MiB]".into()),
        },
        Some("fsck") => match args.get(1) {
            Some(path) => volume::fsck(Path::new(path)).and_then(|(text, clean)| {
                println!("{text}");
                if clean {
                    Ok(())
                } else {
                    Err("the volume has problems".into())
                }
            }),
            None => Err("usage: cargo xtask fsck <file>".into()),
        },
        Some("test") if flag("--all") => test::run_all(),
        Some("test") if flag("--std") => test::run_std(),
        Some("test") if flag("--default") => test::run_default(),
        Some("test") if flag("--metrics") => test::run_metrics(),
        Some("test") if flag("--m3") => test::run_m3(),
        Some("test") if flag("--m4") => test::run_m4(),
        Some("test") if flag("--m5") => test::run_m5(flag("--bless")),
        Some("test") if flag("--m6") => test::run_m6(flag("--bless")),
        Some("test") if flag("--m7") => test::run_m7(flag("--bless")),
        Some("test") if flag("--m8") => test::run_m8(),
        Some("test") if flag("--m9") => test::run_m9(),
        Some("test") if flag("--m10") => test::run_m10(),
        Some("test") if flag("--m11") => test::run_m11(flag("--bless")),
        Some("test") if flag("--m12") => test::run_m12(flag("--bless")),
        Some("test") if flag("--m13") => test::run_m13(flag("--bless")),
        Some("test") if flag("--m14") => test::run_m14(),
        Some("test") if flag("--m15") => test::run_m15(),
        Some("test") if flag("--m16") => test::run_m16(),
        Some("test") if flag("--apps") => test::run_apps(),
        Some("test") if flag("--browser") => test::run_browser(flag("--bless")),
        Some("test") if flag("--m17") => test::run_m17(flag("--bless")),
        Some("test") if flag("--m18") => test::run_m18(flag("--bless")),
        Some("test") if flag("--random") => test::run_random(&args),
        Some("test") => test::run(flag("--bless")),
        Some("repro") => build::repro(),
        Some("lint") => lint::run(),
        Some("package") => package::package_cmd(&args[1..]),
        Some("package-base") => package::package_base_cmd(&args[1..]),
        Some("sign-index") => package::sign_index_cmd(&args[1..]),
        Some("serve") => package::serve_cmd(&args[1..]),
        Some("roots") => roots::run(&args[1..]),
        Some("fuzz") => fuzz::run(&args[1..]),
        Some("media-check") => media::run(&args[1..]),
        Some("shell-host") => shell_host(),
        Some("theme-check") => theme_check(std::env::args().nth(2)),
        Some("sysroot") => sysroot::prepare().map(|_| ()),
        _ => {
            println!(
                "usage: cargo xtask <build [--test | --suite | --std | --m3 | --m4 | --m5 | --m6 | --m7 | --m8 | --m8-crash | --m9 | --m10] | run | mkfs <file> [--size MiB] | fsck <file> | test [--bless | --std | --m3 | --m4 | --m5 | --m6 | --m7 | --m8 | --m9 | --m10] | repro | lint | sysroot | theme-check [DIR] | package <dir>... | sign-index <dir> [--key F] | serve <dir> [--port N] | fuzz [TARGET...] [--seconds N] [--seed S] [--replay FILE] [--list] | media-check [--bless] [--made FIRST LAST] [--frames N] [--keep SEED...] | shell-host [--scale S] [--size WxH]>"
            );
            Ok(())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: error: {e}");
            ExitCode::FAILURE
        }
    }
}
