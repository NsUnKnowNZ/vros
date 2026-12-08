//! Building the boot pieces with cargo, then the disk image.

use crate::{Result, image, root};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A built disk image.
pub struct Image {
    /// Where it was written.
    pub path: PathBuf,
    /// SHA-256 of its bytes, hex.
    pub sha256: String,
    /// Name, size and SHA-256 of each piece, for the summary.
    pub pieces: [(&'static str, usize, String); 3],
}

impl Image {
    /// One-paragraph description.
    pub fn summary(&self) -> String {
        let pieces: Vec<String> = self
            .pieces
            .iter()
            .map(|(n, s, h)| format!("\n  {n:<10} {:>4} KiB  sha256 {h}", s.div_ceil(1024)))
            .collect();
        format!(
            "{}\n  sha256 {}{}",
            self.path.display(),
            self.sha256,
            pieces.concat()
        )
    }
}

/// Flags that make the output independent of where and on which OS it was built.
fn reproducible_flags() -> Vec<String> {
    let mut flags = vec!["-Zlocation-detail=none".to_string()];
    flags.push(format!("--remap-path-prefix={}=/vros", root().display()));
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".cargo")));
    if let Some(home) = cargo_home {
        flags.push(format!("--remap-path-prefix={}=/cargo", home.display()));
    }
    if let Some(sysroot) = sysroot() {
        flags.push(format!("--remap-path-prefix={sysroot}=/rust"));
    }
    flags
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// The toolchain's sysroot (holds the `core` sources that `init` is built from).
fn sysroot() -> Option<String> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(rustc)
        .current_dir(root())
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    let path = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !path.is_empty()).then_some(path)
}

fn cargo(
    package: &str,
    target: &str,
    extra_flags: &[&str],
    extra_args: &[&str],
    target_dir: &Path,
) -> Result<PathBuf> {
    let mut flags = reproducible_flags();
    flags.extend(extra_flags.iter().map(|s| s.to_string()));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root())
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            package,
            "--target",
            target,
        ])
        .args(extra_args)
        .arg("--target-dir")
        .arg(target_dir)
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
        .env_remove("RUSTFLAGS")
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !status.success() {
        return Err(format!("building {package} failed"));
    }
    let triple = Path::new(target)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(target);
    Ok(target_dir.join(triple).join("release"))
}

/// Builds the bootloader, kernel and init, and assembles the disk image.
pub fn image(test: bool, target_dir: Option<&Path>) -> Result<Image> {
    let target_dir = target_dir.map_or_else(|| root().join("target"), Path::to_path_buf);
    // /Brepro: hash-based PE timestamp instead of the build time; /DEBUG:NONE: no
    // PDB reference (its GUID depends on build paths).
    let boot = cargo(
        "vros-boot",
        "x86_64-unknown-uefi",
        &["-Clink-arg=/Brepro", "-Clink-arg=/DEBUG:NONE"],
        &[],
        &target_dir,
    )?
    .join("vros-boot.efi");
    let kernel = cargo(
        "vros-kernel",
        "x86_64-unknown-none",
        &["-Crelocation-model=static"],
        &[],
        &target_dir,
    )?
    .join("vros-kernel");
    let user_target = root().join("targets").join("x86_64-unknown-vros.json");
    let init = cargo(
        "init",
        &user_target.to_string_lossy(),
        &[],
        &[
            "-Zbuild-std=core",
            "-Zbuild-std-features=compiler-builtins-mem",
            "-Zjson-target-spec",
        ],
        &target_dir,
    )?
    .join("init");

    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let (boot, kernel, init) = (read(&boot)?, read(&kernel)?, read(&init)?);
    let mut config = String::from("resolution = 1280x800\n");
    if test {
        config.push_str("test_exit = true\n");
    }
    let pieces = [
        ("bootloader", boot.len(), hex_sha256(&boot)),
        ("kernel", kernel.len(), hex_sha256(&kernel)),
        ("init", init.len(), hex_sha256(&init)),
    ];
    let files = [
        ("EFI/BOOT/BOOTX64.EFI", boot),
        ("VROS/KERNEL", kernel),
        ("VROS/INIT", init),
        ("VROS/BOOT.CFG", config.into_bytes()),
    ];
    let disk = image::disk(&files)?;

    let out_dir = root().join("build");
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("cannot create build/: {e}"))?;
    let name = if test { "vros-test.img" } else { "vros.img" };
    let path = out_dir.join(name);
    std::fs::write(&path, &disk).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let sha256 = hex_sha256(&disk);
    let sha_path = out_dir.join(format!("{name}.sha256"));
    std::fs::write(&sha_path, format!("{sha256}  {name}\n"))
        .map_err(|e| format!("cannot write {}: {e}", sha_path.display()))?;
    Ok(Image {
        path,
        sha256,
        pieces,
    })
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Builds the test image twice from empty target directories and compares.
pub fn repro() -> Result<()> {
    let base = root().join("build").join("repro");
    let mut hashes = Vec::new();
    for run in ["a", "b"] {
        let dir = base.join(run);
        let _ = std::fs::remove_dir_all(&dir);
        let img = image(true, Some(&dir))?;
        println!("build {run}: {}", img.sha256);
        hashes.push(img.sha256);
    }
    if hashes[0] == hashes[1] {
        println!("repro: OK, both clean builds produced the same image");
        Ok(())
    } else {
        Err("repro: the two clean builds differ".into())
    }
}
