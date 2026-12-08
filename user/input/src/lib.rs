//! The input protocol (ARCHITECTURE.md §8.3): an input driver sends each
//! client, on the channel the client got from `devmgr` (class `input`),
//! messages of one or more [`Event`]s, [`Event::SIZE`] bytes each. Keys
//! are USB HID usages (page 0x07, keyboard), whatever the hardware
//! reports, so clients need no per-device tables.
//!
//! The tables translate Linux input key codes (what virtio-input reports)
//! and PC scan code set 1 (what the i8042 delivers with translation on).
//! They cover the keys of a US 104-key keyboard.
#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

/// HID usage page of keyboard keys.
pub const PAGE_KEYBOARD: u16 = 0x07;

/// One key going down or up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// HID usage page ([`PAGE_KEYBOARD`]).
    pub page: u16,
    /// HID usage within the page.
    pub usage: u16,
    /// Pressed (true) or released.
    pub pressed: bool,
}

impl Event {
    /// Encoded size in bytes.
    pub const SIZE: usize = 8;

    /// A keyboard event.
    pub const fn key(usage: u16, pressed: bool) -> Self {
        Self {
            page: PAGE_KEYBOARD,
            usage,
            pressed,
        }
    }

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..2].copy_from_slice(&self.page.to_le_bytes());
        out[2..4].copy_from_slice(&self.usage.to_le_bytes());
        out[4] = u8::from(self.pressed);
        out[5..].fill(0);
    }

    /// Decodes from `b`.
    pub fn decode(b: &[u8; Self::SIZE]) -> Self {
        Self {
            page: u16::from_le_bytes([b[0], b[1]]),
            usage: u16::from_le_bytes([b[2], b[3]]),
            pressed: b[4] != 0,
        }
    }
}

/// The keyboard usage of Linux key code `code` (virtio-input `EV_KEY`).
pub fn usage_from_linux(code: u16) -> Option<u16> {
    let usage = match code {
        1 => 0x29,                   // Esc
        2..=10 => 0x1E + (code - 2), // 1-9
        11 => 0x27,                  // 0
        12 => 0x2D,                  // -
        13 => 0x2E,                  // =
        14 => 0x2A,                  // Backspace
        15 => 0x2B,                  // Tab
        16..=27 => LINUX_QWERTY_ROW[usize::from(code - 16)],
        28 => 0x28, // Enter
        29 => 0xE0, // Left Ctrl
        30..=41 => LINUX_HOME_ROW[usize::from(code - 30)],
        42 => 0xE1, // Left Shift
        43 => 0x31, // Backslash
        44..=53 => LINUX_BOTTOM_ROW[usize::from(code - 44)],
        54 => 0xE5,                    // Right Shift
        55 => 0x55,                    // Keypad *
        56 => 0xE2,                    // Left Alt
        57 => 0x2C,                    // Space
        58 => 0x39,                    // Caps Lock
        59..=68 => 0x3A + (code - 59), // F1-F10
        87 => 0x44,                    // F11
        88 => 0x45,                    // F12
        97 => 0xE4,                    // Right Ctrl
        100 => 0xE6,                   // Right Alt
        102 => 0x4A,                   // Home
        103 => 0x52,                   // Up
        104 => 0x4B,                   // Page Up
        105 => 0x50,                   // Left
        106 => 0x4F,                   // Right
        107 => 0x4D,                   // End
        108 => 0x51,                   // Down
        109 => 0x4E,                   // Page Down
        110 => 0x49,                   // Insert
        111 => 0x4C,                   // Delete
        125 => 0xE3,                   // Left Meta
        126 => 0xE7,                   // Right Meta
        _ => return None,
    };
    Some(usage)
}

/// Q W E R T Y U I O P [ ]
const LINUX_QWERTY_ROW: [u16; 12] = [
    0x14, 0x1A, 0x08, 0x15, 0x17, 0x1C, 0x18, 0x0C, 0x12, 0x13, 0x2F, 0x30,
];
/// A S D F G H J K L ; ' `
const LINUX_HOME_ROW: [u16; 12] = [
    0x04, 0x16, 0x07, 0x09, 0x0A, 0x0B, 0x0D, 0x0E, 0x0F, 0x33, 0x34, 0x35,
];
/// Z X C V B N M , . /
const LINUX_BOTTOM_ROW: [u16; 10] = [0x1D, 0x1B, 0x06, 0x19, 0x05, 0x11, 0x10, 0x36, 0x37, 0x38];

/// Decodes scan code set 1 one byte at a time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Set1 {
    extended: bool,
}

impl Set1 {
    /// Feeds one byte from the i8042; returns an event once a key is
    /// complete. Unknown keys are skipped.
    pub fn feed(&mut self, byte: u8) -> Option<Event> {
        if byte == 0xE0 {
            self.extended = true;
            return None;
        }
        let extended = core::mem::take(&mut self.extended);
        let pressed = byte & 0x80 == 0;
        let code = byte & 0x7F;
        let usage = if extended {
            match code {
                0x1D => 0xE4, // Right Ctrl
                0x38 => 0xE6, // Right Alt
                0x47 => 0x4A, // Home
                0x48 => 0x52, // Up
                0x49 => 0x4B, // Page Up
                0x4B => 0x50, // Left
                0x4D => 0x4F, // Right
                0x4F => 0x4D, // End
                0x50 => 0x51, // Down
                0x51 => 0x4E, // Page Down
                0x52 => 0x49, // Insert
                0x53 => 0x4C, // Delete
                0x5B => 0xE3, // Left Meta
                0x5C => 0xE7, // Right Meta
                _ => return None,
            }
        } else {
            // Set 1 codes 0x01-0x58 are the Linux key codes of the same keys.
            match code {
                0x01..=0x3A | 0x3B..=0x44 | 0x57 | 0x58 => usage_from_linux(u16::from(code))?,
                _ => return None,
            }
        };
        Some(Event::key(usage, pressed))
    }
}
