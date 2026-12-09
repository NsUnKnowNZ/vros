//! The store's files on the volume (docs/plans/M14.md §1, §4):
//!
//! ```text
//! /volume/etc/system.toml                 what you want (vros install/remove edit it)
//! /volume/etc/system.lock                 copy of the current generation's lock
//! /volume/store/<hash>-<name>-<version>/  package.vpkg + package.toml, never changed
//! /volume/system/generations/<n>/         system.toml + system.lock of generation n
//! /volume/system/current                  "<n>\n": the generation in use
//! /volume/system/good                     "<n>\n": the last one that started well
//! /volume/system/tries                    "<n> <k>\n": starts of n not yet good
//! /volume/system/source                   the last source used (for apply/upgrade)
//! ```
//!
//! A generation is written completely before `current` names it; the
//! switch is one rename, and the volume commits operations in order, so
//! after a crash `current` names either the old or the new generation,
//! whole.

use std::fs;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};
use vros_pkg::{Lock, Locked, SystemConfig};

pub const ETC: &str = "/volume/etc";
pub const CONFIG: &str = "/volume/etc/system.toml";
pub const LOCK: &str = "/volume/etc/system.lock";
pub const STORE: &str = "/volume/store";
pub const INCOMING: &str = "/volume/store/.incoming";
pub const SYSTEM: &str = "/volume/system";
pub const GENERATIONS: &str = "/volume/system/generations";
pub const CURRENT: &str = "/volume/system/current";
pub const GOOD: &str = "/volume/system/good";
pub const TRIES: &str = "/volume/system/tries";
pub const SOURCE: &str = "/volume/system/source";

/// `--step-pause-ms N` (the M14 kill test only): after each step of
/// making or switching a generation, commit the volume and wait N ms, so
/// kills land between any two steps with each one already on the disk.
pub static STEP_PAUSE_MS: AtomicU64 = AtomicU64::new(0);

fn step() {
    let ms = STEP_PAUSE_MS.load(Ordering::Relaxed);
    if ms > 0 {
        sync();
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// Whether the volume is there (fs may find it after we start).
pub fn volume_ready() -> bool {
    fs::metadata("/volume").is_ok()
}

fn read_text(path: &str) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(b) => String::from_utf8(b)
            .map(Some)
            .map_err(|_| format!("{path}: not UTF-8")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// Writes `path` whole (through a temporary file and a rename).
pub fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    let tmp = format!("{path}.new");
    fs::write(&tmp, data).map_err(|e| format!("{tmp}: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("{path}: {e}"))
}

/// Makes the volume commit what was written so far.
pub fn sync() {
    if let Ok(f) = fs::File::open(CURRENT).or_else(|_| fs::File::open(CONFIG)) {
        let _ = f.sync_all();
    }
}

fn number(path: &str) -> Result<Option<u32>, String> {
    Ok(read_text(path)?.and_then(|t| vros_pkg::parse_current(&t)))
}

/// The current generation, if there is one.
pub fn current() -> Result<Option<u32>, String> {
    number(CURRENT)
}

/// The last generation that started well.
pub fn good() -> Result<Option<u32>, String> {
    number(GOOD)
}

/// `system.toml` (an empty one if there is none yet) and its text.
pub fn config() -> Result<SystemConfig, String> {
    match read_text(CONFIG)? {
        Some(t) => SystemConfig::parse(&t).map_err(problems),
        None => Ok(SystemConfig::default()),
    }
}

pub fn problems(p: Vec<vros_pkg::Problem>) -> String {
    p.iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn generation_dir(n: u32) -> String {
    format!("{GENERATIONS}/{n}")
}

/// Generation `n`'s lock.
pub fn lock_of(n: u32) -> Result<Lock, String> {
    let path = format!("{}/system.lock", generation_dir(n));
    let text = read_text(&path)?.ok_or_else(|| format!("generation {n} has no system.lock"))?;
    Lock::parse(&text).map_err(problems)
}

/// The current generation's lock (empty without one).
pub fn current_lock() -> Result<Lock, String> {
    match current()? {
        Some(n) => lock_of(n),
        None => Ok(Lock::default()),
    }
}

/// Every generation's number, ascending.
pub fn generations() -> Vec<u32> {
    let mut out: Vec<u32> = fs::read_dir(GENERATIONS)
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().to_string_lossy().parse().ok())
                .collect()
        })
        .unwrap_or_default();
    out.sort_unstable();
    out
}

/// Store entry directory names (not `.incoming`).
pub fn entries() -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(STORE)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Whether store entry `entry` exists.
pub fn in_store(entry: &str) -> bool {
    fs::metadata(format!("{STORE}/{entry}/package.vpkg")).is_ok()
}

/// A locked package's file, checked against the hash the lock pins.
pub fn package_file(p: &Locked) -> Result<Vec<u8>, String> {
    let path = format!("{STORE}/{}/package.vpkg", p.entry());
    let file = fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    if vros_pkg::package_hash(&file) != p.blake3 {
        return Err(format!(
            "{path}: its bytes no longer match the lock (changed on the volume)"
        ));
    }
    Ok(file)
}

/// Puts a checked package file into the store as `entry`.
pub fn add_entry(entry: &str, file: &[u8], meta: &vros_pkg::Meta) -> Result<(), String> {
    if in_store(entry) {
        return Ok(());
    }
    fs::create_dir_all(INCOMING).map_err(|e| format!("{INCOMING}: {e}"))?;
    let dir = format!("{STORE}/{entry}");
    let tmp = format!("{INCOMING}/{entry}");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("{tmp}: {e}"))?;
    fs::write(format!("{tmp}/package.toml"), meta.to_toml()).map_err(|e| format!("{tmp}: {e}"))?;
    fs::write(format!("{tmp}/package.vpkg"), file).map_err(|e| format!("{tmp}: {e}"))?;
    let _ = fs::remove_dir_all(&dir);
    fs::rename(&tmp, &dir).map_err(|e| format!("{dir}: {e}"))
}

/// Writes generation `n` (config and lock), then makes it current.
pub fn make_generation(n: u32, config: &SystemConfig, lock: &Lock) -> Result<(), String> {
    let dir = generation_dir(n);
    let tmp = format!("{GENERATIONS}/.{n}");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).map_err(|e| format!("{tmp}: {e}"))?;
    step();
    fs::write(format!("{tmp}/system.toml"), config.to_toml()).map_err(|e| format!("{tmp}: {e}"))?;
    step();
    fs::write(format!("{tmp}/system.lock"), lock.to_toml()).map_err(|e| format!("{tmp}: {e}"))?;
    step();
    fs::rename(&tmp, &dir).map_err(|e| format!("{dir}: {e}"))?;
    step();
    fs::create_dir_all(ETC).map_err(|e| format!("{ETC}: {e}"))?;
    write_file(CONFIG, config.to_toml().as_bytes())?;
    step();
    switch(n)
}

