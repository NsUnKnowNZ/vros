//! Finding and launching QEMU with OVMF.
//!
//! Overrides: `VROS_QEMU` (binary), `VROS_OVMF_CODE` / `VROS_OVMF_VARS`
//! (firmware), `VROS_ACCEL` (e.g. `tcg`), `VROS_QEMU_CPU` (default `max`).

use crate::{Result, root};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn qemu_binary() -> PathBuf {
    if let Some(path) = std::env::var_os("VROS_QEMU") {
        return path.into();
    }
    if cfg!(windows) {
        let default = Path::new(r"C:\Program Files\qemu\qemu-system-x86_64.exe");
        if default.exists() {
            return default.to_path_buf();
        }
    }
    PathBuf::from("qemu-system-x86_64")
}

/// Locates the OVMF code and variable-store images.
fn firmware() -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(code) = std::env::var_os("VROS_OVMF_CODE") {
        return Ok((
            code.into(),
            std::env::var_os("VROS_OVMF_VARS").map(PathBuf::from),
        ));
    }
    let mut candidates: Vec<(PathBuf, PathBuf)> = Vec::new();
    // QEMU's own share directory (Windows installer, Homebrew, source builds).
    let qemu = qemu_binary();
    if let Some(dir) = qemu.parent().filter(|d| !d.as_os_str().is_empty()) {
        for share in [dir.join("share"), dir.join("../share/qemu")] {
            candidates.push((
                share.join("edk2-x86_64-code.fd"),
                share.join("edk2-i386-vars.fd"),
            ));
        }
    }
    for (code, vars) in [
        (
            "/usr/share/OVMF/OVMF_CODE_4M.fd",
            "/usr/share/OVMF/OVMF_VARS_4M.fd",
        ),
        (
            "/usr/share/OVMF/OVMF_CODE.fd",
            "/usr/share/OVMF/OVMF_VARS.fd",
        ),
        (
            "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
            "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
        ),
        (
            "/usr/share/edk2/ovmf/OVMF_CODE.fd",
            "/usr/share/edk2/ovmf/OVMF_VARS.fd",
        ),
        (
            "/usr/share/qemu/edk2-x86_64-code.fd",
            "/usr/share/qemu/edk2-i386-vars.fd",
        ),
        (
            r"C:\Program Files\qemu\share\edk2-x86_64-code.fd",
            r"C:\Program Files\qemu\share\edk2-i386-vars.fd",
        ),
    ] {
        candidates.push((code.into(), vars.into()));
    }
    candidates
        .into_iter()
        .find(|(code, _)| code.exists())
        .map(|(code, vars)| {
            let vars = vars.exists().then_some(vars);
            (code, vars)
        })
        .ok_or_else(|| {
            "OVMF firmware not found; install it or set VROS_OVMF_CODE (see docs/DEV_SETUP.md)"
                .into()
        })
}

fn accelerators() -> Vec<String> {
    if let Ok(accel) = std::env::var("VROS_ACCEL") {
        return vec![accel];
    }
    if cfg!(windows) {
        vec!["whpx".into(), "tcg".into()]
    } else if Path::new("/dev/kvm").exists() {
        vec!["kvm".into(), "tcg".into()]
    } else {
        vec!["tcg".into()]
    }
}

/// Whether timing targets should be enforced (hardware acceleration in use).
pub fn accelerated() -> bool {
    accelerators().first().is_some_and(|a| a != "tcg")
}

/// How QEMU should present the machine.
pub enum Mode {
    /// A window, for people.
    Interactive,
    /// Headless, serial on stdio, QMP on `port`, debug-exit device present.
    Test { port: u16 },
}

/// Starts QEMU on `image`.
pub fn spawn(image: &Path, mode: &Mode) -> Result<Child> {
    let (code, vars) = firmware()?;
    let mut cmd = Command::new(qemu_binary());
    cmd.args([
        "-machine",
        "q35",
        "-m",
        "2G",
        "-smp",
        "1",
        "-nodefaults",
        "-no-reboot",
        "-vga",
        "std",
    ]);
    let cpu = std::env::var("VROS_QEMU_CPU").unwrap_or_else(|_| "max".into());
    cmd.args(["-cpu", &cpu]);
    for accel in accelerators() {
        cmd.args(["-accel", &accel]);
    }
    cmd.arg("-drive").arg(format!(
        "if=pflash,format=raw,readonly=on,file={}",
        code.display()
    ));
    if let Some(vars) = vars {
        // OVMF writes its variable store; give it a private copy.
        let copy = root().join("build").join("ovmf-vars.fd");
        std::fs::copy(&vars, &copy).map_err(|e| format!("cannot copy {}: {e}", vars.display()))?;
        cmd.arg("-drive")
            .arg(format!("if=pflash,format=raw,file={}", copy.display()));
    }
    cmd.arg("-drive").arg(format!(
        "format=raw,file={},if=ide,snapshot=on",
        image.display()
    ));
    cmd.args(["-serial", "stdio"]);
    match mode {
        Mode::Interactive => {
            cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit());
        }
        Mode::Test { port } => {
            cmd.args([
                "-display",
                "none",
                "-device",
                "isa-debug-exit,iobase=0xf4,iosize=0x04",
            ]);
            cmd.arg("-qmp")
                .arg(format!("tcp:127.0.0.1:{port},server=on,wait=off"));
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        }
    }
    cmd.spawn()
        .map_err(|e| format!("cannot start QEMU ({}): {e}", qemu_binary().display()))
}

/// Boots `image` in a QEMU window and waits for it to close.
pub fn run_interactive(image: &Path) -> Result<()> {
    let mut child = spawn(image, &Mode::Interactive)?;
    child.wait().map_err(|e| format!("waiting for QEMU: {e}"))?;
    Ok(())
}
