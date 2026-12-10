//! The input protocol (ARCHITECTURE.md §8.3): an input driver sends each
//! client, on the channel the client got from `devmgr` (class `input`),
//! messages of one or more [`Event`]s, [`Event::SIZE`] bytes each. Keys
//! are USB HID usages (page 0x07, keyboard), whatever the hardware
//! reports, so clients need no per-device tables.
//!
//! Pointers report an absolute position scaled to `0..=`[`POINTER_MAX`] on
//! both axes (page [`PAGE_DESKTOP`], usage [`USAGE_POINTER`]) and buttons
//! on page [`PAGE_BUTTON`] (usage 1 left, 2 right, 3 middle), each with the
//! position at the time. A wheel reports its notches (usage
//! [`USAGE_WHEEL`] on [`PAGE_DESKTOP`]).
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

/// HID usage page of pointer positions (Generic Desktop).
pub const PAGE_DESKTOP: u16 = 0x01;
/// Usage of an absolute pointer position on [`PAGE_DESKTOP`].
pub const USAGE_POINTER: u16 = 0x01;
/// Usage of a wheel step on [`PAGE_DESKTOP`] (the HID "Wheel" usage):
/// [`Event::delta`] notches, with the position at the time.
pub const USAGE_WHEEL: u16 = 0x38;
/// HID usage page of pointer buttons.
pub const PAGE_BUTTON: u16 = 0x09;
/// Largest pointer coordinate (both axes run `0..=POINTER_MAX`).
pub const POINTER_MAX: u16 = 32767;

/// One key or button going down or up, or the pointer moving.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// HID usage page ([`PAGE_KEYBOARD`], [`PAGE_DESKTOP`] or
    /// [`PAGE_BUTTON`]).
    pub page: u16,
    /// HID usage within the page.
    pub usage: u16,
    /// Pressed (true) or released; false for pointer moves.
    pub pressed: bool,
    /// Pointer events: the position, `0..=POINTER_MAX` on each axis.
    pub x: u16,
    /// See [`x`](Self::x).
    pub y: u16,
    /// Wheel events: notches turned, positive away from the user (the
    /// view moves up).
    pub delta: i8,
    /// When the driver took the event from the device (`clock_ns`); 0 if
    /// not stamped.
    pub time_ns: u64,
}

impl Event {
    /// Encoded size in bytes.
    pub const SIZE: usize = 20;

    /// A keyboard event.
    pub const fn key(usage: u16, pressed: bool) -> Self {
        Self {
            page: PAGE_KEYBOARD,
            usage,
            pressed,
            x: 0,
            y: 0,
            delta: 0,
            time_ns: 0,
        }
    }

    /// The pointer now at (`x`, `y`).
    pub const fn pointer(x: u16, y: u16) -> Self {
        Self {
            page: PAGE_DESKTOP,
            usage: USAGE_POINTER,
            pressed: false,
            x,
            y,
            delta: 0,
            time_ns: 0,
        }
    }

    /// The wheel turned `delta` notches (positive: away from the user)
    /// with the pointer at (`x`, `y`).
    pub const fn wheel(delta: i8, x: u16, y: u16) -> Self {
        Self {
            page: PAGE_DESKTOP,
            usage: USAGE_WHEEL,
            pressed: false,
            x,
            y,
            delta,
            time_ns: 0,
        }
    }

    /// Pointer button `button` (1 left, 2 right, 3 middle) going down or up
    /// with the pointer at (`x`, `y`).
    pub const fn button(button: u16, pressed: bool, x: u16, y: u16) -> Self {
        Self {
            page: PAGE_BUTTON,
            usage: button,
            pressed,
            x,
            y,
            delta: 0,
            time_ns: 0,
        }
    }

    /// A key or button press (the events that carry an intent).
    pub fn is_press(&self) -> bool {
        self.pressed && matches!(self.page, PAGE_KEYBOARD | PAGE_BUTTON)
    }

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..2].copy_from_slice(&self.page.to_le_bytes());
        out[2..4].copy_from_slice(&self.usage.to_le_bytes());
        out[4] = u8::from(self.pressed);
        out[5] = self.delta as u8;
        out[6..8].fill(0);
        out[8..10].copy_from_slice(&self.x.to_le_bytes());
        out[10..12].copy_from_slice(&self.y.to_le_bytes());
        out[12..20].copy_from_slice(&self.time_ns.to_le_bytes());
    }

    /// The same event stamped with `time_ns`.
    pub const fn at(mut self, time_ns: u64) -> Self {
        self.time_ns = time_ns;
        self
    }

    /// Decodes from `b`.
    pub fn decode(b: &[u8; Self::SIZE]) -> Self {
        Self {
            page: u16::from_le_bytes([b[0], b[1]]),
            usage: u16::from_le_bytes([b[2], b[3]]),
            pressed: b[4] != 0,
            delta: b[5] as i8,
            x: u16::from_le_bytes([b[8], b[9]]),
            y: u16::from_le_bytes([b[10], b[11]]),
            time_ns: u64::from_le_bytes([b[12], b[13], b[14], b[15], b[16], b[17], b[18], b[19]]),
        }
    }
}

/// The button number (1 left, 2 right, 3 middle) of Linux key code `code`
/// (`BTN_LEFT`, `BTN_RIGHT`, `BTN_MIDDLE`).
pub fn button_from_linux(code: u16) -> Option<u16> {
    match code {
        0x110 => Some(1),
        0x111 => Some(2),
        0x112 => Some(3),
        _ => None,
    }
}

/// `value` on an axis running `min..=max`, scaled to `0..=POINTER_MAX`.
pub fn scale_axis(value: i32, min: i32, max: i32) -> u16 {
    if max <= min {
        return 0;
    }
    let v = i64::from(value.clamp(min, max) - min);
    let span = i64::from(max) - i64::from(min);
    (v * i64::from(POINTER_MAX) / span) as u16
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
