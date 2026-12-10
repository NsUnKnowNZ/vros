//! HTTP/1.1 as the browser speaks it: requests (GET, and POST for
//! forms), and answers read whole: the status, the headers it needs and
//! the body, with `chunked` transfer coding undone. [`complete`] says
//! when an answer on a connection kept open has all arrived. The
//! connection itself is the app's.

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
    /// `Content-Encoding`, lower case (`gzip`; empty: none). The body
    /// is as it came: undoing this is the app's.
    pub encoding: String,
    /// Each `Set-Cookie` header's value.
    pub cookies: Vec<String>,
    /// `Content-Disposition`'s file name, if it gave one.
    pub file_name: Option<String>,
    /// `Content-Range: bytes FIRST-LAST/TOTAL` (the answer to a range
    /// request): first, last, and the total unless it is `*`.
    pub range: Option<(u64, u64, Option<u64>)>,
    /// The server will take another request on this connection.
    pub keep: bool,
    pub body: Vec<u8>,
}

impl Response {
    /// A redirect (301, 302, 303, 307, 308) with somewhere to go.
    pub fn redirect(&self) -> Option<&str> {
        matches!(self.status, 301 | 302 | 303 | 307 | 308)
            .then_some(self.location.as_deref())
            .flatten()
    }

    /// The body as text: UTF-8, or Latin-1 when the type says so or the
    /// bytes are not UTF-8 and nothing says they should be.
    pub fn text(&self) -> String {
        text(&self.content_type, &self.body)
    }
}

/// `body` as text; see [`Response::text`].
pub fn text(content_type: &str, body: &[u8]) -> String {
    let latin = |b: &[u8]| b.iter().map(|&b| char::from(b)).collect();
    let ct = content_type;
    if ct.contains("iso-8859-1") || ct.contains("latin1") || ct.contains("windows-1252") {
        return latin(body);
    }
    match core::str::from_utf8(body) {
        Ok(s) => s.to_string(),
        Err(_) => {
            // What the page says of itself, in its first bytes.
            let head = &body[..body.len().min(2048)];
            let head = String::from_utf8_lossy(head).to_ascii_lowercase();
            let says_utf8 = ct.contains("utf-8")
                || head.contains("charset=utf-8")
                || head.contains("charset=\"utf-8");
            let says_latin = head.contains("iso-8859-1") || head.contains("windows-1252");
            if says_latin || !says_utf8 {
                latin(body)
            } else {
                String::from_utf8_lossy(body).into_owned()
            }
        }
    }
}

/// A request.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// `host` as the `Host` header wants it: with `:port` when not the
    /// default.
    pub host: &'a str,
    /// Path and query.
    pub path: &'a str,
    /// The `Cookie` header's value.
    pub cookie: Option<&'a str>,
    /// A form sent with POST: its fields, url-encoded.
    pub form: Option<&'a str>,
    /// Ask for a picture (the `Accept` header).
    pub picture: bool,
    /// `gzip` and `deflate` answers are understood.
    pub gzip: bool,
    /// Only these bytes are wanted: the first, and the last (to the end
    /// without one).
    pub range: Option<(u64, Option<u64>)>,
}

impl Request<'_> {
    /// The bytes to send.
    pub fn bytes(&self) -> Vec<u8> {
        let mut s = String::new();
        let method = if self.form.is_some() { "POST" } else { "GET" };
        s.push_str(&alloc::format!(
            "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: vros-web/1.1\r\n",
            self.path,
            self.host
        ));
        s.push_str(if self.range.is_some() {
            "Accept: */*\r\n"
        } else if self.picture {
            "Accept: image/png, image/jpeg, image/gif, */*;q=0.1\r\n"
        } else {
            "Accept: text/html, text/plain;q=0.9, */*;q=0.1\r\n"
        });
        s.push_str(if self.gzip {
            "Accept-Encoding: gzip, deflate\r\n"
        } else {
            "Accept-Encoding: identity\r\n"
        });
        match self.range {
            Some((first, Some(last))) => {
                s.push_str(&alloc::format!("Range: bytes={first}-{last}\r\n"));
            }
            Some((first, None)) => s.push_str(&alloc::format!("Range: bytes={first}-\r\n")),
            None => {}
        }
        if let Some(c) = self.cookie {
            s.push_str(&alloc::format!("Cookie: {c}\r\n"));
        }
        if let Some(f) = self.form {
            s.push_str(&alloc::format!(
                "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n",
                f.len()
            ));
        }
        s.push_str("Connection: keep-alive\r\n\r\n");
        s.push_str(self.form.unwrap_or(""));
        s.into_bytes()
    }
}

