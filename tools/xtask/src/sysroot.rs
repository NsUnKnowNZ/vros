//! `cargo xtask sysroot`: the patched std sources for `x86_64-unknown-vros`
//! (ARCHITECTURE.md §9.2, Phase B).
//!
//! Copies the pinned nightly's `rust-src` library (without `vendor/`, which
//! only rustc's own offline build uses) to `target/vros-std/library`, then
//! applies `tools/std-patches`: the files under `files/` are added and the
//! insertions in `edits.txt` are made, each at an anchor that must occur
//! exactly once (so a nightly bump that moves the code fails loudly).
//! Cargo builds std from that copy with `-Zbuild-std`, pointed there by
//! `__CARGO_TESTS_ONLY_SRC_ROOT` (see [`SRC_ROOT_ENV`]).
//!
//! The copy is redone only when the toolchain or the patches change (a hash
//! of both is kept in `target/vros-std/stamp`).

use crate::{Result, root};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The variable that makes `-Zbuild-std` read the standard library from a
/// directory other than the toolchain's `rust-src`. Cargo names it a
/// testing aid; on the pinned nightly it is the only way to build std from
/// patched sources without a rustc checkout.
pub const SRC_ROOT_ENV: &str = "__CARGO_TESTS_ONLY_SRC_ROOT";

fn patches() -> PathBuf {
    root().join("tools").join("std-patches")
}

/// Where the patched library goes. Fixed (not under a custom target
/// directory) because the patched `std/Cargo.toml` reaches `vros-rt` by a
/// relative path from here.
pub fn library_dir() -> PathBuf {
    root().join("target").join("vros-std").join("library")
}

fn rust_src() -> Result<PathBuf> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(rustc)
        .current_dir(root())
        .args(["--print", "sysroot"])
        .output()
        .map_err(|e| format!("cannot run rustc: {e}"))?;
    let sysroot = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let lib = Path::new(&sysroot).join("lib/rustlib/src/rust/library");
    if !lib.join("std").is_dir() {
        return Err(format!(
            "{} has no std sources (is the rust-src component installed?)",
            lib.display()
        ));
    }
    Ok(lib)
}

