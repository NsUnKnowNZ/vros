//! Fetching over HTTP and HTTPS for the programs that have std (`web`,
//! `play`): connections (plain, or TLS 1.3 through `vros-tls`) kept open
//! between requests to the same server, cookies, redirects, forms sent
//! with POST, byte ranges, and `gzip` or `deflate` answers undone. A
//! [`Net`] is shared by a program's threads.
//!
//! Built for VROS; it also builds on the development machine, so its
//! tests talk to a server on 127.0.0.1 (plain HTTP only: there HTTPS is
//! refused, for want of the kernel's random numbers).

#![cfg_attr(target_os = "vros", feature(rustc_private))]
#![forbid(unsafe_code)]

mod roots;
#[cfg(test)]
mod tests;

pub use roots::base64;

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use vros_html::cookies::Jar;
use vros_html::http;
use vros_html::url::Url;
use vros_tls::client::Client;

/// A connection nobody used for this long is not used again: the server
/// has likely closed it.
const IDLE: Duration = Duration::from_secs(25);
/// Most connections kept open.
const KEPT: usize = 6;
/// 2020-01-01: a clock before it has not been set, so certificate dates
/// cannot be checked.
const CLOCK_SET: i64 = 1_577_836_800;

/// What a program's threads share: the cookies and the connections
/// kept open.
pub struct Net {
    pub jar: Mutex<Jar>,
    idle: Mutex<Vec<(String, Conn, Instant)>>,
    /// The program's name, for its log lines and error texts.
    who: &'static str,
}

/// 64 random bytes for a TLS handshake, from the kernel. On the
/// development machine there is no such call, and HTTPS is refused
/// there rather than done with numbers that are not random.
fn random() -> Result<[u8; 64], String> {
    #[cfg(target_os = "vros")]
    {
        let mut random = [0u8; 64];
        std::os::vros::rt::sys::random_get(&mut random)
            .map_err(|e| format!("no random numbers: {e:?}"))?;
        Ok(random)
    }
    #[cfg(not(target_os = "vros"))]
    Err("HTTPS is only done inside VROS".into())
}

/// One connection to a server.
struct Conn {
    s: TcpStream,
    tls: Option<Box<Client<'static>>>,
    /// Certificate dates were checked (true without TLS).
    dated: bool,
    /// Bytes of answers read and not yet taken.
    plain: Vec<u8>,
}

/// The trusted roots, read once and kept for the life of the app.
fn roots() -> &'static [&'static [u8]] {
    static ROOTS: std::sync::OnceLock<&'static [&'static [u8]]> = std::sync::OnceLock::new();
    ROOTS.get_or_init(|| {
        let all: Vec<&'static [u8]> = roots::roots()
            .into_iter()
            .map(|der| &*Box::leak(der.into_boxed_slice()))
            .collect();
        Box::leak(all.into_boxed_slice())
    })
}

