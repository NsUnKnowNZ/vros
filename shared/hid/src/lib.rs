//! USB HID (docs/plans/M11.md step 3): a report descriptor parser and a
//! decoder that turns input reports into [`vros_input::Event`]s.
//!
//! The parser keeps what keyboards, mice and tablets use: usage pages and
//! usages (single and ranges), logical ranges, report sizes, counts and
//! ids, and `Input` items (variable or array, absolute or relative,
//! constant padding). Outputs and features take no part in input reports
//! and are skipped. The decoder keeps the keys and buttons held and the
//! pointer position, and reports changes: keys and buttons as HID usages
//! going down or up (keys released before keys pressed), the pointer as an
//! absolute position in `0..=POINTER_MAX` (absolute axes scaled from their
//! logical range; relative axes moved within it).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(test)]
mod tests;

use alloc::vec::Vec;
use vros_input::{
    Event, PAGE_BUTTON, PAGE_DESKTOP, PAGE_KEYBOARD, POINTER_MAX, USAGE_WHEEL, scale_axis,
};

/// Generic Desktop usages.
pub const USAGE_X: u16 = 0x30;
pub const USAGE_Y: u16 = 0x31;
/// Pointer units per count of a relative axis.
pub const RELATIVE_STEP: i32 = 16;

/// One run of values in an input report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    /// The report it is in (0: reports have no id).
    pub report_id: u8,
    /// Where its first value starts, in bits after the id byte.
    pub bit_offset: u32,
    /// Bits per value.
    pub size: u32,
    /// Values.
    pub count: u32,
    pub page: u16,
    /// Variable fields: the usage of each value (the last repeats).
    pub usages: Vec<u16>,
    /// Array fields: values index `usage_min..=usage_max`.
    pub usage_min: u16,
    pub usage_max: u16,
    pub logical_min: i32,
    pub logical_max: i32,
    /// Variable (else array).
    pub variable: bool,
    /// Relative (else absolute).
    pub relative: bool,
}

/// What a report descriptor says about input reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Descriptor {
    pub fields: Vec<Field>,
    /// Reports start with an id byte.
    pub has_ids: bool,
}

/// Why a descriptor was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// An item runs past the end.
    Truncated,
    /// More pushes than pops, a pop with nothing pushed, or an absurd
    /// size or count.
    Malformed,
}

#[derive(Clone, Copy, Default)]
struct Globals {
    page: u16,
    logical_min: i32,
    logical_max: i32,
    size: u32,
    count: u32,
    report_id: u8,
}

/// The value of a short item's data, unsigned and sign-extended.
fn data(bytes: &[u8]) -> (u32, i32) {
    match bytes.len() {
        1 => (u32::from(bytes[0]), i32::from(bytes[0] as i8)),
        2 => {
            let v = u16::from_le_bytes([bytes[0], bytes[1]]);
            (u32::from(v), i32::from(v as i16))
        }
        4 => {
            let v = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            (v, v as i32)
        }
        _ => (0, 0),
    }
}

