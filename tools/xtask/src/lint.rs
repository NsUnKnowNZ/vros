//! `cargo xtask lint`: the unsafe-code gate (ARCHITECTURE.md §3.2) and clippy.
//!
//! Every crate must either carry `#![forbid(unsafe_code)]` or be listed in
//! `unsafe-allowlist.toml` with a budget for the number of source lines that
//! contain the `unsafe` keyword. Counts are printed for docs/PROGRESS.md.

use crate::{Result, root};
use std::path::Path;
use std::process::Command;

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
}

/// (lines containing `unsafe` outside comments, total non-blank lines)
pub fn count(crate_dir: &Path) -> (usize, usize) {
    count_in(&crate_dir.join("src"))
}

/// As [`count`], for every `.rs` file under `dir`.
fn count_in(dir: &Path) -> (usize, usize) {
    let mut files = Vec::new();
    rust_files(dir, &mut files);
    let (mut unsafe_lines, mut total) = (0, 0);
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for line in text.lines() {
            // Drop comments and string literals (crudely: text between quotes).
            let code: String = line
                .split("//")
                .next()
                .unwrap_or("")
                .split('"')
                .step_by(2)
                .collect::<Vec<_>>()
                .join(" ");
            if !line.trim().is_empty() {
                total += 1;
            }
            let has_keyword = code
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| word == "unsafe");
            if has_keyword
                && !code.contains("forbid(unsafe_code)")
                && !code.contains("deny(unsafe_code)")
            {
                unsafe_lines += 1;
            }
        }
    }
    (unsafe_lines, total)
}

fn allowlist() -> Vec<(String, usize)> {
    let text = std::fs::read_to_string(root().join("unsafe-allowlist.toml")).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            let (key, value) = line.split_once('=')?;
            Some((
                key.trim().trim_matches('"').to_string(),
                value.trim().parse().ok()?,
            ))
        })
        .collect()
}

