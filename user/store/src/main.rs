//! `store`: installs software (docs/plans/M14.md step 4). The only writer
//! of `/volume/store` and `/volume/system`, and the only holder of the
//! `exec-grant` capability (decision D1): programs from packages become
//! runnable only through it, and only from the current generation, byte
//! for byte as its lock pins them.
//!
//! Clients (the shell, `connect:store`) send `vros_abi::storeproto`
//! requests; one at a time, in order. Asleep unless asked: no timers, no
//! wake-ups.
#![forbid(unsafe_code)]
// `std::os::vros::rt` re-exports vros-rt, which std builds as a private
// dependency, so its items need `rustc_private` as well.
#![feature(rustc_private)]

mod source;
mod state;

use source::Source;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::os::vros::rt::storeproto as proto;
use std::os::vros::rt::sys::{self, Handle};
use std::os::vros::rt::{
    BootRecord, Error, MESSAGE_BYTES_MAX, WaitResult, object_type, signal, startup, topic,
};
use std::time::Instant;
use vros_pkg::{Index, IndexEntry, Lock, Package, Plan, SystemConfig};

/// Where trusted repository keys are (boot archive): lines of 64 hex
/// digits, then a name.
const KEYS: &str = "/etc/store-keys";

/// What a request answers: text, or an error with text.
type Reply = Result<String, (Error, String)>;

fn fail(e: Error, why: impl Into<String>) -> (Error, String) {
    (e, why.into())
}

fn failed(why: impl Into<String>) -> (Error, String) {
    fail(Error::IoError, why)
}

/// A plan waiting for approval.
struct Pending {
    config: SystemConfig,
    plan: Plan,
    summary: String,
}

struct Store {
    grant: Handle,
    keys: Vec<[u8; 32]>,
    pending: Option<Pending>,
    /// Whether the start was counted (once the volume is there).
    counted: bool,
}

fn main() {
    let cap = |name: &str| std::os::vros::rt::env::capability(name);
    let (Some(grant), Some(accept)) = (cap("exec-grant"), cap("accept")) else {
        eprintln!("store: needs the exec-grant and accept capabilities");
        std::process::exit(2)
    };
    let args: Vec<String> = std::env::args().collect();
    if let Some(ms) = args
        .iter()
        .position(|a| a == "--step-pause-ms")
        .and_then(|i| args.get(i + 1)?.parse::<u64>().ok())
    {
        println!("store: --step-pause-ms {ms}: committing and pausing at each step (test)");
        state::STEP_PAUSE_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
    }
    let keys = read_keys();
    println!("store: {} trusted repository key(s)", keys.len());
    let mut store = Store {
        grant,
        keys,
        pending: None,
        counted: false,
    };
    let waitset = sys::waitset_create().unwrap_or_else(|e| {
        eprintln!("store: no wait set: {e:?}");
        std::process::exit(1)
    });
    const ACCEPT: u64 = u64::MAX;
    if sys::waitset_add(waitset, accept, signal::READABLE, ACCEPT).is_err() {
        eprintln!("store: bad accept channel");
        std::process::exit(1)
    }
    // The volume may come up after us: count this start once it is there
    // (a short wait; nothing to do without it).
    for _ in 0..300 {
        if state::volume_ready() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    store.at_start();
    let mut buf = vec![0u8; MESSAGE_BYTES_MAX];
    let mut ready = [WaitResult::default(); 16];
    loop {
        let Ok(n) = sys::waitset_wait(waitset, &mut ready, 0) else {
            continue;
        };
        for r in &ready[..n] {
            if r.key == ACCEPT {
                let mut name = [0u8; 64];
                let mut h = [0 as Handle; 1];
                if let Ok(got) = sys::channel_recv(accept, &mut name, &mut h, 1)
                    && got.handles == 1
                    && sys::waitset_add(
                        waitset,
                        h[0],
                        signal::READABLE | signal::PEER_CLOSED,
                        u64::from(h[0]),
                    )
                    .is_err()
                {
                    let _ = sys::handle_close(h[0]);
                }
                continue;
            }
            let ch = r.key as Handle;
            if r.bits & signal::READABLE == 0 && r.bits & signal::PEER_CLOSED != 0 {
                let _ = sys::waitset_remove(waitset, r.key);
                let _ = sys::handle_close(ch);
                continue;
            }
            let mut handles = [0 as Handle; 2];
            let Ok(got) = sys::channel_recv(ch, &mut buf, &mut handles, 1) else {
                continue;
            };
            let request = String::from_utf8_lossy(&buf[..got.bytes]).into_owned();
            let given = handles[..got.handles].to_vec();
            let (reply, out) = store.serve(&request, &given);
            for h in given {
                let _ = sys::handle_close(h);
            }
            let (status, text) = match reply {
                Ok(t) => (0i32, t),
                Err((e, t)) => (e.code(), t),
            };
            let mut m = status.to_le_bytes().to_vec();
            let t = text.as_bytes();
            m.extend_from_slice(&t[..t.len().min(proto::REPLY_MAX)]);
            if got.call_id != 0 {
                let _ = sys::channel_reply(ch, got.call_id, &m, &out);
            }
            for h in out {
                let _ = sys::handle_close(h);
            }
        }
    }
}

fn read_keys() -> Vec<[u8; 32]> {
    let Ok(text) = std::fs::read_to_string(KEYS) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let hex = l.split_whitespace().next()?;
            if hex.starts_with('#') || hex.len() != 64 {
                return None;
            }
            let bytes: Option<Vec<u8>> = (0..64)
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
                .collect();
            <[u8; 32]>::try_from(bytes?).ok()
        })
        .collect()
}

