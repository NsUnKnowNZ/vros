//! Package sources (decision D4): a folder (on the volume or USB media,
//! `/media/<label>/...`) or plain HTTP (`http://host[:port]/path`). The
//! signed index makes both trustworthy, so neither needs TLS.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// Where packages come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A directory, from the namespace root (`/media/stick/repo`).
    Folder(String),
    /// `host:port` and the path prefix (no trailing `/`).
    Http { host: String, path: String },
}

impl Source {
    /// Parses `--from`'s value.
    pub fn parse(s: &str) -> Result<Source, String> {
        if let Some(rest) = s.strip_prefix("http://") {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            if host.is_empty() {
                return Err(format!("{s}: no host"));
            }
            let host = if host.contains(':') {
                host.to_string()
            } else {
                format!("{host}:80")
            };
            Ok(Source::Http {
                host,
                path: path.trim_end_matches('/').to_string(),
            })
        } else if s.starts_with("https://") {
            Err("https sources wait for a TLS decision (docs/plans/M14.md P3); use http:// or a folder".into())
        } else if s.starts_with('/') {
            Ok(Source::Folder(s.trim_end_matches('/').to_string()))
        } else {
            Err(format!(
                "{s}: a source is a folder (/media/stick/repo) or http://host:port/path"
            ))
        }
    }

    /// File `name` of the source.
    pub fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        match self {
            Source::Folder(dir) => {
                let path = format!("{dir}/{name}");
                std::fs::read(&path).map_err(|e| format!("{path}: {e}"))
            }
            Source::Http { host, path } => {
                let target = if path.is_empty() {
                    format!("/{name}")
                } else {
                    format!("/{path}/{name}")
                };
                http_get(host, &target).map_err(|e| format!("http://{host}{target}: {e}"))
            }
        }
    }

    /// The `*.vpkg` files directly in a folder source (for `--unsigned`).
    pub fn packages(&self) -> Result<Vec<String>, String> {
        let Source::Folder(dir) = self else {
            return Err("--unsigned takes packages from a folder only".into());
        };
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map_err(|e| format!("{dir}: {e}"))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".vpkg"))
            .collect();
        names.sort();
        Ok(names)
    }
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Folder(d) => write!(f, "{d}"),
            Source::Http { host, path } => write!(f, "http://{host}/{path}"),
        }
    }
}

/// Most bytes one download may have (a package or an index).
const DOWNLOAD_MAX: usize = 64 << 20;

/// `GET target` from `host` (HTTP/1.1, one request per connection).
fn http_get(host: &str, target: &str) -> Result<Vec<u8>, String> {
    let mut s = TcpStream::connect(host).map_err(|e| format!("cannot connect: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(20)));
    let name = host.split(':').next().unwrap_or(host);
    write!(
        s,
        "GET {target} HTTP/1.1\r\nHost: {name}\r\nUser-Agent: vros-store\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| format!("cannot send: {e}"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > DOWNLOAD_MAX {
                    return Err("too large".into());
                }
            }
            Err(e) => return Err(format!("cannot read: {e}")),
        }
    }
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no HTTP header")?;
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let body = &raw[end + 4..];
    let mut lines = head.lines();
    let status = lines.next().unwrap_or("");
    let code = status.split_whitespace().nth(1).unwrap_or("");
    if code != "200" {
        return Err(format!("server answered {status}"));
    }
    let length = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| v.trim().parse::<usize>().ok())?
    });
    match length {
        Some(n) if n <= body.len() => Ok(body[..n].to_vec()),
        Some(n) => Err(format!("cut short: {} of {n} bytes", body.len())),
        None => Ok(body.to_vec()),
    }
}
