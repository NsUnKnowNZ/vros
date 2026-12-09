//! `mkfs [--blank-only] [<device>]`: makes an empty VRFS volume
//! (docs/plans/M8.md) on a writable block device from `devmgr` (the
//! `devmgr` capability): the one named (an instance name such as
//! `blk-virtio@00:04.0`), or the first writable one. Everything on it is
//! lost. With `--blank-only` it only formats a blank device (its first
//! blocks all zero), never one that holds anything, even a damaged
//! volume. A std program.
//!
//! Formatting a device that `fs` has mounted would pull the volume from
//! under it; `fs` only mounts a device that held a volume when it looked,
//! so `--blank-only` is the safe form at start-up.
#![forbid(unsafe_code)]
#![feature(rustc_private)]

#[path = "../../fs/src/blk.rs"]
mod blk;

use blk::Blk;
use std::os::vros::rt::{clock_ns, env, process, sys};
use vros_vrfs::{BlockDevice, Fs};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let blank_only = args.iter().any(|a| a == "--blank-only");
    let wanted = args.iter().find(|a| !a.starts_with("--"));
    let Some(devmgr) = env::capability("connect:devmgr") else {
        eprintln!("mkfs: needs the devmgr capability");
        std::process::exit(2)
    };
    let mut list = [0u8; 1024];
    let n = process::list_devices(devmgr, "block", &mut list).unwrap_or(0);
    let names = String::from_utf8_lossy(&list[..n]).into_owned();
    for name in names.lines().filter(|l| !l.is_empty()) {
        if wanted.is_some_and(|w| w != name) {
            continue;
        }
        let blk = match process::open_device(devmgr, name).and_then(Blk::connect) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("mkfs: cannot use {name}: {e:?}");
                continue;
            }
        };
        if blk.info.read_only {
            if wanted.is_some() {
                eprintln!("mkfs: {name} is read-only");
                std::process::exit(1)
            }
            continue;
        }
        let mut blk = blk;
        if blank_only {
            // Blank: the first blocks (where superblocks go) all zero.
            let mut head = vec![0u8; 4 * vros_vrfs::BLOCK];
            match blk.read(0, &mut head) {
                Ok(()) if head.iter().all(|&b| b == 0) => {}
                Ok(()) => {
                    println!("mkfs: {name} is not blank; left alone");
                    return;
                }
                Err(e) => {
                    eprintln!("mkfs: cannot read {name}: {e:?}");
                    std::process::exit(1)
                }
            }
        }
        let mut uuid = [0u8; 16];
        if sys::random_get(&mut uuid).is_err() {
            uuid[..8].copy_from_slice(&clock_ns().to_le_bytes());
        }
        match Fs::format(blk, uuid, clock_ns()) {
            Ok(fs) => {
                println!(
                    "mkfs: {name}: {} blocks of {} bytes, {} free",
                    fs.blocks(),
                    vros_vrfs::BLOCK,
                    fs.free_blocks()
                );
                return;
            }
            Err(e) => {
                eprintln!("mkfs: formatting {name} failed: {e:?}");
                std::process::exit(1)
            }
        }
    }
    eprintln!(
        "mkfs: no writable block device{}",
        wanted.map_or(String::new(), |w| format!(" named {w}"))
    );
    std::process::exit(1)
}