/// What the bootloader started (the kernel passes it on).
fn running() -> BootRecord {
    let mut b = [0u8; BootRecord::SIZE];
    match sys::object_inspect(startup::PROCESS, topic::BOOT, &mut b) {
        Ok(n) if n == b.len() => BootRecord::decode(&b),
        _ => BootRecord::EMPTY,
    }
}

impl Store {
    fn at_start(&mut self) {
        if !state::volume_ready() {
            println!("store: no volume yet");
            return;
        }
        self.counted = true;
        state::refresh_lock_copy();
        let boot = running();
        match (boot.generation, boot.base_str()) {
            (0, _) => println!("store: running the boot partition's system (generation 0)"),
            (n, "") => println!("store: running generation {n} (the boot partition's base)"),
            (n, base) => println!("store: running generation {n} ({base})"),
        }
        if boot.fell_back_from != 0 {
            match state::after_fall_back(boot.fell_back_from, boot.generation) {
                Ok(Some(line)) => println!("store: {line}"),
                Ok(None) => {}
                Err(e) => println!("store: {e}"),
            }
        }
        match adopt_bundled() {
            Ok(Some(line)) => println!("store: {line}"),
            Ok(None) => {}
            Err(e) => println!("store: the system's own packages were left as they are: {e}"),
        }
        match state::current() {
            Ok(Some(n)) => println!("store: generation {n} is current"),
            Ok(None) => println!("store: no generation yet"),
            Err(e) => println!("store: {e}"),
        }
    }

    fn serve(&mut self, request: &str, given: &[Handle]) -> (Reply, Vec<Handle>) {
        if !state::volume_ready() {
            return (
                Err(fail(
                    Error::NotFound,
                    "no volume: packages live on the root volume",
                )),
                Vec::new(),
            );
        }
        if !self.counted {
            self.at_start();
        }
        let r = request.as_bytes();
        let words = |prefix: &[u8]| {
            request[prefix.len()..]
                .split_whitespace()
                .collect::<Vec<_>>()
        };
        if r.starts_with(proto::PLAN) {
            (self.plan(&words(proto::PLAN)), Vec::new())
        } else if r == proto::APPROVE {
            (self.approve(given), Vec::new())
        } else if r == proto::GENERATIONS {
            (generations(), Vec::new())
        } else if r.starts_with(proto::ROLLBACK) {
            (rollback(&words(proto::ROLLBACK)), Vec::new())
        } else if r == proto::GC {
            (gc(), Vec::new())
        } else if r == proto::APPS {
            (apps(), Vec::new())
        } else if r.starts_with(proto::EXEC) {
            match self.exec(request[proto::EXEC.len()..].trim()) {
                Ok((text, h)) => (Ok(text), vec![h]),
                Err(e) => (Err(e), Vec::new()),
            }
        } else if r == proto::GOOD {
            (good(), Vec::new())
        } else {
            (
                Err(fail(
                    Error::InvalidArgument,
                    format!("unknown request: {request}"),
                )),
                Vec::new(),
            )
        }
    }

