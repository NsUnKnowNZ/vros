//! The M3 exit criterion's crate test suites (ROADMAP.md M3): the unit and
//! integration tests of four crates, built unmodified for
//! `x86_64-unknown-vros` with libtest's panic=abort mode
//! (`-Zpanic-abort-tests`, which runs each test as a child process).
//!
//! * Sources: `serde_json`, `hashbrown` and `crossbeam-channel` are the
//!   crates.io packages (cargo checks them against the index). `regex`
//!   comes from its git tag, checked against the tag's commit, because its
//!   package leaves out `tests/fuzz`, without which its tests do not build.
//! * Versions: each suite builds with `--locked` from the lockfile in
//!   `tools/crate-tests/locks/` (first taken from the crates.io package;
//!   `VROS_RELOCK=1` lets cargo update them, for a version bump or a
//!   changed port).
//! * Test-only dependencies that do not know VROS get small ports
//!   (`tools/crate-tests/ports/<crate>-<version>/edits.txt`, applied to a
//!   copy of the crates.io source and used through `[patch.crates-io]`).

use crate::build::{
    STD_BUILD_FLAGS, cargo_home, reproducible_flags, user_link_script, user_target, wrapper,
};
use crate::sysroot::{self, apply, files_under, parse_edits, read, write};
use crate::{Result, root};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A crate whose tests are part of the exit criterion.
pub struct Suite {
    pub name: &'static str,
    pub version: &'static str,
    /// `Some((url, commit))`: from a git tag instead of crates.io.
    pub git: Option<(&'static str, &'static str)>,
    /// libtest arguments per test binary (`(binary, args)`), skipping tests
    /// that need what VROS does not have yet (README.md says which and
    /// why).
    pub skips: &'static [(&'static str, &'static str)],
}

pub const SUITES: [Suite; 4] = [
    Suite {
        name: "regex",
        version: "1.13.2",
        git: Some((
            "https://github.com/rust-lang/regex",
            "4226f214c56e584304520adb9080bcc4c792390e",
        )),
        skips: &[],
    },
    Suite {
        name: "serde_json",
        version: "1.0.157",
        git: None,
        skips: &[
            // trybuild's compile-fail test runs cargo and rustc.
            ("compiletest", "--skip ui"),
            // TCP (std::net comes with the network service).
            ("test", "--skip test_deserialize_from_stream"),
        ],
    },
    Suite {
        name: "hashbrown",
        version: "0.16.1",
        git: None,
        // catch_unwind (VROS programs abort on panic).
        skips: &[("hashbrown", "--skip test_catch_panic_clone_from")],
    },
    Suite {
        name: "crossbeam-channel",
        version: "0.5.17",
        git: None,
        // catch_unwind (VROS programs abort on panic).
        skips: &[("array", "--skip panic_on_drop")],
    },
];

/// The ported dependencies (directories under `tools/crate-tests/ports`).
fn ports() -> Result<Vec<(String, String)>> {
    let dir = root().join("tools").join("crate-tests").join("ports");
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))? {
        let name = e.map_err(|e| e.to_string())?.file_name();
        let name = name.to_string_lossy();
        let (krate, version) = name
            .rsplit_once('-')
            .ok_or_else(|| format!("{name}: not <crate>-<version>"))?;
        out.push((krate.to_string(), version.to_string()));
    }
    out.sort();
    Ok(out)
}

fn work_dir() -> PathBuf {
    root().join("target").join("crate-tests")
}

/// `$CARGO_HOME/registry/src/*/<crate>-<version>`, if cargo has it.
fn registry_source(krate: &str, version: &str) -> Option<PathBuf> {
    let src = cargo_home()?.join("registry").join("src");
    std::fs::read_dir(src).ok()?.flatten().find_map(|index| {
        let dir = index.path().join(format!("{krate}-{version}"));
        dir.join("Cargo.toml").is_file().then_some(dir)
    })
}