/// Parses a report descriptor.
pub fn parse(desc: &[u8]) -> Result<Descriptor, Error> {
    let mut out = Descriptor::default();
    let mut g = Globals::default();
    let mut stack: Vec<Globals> = Vec::new();
    let mut usages: Vec<u32> = Vec::new();
    let mut usage_min: Option<u32> = None;
    let mut usage_max: Option<u32> = None;
    // Next free bit of each report id seen.
    let mut offsets: Vec<(u8, u32)> = Vec::new();
    let mut at = 0;
    while at < desc.len() {
        let prefix = desc[at];
        if prefix == 0xFE {
            // Long item: size, tag, data.
            let size = usize::from(*desc.get(at + 1).ok_or(Error::Truncated)?);
            at += 3 + size;
            continue;
        }
        let size = match prefix & 3 {
            3 => 4,
            n => usize::from(n),
        };
        let bytes = desc.get(at + 1..at + 1 + size).ok_or(Error::Truncated)?;
        at += 1 + size;
        let (u, i) = data(bytes);
        let tag = prefix >> 4;
        match (prefix >> 2) & 3 {
            // Main items.
            0 => {
                if tag == 0x8 {
                    // Input.
                    if g.size == 0 || g.size > 32 || g.count > 1024 {
                        return Err(Error::Malformed);
                    }
                    let id = g.report_id;
                    let slot = match offsets.iter().position(|(r, _)| *r == id) {
                        Some(s) => s,
                        None => {
                            offsets.push((id, 0));
                            offsets.len() - 1
                        }
                    };
                    let bit_offset = offsets[slot].1;
                    offsets[slot].1 += g.size * g.count;
                    let constant = u & 1 != 0;
                    if !constant {
                        let page_of = |x: u32| {
                            if x > 0xFFFF { (x >> 16) as u16 } else { g.page }
                        };
                        let low = |x: u32| x as u16;
                        let first = usages.first().copied().or(usage_min).unwrap_or(0);
                        let mut f = Field {
                            report_id: id,
                            bit_offset,
                            size: g.size,
                            count: g.count,
                            page: page_of(first),
                            logical_min: g.logical_min,
                            logical_max: g.logical_max,
                            variable: u & 2 != 0,
                            relative: u & 4 != 0,
                            ..Field::default()
                        };
                        // A logical maximum read as negative was unsigned.
                        if f.logical_max < f.logical_min && g.size < 32 {
                            f.logical_max = (f.logical_max as u32 & ((1u32 << g.size) - 1)) as i32;
                        }
                        if f.variable {
                            if usages.is_empty() {
                                let (lo, hi) = (usage_min.unwrap_or(0), usage_max.unwrap_or(0));
                                let mut x = lo;
                                while x <= hi && f.usages.len() < g.count as usize {
                                    f.usages.push(low(x));
                                    x += 1;
                                }
                            } else {
                                f.usages = usages.iter().map(|&x| low(x)).collect();
                            }
                        } else {
                            f.usage_min = low(usage_min.or(usages.first().copied()).unwrap_or(0));
                            f.usage_max = low(usage_max.or(usages.last().copied()).unwrap_or(0));
                        }
                        out.fields.push(f);
                    }
                }
                usages.clear();
                usage_min = None;
                usage_max = None;
            }
            // Global items.
            1 => match tag {
                0x0 => g.page = u as u16,
                0x1 => g.logical_min = i,
                0x2 => g.logical_max = i,
                0x7 => g.size = u,
                0x8 => {
                    g.report_id = u as u8;
                    out.has_ids = true;
                }
                0x9 => g.count = u,
                0xA => stack.push(g),
                0xB => g = stack.pop().ok_or(Error::Malformed)?,
                _ => {}
            },
            // Local items.
            2 => match tag {
                0x0 => usages.push(if size == 4 { u } else { u & 0xFFFF }),
                0x1 => usage_min = Some(u),
                0x2 => usage_max = Some(u),
                _ => {}
            },
            _ => {}
        }
    }
    Ok(out)
}

/// `size` bits at `bit` of `report` (little endian), unsigned.
fn bits(report: &[u8], bit: u32, size: u32) -> u32 {
    let mut v = 0u64;
    for k in 0..size {
        let b = bit + k;
        let byte = report.get((b / 8) as usize).copied().unwrap_or(0);
        if byte & (1 << (b % 8)) != 0 {
            v |= 1 << k;
        }
    }
    v as u32
}

/// Sign-extends a `size`-bit value when the field's range is signed.
fn value(raw: u32, size: u32, signed: bool) -> i32 {
    if signed && size < 32 && raw & (1 << (size - 1)) != 0 {
        (raw | !((1u32 << size) - 1)) as i32
    } else {
        raw as i32
    }
}

/// Turns input reports into events.
pub struct Decoder {
    desc: Descriptor,
    /// Keys (page 7) and buttons (page 9, as `0x10000 | usage`) held.
    held: Vec<u32>,
    x: u16,
    y: u16,
}

impl Decoder {
    pub fn new(desc: Descriptor) -> Self {
        Self {
            desc,
            held: Vec::new(),
            x: POINTER_MAX / 2,
            y: POINTER_MAX / 2,
        }
    }

    /// Whether the device reports keys.
    pub fn is_keyboard(&self) -> bool {
        self.desc.fields.iter().any(|f| f.page == PAGE_KEYBOARD)
    }

