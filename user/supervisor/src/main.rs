//! `supervisor` (ARCHITECTURE.md §10): reads `etc/manifest.toml` from the
//! boot archive, starts every service in dependency order with exactly the
//! capabilities and account limits the manifest gives it, restarts services
//! per their policy (first restart at once, then with doubling back-off),
//! and keeps a bounded log ring per service, fed by the service's stdout
//! and stderr channel. Log lines are also copied to the console.
//!
//! Each service runs in an account of its own under the supervisor's. Its
//! capabilities arrive as extra handles, each named by a `VROS_CAP_<name>`
//! variable (`vros_rt::env::capability`); `{name}` in its arguments becomes
//! that handle's number. `VROS_RESTARTS` says how often it was restarted.
//!
//! A service marked `shutdown_on_exit` ends the system when it ends (test
//! images): the supervisor stops the others and exits with its code.
//!
//! A service given the `supervisor` capability (the shell) gets a channel
//! to the supervisor itself (`vros_abi::superproto`): it can list the
//! services, read their logs, and turn them off (stopped and not restarted
//! until turned on again) and on. When `fs` has the root volume (M8), the
//! services turned off are saved there (`state.rs`) and stay off after a
//! reboot; without one, only for this boot.
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

mod state;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use vros_archive::{Archive, Node};
use vros_manifest::{Manifest, Restart, Service};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::{AccountLimits, Error, WaitResult, perm, println, signal, superproto};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

/// Restart back-off: first restart at once, then from this, doubling.
const BACKOFF_FIRST_MS: u64 = 100;
const BACKOFF_MAX_MS: u64 = 10_000;
/// A service that ran this long before ending is restarted at once again.
const STABLE_MS: u64 = 30_000;

/// What the supervisor itself was given.
struct Given {
    archive: Archive<'static>,
    archive_mo: Handle,
    pci_root: Option<Handle>,
    sched_control: Option<Handle>,
    intent_mint: Option<Handle>,
    exec_grant: Option<Handle>,
    /// The account services' accounts go under (`MANAGE`).
    account: Handle,
}

/// A running instance of a service.
struct Instance {
    process: Handle,
    pid: u64,
    /// Our end of its stdout/stderr channel.
    log: Option<Handle>,
    /// Our end of its `accept` channel (client connections go in here).
    accept: Option<Handle>,
    /// Our end of its `supervisor` channel (requests to us).
    control: Option<Handle>,
    started_ns: u64,
}

struct Svc {
    spec: Service,
    account: Handle,
    instance: Option<Instance>,
    restarts: u32,
    backoff_ms: u64,
    /// When to start it again.
    restart_at: Option<u64>,
    /// Its log, oldest bytes dropped first.
    ring: VecDeque<u8>,
    shutdown_on_exit: bool,
    /// A `shutdown_on_exit` service that could not start and will not be
    /// retried: the system ends.
    start_failed: bool,
    /// Turned off (`superproto::OFF`): stays stopped until turned on.
    off: bool,
}

/// What a waitset key is about, after the service index.
const K_PROCESS: u64 = 0;
const K_LOG: u64 = 1;
const K_CONTROL: u64 = 2;

/// Waitset keys: service index * 3, + what.
fn key(i: usize, what: u64) -> u64 {
    (i as u64) * 3 + what
}

fn main() -> i32 {
    let given = match given() {
        Ok(g) => g,
        Err(why) => {
            println!("supervisor: {why}");
            return 1;
        }
    };
    let text = match given.archive.lookup(b"etc/manifest.toml") {
        Some(Node::File(f)) => core::str::from_utf8(f.data).unwrap_or(""),
        _ => {
            println!("supervisor: no etc/manifest.toml in the boot archive");
            return 1;
        }
    };
    let manifest = match Manifest::parse(text) {
        Ok(m) => m,
        Err(e) => {
            println!("supervisor: the manifest is refused: {e:?}");
            return 1;
        }
    };
    let order = manifest.start_order().unwrap_or_default();
    let Ok(waitset) = sys::waitset_create() else {
        println!("supervisor: no waitset");
        return 1;
    };
    let mut svcs = Vec::new();
    for s in manifest.service {
        let account = match make_account(&given, &s) {
            Ok(a) => a,
            Err(e) => {
                println!("supervisor: cannot make an account for {}: {e:?}", s.name);
                return 1;
            }
        };
        svcs.push(Svc {
            shutdown_on_exit: s.shutdown_on_exit,
            start_failed: false,
            off: false,
            ring: VecDeque::new(),
            spec: s,
            account,
            instance: None,
            restarts: 0,
            backoff_ms: 0,
            restart_at: None,
        });
    }
    println!(
        "supervisor: manifest has {} service(s) and {} driver(s)",
        svcs.len(),
        manifest.driver.len()
    );
    for &i in &order {
        if svcs[i].off {
            println!(
                "supervisor: {} is off (saved state); not started",
                svcs[i].spec.name
            );
            continue;
        }
        start(&given, &mut svcs, i, waitset);
        if svcs[i].spec.name == "fs" && svcs[i].spec.args.iter().any(|a| a == "--volume") {
            load_state(&mut svcs);
        }
    }
    run(&given, &mut svcs, waitset)
}