    /// `plan install|remove|apply|upgrade ... [--from S] [--unsigned]`.
    fn plan(&mut self, words: &[&str]) -> Reply {
        let usage = || {
            fail(
                Error::InvalidArgument,
                "usage: install NAME... | remove NAME... | apply | upgrade, then [--from SOURCE] [--unsigned]",
            )
        };
        let (&verb, rest) = words.split_first().ok_or_else(usage)?;
        let mut names = Vec::new();
        let mut from = None;
        let mut unsigned = false;
        let mut it = rest.iter();
        while let Some(&w) = it.next() {
            match w {
                "--from" => from = Some(*it.next().ok_or_else(usage)?),
                "--unsigned" => unsigned = true,
                w if w.starts_with("--") => return Err(usage()),
                w => names.push(w),
            }
        }
        let upgrade = verb == "upgrade";
        let mut config = state::config().map_err(failed)?;
        let current = state::current_lock().map_err(failed)?;
        match verb {
            "install" if !names.is_empty() => {
                for n in &names {
                    // NAME or NAME@REQUIREMENT.
                    let (name, req) = n.split_once('@').unwrap_or((n, "*"));
                    if !vros_pkg::valid_name(name) || vros_pkg::Requirement::parse(req).is_none() {
                        return Err(fail(
                            Error::InvalidArgument,
                            format!("{n}: not a package name (NAME or NAME@1.2)"),
                        ));
                    }
                    config.packages.insert(name.into(), req.into());
                }
            }
            "remove" if !names.is_empty() => {
                for n in &names {
                    // A change stopped after writing etc/system.toml but
                    // before the switch leaves the name out of the config
                    // while the current generation still has it: removing
                    // it again finishes that change.
                    let in_current = current.package.iter().any(|p| p.name == *n);
                    if config.packages.remove(*n).is_none() && !in_current {
                        return Err(fail(Error::NotFound, format!("{n} is not installed")));
                    }
                }
            }
            "apply" | "upgrade" if names.is_empty() => {}
            _ => return Err(usage()),
        }
        // Removing needs no source: what stays is pinned.
        let needs_source = verb != "remove";
        let from = match from {
            Some(f) => Some(f.to_string()),
            None if needs_source => state::source(),
            None => None,
        };
        // Files of an unsigned source, read to make its index: fetching
        // takes them from here, so each is read from the source once.
        let mut read: HashMap<String, Vec<u8>> = HashMap::new();
        let (index, source, mut unsigned_hashes, label) = match &from {
            Some(f) if needs_source || unsigned => {
                let source = Source::parse(f).map_err(|e| fail(Error::InvalidArgument, e))?;
                let (index, hashes) = if unsigned {
                    let (index, hashes, files) = unsigned_index(&source)?;
                    read = files;
                    (index, hashes)
                } else {
                    (self.signed_index(&source)?, HashSet::new())
                };
                let label = format!(
                    "from {source} ({})",
                    if unsigned { "unsigned" } else { "signed" }
                );
                (index, Some(source), hashes, label)
            }
            _ if needs_source => {
                return Err(fail(
                    Error::NotFound,
                    "no source yet: add --from /media/<stick>/<folder> or --from http://host:port/path",
                ));
            }
            _ => (Index::default(), None, HashSet::new(), String::new()),
        };
        let plan = vros_pkg::resolve(&config, &index, &current, upgrade, &state::in_store)
            .map_err(|p| fail(Error::NotFound, state::problems(p)))?;
        // Fetch and check what is missing.
        let mut fetched = 0usize;
        let started = Instant::now();
        for (i, e) in plan.fetch.iter().enumerate() {
            let s = source
                .as_ref()
                .ok_or_else(|| failed("nothing to fetch from"))?;
            println!(
                "store: fetching {} {} ({} of {}, {} KiB)",
                e.name,
                e.version,
                i + 1,
                plan.fetch.len(),
                e.size.div_ceil(1024)
            );
            fetched += fetch(s, e, read.remove(&e.file))?;
        }
        drop(read);
        if !plan.fetch.is_empty() {
            println!(
                "store: fetched {} package(s), {} KiB, in {} ms",
                plan.fetch.len(),
                fetched.div_ceil(1024),
                started.elapsed().as_millis()
            );
        }
        // Packages taken unsigned stay marked unsigned, also when kept.
        for p in &current.package {
            if p.unsigned {
                unsigned_hashes.insert(p.blake3.clone());
            }
        }
        let mut plan = plan;
        for p in &mut plan.lock.package {
            p.unsigned = unsigned_hashes.contains(&p.blake3);
        }
        if let Some(f) = &from
            && needs_source
        {
            state::set_source(f);
        }
        let mut out = String::new();
        if !label.is_empty() {
            out.push_str(&label);
            out.push('\n');
        }
        let summary = describe(&plan, &current);
        if summary.is_empty() {
            self.pending = None;
            out.push_str("nothing to change");
            return Ok(out);
        }
        out.push_str(&summary);
        if fetched > 0 {
            out.push_str(&format!(
                "\nfetched {} package(s), {} KiB",
                plan.fetch.len(),
                fetched.div_ceil(1024)
            ));
        }
        let next = state::generations().last().copied().unwrap_or(0) + 1;
        if plan.to_approve.is_empty() {
            let pending = Pending {
                config,
                plan,
                summary,
            };
            let line = commit(&pending, next)?;
            self.pending = None;
            out.push('\n');
            out.push_str(&line);
        } else {
            out.push_str(&format!(
                "\nto install it, type vros approve in Command and press Enter (makes generation {next})"
            ));
            self.pending = Some(Pending {
                config,
                plan,
                summary,
            });
        }
        Ok(out)
    }

