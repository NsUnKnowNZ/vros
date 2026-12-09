//! `cargo xtask test --m9`: the M9 exit criterion (docs/plans/M9.md step 7).
//!
//! The harness serves, on the host's loopback (QEMU's user networking shows
//! it to the guest as 10.0.2.2): HTTP with a 64 MiB file of known bytes,
//! DNS answering `files.vros.test` with 10.0.2.2, and a UDP echo. The M9
//! image (`tools/m9/manifest.toml`) runs `net` (told the DNS server's port)
//! and `m9check`: a program without the network capability, a UDP round
//! trip, then the GET. Checks: a DHCP lease; the name resolves through the
//! harness's DNS server; the body's size and BLAKE3 match; the speed (at
//! least 200 Mbit/s with hardware acceleration, reported only under TCG);
//! the bytes `net` billed to `m9check`'s account match the bytes moved
//! within 1%; the denied program's calls fail and the kernel records them
//! in its denials ring; the network panel lists the connection.

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build};
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const SIZE: usize = 64 << 20;
const NAME: &str = "files.vros.test";
/// Least speed with hardware acceleration, Mbit/s.
const MIN_MBIT: f64 = 200.0;

fn line<'a>(session: &'a Session, text: &str) -> Option<&'a str> {
    session
        .lines
        .iter()
        .find(|(_, l)| l.contains(text))
        .map(|(_, l)| l.as_str())
}

/// The file's bytes: a fixed pseudo-random sequence.
fn content() -> Vec<u8> {
    let mut state = 0x6d39_u64;
    let mut out = Vec::with_capacity(SIZE);
    while out.len() < SIZE {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out
}

/// Answers every query with one A record, 10.0.2.2; counts queries.
fn dns_answer(query: &[u8]) -> Option<Vec<u8>> {
    if query.len() < 12 {
        return None;
    }
    // The question: labels up to the zero byte, then type and class.
    let mut at = 12;
    while *query.get(at)? != 0 {
        at += 1 + usize::from(query[at]);
    }
    let question = query.get(12..at + 5)?;
    let mut r = Vec::with_capacity(64);
    r.extend_from_slice(&query[..2]);
    r.extend_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
    r.extend_from_slice(question);
    r.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 2, 2]);
    Some(r)
}

struct Servers {
    http: u16,
    dns: u16,
    udp: u16,
    queries: Arc<AtomicU64>,
    served: Arc<AtomicU64>,
}