/// `fs`'s accept channel, if it is running.
fn fs_accept(svcs: &[Svc]) -> Option<Handle> {
    svcs.iter()
        .find(|s| s.spec.name == "fs")
        .and_then(|s| s.instance.as_ref()?.accept)
}

/// Marks the services saved as off (waiting a little for `fs` to find
/// the root volume).
fn load_state(svcs: &mut [Svc]) {
    let Some(accept) = fs_accept(svcs) else {
        return;
    };
    if !state::wait_volume(accept, 3000) {
        println!("supervisor: no root volume; services turned off last only this boot");
        return;
    }
    match state::load(accept) {
        Ok(names) => {
            for name in names {
                match svcs.iter_mut().find(|s| s.spec.name == name) {
                    Some(s) if s.instance.is_none() => s.off = true,
                    Some(_) => println!("supervisor: {name} is saved as off but already running"),
                    None => {}
                }
            }
        }
        Err(e) => println!("supervisor: cannot read the saved state: {e:?}"),
    }
}

/// Saves which services are off, if `fs` has the root volume.
fn save_state(svcs: &[Svc]) {
    let Some(accept) = fs_accept(svcs) else {
        return;
    };
    let off: Vec<&str> = svcs
        .iter()
        .filter(|s| s.off)
        .map(|s| s.spec.name.as_str())
        .collect();
    match state::save(accept, &off) {
        Ok(()) => println!("supervisor: saved: off = {off:?}"),
        // No volume: off lasts this boot.
        Err(Error::NotFound) => {}
        Err(e) => println!("supervisor: cannot save the state: {e:?}"),
    }
}

fn given() -> Result<Given, &'static str> {
    let archive_mo = vros_rt::env::capability("boot-archive").ok_or("no boot archive")?;
    let mut header = [0u8; 16];
    sys::mo_read(archive_mo, 0, &mut header).map_err(|_| "cannot read the boot archive")?;
    let len = u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as usize;
    let bytes = sys::vm_map(archive_mo, 0, len, perm::READ)
        .map_err(|_| "cannot map the boot archive")?
        .leak();
    let archive = Archive::parse(bytes).ok_or("the boot archive is malformed")?;
    let account = process::spawn_account().map_err(|_| "no account to start services in")?;
    Ok(Given {
        archive,
        archive_mo,
        pci_root: vros_rt::env::capability("pci-root"),
        sched_control: vros_rt::env::capability("sched-control"),
        intent_mint: vros_rt::env::capability("intent-mint"),
        exec_grant: vros_rt::env::capability("exec-grant"),
        account,
    })
}

fn make_account(given: &Given, s: &Service) -> Result<Handle, Error> {
    let account = sys::account_create(given.account, &s.name)?;
    let limits = AccountLimits {
        cpu_weight: 1024,
        cpu_budget_ns: 0,
        cpu_period_ns: 100_000_000,
        affinity: u64::MAX,
        memory_commit: s.limits.memory_mib << 20,
        handles: 4096,
        threads: s.limits.threads,
        processes: s.limits.processes,
        class: vros_rt::class::FAIR,
    };
    sys::account_set_limits(account, &limits)?;
    Ok(account)
}