    /// The source's index, its signature checked against the trusted keys.
    fn signed_index(&self, source: &Source) -> Result<Index, (Error, String)> {
        let text = source.read("index.toml").map_err(failed)?;
        let sig = source.read("index.sig").map_err(failed)?;
        if self.keys.is_empty() {
            return Err(fail(
                Error::AccessDenied,
                format!("{KEYS} lists no trusted keys: only --unsigned packages can be installed"),
            ));
        }
        if !self
            .keys
            .iter()
            .any(|k| vros_pkg::verify_index(&text, &sig, k))
        {
            return Err(fail(
                Error::AccessDenied,
                format!(
                    "{source}: index.sig is not a trusted key's signature of index.toml; nothing changed"
                ),
            ));
        }
        let text = String::from_utf8(text).map_err(|_| failed("index.toml: not UTF-8"))?;
        Index::parse(&text).map_err(|p| failed(state::problems(p)))
    }

    /// `approve` with an intent.
    fn approve(&mut self, given: &[Handle]) -> Reply {
        let Some(pending) = self.pending.as_ref() else {
            return Err(fail(Error::NotFound, "nothing is waiting for approval"));
        };
        let intent = given
            .iter()
            .copied()
            .find(|&h| sys::handle_info(h).is_ok_and(|(t, _)| t == object_type::INTENT));
        let Some(intent) = intent else {
            println!("store: approval refused: no key press came with it");
            return Err(fail(
                Error::AccessDenied,
                "approving needs a key press: type vros approve in Command and press Enter",
            ));
        };
        if let Err(e) = sys::intent_use(intent) {
            println!("store: approval refused: the key press was used or too old ({e:?})");
            return Err(fail(
                Error::AccessDenied,
                "the key press was used before or is too old; type vros approve again",
            ));
        }
        let next = state::generations().last().copied().unwrap_or(0) + 1;
        let line = commit(pending, next)?;
        println!(
            "store: approved by a key press: {}",
            pending.summary.replace('\n', "; ")
        );
        self.pending = None;
        Ok(line)
    }

