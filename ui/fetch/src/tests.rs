//! Host tests against a small server on 127.0.0.1 (plain HTTP; HTTPS is
//! checked inside VROS by `cargo xtask test --m16`), and of what
//! [`crate::place`] does on a normal desktop.

use crate::Net;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use vros_html::url::Url;

/// A file of 5,000 bytes that are easy to check.
fn file() -> Vec<u8> {
    (0..5000u32).map(|i| (i * 7 % 251) as u8).collect()
}

const TEXT: &[u8] = include_bytes!("../../../shared/codec/tests/data/text.raw");
const TEXT_GZ: &[u8] = include_bytes!("../../../shared/codec/tests/data/text.gz");
const TEXT_ZLIB: &[u8] = include_bytes!("../../../shared/codec/tests/data/text.zlib");
const TEXT_DEFLATE: &[u8] = include_bytes!("../../../shared/codec/tests/data/fixed.deflate");

/// What the server saw: (connection number, request line, headers).
type Seen = Arc<Mutex<Vec<(usize, String, String)>>>;

fn server() -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().flatten().enumerate() {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut out = stream;
                loop {
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let (mut headers, mut length) = (String::new(), 0usize);
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        headers += &h;
                    }
                    let mut sent = vec![0; length];
                    reader.read_exact(&mut sent).unwrap();
                    let target = first.split_whitespace().nth(1).unwrap_or("").to_string();
                    log.lock()
                        .unwrap()
                        .push((n, first.trim().to_string(), headers.clone()));
                    let range = headers
                        .lines()
                        .find_map(|l| l.strip_prefix("Range: bytes="))
                        .and_then(|r| r.trim().split_once('-'))
                        .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().ok()));
                    let (status, extra, body): (&str, String, Vec<u8>) = match target.as_str() {
                        "/" => (
                            "200 OK",
                            "Set-Cookie: sid=41; Path=/\r\n".into(),
                            b"<p>home</p>".to_vec(),
                        ),
                        "/moved" => ("302 Found", "Location: /\r\n".into(), Vec::new()),
                        "/form" => ("303 See Other", "Location: /echo\r\n".into(), Vec::new()),
                        "/echo" => ("200 OK", String::new(), headers.clone().into_bytes()),
                        "/gz" => (
                            "200 OK",
                            "Content-Encoding: gzip\r\n".into(),
                            TEXT_GZ.to_vec(),
                        ),
                        "/zlib" => (
                            "200 OK",
                            "Content-Encoding: deflate\r\n".into(),
                            TEXT_ZLIB.to_vec(),
                        ),
                        "/bare" => (
                            "200 OK",
                            "Content-Encoding: deflate\r\n".into(),
                            TEXT_DEFLATE.to_vec(),
                        ),
                        "/br" => ("200 OK", "Content-Encoding: br\r\n".into(), vec![1, 2, 3]),
                        "/file" => match range {
                            Some((a, b)) => {
                                let all = file();
                                let b = b.unwrap_or(all.len() - 1).min(all.len() - 1);
                                (
                                    "206 Partial Content",
                                    format!("Content-Range: bytes {a}-{b}/{}\r\n", all.len()),
                                    all[a..=b].to_vec(),
                                )
                            }
                            None => ("200 OK", "Accept-Ranges: bytes\r\n".into(), file()),
                        },
                        // A server that does not do ranges.
                        "/whole" => ("200 OK", String::new(), file()),
                        "/far" => ("302 Found", "Location: /file\r\n".into(), Vec::new()),
                        _ => ("404 Not Found", String::new(), b"nothing".to_vec()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\n{extra}Content-Type: text/html\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    if out.write_all(head.as_bytes()).is_err() || out.write_all(&body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

#[test]
fn pages_redirects_cookies_on_one_connection() {
    let (port, seen) = server();
    let net = Net::new("test");
    let url = |path: &str| Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
    let got = net.fetch(&url("/moved"), None, false, 1 << 20).unwrap();
    assert_eq!(
        (got.status, got.url.path.as_str(), &got.body[..]),
        (200, "/", &b"<p>home</p>"[..])
    );
    assert!(got.range.is_none() && got.dated);
    // The cookie the home page set goes back; a form is sent with POST
    // and not sent again after a 303.
    let got = net
        .fetch(&url("/form"), Some("q=1"), false, 1 << 20)
        .unwrap();
    let echoed = String::from_utf8(got.body).unwrap();
    assert!(echoed.contains("Cookie: sid=41"), "{echoed}");
    assert_eq!(
        net.fetch(&url("/none"), None, false, 1 << 20)
            .unwrap()
            .status,
        404
    );
    let seen = seen.lock().unwrap();
    let lines: Vec<&str> = seen.iter().map(|s| s.1.as_str()).collect();
    assert_eq!(
        lines,
        [
            "GET /moved HTTP/1.1",
            "GET / HTTP/1.1",
            "POST /form HTTP/1.1",
            "GET /echo HTTP/1.1",
            "GET /none HTTP/1.1"
        ]
    );
    // Every request went over the first connection.
    assert!(
        seen.iter().all(|s| s.0 == 0),
        "{:?}",
        seen.iter().map(|s| s.0).collect::<Vec<_>>()
    );
}

#[test]
fn packed_answers_are_undone() {
    let (port, _) = server();
    let net = Net::new("test");
    let url = |path: &str| Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
    for path in ["/gz", "/zlib", "/bare"] {
        let got = net.fetch(&url(path), None, false, 1 << 20).unwrap();
        assert!(got.body == TEXT, "{path}");
    }
    let small = net.fetch(&url("/gz"), None, false, 1000).err().unwrap();
    assert!(small.contains("larger than"), "{small}");
    let other = net.fetch(&url("/br"), None, false, 1 << 20).err().unwrap();
    assert!(
        other.contains("packed with br, which test cannot undo"),
        "{other}"
    );
}

#[test]
fn byte_ranges() {
    let (port, seen) = server();
    let net = Net::new("test");
    let url = |path: &str| Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
    let all = file();
    let got = net
        .fetch_range(&url("/file"), 100, Some(299), 1 << 20)
        .unwrap();
    assert_eq!((got.status, got.range), (206, Some((100, 299, Some(5000)))));
    assert!(got.body == all[100..300]);
    // To the end, and through a redirect.
    let got = net.fetch_range(&url("/far"), 4990, None, 1 << 20).unwrap();
    assert_eq!(got.range, Some((4990, 4999, Some(5000))));
    assert!(got.body == all[4990..]);
    // A server that sends the whole says so by sending no range.
    let got = net
        .fetch_range(&url("/whole"), 100, Some(299), 1 << 20)
        .unwrap();
    assert_eq!((got.status, got.range, got.body.len()), (200, None, 5000));
    let seen = seen.lock().unwrap();
    // A range is asked for unpacked, and on the kept connection.
    assert!(
        seen[0].2.contains("Range: bytes=100-299\r\n")
            && seen[0].2.contains("Accept-Encoding: identity\r\n")
    );
    assert!(seen[2].2.contains("Range: bytes=4990-\r\n"));
    assert!(seen.iter().all(|s| s.0 == 0));
}

#[test]
fn random_numbers_come_and_differ() {
    let a = crate::place::random().unwrap();
    let b = crate::place::random().unwrap();
    assert_ne!(a, b);
    assert_ne!(a, [0u8; 64]);
    // Not a few values repeated.
    let mut seen = [false; 256];
    for byte in a.iter().chain(&b) {
        seen[usize::from(*byte)] = true;
    }
    assert!(seen.iter().filter(|s| **s).count() > 60);
}

#[test]
fn proxy_settings_are_read() {
    use crate::place::proxy_from;
    let plain = Some(("proxy.test".to_string(), 3128, None));
    assert_eq!(
        proxy_from("http://proxy.test:3128", None, "a.example"),
        plain
    );
    assert_eq!(proxy_from("proxy.test:3128/", None, "a.example"), plain);
    assert_eq!(
        proxy_from("http://me:secret@proxy.test", None, "a.example"),
        Some(("proxy.test".to_string(), 80, Some("me:secret".to_string())))
    );
    let no = Some("localhost, 127.0.0.1,.internal.test,*.corp.test,example.org");
    for spared in [
        "localhost",
        "127.0.0.1",
        "a.internal.test",
        "x.y.corp.test",
        "www.example.org",
        "EXAMPLE.org",
    ] {
        assert_eq!(
            proxy_from("http://proxy.test:3128", no, spared),
            None,
            "{spared}"
        );
    }
    for through in [
        "a.example",
        "notexample.org",
        "internal.test.evil",
        "127.0.0.10",
    ] {
        assert_eq!(
            proxy_from("http://proxy.test:3128", no, through),
            plain,
            "{through}"
        );
    }
    assert_eq!(crate::place::to_base64(b"me:secret"), "bWU6c2VjcmV0");
    assert_eq!(crate::place::to_base64(b"a"), "YQ==");
    assert_eq!(crate::place::to_base64(b"ab"), "YWI=");
}

/// A proxy that answers one CONNECT with `answer` and then sends back
/// what it is sent.
fn proxy(answer: &'static str) -> (u16, Arc<Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked: Arc<Mutex<String>> = Arc::default();
    let log = asked.clone();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut out = stream;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            *log.lock().unwrap() += &line;
        }
        out.write_all(answer.as_bytes()).unwrap();
        let mut buf = [0u8; 64];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out.write_all(&buf[..n]).is_err() {
                break;
            }
        }
    });
    (port, asked)
}

