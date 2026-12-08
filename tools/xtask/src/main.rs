//! `cargo xtask`: builds the VROS disk image and runs it in QEMU.
//!
//! Runs the same way on Windows and Linux (ROADMAP.md, test infrastructure).
//!
//! ```text
//! cargo xtask build [--test]     build build/vros.img (or build/vros-test.img)
//! cargo xtask run                build and boot in a QEMU window
//! cargo xtask test [--bless]     boot the test image headless and check the M1 exit criterion
//! cargo xtask repro              build twice from clean target dirs and compare images
//! cargo xtask lint               unsafe-code gate + clippy on every target
//! ```
#![forbid(unsafe_code)]

mod build;
mod image;
mod lint;
mod qemu;
mod screen;
mod test;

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

fn main() -> ExitCode {
    if std::env::var_os(build::WRAPPER_ENV).is_some() {
        return build::rustc_wrapper();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let result = match args.first().map(String::as_str) {
        Some("build") => {
            build::image(flag("--test"), None).map(|img| println!("{}", img.summary()))
        }
        Some("run") => build::image(false, None).and_then(|img| qemu::run_interactive(&img.path)),
        Some("test") => test::run(flag("--bless")),
        Some("repro") => build::repro(),
        Some("lint") => lint::run(),
        _ => {
            println!("usage: cargo xtask <build [--test] | run | test [--bless] | repro | lint>");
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