/// Starts service `i`; on failure schedules a retry per its policy.
fn start(given: &Given, svcs: &mut [Svc], i: usize, waitset: Handle) {
    match spawn(given, svcs, i) {
        Ok(inst) => {
            let s = &svcs[i];
            println!(
                "supervisor: started {} (pid {}){}",
                s.spec.name,
                inst.pid,
                if s.restarts > 0 {
                    format!(", restart {}", s.restarts)
                } else {
                    String::new()
                }
            );
            let _ = sys::waitset_add(waitset, inst.process, signal::TERMINATED, key(i, K_PROCESS));
            for (h, what) in [(inst.log, K_LOG), (inst.control, K_CONTROL)] {
                if let Some(h) = h {
                    let _ = sys::waitset_add(
                        waitset,
                        h,
                        signal::READABLE | signal::PEER_CLOSED,
                        key(i, what),
                    );
                }
            }
            svcs[i].instance = Some(inst);
        }
        Err(why) => {
            println!("supervisor: cannot start {}: {why}", svcs[i].spec.name);
            if schedule_restart(&mut svcs[i], false).is_none() && svcs[i].shutdown_on_exit {
                // Nothing will end the system otherwise.
                svcs[i].start_failed = true;
            }
        }
    }
}

fn spawn(given: &Given, svcs: &[Svc], i: usize) -> Result<Instance, String> {
    let s = &svcs[i];
    let file = match given.archive.lookup(s.spec.image.as_bytes()) {
        Some(Node::File(f)) if f.flags & vros_archive::EXECUTABLE != 0 => f,
        _ => {
            return Err(format!(
                "{} is not a program in the boot archive",
                s.spec.image
            ));
        }
    };
    let image = sys::mo_copy(given.archive_mo, f_offset(&file), file.data.len() as u64)
        .map_err(|e| format!("cannot load {}: {e:?}", s.spec.image))?;
    let mut to_close = Vec::new();
    to_close.push(image);
    let result = spawn_with(given, svcs, i, image, file.data.len() as u64, &mut to_close);
    for h in to_close {
        let _ = sys::handle_close(h);
    }
    result
}

fn f_offset(f: &vros_archive::File<'_>) -> u64 {
    f.offset as u64
}