fn rustc_version() -> String {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    Command::new(rustc)
        .current_dir(root())
        .arg("-vV")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Files under `dir`, as paths relative to it, sorted.
pub(crate) fn files_under(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let entries = fs::read_dir(dir.join(&rel))
            .map_err(|e| format!("cannot list {}: {e}", rel.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("cannot list {}: {e}", rel.display()))?;
            let path = rel.join(entry.file_name());
            if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

pub(crate) fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

pub(crate) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::write(path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

pub(crate) fn hash_dir(h: &mut Sha256, dir: &Path) -> Result<()> {
    for rel in files_under(dir)? {
        h.update(rel.to_string_lossy().replace('\\', "/"));
        h.update([0]);
        h.update(read(&dir.join(&rel))?);
        h.update([0]);
    }
    Ok(())
}

/// Hash of the toolchain version and every patch file.
fn stamp() -> Result<String> {
    let mut h = Sha256::new();
    h.update(rustc_version());
    hash_dir(&mut h, &patches())?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Names what std is built from: the patched sources and the crates std
/// depends on in this workspace (`vros-rt`, `vros-abi`). Cargo does not
/// notice changes in std's dependencies (it treats the standard library as
/// fixed), so std programs are built in a target directory named after
/// this, and a change means a fresh build.
pub fn std_stamp() -> Result<String> {
    let mut h = Sha256::new();
    h.update(stamp()?);
    for dir in ["user/rt", "shared/abi"] {
        let dir = root().join(dir);
        hash_dir(&mut h, &dir.join("src"))?;
        h.update(read(&dir.join("Cargo.toml"))?);
    }
    Ok(h.finalize()
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// One insertion from an `edits.txt` (`tools/std-patches`,
/// `tools/crate-tests/ports`): the `+++` lines go before the `<<<` anchor.
pub(crate) struct Edit {
    file: String,
    anchor: String,
    insert: String,
}

/// Parses an edit list; `origin` names it in errors.
pub(crate) fn parse_edits(text: &str, origin: &str) -> Result<Vec<Edit>> {
    let mut edits: Vec<Edit> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bad = || format!("{origin}:{}: unexpected line", n + 1);
        if let Some(file) = line.strip_prefix("=== ") {
            edits.push(Edit {
                file: file.trim().to_string(),
                anchor: String::new(),
                insert: String::new(),
            });
        } else if let Some(rest) = line.strip_prefix("<<<") {
            let e = edits.last_mut().ok_or_else(bad)?;
            e.anchor.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            e.anchor.push('\n');
        } else if let Some(rest) = line.strip_prefix("+++") {
            let e = edits.last_mut().ok_or_else(bad)?;
            e.insert.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            e.insert.push('\n');
        } else if !(line.is_empty() || line.starts_with('#')) {
            return Err(bad());
        }
    }
    if let Some(e) = edits
        .iter()
        .find(|e| e.anchor.is_empty() || e.insert.is_empty())
    {
        return Err(format!(
            "{origin}: edit of {} has no anchor or nothing to insert",
            e.file
        ));
    }
    Ok(edits)
}

/// Makes `edit` in the tree at `dir`.
pub(crate) fn apply(dir: &Path, edit: &Edit) -> Result<()> {
    let path = dir.join(&edit.file);
    let text =
        String::from_utf8(read(&path)?).map_err(|_| format!("{} is not UTF-8", path.display()))?;
    // rust-src and crates.io sources have Unix line endings; match on those.
    let text = text.replace("\r\n", "\n");
    let mut found = text.match_indices(&edit.anchor);
    let (at, _) = found.next().ok_or_else(|| {
        format!(
            "patch: anchor not found in {}:\n{}",
            path.display(),
            edit.anchor
        )
    })?;
    if found.next().is_some() {
        return Err(format!(
            "patch: anchor occurs more than once in {}:\n{}",
            path.display(),
            edit.anchor
        ));
    }
    let patched = format!("{}{}{}", &text[..at], edit.insert, &text[at..]);
    write(&path, patched.as_bytes())
}

/// Makes sure `target/vros-std/library` holds the patched sources; returns
/// its path.
pub fn prepare() -> Result<PathBuf> {
    let lib = library_dir();
    let stamp_file = lib.with_file_name("stamp");
    let want = stamp()?;
    if lib.is_dir() && fs::read_to_string(&stamp_file).is_ok_and(|s| s.trim() == want) {
        return Ok(lib);
    }
    let src = rust_src()?;
    if lib.exists() {
        fs::remove_dir_all(&lib).map_err(|e| format!("cannot remove {}: {e}", lib.display()))?;
    }
    let _ = fs::remove_file(&stamp_file);
    let mut copied = 0;
    for rel in files_under(&src)? {
        if rel.starts_with("vendor") {
            continue;
        }
        write(&lib.join(&rel), &read(&src.join(&rel))?)?;
        copied += 1;
    }
    let overlay = patches().join("files");
    let added = files_under(&overlay)?;
    for rel in &added {
        let dst = lib.join(rel);
        if dst.exists() {
            return Err(format!(
                "std patch: {} already exists upstream",
                rel.display()
            ));
        }
        write(&dst, &read(&overlay.join(rel))?)?;
    }
    let edits = String::from_utf8(read(&patches().join("edits.txt"))?)
        .map_err(|_| "tools/std-patches/edits.txt is not UTF-8".to_string())?;
    let edits = parse_edits(&edits, "tools/std-patches/edits.txt")?;
    for edit in &edits {
        apply(&lib, edit)?;
    }
    write(&stamp_file, want.as_bytes())?;
    println!(
        "sysroot: {} files from rust-src, {} added, {} insertions -> {}",
        copied,
        added.len(),
        edits.len(),
        lib.display()
    );
    Ok(lib)
}
