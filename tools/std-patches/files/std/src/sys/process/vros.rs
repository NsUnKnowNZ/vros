//! `std::process` over `vros_rt::process`: a program is a file the
//! namespace serves as an executable memory object; the child gets the
//! arguments and environment in its start-up block, its own channel to the
//! parent's namespace, and channels (or the parent's own) as stdio.

use super::env::{CommandEnv, CommandEnvs, CommandResolvedEnvs};
pub use crate::ffi::OsString as EnvKey;
use crate::ffi::{OsStr, OsString};
use crate::num::NonZero;
use crate::path::Path;
use crate::process::StdioPipes;
use crate::sys::fs::File;
use crate::sys::map_vros_error;
use crate::sys::pipe::Pipe;
use crate::{fmt, io};
use vros_rt::process::{self as rt, Spawn};
use vros_rt::sys::{self, Handle};
use vros_rt::{block, fs, fsproto, startup};

pub enum Stdio {
    Inherit,
    Null,
    MakePipe,
    ParentStdout,
    ParentStderr,
    /// An existing pipe end (from another child or `io::pipe`).
    Pipe(Pipe),
    /// Files cannot be stdio yet: spawning with one fails.
    #[allow(dead_code)]
    File(File),
}

/// A stdio number from the start-up block as a child's stream.
fn from_block(n: u32) -> rt::Stdio {
    match n {
        0 => rt::Stdio::Console,
        block::NULL => rt::Stdio::Null,
        h => rt::Stdio::Channel(h),
    }
}

/// Which way a child's stream flows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    In,
    Out,
}

impl Stdio {
    /// The child's stream `i`, plus the parent's end of a new pipe and
    /// the child's end to close once it has started.
    fn to_child(&self, i: usize) -> io::Result<(rt::Stdio, Option<Pipe>, Option<Handle>)> {
        let own = vros_rt::env::handles();
        let parent = [own.stdin, own.stdout, own.stderr];
        Ok(match self {
            Stdio::Inherit => (from_block(parent[i]), None, None),
            Stdio::Null => (rt::Stdio::Null, None, None),
            Stdio::ParentStdout => (from_block(own.stdout), None, None),
            Stdio::ParentStderr => (from_block(own.stderr), None, None),
            Stdio::Pipe(p) => (rt::Stdio::Channel(p.handle()), None, None),
            Stdio::MakePipe => {
                let flow = if i == 0 { Flow::In } else { Flow::Out };
                let (a, b) = sys::channel_create().map_err(map_vros_error)?;
                let (child, ours) = if flow == Flow::In { (a, b) } else { (b, a) };
                (rt::Stdio::Channel(child), Some(Pipe::from_handle(ours)), Some(child))
            }
            Stdio::File(_) => {
                return Err(io::const_error!(
                    io::ErrorKind::Unsupported,
                    "a file cannot be a child's stdio yet",
                ));
            }
        })
    }
}

pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env: CommandEnv,
    cwd: Option<OsString>,
    stdin: Option<Stdio>,
    stdout: Option<Stdio>,
    stderr: Option<Stdio>,
    account: Option<Handle>,
    reason: Option<String>,
}

/// Closes handles when dropped (the parent's copies of what it passed).
struct CloseOnDrop(Vec<Handle>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        for &h in &self.0 {
            let _ = sys::handle_close(h);
        }
    }
}

impl Command {
    pub fn new(program: &OsStr) -> Command {
        Command {
            program: program.to_owned(),
            args: Vec::new(),
            env: Default::default(),
            cwd: None,
            stdin: None,
            stdout: None,
            stderr: None,
            account: None,
            reason: None,
        }
    }

    pub fn arg(&mut self, arg: &OsStr) {
        self.args.push(arg.to_owned());
    }

    pub fn env_mut(&mut self) -> &mut CommandEnv {
        &mut self.env
    }

    pub fn cwd(&mut self, dir: &OsStr) {
        self.cwd = Some(dir.to_owned());
    }

    pub fn stdin(&mut self, stdin: Stdio) {
        self.stdin = Some(stdin);
    }

    pub fn stdout(&mut self, stdout: Stdio) {
        self.stdout = Some(stdout);
    }

    pub fn stderr(&mut self, stderr: Stdio) {
        self.stderr = Some(stderr);
    }

    /// `CommandExt::account`.
    pub fn set_account(&mut self, account: Handle) {
        self.account = Some(account);
    }