/// Has cargo download the crates.io packages (suites and ported crates).
fn fetch(packages: &[(String, String)]) -> Result<()> {
    if packages
        .iter()
        .all(|(k, v)| registry_source(k, v).is_some())
    {
        return Ok(());
    }
    let dir = work_dir().join("fetch");
    let mut manifest = String::from(
        "[package]\nname = \"fetch\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\n",
    );
    for (i, (k, v)) in packages.iter().enumerate() {
        manifest.push_str(&format!(
            "p{i} = {{ package = \"{k}\", version = \"={v}\" }}\n"
        ));
    }
    write(&dir.join("Cargo.toml"), manifest.as_bytes())?;
    write(&dir.join("src").join("lib.rs"), b"")?;
    let status = Command::new(cargo())
        .current_dir(&dir)
        .args(["fetch", "--manifest-path"])
        .arg(dir.join("Cargo.toml"))
        .status()
        .map_err(|e| format!("cannot run cargo fetch: {e}"))?;
    if !status.success() {
        return Err("cargo fetch of the crate test sources failed".into());
    }
    Ok(())
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())
}

/// Copies `from` to `to` (replacing it), leaving out `target/` and `.git/`.
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        std::fs::remove_dir_all(to).map_err(|e| format!("cannot remove {}: {e}", to.display()))?;
    }
    for rel in files_under(from)? {
        if rel.starts_with("target") || rel.starts_with(".git") {
            continue;
        }
        write(&to.join(&rel), &read(&from.join(&rel))?)?;
    }
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The suite's source tree, ready to build; returns its directory.
fn source(s: &Suite) -> Result<PathBuf> {
    let dir = work_dir()
        .join("src")
        .join(format!("{}-{}", s.name, s.version));
    match s.git {
        Some((url, commit)) => {
            let fresh = dir.join(".git").is_dir()
                && git(&dir, &["rev-parse", "HEAD"]).is_ok_and(|h| h == commit);
            if !fresh {
                if dir.exists() {
                    std::fs::remove_dir_all(&dir)
                        .map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
                }
                std::fs::create_dir_all(work_dir().join("src")).map_err(|e| e.to_string())?;
                let target = dir.to_string_lossy().into_owned();
                git(
                    &work_dir(),
                    &[
                        "clone", "--quiet", "--depth", "1", "--branch", s.version, url, &target,
                    ],
                )?;
                let head = git(&dir, &["rev-parse", "HEAD"])?;
                if head != commit {
                    return Err(format!(
                        "{url} tag {} is {head}, expected {commit}",
                        s.version
                    ));
                }
            }
        }
        None => {
            let from = registry_source(s.name, s.version)
                .ok_or_else(|| format!("{} {} was not fetched", s.name, s.version))?;
            copy_tree(&from, &dir)?;
        }
    }
    write(&dir.join("Cargo.lock"), &read(&lock_file(s))?)?;
    Ok(dir)
}

fn lock_file(s: &Suite) -> PathBuf {
    root()
        .join("tools")
        .join("crate-tests")
        .join("locks")
        .join(format!("{}.lock", s.name))
}

/// Copies the ported crates and applies their edits; returns
/// `--config patch...` arguments for cargo.
fn prepare_ports(ports: &[(String, String)]) -> Result<Vec<String>> {
    let mut args = Vec::new();
    for (k, v) in ports {
        let name = format!("{k}-{v}");
        let from = registry_source(k, v).ok_or_else(|| format!("{name} was not fetched"))?;
        let dir = work_dir().join("ports").join(&name);
        copy_tree(&from, &dir)?;
        let list = root()
            .join("tools")
            .join("crate-tests")
            .join("ports")
            .join(&name)
            .join("edits.txt");
        let text = String::from_utf8(read(&list)?)
            .map_err(|_| format!("{} is not UTF-8", list.display()))?;
        for edit in parse_edits(&text, &format!("tools/crate-tests/ports/{name}/edits.txt"))? {
            apply(&dir, &edit)?;
        }
        let path = dir.to_string_lossy().replace('\\', "/");
        // One entry per version (several getrandom versions are patched).
        let key = format!("{k}_{}", v.replace('.', "_"));
        args.push("--config".into());
        args.push(format!("patch.crates-io.{key}.path=\"{path}\""));
        args.push("--config".into());
        args.push(format!("patch.crates-io.{key}.package=\"{k}\""));
    }
    Ok(args)
}

