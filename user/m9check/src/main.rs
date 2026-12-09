//! `m9check`: the guest side of `cargo xtask test --m9` (docs/plans/M9.md
//! step 7). A std program.
//!
//! - `m9check fetch <host> <port> <path>`: resolves `host` (waiting for the
//!   network to come up), GETs `http://host:port/path` over
//!   `std::net::TcpStream`, and prints the body's size, BLAKE3, speed and
//!   the bytes `net` billed to this process's account.
//! - `m9check udp <host> <port>`: sends a datagram and prints the echo.
//! - `m9check denied`: run without the network capability; every socket
//!   call must fail with `PermissionDenied`, and the kernel must have
//!   recorded the attempts in this process's denials ring.
#![forbid(unsafe_code)]
#![feature(rustc_private)]

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("fetch") if args.len() == 5 => fetch(&args[2], &args[3], &args[4]),
        Some("udp") if args.len() == 4 => udp(&args[2], &args[3]),
        Some("denied") => denied(),
        _ => {
            eprintln!("usage: m9check fetch <host> <port> <path> | udp <host> <port> | denied");
            2
        }
    };
    std::process::exit(code);
}

/// Resolves `host:port`, retrying while the network comes up.
fn resolve(host: &str, port: u16) -> Option<std::net::SocketAddr> {
    let start = Instant::now();
    loop {
        match (host, port).to_socket_addrs() {
            Ok(mut a) => {
                if let Some(a) = a.next() {
                    println!(
                        "m9check: {host} is {} ({} ms)",
                        a.ip(),
                        start.elapsed().as_millis()
                    );
                    return Some(a);
                }
            }
            Err(e) if start.elapsed() > Duration::from_secs(30) => {
                println!("m9check: cannot resolve {host}: {e}");
                return None;
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn fetch(host: &str, port: &str, path: &str) -> i32 {
    let Ok(port) = port.parse::<u16>() else {
        println!("m9check: bad port {port}");
        return 2;
    };
    let Some(addr) = resolve(host, port) else {
        return 1;
    };
    let mut s = match TcpStream::connect(addr) {
        Ok(s) => s,
        Err(e) => {
            println!("m9check: connect {addr}: {e}");
            return 1;
        }
    };
    let request = format!("GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n");
    if let Err(e) = s.write_all(request.as_bytes()) {
        println!("m9check: send: {e}");
        return 1;
    }
    let start = Instant::now();
    let mut head = Vec::new();
    let mut hasher = vros_blake3::Hasher::new();
    let mut body = 0u64;
    let mut buf = vec![0u8; 64 << 10];
    let mut in_body = false;
    let mut total = request.len() as u64;
    loop {
        let n = match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                println!("m9check: receive after {body} body bytes: {e}");
                return 1;
            }
        };
        total += n as u64;
        if in_body {
            hasher.update(&buf[..n]);
            body += n as u64;
            continue;
        }
        head.extend_from_slice(&buf[..n]);
        if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = head.split_off(end + 4);
            hasher.update(&rest);
            body += rest.len() as u64;
            in_body = true;
        }
    }
    let secs = start.elapsed().as_secs_f64().max(1e-6);
    // The network panel as `net` shows it to this client, connection open.
    {
        use std::os::vros::rt::net;
        use std::os::vros::rt::netproto::sock::{DATA_MAX, HEAD, Head, op};
        let mut b = vec![0u8; HEAD + DATA_MAX];
        let head = Head {
            op: op::STATUS,
            ..Head::default()
        };
        match net::call(&mut b, &head, 0) {
            Ok(r) => {
                for l in String::from_utf8_lossy(&b[r]).lines() {
                    println!("m9check: panel: {l}");
                }
            }
            Err(e) => println!("m9check: panel: {e:?}"),
        }
    }
    let status =
        String::from_utf8_lossy(head.split(|&b| b == b'\r').next().unwrap_or(&[])).into_owned();
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    println!(
        "m9check: GET http://{host}:{port}{path}: {status}, {body} bytes in {} ms ({:.1} Mbit/s), blake3 {hex}",
        (secs * 1000.0) as u64,
        body as f64 * 8.0 / secs / 1e6
    );
    // What `net` reported to the kernel for this account.
    use std::os::vros::rt::{startup, sys};
    match sys::account_stats(startup::ACCOUNT) {
        Ok(a) => {
            let billed = a.net_rx_bytes + a.net_tx_bytes;
            println!(
                "m9check: moved {total} bytes; billed to this account: {} in, {} out ({billed}), {:.3}% apart; CPU billed by services {} us",
                a.net_rx_bytes,
                a.net_tx_bytes,
                (billed as f64 - total as f64).abs() * 100.0 / total as f64,
                a.billed_cpu_ns / 1000
            );
            0
        }
        Err(e) => {
            println!("m9check: moved {total} bytes; cannot read this account's statistics: {e:?}");
            1
        }
    }
}

fn udp(host: &str, port: &str) -> i32 {
    let Ok(port) = port.parse::<u16>() else {
        return 2;
    };
    let Some(addr) = resolve(host, port) else {
        return 1;
    };
    let result = UdpSocket::bind("0.0.0.0:0").and_then(|s| {
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        s.send_to(b"ping from VROS", addr)?;
        let mut b = [0u8; 256];
        let (n, from) = s.recv_from(&mut b)?;
        Ok((String::from_utf8_lossy(&b[..n]).into_owned(), from))
    });
    match result {
        Ok((text, from)) => {
            println!("m9check: UDP echo from {from}: {text}");
            0
        }
        Err(e) => {
            println!("m9check: UDP to {addr}: {e}");
            1
        }
    }
}

fn denied() -> i32 {
    let tcp = TcpStream::connect(("10.0.2.2", 80)).map(drop);
    let udp = UdpSocket::bind("0.0.0.0:0").map(drop);
    let dns = ("example.org", 80).to_socket_addrs().map(drop);
    let all_denied = [&tcp, &udp, &dns]
        .iter()
        .all(|r| matches!(r, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied));
    let show = |r: &std::io::Result<()>| match r {
        Ok(()) => "allowed".to_string(),
        Err(e) => format!("{e}"),
    };
    println!(
        "m9check: without the network capability: connect {}, bind {}, resolve {}",
        show(&tcp),
        show(&udp),
        show(&dns)
    );
    // The kernel's record of the attempts (the process's denials ring).
    use std::os::vros::rt::{absent, startup, sys};
    match sys::denials(startup::PROCESS) {
        Ok(d) => {
            let network: Vec<String> = d
                .iter()
                .filter(|d| d.handle == absent::NETWORK)
                .map(|d| format!("call {} error {}", d.call, d.error))
                .collect();
            println!(
                "m9check: denials ring: {} network denial(s) ({})",
                network.len(),
                network.join(", ")
            );
            if all_denied && network.len() >= 3 {
                0
            } else {
                1
            }
        }
        Err(e) => {
            println!("m9check: cannot read the denials ring: {e:?}");
            1
        }
    }
}
