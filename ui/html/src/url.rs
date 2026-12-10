//! URLs as the browser needs them: `scheme://host[:port]/path?query`,
//! and links resolved against the page they are on.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/` (no fragment).
    pub path: String,
}

impl Url {
    /// Parses an absolute URL; a bare `host/path` is taken as `http://`.
    pub fn parse(s: &str) -> Option<Url> {
        let s = s.trim();
        let s = s.split('#').next().unwrap_or("");
        let (scheme, rest) = match s.split_once("://") {
            Some((sc, r)) => (sc.to_ascii_lowercase(), r),
            None => ("http".to_string(), s),
        };
        let default = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        };
        let (authority, path) = match rest.find(['/', '?']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let (host, port) = if authority.starts_with('[') {
            // An IPv6 address in brackets, then perhaps a port.
            let end = authority.find(']')?;
            let port = match &authority[end + 1..] {
                "" => default,
                after => after.strip_prefix(':')?.parse().ok()?,
            };
            (&authority[..=end], port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h, p.parse().ok()?),
                None => (authority, default),
            }
        };
        if !valid_host(host) {
            return None;
        }
        let path = if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_string()
        };
        Some(Url {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path,
        })
    }

    /// `link` (as written on this page) as an absolute URL.
    pub fn join(&self, link: &str) -> Option<Url> {
        let link = link.trim();
        if link.contains("://") {
            return Url::parse(link);
        }
        if let Some(rest) = link.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", self.scheme));
        }
        let link = link.split('#').next().unwrap_or("");
        if link.is_empty() {
            return Some(self.clone());
        }
        let path = if link.starts_with('/') {
            link.to_string()
        } else if link.starts_with('?') {
            let base = self.path.split('?').next().unwrap_or("/");
            format!("{base}{link}")
        } else {
            let base = self.path.split('?').next().unwrap_or("/");
            let dir = &base[..base.rfind('/').map_or(0, |i| i + 1)];
            format!("{dir}{link}")
        };
        Some(Url {
            path: normalize(&path),
            ..self.clone()
        })
    }
}

/// A host name or address: `[` hex digits, colons and dots `]`, or a
/// name with none of the characters that separate a URL's parts.
fn valid_host(host: &str) -> bool {
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(inside) => {
            !inside.is_empty()
                && inside
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        }
        None => {
            !host.is_empty()
                && !host
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || ":[]@/?#\\".contains(c))
        }
    }
}

/// Removes `.` and `..` segments.
fn normalize(path: &str) -> String {
    let (p, query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };
    let mut out: Vec<&str> = Vec::new();
    let parts: Vec<&str> = p.split('/').collect();
    for (i, seg) in parts.iter().enumerate() {
        match *seg {
            "." => {
                if i == parts.len() - 1 {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if i == parts.len() - 1 {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    let mut s = out.join("/");
    if !s.starts_with('/') {
        s.insert(0, '/');
    }
    if let Some(q) = query {
        s.push('?');
        s.push_str(q);
    }
    s
}

impl core::fmt::Display for Url {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let default = (self.scheme == "http" && self.port == 80)
            || (self.scheme == "https" && self.port == 443);
        if default {
            write!(f, "{}://{}{}", self.scheme, self.host, self.path)
        } else {
            write!(
                f,
                "{}://{}:{}{}",
                self.scheme, self.host, self.port, self.path
            )
        }
    }
}