/// One built test binary.
pub struct TestBinary {
    /// Archive path, `tests/<crate>/<target>`.
    pub path: String,
    pub bytes: Vec<u8>,
    /// libtest arguments for it.
    pub args: &'static str,
}

/// Builds every suite; returns the test binaries.
pub fn build() -> Result<Vec<TestBinary>> {
    let library = sysroot::prepare()?;
    let ports = ports()?;
    let mut packages: Vec<(String, String)> = SUITES
        .iter()
        .filter(|s| s.git.is_none())
        .map(|s| (s.name.to_string(), s.version.to_string()))
        .collect();
    packages.extend(ports.iter().cloned());
    fetch(&packages)?;
    let patch_args = prepare_ports(&ports)?;
    let target_dir = crate::build::std_target_dir(&work_dir())?;
    let mut flags = reproducible_flags();
    flags.push(user_link_script());
    flags.push("-Cstrip=debuginfo".into());
    let relock = std::env::var_os("VROS_RELOCK").is_some();
    let mut out = Vec::new();
    for s in &SUITES {
        let dir = source(s)?;
        let output = Command::new(cargo())
            .current_dir(&dir)
            .args(["test", "--no-run", "--release", "--lib", "--tests"])
            .args((!relock).then_some("--locked"))
            .args(["-p", &format!("{}@{}", s.name, s.version)])
            .args(["--target", &user_target()])
            .args(STD_BUILD_FLAGS)
            // With panic=abort in the profile, -Zpanic-abort-tests builds
            // harnesses that run each test in a child process, so a
            // panicking test (`should_panic` included) does not end the run.
            .arg("-Zpanic-abort-tests")
            .args(["--config", "profile.release.panic=\"abort\""])
            .args(&patch_args)
            .args(["--message-format", "json-render-diagnostics"])
            .arg("--target-dir")
            .arg(&target_dir)
            .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
            .env("RUSTC_WRAPPER", wrapper()?)
            .env(crate::build::WRAPPER_ENV, "1")
            .env(sysroot::SRC_ROOT_ENV, &library)
            .env_remove("RUSTFLAGS")
            .stderr(std::process::Stdio::inherit())
            .output()
            .map_err(|e| format!("cannot run cargo: {e}"))?;
        if !output.status.success() {
            return Err(format!("building the {} tests failed", s.name));
        }
        if relock {
            write(&lock_file(s), &read(&dir.join("Cargo.lock"))?)?;
        }
        let mut found = 0;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Some((target, exe)) = test_executable(line) else {
                continue;
            };
            let args = s
                .skips
                .iter()
                .find(|(t, _)| *t == target)
                .map_or("", |(_, a)| *a);
            out.push(TestBinary {
                path: format!("tests/{}/{target}", s.name),
                bytes: read(Path::new(&exe))?,
                args,
            });
            found += 1;
        }
        if found == 0 {
            return Err(format!("cargo reported no test binaries for {}", s.name));
        }
        println!(
            "crate tests: {} {}: {found} test binaries",
            s.name, s.version
        );
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// `(target name, executable)` from a cargo JSON message that reports a
/// test binary.
fn test_executable(line: &str) -> Option<(String, String)> {
    if !line.contains("\"reason\":\"compiler-artifact\"") || !line.contains("\"test\":true") {
        return None;
    }
    let exe = json_string(line, "\"executable\":\"")?;
    let target = json_string(line.split("\"target\":{").nth(1)?, "\"name\":\"")?;
    Some((target, exe))
}

/// The JSON string value after `key` (with `\\` and `\"` unescaped).
fn json_string(text: &str, key: &str) -> Option<String> {
    let rest = &text[text.find(key)? + key.len()..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => out.push(chars.next()?),
            c => out.push(c),
        }
    }
    None
}
