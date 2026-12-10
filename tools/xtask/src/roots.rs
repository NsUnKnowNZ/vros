//! `cargo xtask roots <cacert.pem>`: the trusted roots `web` carries
//! (`packages/web/roots.bin`, DER certificates one after another) from a
//! PEM bundle of Mozilla's root list, such as `certifi`'s `cacert.pem` or
//! curl's `cacert.pem` (MPL-2.0; docs/NON_RUST.md).

use crate::{Result, root};

fn base64(s: &str) -> Result<Vec<u8>> {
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
            _ => return Err(format!("not base64: {:?}", c as char)),
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Ok(out)
}

pub fn run(args: &[String]) -> Result<()> {
    let pem = args
        .first()
        .ok_or("usage: cargo xtask roots <cacert.pem>")?;
    let text = std::fs::read_to_string(pem).map_err(|e| format!("{pem}: {e}"))?;
    let mut out = Vec::new();
    let (mut b64, mut inside, mut n) = (String::new(), false, 0);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN CERTIFICATE") {
            inside = true;
            b64.clear();
        } else if line.starts_with("-----END CERTIFICATE") {
            inside = false;
            out.extend(base64(&b64)?);
            n += 1;
        } else if inside {
            b64.push_str(line);
        }
    }
    let path = root().join("packages").join("web").join("roots.bin");
    std::fs::write(&path, &out).map_err(|e| format!("{}: {e}", path.display()))?;
    println!(
        "roots: {n} certificates, {} bytes -> {}",
        out.len(),
        path.display()
    );
    Ok(())
}
