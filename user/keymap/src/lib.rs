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
    plain: String,
    shift: String,
}

/// A parsed keymap.
#[derive(Debug)]
pub struct Keymap {
    /// Its name (`us`).
    pub name: String,
    /// (usage, plain, shifted), sorted by usage.
    keys: Vec<(u16, char, char)>,
}

impl Keymap {
    /// Parses and checks a keymap file.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| alloc::format!("{e}"))?;
        let mut keys = Vec::new();
        for run in &file.run {
            let (plain, shift): (Vec<char>, Vec<char>) =
                (run.plain.chars().collect(), run.shift.chars().collect());
            if plain.len() != shift.len() {
                return Err(alloc::format!(
                    "run at {:#04x}: plain and shift differ in length",
                    run.from
                ));
            }
            for (i, (&p, &s)) in plain.iter().zip(&shift).enumerate() {
                let usage = u16::try_from(i)
                    .ok()
                    .and_then(|i| run.from.checked_add(i))
                    .ok_or("a run passes usage 0xFFFF")?;
                keys.push((usage, p, s));
            }
        }
        keys.sort_by_key(|k| k.0);
        if keys.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err("a usage is in two runs".into());
        }
        Ok(Keymap {
            name: file.name,
            keys,
        })
    }

    /// The character `usage` types with `modifiers` held: none with Ctrl,
    /// Alt or Super (those make commands, not text).
    pub fn char_of(&self, usage: u16, modifiers: u8) -> Option<char> {
        if modifiers & (modifier::CTRL | modifier::ALT | modifier::SUPER) != 0 {
            return None;
        }
        let i = self.keys.binary_search_by_key(&usage, |k| k.0).ok()?;
        let (_, plain, shift) = self.keys[i];
        Some(if modifiers & modifier::SHIFT != 0 {
            shift
        } else {
            plain
        })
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
