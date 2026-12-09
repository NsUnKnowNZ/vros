//! The start-up block: what a spawner hands a std program besides handles
//! (ARCHITECTURE.md §9.2): its arguments, its environment (a plain
//! key/value list, nothing inherited implicitly) and which of its handles
//! are stdin, stdout, stderr, its filesystem namespace and the account it
//! may start programs in.
//!
//! The spawner writes the block into a memory object, passes that object in
//! `SpawnArgs::handles` and sets `SpawnArgs::arg` to [`ARG_FLAG`] | the
//! handle's number in the child. This is a user-space convention: the
//! kernel does not read the block.
//!
//! Layout (little-endian): a [`HEADER`]-byte header (`MAGIC`, `VERSION`,
//! total length, argc, envc, stdin, stdout, stderr, namespace, account,
//! network, each `u32`),
//! then each argument as `u32` length and bytes, then each variable as `u32` key
//! length, key, `u32` value length and value. Handle fields are numbers in
//! the child's handle table, 0 for none; a stdio field may also be
//! [`NULL`].

/// "VRSB".
pub const MAGIC: u32 = u32::from_le_bytes(*b"VRSB");
/// Layout version.
pub const VERSION: u32 = 3;
/// Bytes before the first argument.
pub const HEADER: usize = 44;
/// `SpawnArgs::arg` bit meaning "the low 32 bits name a start-up block".
pub const ARG_FLAG: u64 = 1 << 63;
/// Largest block a program accepts.
pub const MAX: usize = 1 << 20;
/// A stdio field meaning "nothing": reads see end of input, writes are
/// discarded.
pub const NULL: u32 = u32::MAX;

/// The handles a block names (numbers in the child, 0 for none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handles {
    /// Channel to read stdin from (none: stdin is empty).
    pub stdin: u32,
    /// Channel stdout goes to (none: the kernel console).
    pub stdout: u32,
    /// Channel stderr goes to (none: the kernel console).
    pub stderr: u32,
    /// Directory the process's paths resolve in (none: no filesystem).
    pub namespace: u32,
    /// Account (with `MANAGE`) the process may start programs in (none: it
    /// may not start programs).
    pub account: u32,
    /// Channel to `net`: the network capability (none: no network).
    pub network: u32,
}

/// Bytes [`encode`] writes for these arguments and variables.
pub fn encoded_len(args: &[&[u8]], env: &[(&[u8], &[u8])]) -> usize {
    HEADER
        + args.iter().map(|a| 4 + a.len()).sum::<usize>()
        + env
            .iter()
            .map(|(k, v)| 8 + k.len() + v.len())
            .sum::<usize>()
}

/// Writes a block into `out` and returns its length, or `None` if `out` is
/// shorter than [`encoded_len`] or the block would exceed [`MAX`].
pub fn encode(
    handles: Handles,
    args: &[&[u8]],
    env: &[(&[u8], &[u8])],
    out: &mut [u8],
) -> Option<usize> {
    let len = encoded_len(args, env);
    if len > out.len() || len > MAX {
        return None;
    }
    let mut at = 0;
    let mut put = |b: &[u8]| {
        out[at..at + b.len()].copy_from_slice(b);
        at += b.len();
    };
    for v in [
        MAGIC,
        VERSION,
        len as u32,
        args.len() as u32,
        env.len() as u32,
        handles.stdin,
        handles.stdout,
        handles.stderr,
        handles.namespace,
        handles.account,
        handles.network,
    ] {
        put(&v.to_le_bytes());
    }
    for a in args {
        put(&(a.len() as u32).to_le_bytes());
        put(a);
    }
    for (k, v) in env {
        put(&(k.len() as u32).to_le_bytes());
        put(k);
        put(&(v.len() as u32).to_le_bytes());
        put(v);
    }
    Some(len)
}

/// A checked block: every length in it is known to fit.
#[derive(Clone, Copy, Debug)]
pub struct Block<'a> {
    /// The handles it names.
    pub handles: Handles,
    argc: usize,
    envc: usize,
    bytes: &'a [u8],
}

/// Splits `n` length-prefixed strings off `bytes`.
fn strings(bytes: &[u8], n: usize) -> Option<&[u8]> {
    let mut rest = bytes;
    for _ in 0..n {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        rest = tail.get(len..)?;
    }
    Some(rest)
}

impl<'a> Block<'a> {
    /// Checks a block; `None` if it is malformed.
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        let header = bytes.get(..HEADER)?;
        let word =
            |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        if word(0) != MAGIC || word(4) != VERSION {
            return None;
        }
        let len = word(8) as usize;
        let (argc, envc) = (word(12) as usize, word(16) as usize);
        let body = bytes.get(HEADER..len)?;
        let after_args = strings(body, argc)?;
        let rest = strings(after_args, envc.checked_mul(2)?)?;
        Some(Self {
            handles: Handles {
                stdin: word(20),
                stdout: word(24),
                stderr: word(28),
                namespace: word(32),
                account: word(36),
                network: word(40),
            },
            argc,
            envc,
            bytes: &body[..body.len() - rest.len()],
        })
    }

    /// Total length from a block's first [`HEADER`] bytes (to know how much
    /// to read or map), if they start a block.
    pub fn length(header: &[u8]) -> Option<usize> {
        let word = |i: usize| Some(u32::from_le_bytes(header.get(i..i + 4)?.try_into().ok()?));
        (word(0)? == MAGIC && word(4)? == VERSION).then_some(word(8)? as usize)
    }

    /// Number of arguments.
    pub fn argc(&self) -> usize {
        self.argc
    }

    /// The arguments, in order.
    pub fn args(&self) -> Strings<'a> {
        Strings {
            rest: self.bytes,
            left: self.argc,
        }
    }

    /// The environment as (key, value) pairs, in order.
    pub fn env(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> + use<'a> {
        let rest = strings(self.bytes, self.argc).unwrap_or_default();
        let mut s = Strings {
            rest,
            left: self.envc * 2,
        };
        core::iter::from_fn(move || Some((s.next()?, s.next()?)))
    }
}

/// Iterator over length-prefixed strings checked by [`Block::parse`].
#[derive(Clone, Debug, Default)]
pub struct Strings<'a> {
    rest: &'a [u8],
    left: usize,
}

impl<'a> Iterator for Strings<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        if self.left == 0 {
            return None;
        }
        let (len, tail) = self.rest.split_first_chunk::<4>()?;
        let (s, rest) = tail.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        self.rest = rest;
        self.left -= 1;
        Some(s)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for Strings<'_> {}
