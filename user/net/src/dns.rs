//! A small DNS resolver: A records over UDP (RFC 1035), one question per
//! query, answers cached for their time to live (at most an hour).

use alloc::string::String;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

/// Builds a query for the A records of `name`; `None` if the name is not
/// a valid host name.
pub fn query(id: u16, name: &str) -> Option<Vec<u8>> {
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.len() > 253 {
        return None;
    }
    let mut q = Vec::with_capacity(18 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    // Recursion desired; one question.
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    // Type A, class IN.
    q.extend_from_slice(&[0, 1, 0, 1]);
    Some(q)
}

/// A parsed answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The addresses and the smallest time to live, in seconds.
    Found(Vec<Ipv4Addr>, u32),
    /// The name does not exist, or has no A records.
    NotFound,
    /// The server failed.
    Failed,
}

/// Parses a response; `None` if it is not one (malformed). Returns the
/// query id and the answer.
pub fn parse(msg: &[u8]) -> Option<(u16, Answer)> {
    let be16 =
        |i: usize| -> Option<u16> { Some(u16::from_be_bytes([*msg.get(i)?, *msg.get(i + 1)?])) };
    let id = be16(0)?;
    let flags = be16(2)?;
    if flags & 0x8000 == 0 {
        return None;
    }
    let rcode = flags & 0xF;
    let questions = be16(4)?;
    let answers = be16(6)?;
    match rcode {
        0 => {}
        3 => return Some((id, Answer::NotFound)),
        _ => return Some((id, Answer::Failed)),
    }
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(msg, at)? + 4;
    }
    let mut found = Vec::new();
    let mut ttl = u32::MAX;
    for _ in 0..answers {
        at = skip_name(msg, at)?;
        let kind = be16(at)?;
        let class = be16(at + 2)?;
        let t = u32::from_be_bytes(msg.get(at + 4..at + 8)?.try_into().ok()?);
        let len = usize::from(be16(at + 8)?);
        let data = msg.get(at + 10..at + 10 + len)?;
        if kind == 1 && class == 1 && len == 4 {
            found.push(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            ttl = ttl.min(t);
        }
        at += 10 + len;
    }
    if found.is_empty() {
        Some((id, Answer::NotFound))
    } else {
        Some((id, Answer::Found(found, ttl.min(3600))))
    }
}

/// The offset after the name at `at` (labels or a compression pointer).
fn skip_name(msg: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let len = *msg.get(at)?;
        match len {
            0 => return Some(at + 1),
            l if l & 0xC0 == 0xC0 => return Some(at + 2),
            l => at += 1 + usize::from(l),
        }
    }
}

/// A host name, lower case, without a final dot.
pub fn normal(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}