fn spawn_with(
    given: &Given,
    svcs: &[Svc],
    i: usize,
    image: Handle,
    image_len: u64,
    to_close: &mut Vec<Handle>,
) -> Result<Instance, String> {
    let s = &svcs[i];
    let (log_ours, log_theirs) = sys::channel_create().map_err(|e| format!("{e:?}"))?;
    to_close.push(log_theirs);
    let mut extra: Vec<(String, Handle)> = Vec::new();
    let mut accept = None;
    let mut control = None;
    let mut spawn_account = None;
    let mut namespace = None;
    let mut network = None;
    for cap in &s.spec.capabilities {
        match cap.as_str() {
            "pci-root" => {
                let root = given.pci_root.ok_or("no PCI root to give")?;
                extra.push((cap.clone(), root));
            }
            "boot-archive" => extra.push((cap.clone(), given.archive_mo)),
            "sched-control" => {
                let control = given.sched_control.ok_or("no scheduling control to give")?;
                extra.push((cap.clone(), control));
            }
            "intent-mint" => {
                let mint = given.intent_mint.ok_or("no intent mint to give")?;
                extra.push((cap.clone(), mint));
            }
            "exec-grant" => {
                let grant = given.exec_grant.ok_or("no exec grant to give")?;
                extra.push((cap.clone(), grant));
            }
            "inspect" => {
                let view = sys::handle_duplicate(
                    given.account,
                    vros_rt::rights::INSPECT | vros_rt::rights::TRANSFER,
                )
                .map_err(|e| format!("{e:?}"))?;
                to_close.push(view);
                extra.push((cap.clone(), view));
            }
            "spawn" => spawn_account = Some(s.account),
            "accept" => {
                let (ours, theirs) = sys::channel_create().map_err(|e| format!("{e:?}"))?;
                to_close.push(theirs);
                accept = Some(ours);
                extra.push((cap.clone(), theirs));
            }
            "supervisor" => {
                let (ours, theirs) = sys::channel_create().map_err(|e| format!("{e:?}"))?;
                to_close.push(theirs);
                control = Some(ours);
                extra.push((cap.clone(), theirs));
            }
            other => {
                let as_namespace = other.strip_prefix("namespace:");
                // The network capability is a connection to `net`.
                let as_network = other == "network";
                let target = if as_network {
                    "net"
                } else {
                    as_namespace
                        .or_else(|| other.strip_prefix("connect:"))
                        .unwrap_or(other)
                };
                let server = svcs
                    .iter()
                    .find(|t| t.spec.name == target)
                    .and_then(|t| t.instance.as_ref()?.accept)
                    .ok_or_else(|| format!("{target} is not running"))?;
                let (client, theirs) = sys::channel_create().map_err(|e| format!("{e:?}"))?;
                to_close.push(client);
                sys::channel_send(server, s.spec.name.as_bytes(), &[theirs])
                    .map_err(|e| format!("{target} takes no clients: {e:?}"))?;
                if as_namespace.is_some() {
                    namespace = Some(client);
                } else if as_network {
                    network = Some(client);
                } else {
                    extra.push((cap.clone(), client));
                }
            }
        }
    }
    if let Some(r) = s.spec.reserve {
        // The user's grant (the manifest is theirs), on the last CPU, as
        // devmgr places drivers' reservations.
        let control = given
            .sched_control
            .ok_or("a reservation is granted but the supervisor has no sched-control")?;
        let cpu = vros_rt::thread::cpus().saturating_sub(1) as u32;
        let reservation =
            sys::reservation_create(control, cpu, r.budget_us * 1000, r.period_us * 1000)
                .map_err(|e| format!("no reservation: {e:?}"))?;
        to_close.push(reservation);
        extra.push(("reservation".into(), reservation));
    }
    let handles: Vec<Handle> = extra.iter().map(|(_, h)| *h).collect();
    let mut sp = Spawn {
        image,
        image_len,
        account: s.account,
        name: s.spec.name.as_bytes(),
        reason: s.spec.reason.as_bytes(),
        args: &[],
        env: &[],
        stdio: [
            Stdio::Null,
            Stdio::Channel(log_theirs),
            Stdio::Channel(log_theirs),
        ],
        namespace,
        spawn_account,
        network,
        extra: &handles,
        intent: None,
    };
    let numbers: Vec<(String, String)> = extra
        .iter()
        .enumerate()
        .map(|(n, (name, _))| (name.clone(), format!("{}", sp.extra_number(n))))
        .collect();
    let mut args: Vec<String> = Vec::new();
    args.push(s.spec.image.clone());
    for a in &s.spec.args {
        let mut a = a.clone();
        for (name, number) in &numbers {
            a = a.replace(&format!("{{{name}}}"), number);
        }
        args.push(a);
    }
    let mut env: Vec<(String, String)> = numbers
        .iter()
        .map(|(name, number)| (format!("VROS_CAP_{name}"), number.clone()))
        .collect();
    env.push(("VROS_RESTARTS".into(), format!("{}", s.restarts)));
    let arg_bytes: Vec<&[u8]> = args.iter().map(|a| a.as_bytes()).collect();
    let env_bytes: Vec<(&[u8], &[u8])> = env
        .iter()
        .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
        .collect();
    sp.args = &arg_bytes;
    sp.env = &env_bytes;
    let process = process::spawn(&sp).map_err(|e| {
        for h in [Some(log_ours), accept, control].into_iter().flatten() {
            let _ = sys::handle_close(h);
        }
        format!("process_spawn: {e:?}")
    })?;
    Ok(Instance {
        process,
        pid: process::id(process).unwrap_or(0),
        log: Some(log_ours),
        accept,
        control,
        started_ns: vros_rt::clock_ns(),
    })
}

/// Decides whether and when an ended service starts again; returns the
/// delay in ms, or `None` if it stays stopped.
fn schedule_restart(s: &mut Svc, exited_cleanly: bool) -> Option<u64> {
    let again = match s.spec.restart {
        Restart::Never => false,
        Restart::OnFailure => !exited_cleanly,
        Restart::Always => true,
    };
    if !again {
        s.restart_at = None;
        return None;
    }
    let delay = s.backoff_ms;
    s.backoff_ms = if delay == 0 {
        BACKOFF_FIRST_MS
    } else {
        (delay * 2).min(BACKOFF_MAX_MS)
    };
    s.restart_at = Some(vros_rt::clock_ns() + delay * 1_000_000);
    Some(delay)
}

/// Appends to a service's log ring and copies complete output to the
/// console.
fn log(s: &mut Svc, bytes: &[u8]) {
    let cap = (s.spec.log_kib as usize) << 10;
    s.ring.extend(bytes);
    while s.ring.len() > cap {
        s.ring.pop_front();
    }
    for chunk in bytes.utf8_chunks() {
        let _ = vros_rt::log_write(chunk.valid());
    }
}

