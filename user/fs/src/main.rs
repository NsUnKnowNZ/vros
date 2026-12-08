//! `fs`: serves the boot archive (`vros-archive` format) over the
//! `vros_abi::fsproto` protocol (M3 step 6). A std program.
//!
//! Started with arguments `fs <archive handle> <control handle>`: the
//! archive is a read-only memory object; the control channel brings new
//! client channels (one handle per message), and each client channel is a
//! namespace rooted at the archive's root. Files are copied once into
//! memory objects of their own (`mo_copy`), and each `OPEN` hands out a
//! read-only duplicate (executable for programs).
#![forbid(unsafe_code)]
// `std::os::vros::rt` re-exports vros-rt, which std builds as a private
// dependency, so its items need `rustc_private` as well.
#![feature(rustc_private)]

use std::collections::HashMap;
use std::os::vros::rt::fsproto::{Stat, kind, op};
use std::os::vros::rt::sys::{self, Handle};
use std::os::vros::rt::{Error, MESSAGE_BYTES_MAX, WaitResult, perm, rights, signal};
use vros_archive::{Archive, EXECUTABLE, Node};

/// Waitset key of the control channel; clients use their handle number.
const CONTROL: u64 = u64::MAX;

/// Rights a client gets on a file's memory object.
const FILE_RIGHTS: u32 =
    rights::READ | rights::MAP | rights::INSPECT | rights::DUPLICATE | rights::TRANSFER;

struct Server<'a> {
    archive: Archive<'a>,
    /// The archive's memory object (files are copied out of it).
    archive_mo: Handle,
    /// Memory object per file index, made on first open.
    files: HashMap<usize, Handle>,
    waitset: Handle,
}

fn status(out: &mut Vec<u8>, result: Result<(), Error>) {
    out.clear();
    out.extend_from_slice(&result.map_or_else(Error::code, |()| 0).to_le_bytes());
}

impl<'a> Server<'a> {
    fn node(&self, path: &[u8]) -> Result<Node<'a>, Error> {
        if !(path.is_empty() || vros_archive::valid_path(path)) {
            return Err(Error::InvalidArgument);
        }
        self.archive.lookup(path).ok_or(Error::NotFound)
    }

    fn stat(node: &Node<'_>) -> Stat {
        match node {
            Node::File(f) => Stat {
                kind: kind::FILE,
                executable: f.flags & EXECUTABLE != 0,
                size: f.data.len() as u64,
            },
            Node::Dir => Stat {
                kind: kind::DIR,
                executable: false,
                size: 0,
            },
        }
    }

    /// The memory object of file `i`, made on first use: a kernel copy of
    /// its bytes in the archive, which is executable (and never writable)
    /// because the archive is.
    fn object(&mut self, i: usize, f: &vros_archive::File<'_>) -> Result<Handle, Error> {
        if let Some(&h) = self.files.get(&i) {
            return Ok(h);
        }
        let mo = if f.data.is_empty() {
            sys::mo_create(1)?
        } else {
            sys::mo_copy(self.archive_mo, f.offset as u64, f.data.len() as u64)?
        };
        self.files.insert(i, mo);
        Ok(mo)
    }

    /// Answers one request; returns the reply bytes and handles.
    fn answer(&mut self, request: &[u8], reply: &mut Vec<u8>) -> Result<Vec<Handle>, Error> {
        let (&code, path) = request.split_first().ok_or(Error::InvalidArgument)?;
        let mut stat = [0u8; Stat::SIZE];
        match code {
            op::STAT | op::OPEN => {
                let node = self.node(path)?;
                let s = Self::stat(&node);
                let handles = match node {
                    Node::File(f) if code == op::OPEN => {
                        let i = (0..self.archive.len())
                            .find(|&i| self.archive.file(i).is_some_and(|g| g.path == f.path))
                            .ok_or(Error::NotFound)?;
                        let mo = self.object(i, &f)?;
                        let extra = if s.executable { rights::EXECUTE } else { 0 };
                        vec![sys::handle_duplicate(mo, FILE_RIGHTS | extra)?]
                    }
                    _ => Vec::new(),
                };
                s.encode(&mut stat);
                status(reply, Ok(()));
                reply.extend_from_slice(&stat);
                Ok(handles)
            }
            op::READ_DIR => {
                if self.node(path)? != Node::Dir {
                    return Err(Error::WrongType);
                }
                status(reply, Ok(()));
                reply.extend_from_slice(&[0; 4]);
                let mut count = 0u32;
                for e in self.archive.list(path) {
                    if reply.len() + 3 + e.name.len() > MESSAGE_BYTES_MAX {
                        return Err(Error::BufferTooSmall);
                    }
                    reply.push(if e.dir { kind::DIR } else { kind::FILE });
                    reply.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
                    reply.extend_from_slice(e.name);
                    count += 1;
                }
                reply[4..8].copy_from_slice(&count.to_le_bytes());
                Ok(Vec::new())
            }
            op::CONNECT => {
                let (mine, theirs) = sys::channel_create()?;
                self.add_client(mine)?;
                status(reply, Ok(()));
                Ok(vec![theirs])
            }
            _ => Err(Error::InvalidArgument),
        }
    }

    fn add_client(&mut self, channel: Handle) -> Result<(), Error> {
        sys::waitset_add(
            self.waitset,
            channel,
            signal::READABLE | signal::PEER_CLOSED,
            u64::from(channel),
        )
    }

    fn serve_client(&mut self, channel: Handle, buf: &mut [u8], reply: &mut Vec<u8>) {
        let got = match sys::channel_recv(channel, buf, &mut [], 1) {
            Ok(got) => got,
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => {
                // Gone (or broken): forget it.
                let _ = sys::waitset_remove(self.waitset, u64::from(channel));
                let _ = sys::handle_close(channel);
                return;
            }
        };
        if got.call_id == 0 {
            return; // not a request
        }
        let handles = match self.answer(&buf[..got.bytes], reply) {
            Ok(h) => h,
            Err(e) => {
                status(reply, Err(e));
                Vec::new()
            }
        };
        if sys::channel_reply(channel, got.call_id, reply, &handles).is_err() {
            for h in handles {
                let _ = sys::handle_close(h);
            }
        }
    }

    fn serve_control(&mut self, control: Handle) {
        // A connection is one handle; the bytes (the client's name, from
        // the supervisor) are not needed.
        let mut name = [0u8; 64];
        let mut handles = [0; 1];
        if let Ok(got) = sys::channel_recv(control, &mut name, &mut handles, 1)
            && got.handles == 1
            && self.add_client(handles[0]).is_err()
        {
            let _ = sys::handle_close(handles[0]);
        }
    }
}

