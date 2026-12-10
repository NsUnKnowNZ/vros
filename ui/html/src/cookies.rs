//! Cookies, kept while the browser runs: what `Set-Cookie` gave, and
//! which of them a request to a URL carries. A cookie goes back only to
//! the host that set it (or, with `Domain`, to that domain's hosts),
//! under its `Path`, and a `Secure` one only over HTTPS.

use crate::url::Url;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cookie {
    name: String,
    value: String,
    /// The host that set it, or its `Domain`.
    domain: String,
    /// No `Domain` was given: only that host gets it.
    host_only: bool,
    path: String,
    secure: bool,
}

/// Most cookies kept (the oldest go first).
const MAX: usize = 300;

#[derive(Debug, Clone, Default)]
pub struct Jar {
    cookies: Vec<Cookie>,
}

/// `host` is `domain` or ends with `.domain`.
fn within(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// The path of `url` without its query.
fn path_of(url: &Url) -> &str {
    url.path.split('?').next().unwrap_or("/")
}

impl Jar {
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Takes one `Set-Cookie` header's value from an answer to `url`.
    pub fn set(&mut self, url: &Url, header: &str) {
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else {
            return;
        };
        let (name, value) = (name.trim(), value.trim().trim_matches('"'));
        if name.is_empty() {
            return;
        }
        // The folder of the page that set it.
        let page = path_of(url);
        let folder = match page.rfind('/') {
            Some(0) | None => "/",
            Some(i) => &page[..i],
        };
        let mut c = Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: url.host.clone(),
            host_only: true,
            path: folder.to_string(),
            secure: false,
        };
        let mut gone = false;
        for p in parts {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            match k.as_str() {
                "domain" => {
                    let d = v.trim_start_matches('.').to_ascii_lowercase();
                    // Only for the host's own domain, and not a bare
                    // top-level name.
                    if d.is_empty() || !d.contains('.') || !within(&url.host, &d) {
                        return;
                    }
                    c.domain = d;
                    c.host_only = false;
                }
                "path" if v.starts_with('/') => c.path = v.to_string(),
                "secure" => c.secure = true,
                "max-age" => gone |= v.parse::<i64>().is_ok_and(|n| n <= 0),
                // A date long past (1970 is the custom) deletes it.
                "expires" => {
                    gone |= v
                        .split(|c: char| !c.is_ascii_digit())
                        .filter(|n| n.len() == 4)
                        .filter_map(|n| n.parse::<u32>().ok())
                        .any(|year| year < 2020)
                }
                _ => {}
            }
        }
        self.cookies
            .retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
        if !gone {
            if self.cookies.len() >= MAX {
                self.cookies.remove(0);
            }
            self.cookies.push(c);
        }
    }

    /// The `Cookie` header's value for a request to `url`, if any cookie
    /// goes there.
    pub fn header(&self, url: &Url) -> Option<String> {
        let path = path_of(url);
        let mut out = String::new();
        for c in &self.cookies {
            let host = if c.host_only {
                url.host == c.domain
            } else {
                within(&url.host, &c.domain)
            };
            let under = path == c.path
                || path
                    .strip_prefix(c.path.as_str())
                    .is_some_and(|rest| c.path.ends_with('/') || rest.starts_with('/'));
            if host && under && (!c.secure || url.scheme == "https") {
                if !out.is_empty() {
                    out.push_str("; ");
                }
                out.push_str(&c.name);
                out.push('=');
                out.push_str(&c.value);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}
