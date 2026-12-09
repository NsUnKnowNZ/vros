//! `hello`: the smallest VROS package (docs/plans/M14.md). Prints a
//! greeting and its arguments (which package version runs is the store's
//! to say: `why`). `hello net` opens a TCP
//! connection, which needs the `network` permission this package does
//! not ask for: the call is refused and recorded in the process's denials
//! (the M14 exit test).
#![forbid(unsafe_code)]

use std::net::TcpStream;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    println!(
        "hello from the store; arguments: {}",
        if args.is_empty() {
            "none".into()
        } else {
            args.join(" ")
        }
    );
    if args.first().map(String::as_str) == Some("net") {
        match TcpStream::connect("10.0.2.2:80") {
            Ok(_) => println!("hello: network: connected (not expected)"),
            Err(e) => println!("hello: network: refused ({e})"),
        }
    }
}