/// Makes generation `n` current (one rename), then refreshes the lock
/// copy in `/volume/etc` and commits.
pub fn switch(n: u32) -> Result<(), String> {
    write_file(CURRENT, format!("{n}\n").as_bytes())?;
    step();
    let _ = fs::remove_file(TRIES);
    refresh_lock_copy();
    sync();
    Ok(())
}

/// `/volume/etc/system.lock` = the current generation's (after a crash
/// between the switch and the copy, at start).
pub fn refresh_lock_copy() {
    if let Ok(lock) = current_lock() {
        let text = lock.to_toml();
        if read_text(LOCK).ok().flatten().as_deref() != Some(text.as_str()) {
            let _ = fs::create_dir_all(ETC);
            let _ = write_file(LOCK, text.as_bytes());
        }
    }
}

/// Deletes generation `n`.
pub fn remove_generation(n: u32) -> Result<(), String> {
    let dir = generation_dir(n);
    fs::remove_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))
}

/// Deletes store entry `entry`.
pub fn remove_entry(entry: &str) -> Result<(), String> {
    let dir = format!("{STORE}/{entry}");
    fs::remove_dir_all(&dir).map_err(|e| format!("{dir}: {e}"))
}

/// Notes the last good generation.
pub fn set_good(n: u32) -> Result<(), String> {
    write_file(GOOD, format!("{n}\n").as_bytes())?;
    let _ = fs::remove_file(TRIES);
    sync();
    Ok(())
}

/// At start: counts this start of the current generation if it has not
/// started well yet. After its second failed start (this is the third),
/// switches back to the last good one. What happened, for the log.
pub fn count_start() -> Result<Option<String>, String> {
    let (Some(cur), good) = (current()?, good()?) else {
        return Ok(None);
    };
    if good == Some(cur) {
        return Ok(None);
    }
    let tries = read_text(TRIES)?
        .and_then(|t| {
            let mut w = t.split_whitespace();
            Some((
                w.next()?.parse::<u32>().ok()?,
                w.next()?.parse::<u32>().ok()?,
            ))
        })
        .filter(|&(n, _)| n == cur)
        .map_or(1, |(_, k)| k + 1);
    if tries > 2
        && let Some(g) = good
        && generations().contains(&g)
    {
        switch(g)?;
        return Ok(Some(format!(
            "generation {cur} did not start twice; back to generation {g}"
        )));
    }
    write_file(TRIES, format!("{cur} {tries}\n").as_bytes())?;
    sync();
    Ok(Some(format!(
        "generation {cur}: start {tries} (not yet known to start well)"
    )))
}

/// The remembered source.
pub fn source() -> Option<String> {
    read_text(SOURCE)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
}

pub fn set_source(s: &str) {
    let _ = fs::create_dir_all(SYSTEM);
    let _ = write_file(SOURCE, format!("{s}\n").as_bytes());
}