fn members() -> Vec<String> {
    let text = std::fs::read_to_string(root().join("Cargo.toml")).unwrap_or_default();
    let block = text
        .split("members = [")
        .nth(1)
        .and_then(|s| s.split(']').next())
        .unwrap_or("");
    block
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn unsafe_gate() -> Result<()> {
    let allow = allowlist();
    let mut errors = Vec::new();
    println!(
        "{:<16} {:>8} {:>8} {:>8}",
        "crate", "unsafe", "budget", "lines"
    );
    for member in members() {
        let dir = root().join(&member);
        let (unsafe_lines, total) = count(&dir);
        let budget = allow.iter().find(|(k, _)| *k == member).map(|(_, v)| *v);
        let entry = ["src/lib.rs", "src/main.rs"]
            .iter()
            .map(|f| dir.join(f))
            .find(|p| p.exists());
        let forbids = entry
            .and_then(|p| std::fs::read_to_string(p).ok())
            .is_some_and(|t| t.contains("#![forbid(unsafe_code)]"));
        println!(
            "{member:<16} {unsafe_lines:>8} {:>8} {total:>8}",
            budget.map_or("forbid".into(), |b| b.to_string())
        );
        match budget {
            None if !forbids => errors.push(format!(
                "{member}: not in unsafe-allowlist.toml and lacks #![forbid(unsafe_code)]"
            )),
            None if unsafe_lines > 0 => errors.push(format!(
                "{member}: forbids unsafe but has {unsafe_lines} unsafe lines"
            )),
            Some(b) if unsafe_lines > b => errors.push(format!(
                "{member}: {unsafe_lines} unsafe lines exceed the budget of {b}"
            )),
            _ => {}
        }
    }
    // The std patch series is not a crate, but its new files carry
    // `unsafe` where std's internal interfaces require it (ARCHITECTURE.md
    // §3.1), so it has a budget too.
    let patches = "tools/std-patches";
    let (unsafe_lines, total) = count_in(&root().join(patches).join("files"));
    let budget = allow.iter().find(|(k, _)| k == patches).map(|(_, v)| *v);
    println!(
        "{patches:<16} {unsafe_lines:>8} {:>8} {total:>8}",
        budget.map_or("none".into(), |b| b.to_string())
    );
    if budget.is_none_or(|b| unsafe_lines > b) {
        errors.push(format!(
            "{patches}: {unsafe_lines} unsafe lines exceed its budget in unsafe-allowlist.toml"
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn clippy() -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let user_target = root().join("targets").join("x86_64-unknown-vros.json");
    let user_target = user_target.to_string_lossy().into_owned();
    let runs: [(&[&str], &str, &[&str]); 4] = [
        (&["vros-boot"], "x86_64-unknown-uefi", &[]),
        (&["vros-kernel", "vros-keel"], "x86_64-unknown-none", &[]),
        (
            &[
                "init",
                "suite",
                "runner",
                "supervisor",
                "devmgr",
                "m4check",
                "blk-virtio",
                "net-virtio",
                "net",
                "audio-hda",
                "audio",
                "usb-xhci",
                "usb-hid",
                "usb-storage",
                "vros-usb",
                "input-virtio",
                "input-ps2",
                "input",
                "display",
                "m5check",
                "m6check",
                "term",
                "shell",
                "vros",
                "vros-inspect",
                "monitor",
                "settings",
                "hog",
                "platform-vros",
                "vros-block",
                "vros-rt",
                "vros-virtio",
            ],
            &user_target,
            &[
                "-Zbuild-std=core,alloc",
                "-Zbuild-std-features=compiler-builtins-mem",
                "-Zjson-target-spec",
            ],
        ),
        (
            &[
                "xtask",
                "vros-abi",
                "vros-bootinfo",
                "vros-elf",
                "vros-acpi",
                "vros-blake3",
                "vros-chacha20",
                "vros-archive",
                "vros-manifest",
                "vros-input",
                "vros-hid",
                "vros-edid",
                "vros-qoi",
                "vros-svg",
                "vros-theme",
                "vros-pkg",
                "vros-keymap",
                "vros-command",
                "vros-vrfs",
                "vros-fat",
                "vros-editor",
                "vros-html",
                "vros-css",
                "vros-layout",
                "vros-tls",
                "vros-codec",
                "vros-vp9",
                "vros-media",
                // The desktop build of the browser (the same three are
                // checked for VROS below).
                "vros-fetch",
                "vros-app",
                "web",
            ],
            "",
            &[],
        ),
    ];
    let library = crate::sysroot::prepare()?;
    let std_run: (&[&str], &str, &[&str]) = (
        &[
            "stdcheck",
            "fs",
            "m3exit",
            "mkfs",
            "m8check",
            "m9check",
            "theme",
            "store",
            "hello",
            "notes",
            "vros-app",
            "vros-fetch",
            "edit",
            "files",
            "tools",
            "view",
            "web",
        ],
        &user_target,
        &[
            "-Zbuild-std=std,panic_abort",
            "-Zbuild-std-features=compiler-builtins-mem",
            "-Zjson-target-spec",
        ],
    );
    let std_dir = crate::build::std_target_dir(&root().join("target"))?;
    for (packages, target, extra) in runs.into_iter().chain([std_run]) {
        let mut cmd = Command::new(&cargo);
        cmd.current_dir(root())
            .env(crate::sysroot::SRC_ROOT_ENV, &library)
            .args(["clippy", "--release", "--locked"]);
        if packages[0] == "stdcheck" {
            cmd.arg("--target-dir").arg(&std_dir);
        }
        for p in packages {
            cmd.args(["-p", p]);
        }
        if !target.is_empty() {
            cmd.args(["--target", target]);
        }
        cmd.args(extra).args(["--", "-D", "warnings"]);
        let status = cmd
            .status()
            .map_err(|e| format!("cannot run clippy: {e}"))?;
        if !status.success() {
            return Err(format!("clippy failed for {}", packages.join(", ")));
        }
    }
    Ok(())
}

/// Crates that go into VROS images (bootloader, kernel, programs).
const IMAGE_CRATES: [&str; 47] = [
    "vros-boot",
    "vros-kernel",
    "vros-keel",
    "init",
    "suite",
    "runner",
    "stdcheck",
    "m3exit",
    "fs",
    "supervisor",
    "devmgr",
    "m4check",
    "blk-virtio",
    "net-virtio",
    "net",
    "audio-hda",
    "audio",
    "usb-xhci",
    "usb-hid",
    "usb-storage",
    "vros-usb",
    "vros-hid",
    "vros-edid",
    "vros-qoi",
    "vros-svg",
    "vros-pkg",
    "store",
    "input-virtio",
    "input-ps2",
    "input",
    "display",
    "m5check",
    "m6check",
    "term",
    "shell",
    "vros",
    "vros-inspect",
    "vros-command",
    "monitor",
    "settings",
    "hog",
    "platform-vros",
    "mkfs",
    "m8check",
    "m9check",
    "theme",
    "vros-theme",
];

/// Crates for the development machine only (docs/plans/M5.md step 9).
const HOST_ONLY: [&str; 5] = [
    "platform-host",
    "shell-host",
    "winit",
    "softbuffer",
    "xtask",
];

/// The package apps, and the crates only they use. They also build for
/// a normal desktop, where their window is winit's (`vros-app`'s desktop
/// back end): so their rule is about the VROS target alone.
const PACKAGE_CRATES: [&str; 9] = [
    "hello",
    "notes",
    "edit",
    "files",
    "tools",
    "view",
    "web",
    "vros-app",
    "vros-fetch",
];

/// The host-only crates in what `cargo tree` lists with these arguments.
fn host_only_in(target: &[&str], crates: &[&str]) -> Result<Vec<String>> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut args = vec!["tree", "--locked"];
    args.extend(target);
    args.extend(["-e", "normal,build", "--prefix", "none", "--format", "{p}"]);
    for c in crates {
        args.extend(["-p", c]);
    }
    let out = Command::new(cargo)
        .current_dir(root())
        .args(&args)
        .output()
        .map_err(|e| format!("cannot run cargo tree: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo tree failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found: Vec<String> = text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|name| HOST_ONLY.contains(name))
        .map(str::to_string)
        .collect();
    found.sort_unstable();
    found.dedup();
    Ok(found)
}

/// No image crate depends, on any target, on a host-only crate; no
/// package app does when built for VROS.
fn dependency_tree() -> Result<()> {
    let found = host_only_in(&["--target", "all"], &IMAGE_CRATES)?;
    if !found.is_empty() {
        return Err(format!(
            "host-only crates in an image crate's dependency tree: {}",
            found.join(", ")
        ));
    }
    let user_target = root().join("targets").join("x86_64-unknown-vros.json");
    let user_target = user_target
        .to_str()
        .ok_or("the target file's path is not UTF-8")?
        .to_string();
    let found = host_only_in(
        &["--target", &user_target, "-Zjson-target-spec"],
        &PACKAGE_CRATES,
    )?;
    if !found.is_empty() {
        return Err(format!(
            "host-only crates in a package app's dependency tree for VROS: {}",
            found.join(", ")
        ));
    }
    Ok(())
}

/// Host-side unit tests of the shared crates that have them.
fn host_tests() -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root())
        .args([
            "test",
            "--release",
            "--locked",
            "-p",
            "vros-blake3",
            "-p",
            "vros-chacha20",
            "-p",
            "vros-abi",
            "-p",
            "vros-archive",
            "-p",
            "vros-acpi",
            "-p",
            "vros-manifest",
            "-p",
            "vros-input",
            "-p",
            "vros-hid",
            "-p",
            "vros-edid",
            "-p",
            "vros-qoi",
            "-p",
            "vros-svg",
            "-p",
            "vros-theme",
            "-p",
            "vros-pkg",
            "-p",
            "vros-keymap",
            "-p",
            "vros-tokens",
            "-p",
            "vros-text",
            "-p",
            "vros-ui",
            "-p",
            "vros-shell",
            "-p",
            "vros-password",
            "-p",
            "vros-term",
            "-p",
            "vros-command",
            "-p",
            "vros-vrfs",
            "-p",
            "vros-editor",
            "-p",
            "vros-html",
            "-p",
            "vros-css",
            "-p",
            "vros-layout",
            "-p",
            "vros-tls",
            "-p",
            "vros-codec",
            "-p",
            "vros-fetch",
            "-p",
            "vros-fat",
            "-p",
            "vros-vp9",
            "-p",
            "vros-media",
            "-p",
            "shell-host",
            "--features",
            "vros-archive/alloc",
            // With the stream writer, so that its tests run too.
            "--features",
            "vros-vp9/generate",
        ])
        .status()
        .map_err(|e| format!("cannot run cargo test: {e}"))?;
    if !status.success() {
        return Err("host unit tests failed".into());
    }
    Ok(())
}

/// Runs the checks.
pub fn run() -> Result<()> {
    unsafe_gate()?;
    println!("unsafe gate: OK");
    dependency_tree()?;
    println!("dependency tree: OK");
    clippy()?;
    println!("clippy: OK");
    crate::keys::check()?;
    println!("app keys: OK");
    host_tests()?;
    println!("host tests: OK");
    Ok(())
}