fn drain_log(s: &mut Svc) -> bool {
    let Some(ch) = s.instance.as_ref().and_then(|i| i.log) else {
        return false;
    };
    let mut buf = alloc::vec![0u8; vros_rt::MESSAGE_BYTES_MAX];
    loop {
        match sys::channel_recv(ch, &mut buf, &mut [], 1) {
            Ok(r) => {
                let n = r.bytes;
                log(s, &buf[..n]);
            }
            Err(Error::ShouldWait | Error::TimedOut) => return true,
            Err(_) => return false,
        }
    }
}

fn run(given: &Given, svcs: &mut [Svc], waitset: Handle) -> i32 {
    let mut results = [WaitResult::default(); 16];
    loop {
        if let Some(s) = svcs.iter().find(|s| s.start_failed) {
            println!("supervisor: {} could not start; shutting down", s.spec.name);
            stop_all(svcs);
            return 1;
        }
        let next = svcs.iter().filter_map(|s| s.restart_at).min().unwrap_or(0);
        let n = match sys::waitset_wait(waitset, &mut results, next) {
            Ok(n) => n,
            Err(Error::TimedOut) => 0,
            Err(e) => {
                println!("supervisor: waitset_wait: {e:?}");
                return 1;
            }
        };
        for r in &results[..n] {
            let i = (r.key / 3) as usize;
            if i >= svcs.len() {
                continue;
            }
            if r.key % 3 == K_CONTROL {
                serve(given, svcs, i, waitset);
                continue;
            }
            if r.key % 3 == K_LOG {
                if !drain_log(&mut svcs[i])
                    && let Some(inst) = svcs[i].instance.as_mut()
                    && let Some(ch) = inst.log.take()
                {
                    let _ = sys::waitset_remove(waitset, key(i, K_LOG));
                    let _ = sys::handle_close(ch);
                }
                continue;
            }
            // The process ended: collect the rest of its output first.
            drain_log(&mut svcs[i]);
            let Some(inst) = svcs[i].instance.take() else {
                continue;
            };
            let code = process::try_wait(inst.process).ok().flatten().unwrap_or(-1);
            for what in [K_PROCESS, K_LOG, K_CONTROL] {
                let _ = sys::waitset_remove(waitset, key(i, what));
            }
            for h in [Some(inst.process), inst.log, inst.accept, inst.control]
                .into_iter()
                .flatten()
            {
                let _ = sys::handle_close(h);
            }
            let s = &mut svcs[i];
            if s.off {
                println!(
                    "supervisor: {} (pid {}) stopped: turned off",
                    s.spec.name, inst.pid
                );
                continue;
            }
            if s.shutdown_on_exit {
                println!(
                    "supervisor: {} (pid {}) exited with {code}; shutting down",
                    s.spec.name, inst.pid
                );
                stop_all(svcs);
                return code as i32;
            }
            let ran_ms = (vros_rt::clock_ns() - inst.started_ns) / 1_000_000;
            if ran_ms >= STABLE_MS {
                s.backoff_ms = 0;
            }
            match schedule_restart(s, code == 0) {
                Some(wait) => {
                    s.restarts += 1;
                    println!(
                        "supervisor: {} (pid {}) exited with {code} after {ran_ms} ms; restarting in {wait} ms",
                        s.spec.name, inst.pid
                    );
                }
                None => println!(
                    "supervisor: {} (pid {}) exited with {code}; not restarted ({:?})",
                    s.spec.name, inst.pid, s.spec.restart
                ),
            }
        }
        let now = vros_rt::clock_ns();
        for i in 0..svcs.len() {
            if svcs[i].restart_at.is_some_and(|t| t <= now) {
                svcs[i].restart_at = None;
                start(given, svcs, i, waitset);
            }
        }
    }
}

/// Answers what service `from` asked on its `supervisor` channel.
fn serve(given: &Given, svcs: &mut [Svc], from: usize, waitset: Handle) {
    let Some(ch) = svcs[from].instance.as_ref().and_then(|i| i.control) else {
        return;
    };
    let mut buf = alloc::vec![0u8; 256];
    loop {
        match sys::channel_recv(ch, &mut buf, &mut [], 1) {
            Ok(r) => {
                let request = buf[..r.bytes].to_vec();
                let (code, text) = match answer(given, svcs, from, &request, waitset) {
                    Ok(text) => (0, text),
                    Err((e, text)) => (e as i32, text),
                };
                let mut m = Vec::from(code.to_le_bytes());
                m.extend_from_slice(text.as_bytes());
                let _ = if r.call_id != 0 {
                    sys::channel_reply(ch, r.call_id, &m, &[])
                } else {
                    sys::channel_send(ch, &m, &[])
                };
            }
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => {
                let _ = sys::waitset_remove(waitset, key(from, K_CONTROL));
                if let Some(inst) = svcs[from].instance.as_mut()
                    && let Some(h) = inst.control.take()
                {
                    let _ = sys::handle_close(h);
                }
                return;
            }
        }
    }
}

