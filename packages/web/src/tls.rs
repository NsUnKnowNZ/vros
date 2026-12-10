//! The trusted roots for HTTPS: built in (`roots.bin`, DER certificates
//! one after another) and any certificate in `certs/` in the home
//! directory (DER or PEM). The connections are in `net.rs`.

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

pub fn base64(s: &str) -> Option<Vec<u8>> {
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