/// The request for `path` on `host`, a plain GET.
pub fn request(host: &str, path: &str) -> String {
    let r = Request {
        host,
        path,
        cookie: None,
        form: None,
        picture: false,
        gzip: false,
        range: None,
    };
    String::from_utf8(r.bytes()).unwrap_or_default()
}

/// What an answer's header says about its body.
struct Head {
    /// Where the body starts.
    body: usize,
    status: u16,
    length: Option<usize>,
    chunked: bool,
}

fn head(raw: &[u8]) -> Option<Head> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let text = String::from_utf8_lossy(&raw[..end]);
    let mut lines = text.split("\r\n");
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let (mut length, mut chunked) = (None, false);
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("content-length") {
            length = v.trim().parse().ok();
        } else if k.trim().eq_ignore_ascii_case("transfer-encoding") {
            chunked = v.to_ascii_lowercase().contains("chunked");
        }
    }
    Some(Head {
        body: end + 4,
        status,
        length,
        chunked,
    })
}

/// How many bytes of `raw` the first answer in it takes, once all of it
/// has arrived; `None` while more must come (or when only the
/// connection's end ends it).
pub fn complete(raw: &[u8]) -> Option<usize> {
    let h = head(raw)?;
    if h.status / 100 == 1 || h.status == 204 || h.status == 304 {
        return Some(h.body);
    }
    if h.chunked {
        let mut at = h.body;
        loop {
            let eol = at + raw.get(at..)?.windows(2).position(|w| w == b"\r\n")?;
            let size = core::str::from_utf8(&raw[at..eol]).ok()?;
            let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
            at = eol + 2;
            if size == 0 {
                // Trailers, then an empty line.
                loop {
                    let eol = at + raw.get(at..)?.windows(2).position(|w| w == b"\r\n")?;
                    let empty = eol == at;
                    at = eol + 2;
                    if empty {
                        return Some(at);
                    }
                }
            }
            at = at.checked_add(size)?.checked_add(2)?;
            if at > raw.len() {
                return None;
            }
        }
    }
    let end = h.body.checked_add(h.length?)?;
    (end <= raw.len()).then_some(end)
}

/// `bytes FIRST-LAST/TOTAL` (or `/*`) as numbers.
fn content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let (span, total) = v.trim().strip_prefix("bytes")?.trim().split_once('/')?;
    let (first, last) = span.split_once('-')?;
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    (first <= last).then_some((first, last, total.trim().parse().ok()))
}

/// Reads one whole answer (everything a server sent on a connection it
/// then closed, or the bytes [`complete`] counted).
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
    let (mut encoding, mut cookies, mut file_name) = (String::new(), Vec::new(), None);
    let mut range = None;
    // HTTP/1.1 keeps the connection unless told otherwise; 1.0 closes.
    let mut keep = version != "HTTP/1.0";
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
        } else if k.eq_ignore_ascii_case("content-encoding") {
            encoding = v.to_ascii_lowercase();
        } else if k.eq_ignore_ascii_case("set-cookie") {
            cookies.push(v.to_string());
        } else if k.eq_ignore_ascii_case("connection") {
            let v = v.to_ascii_lowercase();
            keep = !v.contains("close") && (keep || v.contains("keep-alive"));
        } else if k.eq_ignore_ascii_case("content-range") {
            range = content_range(v);
        } else if k.eq_ignore_ascii_case("content-disposition") {
            file_name = v
                .split(';')
                .filter_map(|p| p.trim().strip_prefix("filename="))
                .map(|n| n.trim_matches('"').to_string())
                .find(|n| !n.is_empty());
        }
    }
    let rest = &raw[end + 4..];
    // Without a length the body ends with the connection.
    keep &= chunked || length.is_some();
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
        encoding,
        cookies,
        file_name,
        range,
        keep,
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
