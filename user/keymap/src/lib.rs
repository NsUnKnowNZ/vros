//! What the input service (M6, docs/plans/M6.md step 3) does to raw key
//! events: the keymap (`system/keymaps/<name>.toml`: HID usage to the
//! character it types, with and without Shift), the modifier state, and
//! auto-repeat (500 ms delay, then 30 per second).
//!
//! A keymap file lists runs of consecutive usages:
//!
//! ```toml
//! name = "us"
//! [[run]]
//! from = 0x04
//! plain = "abc"
//! shift = "ABC"
//! ```
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(test)]
mod tests;

use alloc::string::String;
use alloc::vec::Vec;
use serde::Deserialize;
use vros_abi::inputproto::modifier;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    run: Vec<Run>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    from: u16,
    #[serde(default)]
    plain: String,
    #[serde(default)]
    shift: String,
    /// With AltGr (Right Alt) held.
    #[serde(default)]
    altgr: String,
    /// With AltGr and Shift held.
    #[serde(default)]
    altgr_shift: String,
}

/// What one key types on each level: plain, Shift, AltGr, AltGr+Shift.
type Levels = [Option<char>; 4];

/// A parsed keymap.
#[derive(Debug)]
pub struct Keymap {
    /// Its name (`us`).
    pub name: String,
    /// (usage, levels), sorted by usage.
    keys: Vec<(u16, Levels)>,
    /// Whether any key types something with AltGr: then Right Alt is
    /// AltGr ([`modifier::ALTGR`]), not Alt.
    altgr: bool,
}

impl Keymap {
    /// Parses and checks a keymap file. A run gives one or more levels
    /// for consecutive usages; each level's string has one character per
    /// usage. A key may be in several runs, but each level of it once.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| alloc::format!("{e}"))?;
        let mut keys: Vec<(u16, Levels)> = Vec::new();
        for run in &file.run {
            let levels = [&run.plain, &run.shift, &run.altgr, &run.altgr_shift];
            let len = levels.iter().map(|l| l.chars().count()).max().unwrap_or(0);
            if len == 0 {
                return Err(alloc::format!("run at {:#04x} types nothing", run.from));
            }
            for (level, text) in levels.iter().enumerate() {
                let n = text.chars().count();
                if n != 0 && n != len {
                    return Err(alloc::format!(
                        "run at {:#04x}: its levels differ in length",
                        run.from
                    ));
                }
                for (i, c) in text.chars().enumerate() {
                    let usage = u16::try_from(i)
                        .ok()
                        .and_then(|i| run.from.checked_add(i))
                        .ok_or("a run passes usage 0xFFFF")?;
                    let k = match keys.iter().position(|k| k.0 == usage) {
                        Some(k) => k,
                        None => {
                            keys.push((usage, [None; 4]));
                            keys.len() - 1
                        }
                    };
                    if keys[k].1[level].replace(c).is_some() {
                        return Err(alloc::format!(
                            "usage {usage:#04x} is given level {level} twice"
                        ));
                    }
                }
            }
        }
        keys.sort_by_key(|k| k.0);
        let altgr = keys.iter().any(|k| k.1[2].is_some() || k.1[3].is_some());
        Ok(Keymap {
            name: file.name,
            keys,
            altgr,
        })
    }

    /// Whether Right Alt is AltGr in this keymap.
    pub fn has_altgr(&self) -> bool {
        self.altgr
    }

    /// The modifier bits to report for `held` (from [`Modifiers`]): with
    /// an AltGr keymap, Right Alt alone (no Left Alt) is
    /// [`modifier::ALTGR`] instead of Alt.
    pub fn modifiers(&self, held: &Modifiers) -> u8 {
        let mut bits = held.bits();
        if self.altgr && held.right_alt() && !held.left_alt() {
            bits = (bits & !modifier::ALT) | modifier::ALTGR;
        }
        bits
    }

    /// The character `usage` types with `modifiers` held: none with Ctrl,
    /// Alt or Super (those make commands, not text). With AltGr, the
    /// AltGr levels.
    pub fn char_of(&self, usage: u16, modifiers: u8) -> Option<char> {
        if modifiers & (modifier::CTRL | modifier::ALT | modifier::SUPER) != 0 {
            return None;
        }
        let i = self.keys.binary_search_by_key(&usage, |k| k.0).ok()?;
        let levels = self.keys[i].1;
        let shift = usize::from(modifiers & modifier::SHIFT != 0);
        let altgr = if modifiers & modifier::ALTGR != 0 {
            2
        } else {
            0
        };
        levels[altgr + shift]
    }
}