#[test]
fn a_proxy_is_asked_for_a_tunnel() {
    let to = Url::parse("https://www.example.org/").unwrap();
    let (port, asked) = proxy("HTTP/1.1 200 Connection established\r\nVia: test\r\n\r\n");
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    crate::tunnel(&mut s, &to, Some("me:secret")).unwrap();
    assert_eq!(
        *asked.lock().unwrap(),
        "CONNECT www.example.org:443 HTTP/1.1\r\nHost: www.example.org:443\r\n\
         Proxy-Authorization: Basic bWU6c2VjcmV0\r\n"
    );
    // Nothing after the proxy's blank line was taken: the next bytes
    // are the server's.
    s.write_all(b"hello").unwrap();
    let mut back = [0u8; 5];
    s.read_exact(&mut back).unwrap();
    assert_eq!(&back, b"hello");

    let (port, _) = proxy("HTTP/1.1 403 Forbidden\r\n\r\n");
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let e = crate::tunnel(&mut s, &to, None).unwrap_err();
    assert!(
        e.contains("refused www.example.org:443") && e.contains("403"),
        "{e}"
    );
}

#[test]
fn base64_reads_what_data_addresses_hold() {
    assert_eq!(crate::base64("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
    assert_eq!(crate::base64("aGk").as_deref(), Some(&b"hi"[..]));
    assert_eq!(crate::base64("a b"), None);
}