impl Conn {
    fn open(url: &Url, who: &str) -> Result<Conn, String> {
        let at = format!("{}:{}", url.host, url.port);
        let addr = at
            .to_socket_addrs()
            .map_err(|e| format!("cannot find {}: {e}", url.host))?
            .next()
            .ok_or_else(|| format!("cannot find {}", url.host))?;
        let s = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| format!("cannot connect to {at}: {e}"))?;
        let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
        let _ = s.set_write_timeout(Some(Duration::from_secs(20)));
        let _ = s.set_nodelay(true);
        let mut c = Conn {
            s,
            tls: None,
            dated: true,
            plain: Vec::new(),
        };
        if url.scheme != "https" {
            return Ok(c);
        }
        let random = random()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let now = (now >= CLOCK_SET).then_some(now);
        c.dated = now.is_some();
        let mut client = Box::new(Client::new(&url.host, random, now, roots()));
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let out = client.take_output();
            if !out.is_empty() {
                c.s.write_all(&out)
                    .map_err(|e| format!("cannot send: {e}"))?;
            }
            if client.connected() {
                break;
            }
            if client.closed() {
                return Err("the connection closed during the handshake".into());
            }
            let n = match c.s.read(&mut buf) {
                Ok(0) => return Err("the connection closed during the handshake".into()),
                Ok(n) => n,
                Err(e) => return Err(format!("cannot read: {e}")),
            };
            client.received(&buf[..n])?;
        }
        println!("{who}: {} speaks {}", url.host, client.suite().name());
        c.plain.extend(client.take_plain());
        c.tls = Some(client);
        Ok(c)
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
        let sent = match &mut self.tls {
            Some(client) => {
                client.send(bytes);
                self.s.write_all(&client.take_output())
            }
            None => self.s.write_all(bytes),
        };
        sent.map_err(|e| format!("cannot send: {e}"))
    }

    /// Reads what has come; false when the server closed the connection.
    fn more(&mut self) -> Result<bool, String> {
        let mut buf = vec![0u8; 32 * 1024];
        let n = match self.s.read(&mut buf) {
            Ok(0) => return Ok(false),
            Ok(n) => n,
            Err(e) => return Err(format!("cannot read: {e}")),
        };
        match &mut self.tls {
            Some(client) => {
                client.received(&buf[..n])?;
                self.plain.extend(client.take_plain());
                let out = client.take_output();
                if !out.is_empty() {
                    let _ = self.s.write_all(&out);
                }
                Ok(!client.closed())
            }
            None => {
                self.plain.extend_from_slice(&buf[..n]);
                Ok(true)
            }
        }
    }

    /// Sends `request` and reads its answer. An error says whether any
    /// of an answer had come (when none had on a connection used before,
    /// the server had closed it: ask again on a new one).
    fn exchange(&mut self, request: &[u8], max: usize) -> Result<http::Response, (bool, String)> {
        self.send(request).map_err(|e| (false, e))?;
        loop {
            if let Some(n) = http::complete(&self.plain) {
                let r = http::parse(&self.plain[..n]).map_err(|e| (true, e))?;
                self.plain.drain(..n);
                if r.status / 100 == 1 {
                    continue;
                }
                return Ok(r);
            }
            if self.plain.len() > max + (64 << 10) {
                return Err((true, format!("larger than {} MiB", max >> 20)));
            }
            let any = !self.plain.is_empty();
            if !self.more().map_err(|e| (any, e))? {
                // Closed: what came is the answer, if it is one.
                if let Some(n) = http::complete(&self.plain) {
                    let r = http::parse(&self.plain[..n]).map_err(|e| (true, e))?;
                    self.plain.clear();
                    return Ok(http::Response { keep: false, ..r });
                }
                if self.plain.is_empty() {
                    return Err((false, "the server closed the connection".into()));
                }
                let mut r = http::parse(&self.plain).map_err(|e| (true, e))?;
                r.keep = false;
                self.plain.clear();
                return Ok(r);
            }
        }
    }
}

/// What came for an address, after redirects.
pub struct Got {
    /// Where it came from in the end.
    pub url: Url,
    pub status: u16,
    pub reason: String,
    pub content_type: String,
    pub file_name: Option<String>,
    /// The body, `gzip` and `deflate` undone.
    pub body: Vec<u8>,
    /// For an answer to a range request that the server honoured (206):
    /// the first and last byte it holds and, if the server said, the
    /// length of the whole. `None` when the whole came (200).
    pub range: Option<(u64, u64, Option<u64>)>,
    /// Certificate dates were checked (true without TLS).
    pub dated: bool,
}

impl Net {
    /// `who` is the program's name, for its log lines and error texts.
    pub fn new(who: &'static str) -> Net {
        Net {
            jar: Mutex::default(),
            idle: Mutex::default(),
            who,
        }
    }

    fn take(&self, key: &str) -> Option<Conn> {
        let mut idle = self.idle.lock().ok()?;
        idle.retain(|(_, _, since)| since.elapsed() < IDLE);
        let i = idle.iter().rposition(|(k, ..)| k == key)?;
        Some(idle.remove(i).1)
    }

    fn keep(&self, key: String, conn: Conn) {
        if let Ok(mut idle) = self.idle.lock() {
            if idle.len() >= KEPT {
                idle.remove(0);
            }
            idle.push((key, conn, Instant::now()));
        }
    }

    /// Fetches `url` (sending `form` with POST, if given), following
    /// redirects; at most `max` bytes.
    pub fn fetch(
        &self,
        url: &Url,
        form: Option<&str>,
        picture: bool,
        max: usize,
    ) -> Result<Got, String> {
        self.ask(url, form, picture, None, max)
    }