/// The modifier bit of a modifier key's usage (0xE0-0xE7), or 0.
pub fn modifier_of(usage: u16) -> u8 {
    match usage {
        0xE0 | 0xE4 => modifier::CTRL,
        0xE1 | 0xE5 => modifier::SHIFT,
        0xE2 | 0xE6 => modifier::ALT,
        0xE3 | 0xE7 => modifier::SUPER,
        _ => 0,
    }
}

/// Which modifier keys are held (left and right apart, so releasing one
/// Shift while the other is held keeps Shift).
#[derive(Debug, Default, Clone, Copy)]
pub struct Modifiers {
    held: u8,
}

impl Modifiers {
    /// Takes a key event; true if it was a modifier key.
    pub fn update(&mut self, usage: u16, pressed: bool) -> bool {
        if !(0xE0..=0xE7).contains(&usage) {
            return false;
        }
        let bit = 1 << (usage - 0xE0);
        if pressed {
            self.held |= bit;
        } else {
            self.held &= !bit;
        }
        true
    }

    /// Whether Right Alt is held.
    pub fn right_alt(&self) -> bool {
        self.held & (1 << (0xE6 - 0xE0)) != 0
    }

    /// Whether Left Alt is held.
    pub fn left_alt(&self) -> bool {
        self.held & (1 << (0xE2 - 0xE0)) != 0
    }

    /// The [`modifier`] bits now held.
    pub fn bits(&self) -> u8 {
        (0..8u16)
            .filter(|i| self.held & (1 << i) != 0)
            .fold(0, |m, i| m | modifier_of(0xE0 + i))
    }
}

/// Delay before the first repeat.
pub const REPEAT_DELAY_NS: u64 = 500_000_000;
/// Time between repeats (30 per second).
pub const REPEAT_INTERVAL_NS: u64 = 1_000_000_000 / 30;

/// Auto-repeat of the last key pressed while it is held.
#[derive(Debug, Default)]
pub struct Repeat {
    /// (usage, when the next repeat is due).
    key: Option<(u16, u64)>,
}

impl Repeat {
    /// A key went down at `now`: it repeats from `now + REPEAT_DELAY_NS`.
    /// Modifier keys do not repeat.
    pub fn press(&mut self, usage: u16, now: u64) {
        if modifier_of(usage) == 0 {
            self.key = Some((usage, now + REPEAT_DELAY_NS));
        }
    }

    /// A key went up: its repeat stops.
    pub fn release(&mut self, usage: u16) {
        if self.key.is_some_and(|(k, _)| k == usage) {
            self.key = None;
        }
    }

    /// When the next repeat is due.
    pub fn deadline(&self) -> Option<u64> {
        self.key.map(|(_, at)| at)
    }

    /// The key to repeat if one is due at `now` (at most one repeat per
    /// call; the next is scheduled one interval later, never in the past
    /// by more than one interval).
    pub fn due(&mut self, now: u64) -> Option<u16> {
        let (usage, at) = self.key?;
        if now < at {
            return None;
        }
        let next = (at + REPEAT_INTERVAL_NS).max(now.saturating_sub(REPEAT_INTERVAL_NS));
        self.key = Some((usage, next));
        Some(usage)
    }
}