    /// `CommandExt::reason`.
    pub fn set_reason(&mut self, reason: &str) {
        self.reason = Some(reason.to_owned());
    }

    pub fn get_program(&self) -> &OsStr {
        &self.program
    }

    pub fn get_args(&self) -> CommandArgs<'_> {
        CommandArgs { iter: self.args.iter() }
    }

    pub fn get_envs(&self) -> CommandEnvs<'_> {
        self.env.iter()
    }

    pub fn get_env_clear(&self) -> bool {
        self.env.does_clear()
    }

    pub fn get_resolved_envs(&self) -> CommandResolvedEnvs {
        CommandResolvedEnvs::new(self.env.capture())
    }

    pub fn get_current_dir(&self) -> Option<&Path> {
        self.cwd.as_ref().map(Path::new)
    }

    pub fn spawn(
        &mut self,
        default: Stdio,
        needs_stdin: bool,
    ) -> io::Result<(Process, StdioPipes)> {
        if self.cwd.is_some() {
            return Err(io::const_error!(
                io::ErrorKind::Unsupported,
                "VROS has no working directories: paths resolve in the namespace",
            ));
        }
        let program = self.program.as_encoded_bytes();
        let (stat, image) = fs::open(program).map_err(map_vros_error)?;
        let Some(image) = image else {
            return Err(io::const_error!(io::ErrorKind::IsADirectory, "the program is a directory"));
        };
        let mut close = CloseOnDrop(vec![image]);
        if stat.kind != fsproto::kind::FILE || !stat.executable {
            return Err(io::const_error!(
                io::ErrorKind::PermissionDenied,
                "the file is not marked as a program",
            ));
        }
        let account = match self.account {
            Some(a) => a,
            None => rt::spawn_account().map_err(|_| {
                io::const_error!(
                    io::ErrorKind::PermissionDenied,
                    "this process was given no account to start programs in",
                )
            })?,
        };
        let namespace = match fs::connect() {
            Ok(ns) => {
                close.0.push(ns);
                Some(ns)
            }
            Err(vros_rt::Error::AccessDenied) => None,
            Err(e) => return Err(map_vros_error(e)),
        };

        let null = Stdio::Null;
        let streams = [
            self.stdin.as_ref().unwrap_or(if needs_stdin { &default } else { &null }),
            self.stdout.as_ref().unwrap_or(&default),
            self.stderr.as_ref().unwrap_or(&default),
        ];
        let mut stdio = [rt::Stdio::Console; 3];
        let mut ours: [Option<Pipe>; 3] = [None, None, None];
        for (i, s) in streams.into_iter().enumerate() {
            let (child, pipe, theirs) = s.to_child(i)?;
            stdio[i] = child;
            ours[i] = pipe;
            close.0.extend(theirs);
        }

        let mut args: Vec<&[u8]> = vec![program];
        args.extend(self.args.iter().map(|a| a.as_encoded_bytes()));
        let env = self.env.capture();
        let env: Vec<(&[u8], &[u8])> =
            env.iter().map(|(k, v)| (k.as_encoded_bytes(), v.as_encoded_bytes())).collect();
        let name = program.rsplit(|&c| c == b'/').next().unwrap_or(program);
        let reason = self.reason.as_deref().unwrap_or("std::process::Command");

        let handle = rt::spawn(&Spawn {
            image,
            image_len: stat.size,
            account,
            name,
            reason: reason.as_bytes(),
            args: &args,
            env: &env,
            stdio,
            namespace,
            spawn_account: Some(account),
            network: None,
            extra: &[],
            intent: None,
        })
        .map_err(map_vros_error)?;
        drop(close);
        let pid = rt::id(handle).unwrap_or(0) as u32;
        let [stdin, stdout, stderr] = ours;
        Ok((Process { handle, pid }, StdioPipes { stdin, stdout, stderr }))
    }
}

pub fn output(cmd: &mut Command) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let (mut process, mut pipes) = cmd.spawn(Stdio::MakePipe, false)?;
    drop(pipes.stdin.take());
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let read = match (pipes.stdout.take(), pipes.stderr.take()) {
        (None, None) => Ok(()),
        (Some(out), None) => out.read_to_end(&mut stdout).map(drop),
        (None, Some(err)) => err.read_to_end(&mut stderr).map(drop),
        (Some(out), Some(err)) => read_output(out, &mut stdout, err, &mut stderr),
    };
    // Both pipes are at their end: the child closed them, usually by
    // exiting.
    let status = process.wait()?;
    read?;
    Ok((status, stdout, stderr))
}

