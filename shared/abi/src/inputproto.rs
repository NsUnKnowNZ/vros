//! The input service's protocol (M6, docs/plans/M6.md step 3), over the
//! channel a client gets with capability `connect:input`.
//!
//! The service sends each client one [`Record`] per message: a key or
//! button going down or up, an auto-repeat, or the pointer moving. A press
//! (not a repeat) carries one handle, a fresh `Intent` (ARCHITECTURE.md
//! §7.2) the client may pass to `process_spawn` within
//! [`INTENT_LIFETIME_NS`](crate::INTENT_LIFETIME_NS). A client may call the
//! channel (any message) to learn that the service has taken it on; the
//! reply is an `i32` status 0.

/// A client's call `KEYMAP` followed by a keymap's name (`ru`) makes the
/// service use that keymap from the next key on; the reply's status is 0,
/// or -1 if the boot archive has no keymap of that name.
pub const KEYMAP: &[u8] = b"keymap ";

/// Pages, as in `vros-input`.
pub const PAGE_KEYBOARD: u16 = 0x07;
/// Pointer position (Generic Desktop page).
pub const PAGE_DESKTOP: u16 = 0x01;
/// Pointer buttons.
pub const PAGE_BUTTON: u16 = 0x09;

/// Modifier bits of [`Record::modifiers`].
pub mod modifier {
    pub const SHIFT: u8 = 1;
    pub const CTRL: u8 = 2;
    pub const ALT: u8 = 4;
    /// The Super (Windows, Meta) key.
    pub const SUPER: u8 = 8;
    /// AltGr: Right Alt on a keymap that types characters with it (then
    /// Right Alt sets this bit, not [`ALT`]).
    pub const ALTGR: u8 = 16;
}

/// [`Record::flags`] bits.
pub mod flag {
    /// Down (else up, or a pointer move).
    pub const PRESSED: u8 = 1;
    /// An auto-repeat of a held key.
    pub const REPEAT: u8 = 2;
}

/// One input event as the service delivers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// When the driver took it from the device (`clock_ns`); for a repeat,
    /// when the service made it.
    pub time_ns: u64,
    pub page: u16,
    pub usage: u16,
    /// [`flag`] bits.
    pub flags: u8,
    /// [`modifier`] bits held at the time (after this event).
    pub modifiers: u8,
    /// Pointer events: the position, `0..=32767` on each axis.
    pub x: u16,
    pub y: u16,
    /// The character the keymap gives this key with these modifiers
    /// (`'\0'`: none, as with Ctrl, Alt or Super held).
    pub ch: char,
}

impl Record {
    /// Encoded size in bytes.
    pub const SIZE: usize = 24;

    /// Encodes into `out`.
    pub fn encode(&self, out: &mut [u8; Self::SIZE]) {
        out[0..8].copy_from_slice(&self.time_ns.to_le_bytes());
        out[8..10].copy_from_slice(&self.page.to_le_bytes());
        out[10..12].copy_from_slice(&self.usage.to_le_bytes());
        out[12] = self.flags;
        out[13] = self.modifiers;
        out[14..16].copy_from_slice(&self.x.to_le_bytes());
        out[16..18].copy_from_slice(&self.y.to_le_bytes());
        out[18..20].fill(0);
        out[20..24].copy_from_slice(&u32::from(self.ch).to_le_bytes());
    }

    /// Decodes from `b`.
    pub fn decode(b: &[u8; Self::SIZE]) -> Self {
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let mut time = [0u8; 8];
        time.copy_from_slice(&b[0..8]);
        Self {
            time_ns: u64::from_le_bytes(time),
            page: u16_at(8),
            usage: u16_at(10),
            flags: b[12],
            modifiers: b[13],
            x: u16_at(14),
            y: u16_at(16),
            ch: char::from_u32(u32::from_le_bytes([b[20], b[21], b[22], b[23]])).unwrap_or('\0'),
        }
    }

    /// Down, not a repeat: the events that carry an intent.
    pub fn is_press(&self) -> bool {
        self.flags & (flag::PRESSED | flag::REPEAT) == flag::PRESSED
    }
}