fn answer(
    given: &Given,
    svcs: &mut [Svc],
    from: usize,
    request: &[u8],
    waitset: Handle,
) -> Result<String, (Error, String)> {
    let request = core::str::from_utf8(request)
        .map_err(|_| (Error::NotUtf8, String::from("requests are UTF-8")))?;
    let find = |svcs: &[Svc], name: &str| {
        svcs.iter()
            .position(|s| s.spec.name == name)
            .ok_or((Error::NotFound, format!("no service {name}")))
    };
    let arg = |prefix: &[u8]| {
        request
            .as_bytes()
            .starts_with(prefix)
            .then(|| request[prefix.len()..].trim())
    };
    if request == core::str::from_utf8(superproto::SERVICES).unwrap_or("") {
        let mut out = String::new();
        for s in svcs.iter() {
            let state = if s.off {
                "off"
            } else if s.instance.is_some() {
                "running"
            } else if s.restart_at.is_some() {
                "waiting"
            } else {
                "stopped"
            };
            let depends = if s.spec.depends.is_empty() {
                String::from("-")
            } else {
                s.spec.depends.join(",")
            };
            let pid = s.instance.as_ref().map_or(0, |i| i.pid);
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!(
                "{} {state} {pid} {} {depends}",
                s.spec.name, s.restarts
            ));
        }
        return Ok(out);
    }
    if let Some(name) = arg(superproto::LOG) {
        let i = find(svcs, name)?;
        drain_log(&mut svcs[i]);
        let (a, b) = svcs[i].ring.as_slices();
        let mut all = Vec::from(a);
        all.extend_from_slice(b);
        let mut at = all.len().saturating_sub(superproto::LOG_ANSWER);
        if at > 0
            && let Some(nl) = all[at..].iter().position(|&c| c == b'\n')
        {
            at += nl + 1;
        }
        return Ok(String::from(String::from_utf8_lossy(&all[at..]).trim_end()));
    }
    if let Some(name) = arg(superproto::OFF) {
        let i = find(svcs, name)?;
        if i == from {
            return Err((
                Error::AccessDenied,
                String::from("a service cannot turn itself off"),
            ));
        }
        let s = &mut svcs[i];
        s.off = true;
        s.restart_at = None;
        if let Some(inst) = s.instance.as_ref() {
            let _ = process::kill(inst.process);
        }
        println!("supervisor: {name} turned off");
        save_state(svcs);
        return Ok(format!("{name}: off"));
    }
    if let Some(name) = arg(superproto::ON) {
        let i = find(svcs, name)?;
        let s = &mut svcs[i];
        let was_off = core::mem::replace(&mut s.off, false);
        s.backoff_ms = 0;
        if was_off {
            save_state(svcs);
        }
        let s = &mut svcs[i];
        if s.instance.is_none() {
            s.restart_at = None;
            println!("supervisor: {name} turned on");
            start(given, svcs, i, waitset);
        }
        let s = &svcs[i];
        return match s.instance.as_ref() {
            Some(inst) if was_off => Ok(format!("{name}: on (pid {})", inst.pid)),
            Some(inst) => Ok(format!("{name}: already on (pid {})", inst.pid)),
            None => Err((Error::InvalidArgument, format!("{name} did not start"))),
        };
    }
    Err((
        Error::InvalidArgument,
        format!("unknown request {request:?}"),
    ))
}

/// Stops every service, then reports how much of each log is kept.
fn stop_all(svcs: &mut [Svc]) {
    for s in svcs.iter_mut() {
        if let Some(inst) = s.instance.take() {
            let _ = process::kill(inst.process);
            let _ = process::wait(inst.process);
        }
    }
    for s in svcs.iter() {
        println!(
            "supervisor: log {}: {} bytes kept (limit {} KiB)",
            s.spec.name,
            s.ring.len(),
            s.spec.log_kib
        );
    }
}
