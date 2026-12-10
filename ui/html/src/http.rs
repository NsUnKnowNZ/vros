//! HTTP/1.1 answers as the browser reads them: the status, the headers it
//! needs and the body, with `chunked` transfer coding undone. The
//! connection itself is the app's (`Connection: close`, read to the end).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// An answer, read whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// The status line's reason (`Not Found`).
    pub reason: String,
    /// `Location`, for redirects.
    pub location: Option<String>,
    /// `Content-Type`, lower case (`text/html; charset=utf-8`).
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Response {
    /// A redirect (301, 302, 303, 307, 308) with somewhere to go.
    pub fn redirect(&self) -> Option<&str> {
        matches!(self.status, 301 | 302 | 303 | 307 | 308)
            .then_some(self.location.as_deref())
            .flatten()
    }

    /// The body as text: UTF-8, or Latin-1 when the type says so.
    pub fn text(&self) -> String {
        let ct = &self.content_type;
        if ct.contains("iso-8859-1") || ct.contains("latin1") || ct.contains("windows-1252") {
            self.body.iter().map(|&b| char::from(b)).collect()
        } else {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }
}

/// The request for `path` on `host` (`host` as the `Host` header wants
/// it: with `:port` when not the default).
pub fn request(host: &str, path: &str) -> String {
    alloc::format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: vros-web/1.0\r\n\
         Accept: text/html, text/plain;q=0.9, */*;q=0.1\r\nAccept-Encoding: identity\r\n\
         Connection: close\r\n\r\n"
    )
}

/// Reads everything a server sent on a connection it then closed.
pub fn parse(raw: &[u8]) -> Result<Response, String> {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("the server's answer has no end of header")?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err("not an HTTP answer".into());
    }
    let status = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("no status in the answer")?;
    let reason = parts.next().unwrap_or("").to_string();
    let (mut location, mut content_type, mut length, mut chunked) =
        (None, String::new(), None, false);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("location") {
            location = Some(v.to_string());
        } else if k.eq_ignore_ascii_case("content-type") {
            content_type = v.to_ascii_lowercase();
        } else if k.eq_ignore_ascii_case("content-length") {
            length = v.parse::<usize>().ok();
        } else if k.eq_ignore_ascii_case("transfer-encoding") {
            chunked = v.to_ascii_lowercase().contains("chunked");
        }
    }
    let rest = &raw[end + 4..];
    let body = if chunked {
        dechunk(rest)?
    } else {
        match length {
            Some(n) if n <= rest.len() => rest[..n].to_vec(),
            Some(n) => {
                return Err(alloc::format!(
                    "the answer was cut short: {} of {n} bytes",
                    rest.len()
                ));
            }
            None => rest.to_vec(),
        }
    };
    Ok(Response {
        status,
        reason,
        location,
        content_type,
        body,
    })
}

/// Undoes `Transfer-Encoding: chunked`.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let eol = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("a chunk was cut short")?;
        let size_text = core::str::from_utf8(&rest[..eol]).map_err(|_| "bad chunk size")?;
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).map_err(|_| "bad chunk size")?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(body);
        }
        if rest.len() < size {
            return Err("a chunk was cut short".into());
        }
        body.extend_from_slice(&rest[..size]);
        rest = rest[size..].strip_prefix(b"\r\n").unwrap_or(&rest[size..]);
    }
}