    /// Fetches the bytes `first` to `last` of `url` (to its end without
    /// `last`), following redirects; at most `max` bytes. A server that
    /// does not do ranges sends the whole: [`Got::range`] tells which.
    pub fn fetch_range(
        &self,
        url: &Url,
        first: u64,
        last: Option<u64>,
        max: usize,
    ) -> Result<Got, String> {
        self.ask(url, None, false, Some((first, last)), max)
    }

    fn ask(
        &self,
        url: &Url,
        form: Option<&str>,
        picture: bool,
        range: Option<(u64, Option<u64>)>,
        max: usize,
    ) -> Result<Got, String> {
        let who = self.who;
        let mut url = url.clone();
        let mut form = form.map(str::to_string);
        for _ in 0..8 {
            let default = if url.scheme == "https" { 443 } else { 80 };
            let key = format!("{}://{}:{}", url.scheme, url.host, url.port);
            let host = if url.port == default {
                url.host.clone()
            } else {
                format!("{}:{}", url.host, url.port)
            };
            let cookie = self.jar.lock().ok().and_then(|j| j.header(&url));
            let request = http::Request {
                host: &host,
                path: &url.path,
                cookie: cookie.as_deref(),
                form: form.as_deref(),
                picture,
                // A range counts bytes of the file as it is, not packed.
                gzip: range.is_none(),
                range,
            }
            .bytes();
            let wrap = |e: String| format!("{url}: {e}");
            let (mut conn, used) = match self.take(&key) {
                Some(c) => (c, true),
                None => (Conn::open(&url, who).map_err(wrap)?, false),
            };
            let r = match conn.exchange(&request, max) {
                Ok(r) => r,
                Err((false, _)) if used => {
                    conn = Conn::open(&url, who).map_err(wrap)?;
                    conn.exchange(&request, max).map_err(|e| wrap(e.1))?
                }
                Err((_, e)) => return Err(wrap(e)),
            };
            let dated = conn.dated;
            if let Ok(mut jar) = self.jar.lock() {
                for c in &r.cookies {
                    jar.set(&url, c);
                }
            }
            if r.keep {
                self.keep(key, conn);
            }
            if let Some(to) = r.redirect() {
                let next = url
                    .join(to)
                    .ok_or_else(|| format!("{url} sends to {to}, which {who} cannot open"))?;
                // As browsers do: after these the form is not sent again.
                if matches!(r.status, 301..=303) {
                    form = None;
                }
                url = next;
                continue;
            }
            let body = match r.encoding.as_str() {
                "" | "identity" => r.body,
                "gzip" | "x-gzip" => gunzip(&r.body, max).map_err(wrap)?,
                "deflate" => inflate(&r.body, max).map_err(wrap)?,
                other => {
                    return Err(wrap(format!(
                        "packed with {other}, which {who} cannot undo"
                    )));
                }
            };
            return Ok(Got {
                url,
                status: r.status,
                reason: r.reason,
                content_type: r.content_type,
                file_name: r.file_name,
                body,
                range: r.range.filter(|_| r.status == 206),
                dated,
            });
        }
        Err(format!("{url}: too many redirects"))
    }
}

/// Undoes `gzip` (RFC 1952) with our own inflate; the CRC and the length
/// at its end are checked.
fn gunzip(data: &[u8], max: usize) -> Result<Vec<u8>, String> {
    vros_codec::inflate::gzip(data, max).map_err(|e| packed(e, max))
}

/// Undoes `deflate`, which the standard says is zlib data (RFC 1950)
/// and some servers send bare (RFC 1951): tried in that order, as
/// browsers do.
fn inflate(data: &[u8], max: usize) -> Result<Vec<u8>, String> {
    use vros_codec::inflate::{inflate, zlib};
    match zlib(data, max) {
        Err(vros_codec::Error::Damaged(_)) => inflate(data, max).map(|(out, _)| out),
        other => other,
    }
    .map_err(|e| packed(e, max))
}

fn packed(e: vros_codec::Error, max: usize) -> String {
    match e {
        vros_codec::Error::TooLarge => format!("larger than {} MiB", max >> 20),
        _ => String::from("the packed answer is damaged"),
    }
}
