//! Host check of the client against a real server (dev only):
//! `cargo run --release -p vros-tls --example get -- HOST PORT ROOT.der [NAME]`.
use std::io::{Read, Write};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (host, port, root) = (&a[1], &a[2], std::fs::read(&a[3]).unwrap());
    let name = a.get(4).unwrap_or(host);
    let mut random = [0u8; 64];
    std::fs::File::open("/dev/urandom")
        .unwrap()
        .read_exact(&mut random)
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let roots = [root.as_slice()];
    let mut c = vros_tls::client::Client::new(name, random, Some(now), &roots);
    let mut s = std::net::TcpStream::connect(format!("{host}:{port}")).unwrap();
    let mut sent = false;
    let mut buf = [0u8; 16384];
    loop {
        let out = c.take_output();
        if !out.is_empty() {
            s.write_all(&out).unwrap();
        }
        if c.connected() && !sent {
            c.send(
                format!("GET /index.html HTTP/1.1\r\nHost: {name}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            );
            sent = true;
            continue;
        }
        let n = s.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        if let Err(e) = c.received(&buf[..n]) {
            println!("error: {e}");
            return;
        }
        let p = c.take_plain();
        if !p.is_empty() {
            print!("{}", String::from_utf8_lossy(&p));
        }
        if c.closed() {
            break;
        }
    }
    println!("\n[connected={} closed={}]", c.connected(), c.closed());
}