    /// `exec APP`.
    fn exec(&self, app: &str) -> Result<(String, Handle), (Error, String)> {
        let generation = state::current()
            .map_err(failed)?
            .ok_or_else(|| fail(Error::NotFound, format!("{app}: no package is installed")))?;
        let lock = state::lock_of(generation).map_err(failed)?;
        for p in &lock.package {
            let file = state::package_file(p).map_err(failed)?;
            let pkg = Package::parse(&file).map_err(|e| failed(state::problems(e)))?;
            let Some(a) = pkg.meta.app.iter().find(|a| a.name == app) else {
                continue;
            };
            // Only what was approved, even if the package asks for more.
            let perms: Vec<&String> = a
                .permissions
                .iter()
                .filter(|x| p.permissions.contains(x))
                .collect();
            let image = vros_pkg::find(&pkg.archive, &a.image)
                .ok_or_else(|| failed(format!("{app}: {} is missing", a.image)))?;
            let len = image.data.len() as u64;
            let mo = sys::mo_create(len).map_err(|e| failed(format!("no memory: {e:?}")))?;
            let mut at = 0usize;
            let written = loop {
                if at >= image.data.len() {
                    break Ok(());
                }
                let n = (image.data.len() - at).min(64 * 1024);
                if let Err(e) = sys::mo_write(mo, at as u64, &image.data[at..at + n]) {
                    break Err(e);
                }
                at += n;
            };
            let runnable = written.and_then(|()| sys::exec_grant(self.grant, mo, 0, len));
            let _ = sys::handle_close(mo);
            let runnable =
                runnable.map_err(|e| failed(format!("cannot make it runnable: {e:?}")))?;
            let perms = if perms.is_empty() {
                "-".to_string()
            } else {
                perms
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            println!(
                "store: {app}: {} {} (generation {generation}) made runnable",
                p.name, p.version
            );
            return Ok((
                format!(
                    "{} {} {generation} {} {len} {perms}",
                    p.name,
                    p.version,
                    u8::from(p.unsigned)
                ),
                runnable,
            ));
        }
        Err(fail(
            Error::NotFound,
            format!("{app}: no installed package has it (generation {generation})"),
        ))
    }
}

/// Installs the packages that came with the system
/// (`/volume/system/bundled`, docs/plans/apps-friendly.md): a name not
/// offered before joins the configuration, and one installed in an
/// older version (or another build of the same one, or the same one
/// installed unsigned) moves to the system's. Only the store and whoever made the disk
/// write under `/volume/system`, so these are the system's own: they
/// need no signature and no key press, and are not marked unsigned. A
/// package the user removed is not offered again. What was done, as one
/// line (`None`: nothing to do).
fn adopt_bundled() -> Result<Option<String>, String> {
    let source = Source::Folder(state::BUNDLED.into());
    let Ok(text) = source.read("index.toml") else {
        return Ok(None);
    };
    let text = String::from_utf8(text).map_err(|_| "index.toml: not UTF-8")?;
    let index = Index::parse(&text).map_err(state::problems)?;
    let offered_file = format!("{}/offered", state::BUNDLED);
    let offered: BTreeSet<String> = std::fs::read_to_string(&offered_file)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let mut config = state::config()?;
    let current = state::current_lock()?;
    let mut all = offered.clone();
    for e in &index.package {
        if all.insert(e.name.clone()) {
            config
                .packages
                .entry(e.name.clone())
                .or_insert_with(|| "*".into());
        }
    }
    let note = |all: &BTreeSet<String>| {
        if *all != offered {
            let text: String = all.iter().map(|n| format!("{n}\n")).collect();
            state::write_file(&offered_file, text.as_bytes())?;
        }
        Ok::<(), String>(())
    };
    // An installed one that is older than the system's is let go of, so
    // the resolver takes the system's.
    let mut pins = current.clone();
    for e in &index.package {
        let wanted = config
            .packages
            .get(&e.name)
            .and_then(|r| vros_pkg::Requirement::parse(r))
            .is_some_and(|r| r.matches(e.version()));
        // Older, or another build of the same version (a new system
        // image brings its apps along), or the same bytes installed by
        // hand without a signature: the system vouches for them now.
        let behind = current.get(&e.name).is_some_and(|p| {
            p.version() < e.version()
                || (p.version() == e.version() && (p.blake3 != e.blake3 || p.unsigned))
        });
        if wanted && behind {
            pins.package.retain(|p| p.name != e.name);
        }
    }
    let mut plan = vros_pkg::resolve(&config, &index, &pins, false, &state::in_store)
        .map_err(state::problems)?;
    for c in &mut plan.changed {
        c.1 = current.get(&c.0).map(vros_pkg::Locked::version);
    }
    plan.removed
        .retain(|n| !index.package.iter().any(|e| &e.name == n));
    if !plan.removed.is_empty() {
        // A change of the user's was cut short: theirs to finish.
        return Err(format!(
            "an earlier change is unfinished ({} to remove); run vros apply",
            plan.removed.join(", ")
        ));
    }
    if plan.changed.is_empty() {
        note(&all)?;
        return Ok(None);
    }
    for e in &plan.fetch {
        fetch(&source, e, None).map_err(|e| e.1)?;
    }
    // The system vouches for its own: nothing to approve.
    plan.to_approve.clear();
    let summary = describe(&plan, &current);
    let next = state::generations().last().copied().unwrap_or(0) + 1;
    let pending = Pending {
        config,
        plan,
        summary,
    };
    commit(&pending, next).map_err(|e| e.1)?;
    note(&all)?;
    Ok(Some(format!(
        "the system's own packages: {}",
        pending.summary.replace('\n', "; ")
    )))
}

/// Every `*.vpkg` in a folder, as an index (D5), and their hashes.
/// The index of an unsigned folder source: every `*.vpkg` in it, read
/// and parsed. Also the packages' hashes and the files read (by name).
#[allow(clippy::type_complexity)]
fn unsigned_index(
    source: &Source,
) -> Result<(Index, HashSet<String>, HashMap<String, Vec<u8>>), (Error, String)> {
    let mut index = Index::default();
    let mut hashes = HashSet::new();
    let mut files = HashMap::new();
    let names = source
        .packages()
        .map_err(|e| fail(Error::InvalidArgument, e))?;
    let mut kept = 0usize;
    for (i, name) in names.iter().enumerate() {
        let started = Instant::now();
        let file = source.read(name).map_err(failed)?;
        println!(
            "store: read {name} ({} of {}, {} KiB) in {} ms",
            i + 1,
            names.len(),
            file.len().div_ceil(1024),
            started.elapsed().as_millis()
        );
        let p =
            Package::parse(&file).map_err(|e| failed(format!("{name}: {}", state::problems(e))))?;
        hashes.insert(p.hash.clone());
        index
            .package
            .push(IndexEntry::of(&p, name, file.len() as u64));
        // Kept for the fetch while they fit (the store's memory is
        // limited); the rest is read again.
        if kept + file.len() <= UNSIGNED_KEEP {
            kept += file.len();
            files.insert(name.clone(), file);
        }
    }
    Ok((index, hashes, files))
}

/// Most bytes of an unsigned source's files kept between making its
/// index and fetching from it.
const UNSIGNED_KEEP: usize = 24 << 20;

/// Fetches one package, checks it is what the index says, and adds it to
/// the store. Its size.
fn fetch(source: &Source, e: &IndexEntry, read: Option<Vec<u8>>) -> Result<usize, (Error, String)> {
    let started = Instant::now();
    let file = match read {
        Some(file) => file,
        None => source.read(&e.file).map_err(failed)?,
    };
    let read_ms = started.elapsed().as_millis();
    let hash = vros_pkg::package_hash(&file);
    if hash != e.blake3 || file.len() as u64 != e.size {
        println!(
            "store: {} {}: refused, its bytes do not match the index (blake3 {hash})",
            e.name, e.version
        );
        return Err(fail(
            Error::Corrupt,
            format!(
                "{} {} from {source}: the file does not match the index (blake3 {}..., expected {}...); nothing changed",
                e.name,
                e.version,
                &hash[..16],
                &e.blake3[..16]
            ),
        ));
    }
    let p = Package::parse(&file).map_err(|p| failed(state::problems(p)))?;
    if p.meta.package.name != e.name || p.meta.package.version != e.version {
        return Err(fail(
            Error::Corrupt,
            format!(
                "{}: the package says it is {} {}",
                e.file, p.meta.package.name, p.meta.package.version
            ),
        ));
    }
    let checked_ms = started.elapsed().as_millis();
    state::add_entry(
        &vros_pkg::entry_name(&hash, &e.name, e.version()),
        &file,
        &p.meta,
    )
    .map_err(failed)?;
    // Where the time went, for a slow source or volume.
    println!(
        "store: {} {}: read in {read_ms} ms, checked in {} ms, stored in {} ms",
        e.name,
        e.version,
        checked_ms - read_ms,
        started.elapsed().as_millis() - checked_ms
    );
    Ok(file.len())
}

/// What a plan changes, one line per package (empty: nothing).
fn describe(plan: &Plan, current: &Lock) -> String {
    let mut lines = Vec::new();
    for (name, from, to) in &plan.changed {
        let p = plan.lock.get(name);
        let unsigned = if p.is_some_and(|p| p.unsigned) {
            " (unsigned)"
        } else {
            ""
        };
        lines.push(match from {
            None => format!("+ {name} {to}{unsigned}"),
            // The same version from another place (the system's own).
            Some(f) if f == to => format!("= {name} {to}{unsigned}"),
            Some(f) => format!("~ {name} {f} -> {to}{unsigned}"),
        });
    }
    for name in &plan.removed {
        let v = current
            .get(name)
            .map_or(String::new(), |p| format!(" {}", p.version));
        lines.push(format!("- {name}{v}"));
    }
    for (name, perms) in &plan.to_approve {
        lines.push(if perms.is_empty() {
            format!("  {name} asks for no permissions")
        } else {
            format!("  {name} asks for: {}", perms.join(", "))
        });
    }
    lines.join("\n")
}

/// The base package (M15): the bootloader starts it from the store.
const BASE: &str = vros_pkg::BASE;

/// `; restart to start it (vros-base A -> B)` when going from `from` to
/// `to` changes the base system, which takes effect at the next start.
fn restart_note(from: Option<&Lock>, to: &Lock) -> String {
    let version = |l: Option<&Lock>| {
        l.and_then(|l| l.get(BASE))
            .map_or_else(|| "boot partition".to_string(), |p| p.version.clone())
    };
    let (a, b) = (version(from), version(Some(to)));
    let same = from.and_then(|l| l.get(BASE)).map(|p| &p.blake3) == to.get(BASE).map(|p| &p.blake3);
    if same {
        String::new()
    } else {
        format!("; restart to start it ({BASE} {a} -> {b})")
    }
}

/// Makes the plan generation `n`.
fn commit(p: &Pending, n: u32) -> Result<String, (Error, String)> {
    let before = state::current_lock().ok();
    state::make_generation(n, &p.config, &p.plan.lock).map_err(failed)?;
    println!(
        "store: generation {n} is current: {}",
        p.summary.replace('\n', "; ")
    );
    Ok(format!(
        "generation {n} is current{}",
        restart_note(before.as_ref(), &p.plan.lock)
    ))
}

fn generations() -> Reply {
    let cur = state::current().map_err(failed)?;
    let good = state::good().map_err(failed)?;
    let gens = state::generations();
    if gens.is_empty() {
        return Ok("no generations yet: vros install NAME --from SOURCE".into());
    }
    let mut out = Vec::new();
    for n in gens {
        let lock = state::lock_of(n).map_err(failed)?;
        let pkgs: Vec<String> = lock
            .package
            .iter()
            .map(|p| {
                format!(
                    "{}@{}{}",
                    p.name,
                    p.version,
                    if p.unsigned { "(unsigned)" } else { "" }
                )
            })
            .collect();
        out.push(format!(
            "{n} {} {} {}",
            if cur == Some(n) { "current" } else { "-" },
            if good == Some(n) { "good" } else { "-" },
            if pkgs.is_empty() {
                "-".into()
            } else {
                pkgs.join(" ")
            }
        ));
    }
    Ok(out.join("\n"))
}

fn rollback(words: &[&str]) -> Reply {
    let cur = state::current()
        .map_err(failed)?
        .ok_or_else(|| fail(Error::NotFound, "no generations yet"))?;
    let gens = state::generations();
    let to = match words {
        [] => gens
            .iter()
            .rev()
            .copied()
            .find(|&g| g < cur)
            .ok_or_else(|| fail(Error::NotFound, format!("no generation before {cur}")))?,
        [n] => n
            .parse::<u32>()
            .ok()
            .filter(|n| gens.contains(n))
            .ok_or_else(|| fail(Error::NotFound, format!("no generation {n}")))?,
        _ => return Err(fail(Error::InvalidArgument, "usage: rollback [N]")),
    };
    if to == cur {
        return Ok(format!("generation {cur} is already current"));
    }
    let note = match (state::lock_of(cur), state::lock_of(to)) {
        (Ok(a), Ok(b)) => restart_note(Some(&a), &b),
        _ => String::new(),
    };
    state::switch(to).map_err(failed)?;
    println!("store: rolled back from generation {cur} to {to}");
    Ok(format!("generation {to} is current (was {cur}){note}"))
}

fn gc() -> Reply {
    let keep = state::config().map_err(failed)?.system.keep as usize;
    let cur = state::current().map_err(failed)?;
    let good = state::good().map_err(failed)?;
    let gens = state::generations();
    let mut kept: BTreeSet<u32> = gens
        .iter()
        .rev()
        .copied()
        .filter(|&g| Some(g) != cur)
        .take(keep)
        .collect();
    kept.extend(cur);
    // The fallback stays too, and the generation running now (its base
    // may differ from the current one's until the restart).
    kept.extend(good);
    let running = running().generation;
    if running != 0 {
        kept.insert(running);
    }
    let mut out = Vec::new();
    for &g in &gens {
        if !kept.contains(&g) {
            state::remove_generation(g).map_err(failed)?;
            out.push(format!("generation {g}"));
        }
    }
    let locks: Vec<Lock> = kept
        .iter()
        .filter_map(|&g| state::lock_of(g).ok())
        .collect();
    let entries = state::entries();
    for e in vros_pkg::unused(&entries, &locks) {
        state::remove_entry(e).map_err(failed)?;
        out.push(format!("store entry {e}"));
    }
    let _ = std::fs::remove_dir_all(state::INCOMING);
    state::sync();
    if out.is_empty() {
        Ok("nothing to delete".into())
    } else {
        println!("store: gc deleted {} item(s)", out.len());
        Ok(format!("deleted:\n{}", out.join("\n")))
    }
}

fn apps() -> Reply {
    let Some(generation) = state::current().map_err(failed)? else {
        return Ok(String::new());
    };
    let lock = state::lock_of(generation).map_err(failed)?;
    let mut out = Vec::new();
    for p in &lock.package {
        let path = format!("{}/{}/package.toml", state::STORE, p.entry());
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(meta) = vros_pkg::Meta::parse(&text) else {
            continue;
        };
        for a in &meta.app {
            // The approved ones only, as `exec` gives them.
            let perms: Vec<&str> = a
                .permissions
                .iter()
                .filter(|x| p.permissions.contains(x))
                .map(String::as_str)
                .collect();
            out.push(format!(
                "{}\t{}\t{}\t{}\t{}",
                a.name,
                p.name,
                p.version,
                if perms.is_empty() {
                    "-".to_string()
                } else {
                    perms.join(",")
                },
                a.description
            ));
        }
    }
    Ok(out.join("\n"))
}

fn good() -> Reply {
    match state::current().map_err(failed)? {
        Some(n) => {
            if state::good().map_err(failed)? != Some(n) {
                state::set_good(n).map_err(failed)?;
                println!("store: generation {n} started well");
            }
            Ok(format!("generation {n} is good"))
        }
        None => Ok("no generation".into()),
    }
}
