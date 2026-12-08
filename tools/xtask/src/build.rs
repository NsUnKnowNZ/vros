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
    /// Sizes of the pieces, for the summary.
    pub sizes: [(&'static str, usize); 3],
}

impl Image {
    /// One-paragraph description.
    pub fn summary(&self) -> String {
        let pieces: Vec<String> = self
            .sizes
            .iter()
            .map(|(n, s)| format!("{n} {} KiB", s.div_ceil(1024)))
            .collect();
        format!(
            "{}\n  sha256 {}\n  {}",
            self.path.display(),
            self.sha256,
            pieces.join(", ")
        )
    }
}

/// Flags that make the output independent of where and on which OS it was built.
fn reproducible_flags() -> Vec<String> {
    let mut flags = vec!["-Zlocation-detail=none".to_string()];
    flags.push(format!("--remap-path-prefix={}=/vros", root().display()));
    if let Some(home) = std::env::var_os("CARGO_HOME") {
        flags.push(format!(
            "--remap-path-prefix={}=/cargo",
            Path::new(&home).display()
        ));
    }
    flags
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
    let sizes = [
        ("bootloader", boot.len()),
        ("kernel", kernel.len()),
        ("init", init.len()),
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
    let sha256: String = Sha256::digest(&disk)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sha_path = out_dir.join(format!("{name}.sha256"));
    std::fs::write(&sha_path, format!("{sha256}  {name}\n"))
        .map_err(|e| format!("cannot write {}: {e}", sha_path.display()))?;
    Ok(Image {
        path,
        sha256,
        sizes,
    })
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
