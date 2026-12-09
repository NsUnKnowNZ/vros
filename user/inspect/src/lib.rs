//! Reading the system through an `inspect` view: how processes came to run
//! (shared by `term`'s `why` and the shell's `vros why`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;

use vros_rt::sys;
use vros_rt::{Error, ProcessRecord, ProvenanceRecord, cause};

/// Most processes read from a view at once.
pub const MAX: usize = 64;

/// A provenance cause's name.
pub fn cause_name(c: u32) -> &'static str {
    match c {
        cause::BOOT => "Boot",
        cause::SERVICE => "Service",
        cause::USER_INTENT => "UserIntent",
        cause::SPAWNED => "Spawned",
        _ => "?",
    }
}

/// The processes in `view` (up to [`MAX`]).
pub fn processes(view: sys::Handle) -> Result<vec::Vec<ProcessRecord>, Error> {
    let mut records = vec![ProcessRecord::default(); MAX];
    let n = sys::account_processes(view, &mut records)?.min(MAX);
    records.truncate(n);
    Ok(records)
}

/// How process `pid` came to run, in a few lines: who started it and
/// when, the cause, its account, the reason and its program's hash.
pub fn why(view: sys::Handle, pid: u64) -> Result<String, String> {
    let mut buf = vec![0u8; MAX * ProvenanceRecord::SIZE];
    let found = match sys::account_provenances(view, &mut buf) {
        Ok(mut it) => it.find(|p| p.pid == pid),
        Err(e) => return Err(format!("{e:?}")),
    };
    let Some(p) = found else {
        return Err(format!("no process {pid} in view"));
    };
    let records = processes(view).unwrap_or_default();
    let name_of = |pid: u64| {
        records
            .iter()
            .find(|r| r.pid == pid)
            .map_or(String::from("?"), |r| r.name_str().into())
    };
    let hash: String = p.image[..6].iter().map(|b| format!("{b:02x}")).collect();
    let mut text = format!(
        "pid {} ({}): started by pid {} ({}) at {}.{:03} s\ncause {}",
        p.pid,
        name_of(p.pid),
        p.parent,
        name_of(p.parent),
        p.started_ns / 1_000_000_000,
        p.started_ns / 1_000_000 % 1000,
        cause_name(p.cause)
    );
    if p.cause == cause::USER_INTENT {
        text.push_str(&format!(" (intent {})", p.intent));
    }
    text.push_str(&format!(
        ", account {}\nreason \"{}\"\nimage blake3 {hash}…, {} bytes",
        p.account,
        p.reason_str(),
        p.image_len
    ));
    Ok(text)
}