impl From<ChildPipe> for Stdio {
    fn from(pipe: ChildPipe) -> Stdio {
        Stdio::Pipe(pipe)
    }
}

impl From<io::Stdout> for Stdio {
    fn from(_: io::Stdout) -> Stdio {
        Stdio::ParentStdout
    }
}

impl From<io::Stderr> for Stdio {
    fn from(_: io::Stderr) -> Stdio {
        Stdio::ParentStderr
    }
}

impl From<File> for Stdio {
    fn from(file: File) -> Stdio {
        Stdio::File(file)
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            f.debug_struct("Command")
                .field("program", &self.program)
                .field("args", &self.args)
                .field("env", &self.env)
                .finish_non_exhaustive()
        } else {
            for (key, value) in self.get_envs() {
                if let Some(value) = value {
                    write!(f, "{}={value:?} ", key.to_string_lossy())?;
                }
            }
            write!(f, "{:?}", self.program)?;
            for arg in &self.args {
                write!(f, " {arg:?}")?;
            }
            Ok(())
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug, Default)]
pub struct ExitStatus(i32);

impl ExitStatus {
    pub fn exit_ok(&self) -> Result<(), ExitStatusError> {
        match NonZero::new(self.0) {
            None => Ok(()),
            Some(code) => Err(ExitStatusError(code)),
        }
    }

    pub fn code(&self) -> Option<i32> {
        Some(self.0)
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if i64::from(self.0) == rt::KILLED {
            write!(f, "exit code: {} (killed?)", self.0)
        } else {
            write!(f, "exit code: {}", self.0)
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub struct ExitStatusError(NonZero<i32>);

impl Into<ExitStatus> for ExitStatusError {
    fn into(self) -> ExitStatus {
        ExitStatus(self.0.get())
    }
}

impl ExitStatusError {
    pub fn code(self) -> Option<NonZero<i32>> {
        Some(self.0)
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub struct ExitCode(i32);

impl ExitCode {
    pub const SUCCESS: ExitCode = ExitCode(0);
    pub const FAILURE: ExitCode = ExitCode(1);

    pub fn as_i32(&self) -> i32 {
        self.0
    }
}

impl From<u8> for ExitCode {
    fn from(code: u8) -> Self {
        Self(code.into())
    }
}

pub struct Process {
    handle: Handle,
    pid: u32,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = sys::handle_close(self.handle);
    }
}

impl Process {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn kill(&mut self) -> io::Result<()> {
        rt::kill(self.handle).map_err(map_vros_error)
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        rt::wait(self.handle).map(|c| ExitStatus(c as i32)).map_err(map_vros_error)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        rt::try_wait(self.handle)
            .map(|c| c.map(|c| ExitStatus(c as i32)))
            .map_err(map_vros_error)
    }

    /// The process handle (still owned by the `Child`).
    pub fn handle(&self) -> Handle {
        self.handle
    }
}

pub struct CommandArgs<'a> {
    iter: crate::slice::Iter<'a, OsString>,
}

impl<'a> Iterator for CommandArgs<'a> {
    type Item = &'a OsStr;
    fn next(&mut self) -> Option<&'a OsStr> {
        self.iter.next().map(|os| &**os)
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<'a> ExactSizeIterator for CommandArgs<'a> {
    fn len(&self) -> usize {
        self.iter.len()
    }
    fn is_empty(&self) -> bool {
        self.iter.is_empty()
    }
}

impl<'a> fmt::Debug for CommandArgs<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter.clone()).finish()
    }
}

pub type ChildPipe = Pipe;

/// Reads both pipes to their end at once, so the child cannot block
/// filling one while the parent waits on the other.
pub fn read_output(
    out: ChildPipe,
    stdout: &mut Vec<u8>,
    err: ChildPipe,
    stderr: &mut Vec<u8>,
) -> io::Result<()> {
    crate::thread::scope(|s| {
        let err_reader = s.spawn(move || err.read_to_end(stderr));
        let out_res = out.read_to_end(stdout);
        let err_res = err_reader.join().unwrap_or_else(|_| {
            Err(io::const_error!(io::ErrorKind::Other, "stderr reader panicked"))
        });
        out_res?;
        err_res?;
        Ok(())
    })
}

pub fn getpid() -> u32 {
    rt::id(startup::PROCESS).unwrap_or(0) as u32
}
