//! `theme`: the std program behind `vros theme check` and `vros theme
//! install` (docs/plans/M13.md step 3). The shell runs it for those lines,
//! with its own namespace, and shows what it prints.
//!
//! - `theme check <dir>`: every rule of DESIGN.md §9.4 and §10 the
//!   package breaks, with the key or file (`vros_theme::check`).
//! - `theme install <dir>`: checks, then writes the installed form
//!   (wallpaper as QOI) to `/volume/themes/<name>/`, `<name>` being the
//!   theme's `meta.name`; an older install of that name is replaced.
#![forbid(unsafe_code)]
#![feature(rustc_private)]

use std::path::Path;
use std::time::Instant;

/// Where installed themes go.
const THEMES: &str = "/volume/themes";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match (args.get(1).map(String::as_str), args.get(2)) {
        (Some("check"), Some(dir)) if args.len() == 3 => check(Path::new(dir)),
        (Some("install"), Some(dir)) if args.len() == 3 => install(Path::new(dir)),
        _ => {
            println!("usage: theme check <dir> | theme install <dir>");
            2
        }
    };
    std::process::exit(code);
}

fn read(dir: &Path) -> Option<vros_theme::Package> {
    match vros_theme::Package::read_dir(dir) {
        Ok(p) => Some(p),
        Err(e) => {
            println!("{}: {e}", dir.display());
            // What is there instead, to help with a mistyped path.
            if let Some(parent) = dir.parent()
                && let Ok(entries) = std::fs::read_dir(parent)
            {
                let names: Vec<String> = entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                println!("{} holds: {}", parent.display(), names.join(", "));
            }
            None
        }
    }
}

fn check(dir: &Path) -> i32 {
    let Some(package) = read(dir) else {
        return 1;
    };
    let checked = vros_theme::check(&package);
    for f in &checked.found {
        println!("{f}");
    }
    for p in &checked.problems {
        println!("{p}");
    }
    if checked.passes() {
        println!("{} passes", dir.display());
        0
    } else {
        println!("{} problem(s)", checked.problems.len());
        1
    }
}

fn install(dir: &Path) -> i32 {
    let Some(package) = read(dir) else {
        return 1;
    };
    let start = Instant::now();
    let installed = match vros_theme::install(&package) {
        Ok(p) => p,
        Err(problems) => {
            for p in &problems {
                println!("{p}");
            }
            println!("not installed: {} problem(s)", problems.len());
            return 1;
        }
    };
    let Some(name) = vros_theme::check(&installed).tokens.map(|t| t.name) else {
        println!("not installed: the installed form does not resolve");
        return 1;
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        println!(
            "not installed: meta.name {name:?} is not a theme name (letters, digits, - and _)"
        );
        return 1;
    }
    let to = Path::new(THEMES).join(&name);
    let _ = std::fs::remove_dir_all(&to);
    if let Err(e) = installed.write_dir(&to) {
        println!("not installed: {}: {e}", to.display());
        return 1;
    }
    let bytes: usize = installed.files.values().map(Vec::len).sum();
    println!(
        "installed {name} to {} ({} file(s), {} KiB, {} ms); vros theme use {name} switches to it",
        to.display(),
        installed.files.len(),
        bytes / 1024,
        start.elapsed().as_millis()
    );
    0
}