fn handle_arg(arg: Option<String>) -> Handle {
    arg.and_then(|a| a.parse().ok()).unwrap_or_else(|| {
        eprintln!("fs: usage: fs <archive handle> <control handle>");
        std::process::exit(2)
    })
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (archive_handle, control) = (handle_arg(args.next()), handle_arg(args.next()));
    let archive = archive_handle;
    let mut header = [0u8; 16];
    let len = sys::mo_read(archive, 0, &mut header)
        .ok()
        .map(|()| u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize);
    let bytes = len.and_then(|len| sys::vm_map(archive, 0, len, perm::READ).ok());
    let Some(archive) = bytes.as_ref().and_then(|m| Archive::parse(m.bytes())) else {
        eprintln!("fs: the boot archive is unreadable");
        std::process::exit(1)
    };
    let waitset = sys::waitset_create().unwrap_or_else(|e| {
        eprintln!("fs: no wait set: {e:?}");
        std::process::exit(1)
    });
    if sys::waitset_add(
        waitset,
        control,
        signal::READABLE | signal::PEER_CLOSED,
        CONTROL,
    )
    .is_err()
    {
        eprintln!("fs: bad control channel");
        std::process::exit(1)
    }
    println!("fs: serving {} files from the boot archive", archive.len());
    let mut server = Server {
        archive,
        archive_mo: archive_handle,
        files: HashMap::new(),
        waitset,
    };
    let mut buf = vec![0u8; MESSAGE_BYTES_MAX];
    let mut reply = Vec::with_capacity(MESSAGE_BYTES_MAX);
    let mut ready = [WaitResult::default(); 32];
    loop {
        let n = match sys::waitset_wait(waitset, &mut ready, 0) {
            Ok(n) => n,
            Err(_) => continue,
        };
        for r in &ready[..n] {
            if r.key == CONTROL {
                if r.bits & signal::READABLE == 0 && r.bits & signal::PEER_CLOSED != 0 {
                    // Whoever started us has gone; keep serving clients.
                    let _ = sys::waitset_remove(waitset, CONTROL);
                } else {
                    server.serve_control(control);
                }
            } else {
                server.serve_client(r.key as Handle, &mut buf, &mut reply);
            }
        }
    }
}