    /// Whether it reports a pointer.
    pub fn is_pointer(&self) -> bool {
        self.desc
            .fields
            .iter()
            .any(|f| f.page == PAGE_DESKTOP && f.usages.contains(&USAGE_X))
    }

    /// Adds the events of one input report to `events`.
    pub fn feed(&mut self, report: &[u8], events: &mut Vec<Event>) {
        let (id, body) = if self.desc.has_ids {
            match report.split_first() {
                Some((&id, rest)) => (id, rest),
                None => return,
            }
        } else {
            (0, report)
        };
        let mut down: Vec<u32> = Vec::new();
        let mut pages_seen: Vec<u16> = Vec::new();
        let (mut x, mut y) = (None::<u16>, None::<u16>);
        let mut wheel = 0i32;
        for f in self.desc.fields.iter().filter(|f| f.report_id == id) {
            let signed = f.logical_min < 0;
            for k in 0..f.count {
                let raw = bits(body, f.bit_offset + k * f.size, f.size);
                let v = value(raw, f.size, signed);
                let usage = if f.variable {
                    match f.usages.get(k as usize).or(f.usages.last()) {
                        Some(&u) => u,
                        None => continue,
                    }
                } else {
                    // Array: the value names a usage (outside the range:
                    // none, as a key slot left empty).
                    if v < f.logical_min || v > f.logical_max {
                        continue;
                    }
                    let u = u32::from(f.usage_min) + (v - f.logical_min) as u32;
                    if u > u32::from(f.usage_max) || u == 0 {
                        continue;
                    }
                    u as u16
                };
                match f.page {
                    PAGE_KEYBOARD | PAGE_BUTTON => {
                        if !pages_seen.contains(&f.page) {
                            pages_seen.push(f.page);
                        }
                        // Keyboard error codes (rollover): ignore the
                        // report's keys.
                        if f.page == PAGE_KEYBOARD && (1..=3).contains(&usage) {
                            return;
                        }
                        let on = if f.variable { v != 0 } else { true };
                        if on && usage != 0 {
                            let key = if f.page == PAGE_BUTTON {
                                0x1_0000 | u32::from(usage)
                            } else {
                                u32::from(usage)
                            };
                            down.push(key);
                        }
                    }
                    PAGE_DESKTOP if usage == USAGE_X || usage == USAGE_Y => {
                        let current = if usage == USAGE_X { self.x } else { self.y };
                        let p = if f.relative {
                            (i32::from(current) + v * RELATIVE_STEP)
                                .clamp(0, i32::from(POINTER_MAX)) as u16
                        } else {
                            scale_axis(v, f.logical_min, f.logical_max)
                        };
                        if usage == USAGE_X {
                            x = Some(p);
                        } else {
                            y = Some(p);
                        }
                    }
                    PAGE_DESKTOP if usage == USAGE_WHEEL && f.relative => wheel += v,
                    _ => {}
                }
            }
        }
        let (nx, ny) = (x.unwrap_or(self.x), y.unwrap_or(self.y));
        if (nx, ny) != (self.x, self.y) {
            self.x = nx;
            self.y = ny;
            events.push(Event::pointer(nx, ny));
        }
        if wheel != 0 {
            events.push(Event::wheel(wheel.clamp(-127, 127) as i8, nx, ny));
        }
        // Only pages this report carries change state.
        let page_of = |k: u32| {
            if k & 0x1_0000 != 0 {
                PAGE_BUTTON
            } else {
                PAGE_KEYBOARD
            }
        };
        let released: Vec<u32> = self
            .held
            .iter()
            .copied()
            .filter(|k| pages_seen.contains(&page_of(*k)) && !down.contains(k))
            .collect();
        for k in released {
            self.held.retain(|h| *h != k);
            events.push(self.event(k, false));
        }
        for k in down {
            if !self.held.contains(&k) {
                self.held.push(k);
                events.push(self.event(k, true));
            }
        }
    }

    fn event(&self, k: u32, pressed: bool) -> Event {
        if k & 0x1_0000 != 0 {
            Event::button((k & 0xFFFF) as u16, pressed, self.x, self.y)
        } else {
            Event::key(k as u16, pressed)
        }
    }
}
