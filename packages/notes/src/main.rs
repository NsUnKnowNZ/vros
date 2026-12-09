//! `notes`: one-line notes in `notes.txt` in the home directory (an
//! example package for docs/plans/M14.md; permission `home`).
//!
//! - `notes`: lists them, numbered.
//! - `notes add TEXT...`: adds one.
//! - `notes clear`: deletes them all.
#![forbid(unsafe_code)]

use std::fs;
use std::io::Write;

const FILE: &str = "notes.txt";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None => list(),
        Some("add") if args.len() > 1 => add(&args[1..].join(" ")),
        Some("clear") => fs::remove_file(FILE).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        }),
        _ => {
            println!("usage: notes | notes add TEXT | notes clear");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        println!("notes: {FILE}: {e}");
        std::process::exit(1);
    }
}

fn list() -> std::io::Result<()> {
    let text = match fs::read_to_string(FILE) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        println!("no notes");
    }
    for (i, l) in lines.iter().enumerate() {
        println!("{:>3}  {l}", i + 1);
    }
    Ok(())
}

fn add(text: &str) -> std::io::Result<()> {
    let line = text.replace('\n', " ");
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(FILE)?;
    writeln!(f, "{line}")?;
    println!("added note: {line}");
    Ok(())
}
