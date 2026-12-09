//! The boot menu (docs/plans/M15.md, E4): shown only while Space is held
//! at power-on, checked once without waiting, so a normal start loses no
//! time. It lists the generations and starts the chosen one for this
//! boot only.

use crate::generation::Entry;
use alloc::string::String;
use core::time::Duration;
use uefi::proto::console::text::{Key, ScanCode};
use uefi::{boot, println, system};

/// Whether Space is held now (a key waiting in the firmware's buffer).
pub fn space_held() -> bool {
    system::with_stdin(|input| {
        let mut held = false;
        // Drain what is buffered; Space anywhere in it counts.
        while let Ok(Some(key)) = input.read_key() {
            if key == Key::Printable(uefi::Char16::try_from(' ').unwrap_or_default()) {
                held = true;
            }
        }
        held
    })
}

fn key() -> Key {
    loop {
        if let Some(k) = system::with_stdin(|input| input.read_key().ok().flatten()) {
            return k;
        }
        boot::stall(Duration::from_millis(10));
    }
}

fn draw(entries: &[Entry], at: usize, typed: &str) {
    system::with_stdout(|out| {
        let _ = out.clear();
    });
    println!("VROS boot menu: which system to start, for this boot only");
    println!();
    println!("   GEN  STATE     BASE");
    for (i, e) in entries.iter().enumerate() {
        println!(
            "{} {:>4}  {:<8}  {}",
            if i == at { '>' } else { ' ' },
            e.generation,
            e.state,
            e.base
        );
    }
    println!();
    println!("Up/Down and Enter, or type a number and Enter. Esc: start normally.");
    if !typed.is_empty() {
        println!("generation {typed}");
    }
}

/// Lets the user pick a generation; `None` = start normally.
pub fn run(entries: &[Entry]) -> Option<u32> {
    let mut at = 0;
    let mut typed = String::new();
    loop {
        draw(entries, at, &typed);
        match key() {
            Key::Special(ScanCode::ESCAPE) => return None,
            Key::Special(ScanCode::UP) => {
                at = at.saturating_sub(1);
                typed.clear();
            }
            Key::Special(ScanCode::DOWN) => {
                at = (at + 1).min(entries.len().saturating_sub(1));
                typed.clear();
            }
            Key::Printable(c) => match char::from(c) {
                '\r' | '\n' => {
                    let pick = if typed.is_empty() {
                        entries.get(at).map(|e| e.generation)
                    } else {
                        typed
                            .parse()
                            .ok()
                            .filter(|n| entries.iter().any(|e| e.generation == *n))
                    };
                    if let Some(n) = pick {
                        println!("boot: menu: starting generation {n} for this boot");
                        return Some(n);
                    }
                    typed.clear();
                }
                '\u{8}' => {
                    typed.pop();
                }
                d if d.is_ascii_digit() && typed.len() < 9 => typed.push(d),
                _ => {}
            },
            Key::Special(_) => {}
        }
    }
}
