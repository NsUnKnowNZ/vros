//! HTTPS: `vros-tls` over a TCP connection, with the trusted roots built
//! in (`roots.bin`, DER certificates one after another) and any
//! certificate in `certs/` in the home directory (DER or PEM).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::vros::rt::sys;
use vros_tls::client::Client;

static BUILT_IN: &[u8] = include_bytes!("../roots.bin");

/// DER certificates from a PEM text.
fn pem(text: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut b64 = String::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN CERTIFICATE") {
            inside = true;
            b64.clear();
        } else if line.starts_with("-----END CERTIFICATE") {
            inside = false;
            if let Some(der) = base64(&b64) {
                out.push(der);
            }
        } else if inside {
            b64.push_str(line);
        }
    }
    out
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// DER certificates laid one after another.
fn split(mut data: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(e) = vros_tls::der::Der::new(data).read() {
        out.push(e.whole.to_vec());
        data = &data[e.whole.len()..];
    }
    out
}

/// The trusted roots: built in, then the home directory's `certs/`.
pub fn roots() -> Vec<Vec<u8>> {
    let mut roots = split(BUILT_IN);
    if let Ok(dir) = std::fs::read_dir("/certs") {
        for e in dir.flatten() {
            let Ok(data) = std::fs::read(e.path()) else {
                continue;
            };
            if data.starts_with(b"-----") {
                roots.extend(pem(&String::from_utf8_lossy(&data)));
            } else {
                roots.extend(split(&data));
            }
        }
    }
    roots
}

/// 2020-01-01: a clock before it has not been set (VROS has no wall
/// clock yet, so `SystemTime` counts from boot).
const CLOCK_SET: i64 = 1_577_836_800;

/// Sends `request` to `host` over TLS on `s` and reads the answer to
/// its end (at most `max` bytes); and whether certificate dates were
/// checked (only with a clock that knows the date).
pub fn exchange(
    s: &mut TcpStream,
    host: &str,
    request: &[u8],
    max: usize,
) -> Result<(Vec<u8>, bool), String> {
    let owned = roots();
    let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
    let mut random = [0u8; 64];
    sys::random_get(&mut random).map_err(|e| format!("no random numbers: {e:?}"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let now = (now >= CLOCK_SET).then_some(now);
    let mut c = Client::new(host, random, now, &refs);
    let mut sent = false;
    let mut answer = Vec::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        if c.connected() && !sent {
            c.send(request);
            sent = true;
        }
        let out = c.take_output();
        if !out.is_empty() {
            s.write_all(&out).map_err(|e| format!("cannot send: {e}"))?;
        }
        if c.closed() {
            break;
        }
        let n = match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return Err(format!("cannot read: {e}")),
        };
        if let Err(e) = c.received(&buf[..n]) {
            return Err(if owned.is_empty() && e.contains("trusted authority") {
                format!(
                    "{e} (web has no trusted roots yet: put the authority's certificate in certs/ in your home directory)"
                )
            } else {
                e
            });
        }
        answer.extend(c.take_plain());
        if answer.len() > max {
            return Err(format!("larger than {} MiB", max >> 20));
        }
    }
    if !sent {
        return Err("the connection closed during the handshake".into());
    }
    Ok((answer, now.is_some()))
}
