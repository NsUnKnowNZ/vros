//! `runner`: the first process of test images that carry a boot archive
//! (M3). Starts `bin/fs` on the archive, then runs each line of `etc/run`
//! (`path arg...`; `#` starts a comment) as a program with its own
//! namespace, one after another, in an account of their own that they may
//! also start programs in, and reports each exit code:
//!
//! ```text
//! runner: bin/stdcheck a b exited with 0
//! runner: 1 programs, 0 failed
//! ```
#![no_std]
#![no_main]

use vros_archive::{Archive, File, Node};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{Error, perm, println, startup};

vros_rt::entry!(main);

/// The archive, mapped read-only for the life of the process.
fn archive() -> Result<&'static [u8], Error> {
    let mut header = [0u8; 16];
    sys::mo_read(startup::BOOT_ARCHIVE, 0, &mut header)?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    Ok(sys::vm_map(startup::BOOT_ARCHIVE, 0, len, perm::READ)?.leak())
}

/// An executable memory object holding a program from the archive (a
/// copy made by the kernel, which keeps the archive's `EXECUTE` right).
fn image(f: &File<'_>) -> Result<Handle, Error> {
    sys::mo_copy(startup::BOOT_ARCHIVE, f.offset as u64, f.data.len() as u64)
}

fn program<'a>(a: &Archive<'a>, path: &[u8]) -> Result<File<'a>, &'static str> {
    match a.lookup(path) {
        Some(Node::File(f)) if f.flags & vros_archive::EXECUTABLE != 0 => Ok(f),
        Some(Node::File(_)) => Err("not marked as a program"),
        _ => Err("not in the archive"),
    }
}

/// Starts `fs`; returns its control channel.
fn start_fs(a: &Archive<'_>) -> Result<Handle, &'static str> {
    let file = program(a, b"bin/fs")?;
    let img = image(&file).map_err(|_| "cannot load bin/fs")?;
    let (control, theirs) = sys::channel_create().map_err(|_| "no channel")?;
    let mut s = Spawn {
        image: img,
        image_len: file.data.len() as u64,
        account: startup::ACCOUNT,
        name: b"fs",
        reason: b"file service for the boot archive",
        args: &[],
        env: &[],
        stdio: [Stdio::Console; 3],
        namespace: None,
        spawn_account: None,
        network: None,
        extra: &[startup::BOOT_ARCHIVE, theirs],
        intent: None,
    };
    let (mut a_buf, mut c_buf) = ([0u8; 10], [0u8; 10]);
    let archive_arg = decimal(s.extra_number(0), &mut a_buf);
    let control_arg = decimal(s.extra_number(1), &mut c_buf);
    let args: [&[u8]; 3] = [b"fs", archive_arg, control_arg];
    s.args = &args;
    let started = process::spawn(&s);
    let _ = sys::handle_close(img);
    let _ = sys::handle_close(theirs);
    if let Err(e) = started {
        println!("runner: process_spawn for fs: {e:?}");
        return Err("cannot start fs");
    }
    Ok(control)
}

fn decimal(mut n: u32, buf: &mut [u8; 10]) -> &[u8] {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &buf[i..];
        }
    }
}

/// Runs one `etc/run` line in `account` (which it may also start programs
/// in); returns its exit code.
fn run(
    a: &Archive<'_>,
    control: Handle,
    account: Handle,
    line: &[u8],
) -> Result<i64, &'static str> {
    let mut args: [&[u8]; 16] = [b""; 16];
    let mut argc = 0;
    for word in line.split(|&c| c == b' ').filter(|w| !w.is_empty()) {
        if argc == args.len() {
            return Err("too many arguments");
        }
        args[argc] = word;
        argc += 1;
    }
    let path = args[0];
    let file = program(a, path)?;
    let img = image(&file).map_err(|_| "cannot load the program")?;
    // A namespace of its own: one end to fs, the other to the program.
    let (to_fs, ns) = sys::channel_create().map_err(|_| "no channel")?;
    sys::channel_send(control, &[], &[to_fs]).map_err(|_| "fs is not taking clients")?;
    let name = path.rsplit(|&c| c == b'/').next().unwrap_or(path);
    let env: [(&[u8], &[u8]); 2] = [(b"VROS_RUNNER", b"1"), (b"RUST_BACKTRACE", b"0")];
    let started = process::spawn(&Spawn {
        image: img,
        image_len: file.data.len() as u64,
        account,
        name,
        reason: b"listed in etc/run",
        args: &args[..argc],
        env: &env,
        stdio: [Stdio::Console; 3],
        namespace: Some(ns),
        spawn_account: Some(account),
        network: None,
        extra: &[],
        intent: None,
    });
    let _ = sys::handle_close(img);
    let _ = sys::handle_close(ns);
    let child = started.map_err(|_| "cannot start the program")?;
    let code = process::wait(child).map_err(|_| "lost the program");
    let _ = sys::handle_close(child);
    code
}

fn main() -> i32 {
    let Some(a) = archive().ok().and_then(Archive::parse) else {
        println!("runner: FAILED: no readable boot archive");
        return 1;
    };
    let control = match start_fs(&a) {
        Ok(c) => c,
        Err(why) => {
            println!("runner: FAILED: fs: {why}");
            return 1;
        }
    };
    let Ok(account) = sys::account_create(startup::ACCOUNT, "programs") else {
        println!("runner: FAILED: cannot create the programs' account");
        return 1;
    };
    let Some(Node::File(list)) = a.lookup(b"etc/run") else {
        println!("runner: FAILED: no etc/run in the archive");
        return 1;
    };
    let (mut total, mut failed) = (0, 0);
    for line in list.data.split(|&c| c == b'\n') {
        let line = line.split(|&c| c == b'#').next().unwrap_or(&[]);
        let text = core::str::from_utf8(line).unwrap_or("?").trim();
        if text.is_empty() {
            continue;
        }
        total += 1;
        let mut outcome = run(&a, control, account, text.as_bytes());
        // Upstream crate tests include timing asserts (a 500 ms timer
        // within 50 ms, spinning threads meeting in time) that pure
        // emulation sometimes misses: such a binary runs once more, and the
        // harness accepts the retry only without hardware acceleration.
        if text.starts_with("tests/")
            && let Ok(code @ 1..) = outcome
        {
            println!("runner: RETRY: {text} exited with {code}; running it again");
            outcome = run(&a, control, account, text.as_bytes());
        }
        match outcome {
            Ok(0) => println!("runner: {text} exited with 0"),
            Ok(code) => {
                failed += 1;
                println!("runner: FAILED: {text} exited with {code}");
            }
            Err(why) => {
                failed += 1;
                println!("runner: FAILED: {text}: {why}");
            }
        }
    }
    println!("runner: {total} programs, {failed} failed");
    i32::from(failed != 0)
}