fn serve(body: Arc<Vec<u8>>) -> Result<Servers> {
    let err = |e: std::io::Error| format!("harness server: {e}");
    let http = TcpListener::bind("127.0.0.1:0").map_err(err)?;
    let dns = UdpSocket::bind("127.0.0.1:0").map_err(err)?;
    let udp = UdpSocket::bind("127.0.0.1:0").map_err(err)?;
    let s = Servers {
        http: http.local_addr().map_err(err)?.port(),
        dns: dns.local_addr().map_err(err)?.port(),
        udp: udp.local_addr().map_err(err)?.port(),
        queries: Arc::new(AtomicU64::new(0)),
        served: Arc::new(AtomicU64::new(0)),
    };
    let served = Arc::clone(&s.served);
    std::thread::spawn(move || {
        for c in http.incoming().flatten() {
            let body = Arc::clone(&body);
            let served = Arc::clone(&served);
            std::thread::spawn(move || {
                let mut c = c;
                let mut req = Vec::new();
                let mut b = [0u8; 4096];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => req.extend_from_slice(&b[..n]),
                    }
                }
                let head = format!("HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                if c.write_all(head.as_bytes()).is_ok() && c.write_all(&body).is_ok() {
                    served.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    let queries = Arc::clone(&s.queries);
    std::thread::spawn(move || {
        let mut b = [0u8; 512];
        while let Ok((n, from)) = dns.recv_from(&mut b) {
            if let Some(r) = dns_answer(&b[..n]) {
                queries.fetch_add(1, Ordering::Relaxed);
                let _ = dns.send_to(&r, from);
            }
        }
    });
    std::thread::spawn(move || {
        let mut b = [0u8; 2048];
        while let Ok((n, from)) = udp.recv_from(&mut b) {
            let mut r = b"echo: ".to_vec();
            r.extend_from_slice(&b[..n]);
            let _ = udp.send_to(&r, from);
        }
    });
    Ok(s)
}

/// `cargo xtask test --m9`.
pub fn run() -> Result<()> {
    let body = Arc::new(content());
    let hash: String = vros_blake3::hash(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let servers = serve(Arc::clone(&body))?;
    build::set_m9_ports(servers.http, servers.dns, servers.udp);
    let image = build::image(build::Kind::M9, None)?;
    println!("M9 image: {}", image.summary());
    let session = boot_with(&image.path, 4, false, Duration::from_secs(300), &mut |_| {
        Vec::new()
    })?;
    let accelerated = crate::qemu::accelerated();
    let mut checks = Vec::new();
    let lease = line(&session, "net: DHCP lease ");
    checks.push(Check {
        name: "a DHCP lease from QEMU's user networking",
        ok: lease.is_some_and(|l| l.contains("10.0.2.15")),
        detail: lease.unwrap_or("no lease line").to_string(),
    });
    let resolved = line(&session, &format!("m9check: {NAME} is 10.0.2.2"));
    let queries = servers.queries.load(Ordering::Relaxed);
    checks.push(Check {
        name: "DNS resolves a name the harness serves",
        ok: resolved.is_some() && queries > 0,
        detail: format!(
            "{}; the harness answered {queries} quer{}",
            resolved.unwrap_or("not resolved"),
            if queries == 1 { "y" } else { "ies" }
        ),
    });
    let get = line(&session, "m9check: GET ");
    let field = |l: &str, after: &str| -> Option<String> {
        Some(
            l.split(after)
                .nth(1)?
                .split([' ', ',', '('])
                .next()?
                .to_string(),
        )
    };
    let bytes = get
        .and_then(|l| field(l, "OK, "))
        .and_then(|b| b.parse::<usize>().ok());
    let got_hash = get.and_then(|l| field(l, "blake3 "));
    checks.push(Check {
        name: "HTTP GET of 64 MiB over std::net matches the host's BLAKE3",
        ok: bytes == Some(SIZE) && got_hash.as_deref() == Some(hash.as_str()),
        detail: format!(
            "{} (host: {SIZE} bytes, blake3 {hash})",
            get.unwrap_or("no GET line")
        ),
    });
    let mbit = get
        .and_then(|l| l.split(" ms (").nth(1))
        .and_then(|r| r.split(' ').next())
        .and_then(|m| m.parse::<f64>().ok());
    checks.push(Check {
        name: "at least 200 Mbit/s (enforced with hardware acceleration)",
        ok: mbit.is_some_and(|m| m >= MIN_MBIT) || (!accelerated && mbit.is_some()),
        detail: match mbit {
            Some(m) if accelerated => format!("{m:.1} Mbit/s"),
            Some(m) => format!("{m:.1} Mbit/s under TCG (reported, not enforced)"),
            None => "no speed".into(),
        },
    });
    let billed = line(&session, "m9check: moved ");
    // "..., 0.000% apart; ...": the number before "% apart".
    let apart = billed
        .and_then(|l| l.split("% apart").next())
        .and_then(|p| p.rsplit(' ').next())
        .and_then(|p| p.parse::<f64>().ok());
    checks.push(Check {
        name: "bytes billed to the client's account match the bytes moved within 1%",
        ok: apart.is_some_and(|a| a <= 1.0),
        detail: billed.unwrap_or("no billing line").to_string(),
    });
    let denied = line(&session, "m9check: without the network capability:");
    let ring = line(&session, "m9check: denials ring:");
    let ring_count = ring
        .and_then(|l| field(l, "ring: "))
        .and_then(|n| n.parse::<u32>().ok());
    checks.push(Check {
        name: "a program without the network capability is refused, and its denials ring records it",
        ok: denied.is_some_and(|l| l.matches("access denied").count() == 3)
            && ring_count.is_some_and(|n| n >= 3),
        detail: format!(
            "{}; {}",
            denied.unwrap_or("no denied line"),
            ring.unwrap_or("no ring line")
        ),
    });
    let echo = line(&session, "m9check: UDP echo from 10.0.2.2:");
    checks.push(Check {
        name: "a UDP datagram goes to the host and its echo comes back",
        ok: echo.is_some_and(|l| l.ends_with("echo: ping from VROS")),
        detail: echo.unwrap_or("no echo line").to_string(),
    });
    let panel: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.split("m9check: panel: ").nth(1))
        .collect();
    checks.push(Check {
        name: "the network panel shows the address, the client and its connection",
        ok: panel.iter().any(|l| l.starts_with("address 10.0.2.15"))
            && panel.iter().any(|l| l.starts_with("client m9check in "))
            && panel
                .iter()
                .any(|l| l.contains(&format!("-> 10.0.2.2:{}", servers.http))),
        detail: panel.join(" | "),
    });
    checks.push(Check {
        name: "m9check ends cleanly",
        ok: session.failure.is_none()
            && line(&session, "supervisor: m9check (pid")
                .is_some_and(|l| l.contains("exited with 0")),
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.0} s", session.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M9 networking, 4 CPU(s) ({})\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("m9-report.txt", &report, ok);
    if ok {
        println!("M9 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M9 checks FAILED (reports in build/)".into())
    }
}
