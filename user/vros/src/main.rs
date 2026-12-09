//! `vros`: the command-line form of every shell action (DESIGN.md §3; M7,
//! docs/plans/M7.md step 4). It checks the line against the grammar
//! (`vros-command`), sends its canonical form to the shell over the
//! `control` capability and prints the answer. The shell runs the command,
//! exactly as it runs the same command from a key or the Lens, so the two
//! cannot drift apart.
//!
//! Exit status: 0 when the shell ran the command, 2 for a line that is not
//! a command, 1 when the shell refused or could not run it.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use vros_command::Command;
use vros_rt::sys;
use vros_rt::{MESSAGE_BYTES_MAX, env, println};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// How long to wait for the shell's answer.
const ANSWER_NS: u64 = 10_000_000_000;

fn main() -> i32 {
    let mut words: Vec<String> = Vec::from([String::from("vros")]);
    words.extend(
        env::args()
            .skip(1)
            .map(|a| String::from_utf8_lossy(a).into_owned()),
    );
    let line = words.join(" ");
    let command = match Command::parse(&line) {
        Ok(c) => c,
        Err(e) => {
            // Point at the word the parser stopped at.
            let at: usize = words[..e.word.min(words.len())]
                .iter()
                .map(|w| w.len() + 1)
                .sum();
            println!("vros: {}\n  {line}\n  {:at$}^", e.message, "");
            return 2;
        }
    };
    let Some(control) = env::capability("control") else {
        println!("vros: no control capability (only programs started with one can run commands)");
        return 1;
    };
    let line = alloc::format!("{command}");
    let mut buf = alloc::vec![0u8; MESSAGE_BYTES_MAX];
    buf[..line.len()].copy_from_slice(line.as_bytes());
    let deadline = vros_rt::clock_ns() + ANSWER_NS;
    let got = match sys::channel_call(control, &mut buf, line.len(), &mut [], 0, deadline) {
        Ok(got) => got,
        Err(e) => {
            println!("vros: the shell did not answer ({e:?})");
            return 1;
        }
    };
    let reply = &buf[..got.bytes];
    let Some((status, text)) = reply.split_first_chunk::<4>() else {
        println!("vros: the shell's answer is malformed");
        return 1;
    };
    let text = String::from_utf8_lossy(text);
    match i32::from_le_bytes(*status) {
        0 => {
            if !text.is_empty() {
                println!("{text}");
            }
            0
        }
        code => {
            let why = vros_rt::Error::from_code(code)
                .map_or(String::from("?"), |e| alloc::format!("{e:?}"));
            println!("vros: {text} ({why})");
            1
        }
    }
}
