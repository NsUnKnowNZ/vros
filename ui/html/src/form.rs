//! Sending a form: which controls go, and how they are written
//! (`application/x-www-form-urlencoded`).

use crate::{Control, ControlKind};
use alloc::string::String;
use alloc::vec::Vec;

/// `s` as a form value: letters, digits and `-_.*` as they are, a space
/// as `+`, every other byte as `%XX`.
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(char::from(b))
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(char::from(b"0123456789ABCDEF"[usize::from(b >> 4)]));
                out.push(char::from(b"0123456789ABCDEF"[usize::from(b & 15)]));
            }
        }
    }
    out
}

/// The names and values form `form` sends when `submitter` (a submit
/// button of it, if any) is pressed: text and hidden fields, ticked
/// boxes, the chosen options and that button.
pub fn pairs(controls: &[Control], form: usize, submitter: Option<usize>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (i, c) in controls.iter().enumerate() {
        if c.form != Some(form) || c.name.is_empty() {
            continue;
        }
        let value = match c.kind {
            ControlKind::Text | ControlKind::Password | ControlKind::Hidden => c.value.clone(),
            ControlKind::Checkbox | ControlKind::Radio if c.checked => c.value.clone(),
            ControlKind::Submit if submitter == Some(i) => c.value.clone(),
            ControlKind::Select => match c.options.get(c.selected) {
                Some((_, v)) => v.clone(),
                None => continue,
            },
            _ => continue,
        };
        out.push((c.name.clone(), value));
    }
    out
}

/// `pairs` as one string: `a=1&b=two+words`.
pub fn query(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (k, v) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        out.push_str(&encode(k));
        out.push('=');
        out.push_str(&encode(v));
    }
    out
}
