//! `devmgr` (ARCHITECTURE.md §8): walks PCI Express through the `PciRoot`,
//! matches each function against the `[[driver]]` entries of the manifest
//! (`etc/manifest.toml` in the boot archive), and starts one driver process
//! per matching function, in an account of its own with the manifest's
//! limits. A driver gets:
//!
//! - `device`: its `PciDevice`;
//! - `domain`: an `IommuDomain` the function is attached to (its only way
//!   to DMA; a new one for every instance);
//! - `accept`: a channel bringing client connections. `devmgr` keeps both
//!   ends, so connections wait there while a driver restarts.
//!
//! A host controller driver (`bus = "usb"`) also gets `bus`, a channel on
//! which it announces the interfaces of the devices it found
//! (`vros_abi::usbproto`). Each interface a `[[driver]]` entry's `usb`
//! match fits gets an instance of that driver, named after the controller
//! and the port path (`usb-hid@00:04.0-1.1:0`), with `usb` (a session with
//! the controller, made fresh for every start) and `accept`. When the
//! controller closes the interface's opener (the device left), or the
//! controller ends, the instance is gone: its driver is ended and not
//! restarted. Clients may `watch` for such changes (`devproto`).
//!
//! The i8042 driver (`legacy = "i8042"`) gets `status` and `data` (its
//! two ports), `irq` (IRQ 1) and `accept` instead; `devmgr` makes them
//! once and keeps them across restarts.
//!
//! When a driver ends, `devmgr` drops its domain (bus mastering goes off),
//! resets the function (function level reset where the function has one),
//! and starts the driver again: at once the first time, then after 100 ms,
//! doubling to 10 s, back to at once after 30 s without trouble. Clients
//! ask for a driver by class (`vros_abi::devproto`).
//!
//! Started by the supervisor with `pci-root`, `boot-archive`, `spawn` and
//! `accept`; `--test-controls` allows `kill` and `stop` requests (test
//! images).
#![no_std]
#![no_main]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use vros_archive::{Archive, Node};
use vros_manifest::{Driver, Manifest};
use vros_rt::process::{self, Spawn, Stdio};
use vros_rt::sys::{self, Handle};
use vros_rt::usbproto::{self, Attach};
use vros_rt::{AccountLimits, Error, WaitResult, block, devproto, pci, perm, println, signal};

#[global_allocator]
static HEAP: vros_rt::alloc::Heap = vros_rt::alloc::Heap;

vros_rt::entry!(main);

const BACKOFF_FIRST_MS: u64 = 100;
const BACKOFF_MAX_MS: u64 = 10_000;
const STABLE_MS: u64 = 30_000;

/// Waitset keys.
const KEY_ACCEPT: u64 = 0;
const KEY_DRIVER: u64 = 1 << 32;
const KEY_CLIENT: u64 = 2 << 32;
const KEY_BUS: u64 = 3 << 32;
const KEY_OPENER: u64 = 4 << 32;

struct Given {
    archive: Archive<'static>,
    archive_mo: Handle,
    root: Handle,
    account: Handle,
    accept: Handle,
    /// Where drivers' output goes: our own stdout.
    stdout: Stdio,
    /// The right to grant CPU reservations, for drivers the manifest
    /// grants one (`reserve`).
    sched_control: Option<Handle>,
    test_controls: bool,
    /// The manifest's USB class drivers.
    manifest_usb: Vec<Driver>,
}

struct Instance {
    process: Handle,
    pid: u64,
    started_ns: u64,
}

/// One driver for one function (or for the i8042).
struct Drv {
    spec: Driver,
    /// The PCI function, or `None` for the i8042.
    address: Option<u32>,
    device: Handle,
    /// i8042: its status port, data port and IRQ 1, kept across restarts.
    legacy: Option<[Handle; 3]>,
    /// Stopped on request (test images): not restarted.
    stopped: bool,
    account: Handle,
    /// Both ends of its connection channel: (ours, the driver's).
    accept: (Handle, Handle),
    domain: Option<Handle>,
    /// Its CPU reservation, made at first start and kept across restarts.
    reservation: Option<Handle>,
    instance: Option<Instance>,
    restarts: u32,
    backoff_ms: u64,
    restart_at: Option<u64>,
    /// Set once a reset was found impossible, so it is said only once.
    no_reset: bool,
    /// A host controller driver: our end of its `bus` channel (new for
    /// every start).
    bus: Option<Handle>,
    /// A USB interface's driver.
    usb: Option<UsbDev>,
}

/// The USB interface a driver instance is for.
struct UsbDev {
    /// The controller's driver (index in the driver list).
    host: usize,
    /// The controller's PCI function, for the instance name.
    host_name: String,
    /// Its opener: sessions are sent on it.
    opener: Handle,
    attach: Attach,
    /// The device left (or its controller ended): never started again.
    gone: bool,
}

struct Client {
    channel: Handle,
    name: String,
}

fn main() -> i32 {
    let mut given = match given() {
        Ok(g) => g,
        Err(why) => {
            println!("devmgr: {why}");
            return 1;
        }
    };
    let manifest = match given.archive.lookup(b"etc/manifest.toml") {
        Some(Node::File(f)) => core::str::from_utf8(f.data)
            .ok()
            .and_then(|t| Manifest::parse(t).ok()),
        _ => None,
    };
    let Some(manifest) = manifest else {
        println!("devmgr: no usable etc/manifest.toml in the boot archive");
        return 1;
    };
    given.manifest_usb = manifest
        .driver
        .iter()
        .filter(|d| d.usb.is_some())
        .cloned()
        .collect();
    let Ok(waitset) = sys::waitset_create() else {
        println!("devmgr: no waitset");
        return 1;
    };
    let mut drivers = Vec::new();
    for spec in manifest
        .driver
        .iter()
        .filter(|d| d.enabled && d.legacy.as_deref() == Some("i8042"))
    {
        match prepare_i8042(&given, spec) {
            Ok(d) => drivers.push(d),
            Err(e) => println!("devmgr: cannot prepare {} for the i8042: {e:?}", spec.name),
        }
    }
    for (address, vendor, device) in enumerate(given.root) {
        let Some(spec) = manifest.driver.iter().find(|d| {
            d.enabled
                && d.pci
                    .is_some_and(|m| m.vendor == vendor && m.device == device)
        }) else {
            continue;
        };
        match prepare(&given, spec, address) {
            Ok(d) => drivers.push(d),
            Err(e) => println!(
                "devmgr: cannot prepare {} for {}: {e:?}",
                spec.name,
                bdf(Some(address))
            ),
        }
    }
    println!("devmgr: {} driver(s) for present devices", drivers.len());
    for i in 0..drivers.len() {
        start(&given, &mut drivers, i, waitset);
    }
    let _ = sys::waitset_add(
        waitset,
        given.accept,
        signal::READABLE | signal::PEER_CLOSED,
        KEY_ACCEPT,
    );
    run(&given, &mut drivers, waitset)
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
    let stdout = match vros_rt::env::handles().stdout {
        0 => Stdio::Console,
        block::NULL => Stdio::Null,
        h => Stdio::Channel(h),
    };
    Ok(Given {
        archive,
        archive_mo,
        root: vros_rt::env::capability("pci-root").ok_or("no PCI root")?,
        account: process::spawn_account().map_err(|_| "no account to start drivers in")?,
        accept: vros_rt::env::capability("accept").ok_or("no accept channel")?,
        stdout,
        sched_control: vros_rt::env::capability("sched-control"),
        test_controls: vros_rt::env::args().any(|a| a == b"--test-controls"),
        manifest_usb: Vec::new(),
    })
}

fn bdf(address: Option<u32>) -> String {
    let Some(address) = address else {
        return String::from("the i8042");
    };
    format!(
        "{:02x}:{:02x}.{}",
        (address >> 8) & 0xFF,
        (address >> 3) & 31,
        address & 7
    )
}

/// Every function on segment 0: (address, vendor, device), walking from
/// bus 0 through bridges.
fn enumerate(root: Handle) -> Vec<(u32, u16, u16)> {
    let mut found = Vec::new();
    let mut buses = alloc::vec![0u8];
    let mut seen = [false; 256];
    while let Some(bus) = buses.pop() {
        if core::mem::replace(&mut seen[usize::from(bus)], true) {
            continue;
        }
        for slot in 0..32 {
            for function in 0..8 {
                let address = pci::address(0, bus, slot, function);
                let Ok(d) = sys::pci_device_get(root, address) else {
                    if function == 0 {
                        break;
                    }
                    continue;
                };
                let read = |at, width| sys::pci_config_read(d, at, width).unwrap_or(0);
                let id = read(pci::VENDOR_ID, 4);
                let header = read(pci::HEADER_TYPE, 1);
                if header & 0x7F == 1 {
                    // Secondary bus number of a PCI-to-PCI bridge.
                    buses.push(read(0x19, 1) as u8);
                }
                let _ = sys::handle_close(d);
                found.push((address, id as u16, (id >> 16) as u16));
                if function == 0 && header & 0x80 == 0 {
                    break;
                }
            }
        }
    }
    found.sort_unstable();
    found
}

fn prepare(given: &Given, spec: &Driver, address: u32) -> Result<Drv, Error> {
    let device = sys::pci_device_get(given.root, address)?;
    let mut d = new_drv(given, spec, device)?;
    d.address = Some(address);
    Ok(d)
}

/// The i8042 (PS/2 controller): its two ports and IRQ 1, made once.
fn prepare_i8042(given: &Given, spec: &Driver) -> Result<Drv, Error> {
    let status = sys::ioport_range_create(given.root, 0x64, 1)?;
    let data = sys::ioport_range_create(given.root, 0x60, 1)?;
    let irq = sys::interrupt_bind(given.root, 1)?;
    let mut d = new_drv(given, spec, 0)?;
    d.legacy = Some([status, data, irq]);
    Ok(d)
}

fn new_drv(given: &Given, spec: &Driver, device: Handle) -> Result<Drv, Error> {
    let account = sys::account_create(given.account, &spec.name)?;
    sys::account_set_limits(
        account,
        &AccountLimits {
            cpu_weight: 1024,
            cpu_budget_ns: 0,
            cpu_period_ns: 100_000_000,
            affinity: u64::MAX,
            memory_commit: spec.limits.memory_mib << 20,
            handles: 4096,
            threads: spec.limits.threads,
            processes: spec.limits.processes,
            class: vros_rt::class::FAIR,
        },
    )?;
    Ok(Drv {
        spec: spec.clone(),
        address: None,
        device,
        legacy: None,
        stopped: false,
        account,
        accept: sys::channel_create()?,
        domain: None,
        instance: None,
        restarts: 0,
        backoff_ms: 0,
        restart_at: None,
        no_reset: false,
        reservation: None,
        bus: None,
        usb: None,
    })
}

fn start(given: &Given, drivers: &mut [Drv], i: usize, waitset: Handle) {
    let d = &mut drivers[i];
    match spawn(given, d) {
        Ok(inst) => {
            println!(
                "devmgr: started {} (pid {}) for {}{}",
                d.spec.name,
                inst.pid,
                match &d.usb {
                    Some(u) => format!(
                        "USB {}-{}",
                        u.host_name,
                        String::from_utf8_lossy(u.attach.path())
                    ),
                    None => bdf(d.address),
                },
                if d.restarts > 0 {
                    format!(", restart {}", d.restarts)
                } else {
                    String::new()
                }
            );
            let _ = sys::waitset_add(
                waitset,
                inst.process,
                signal::TERMINATED,
                KEY_DRIVER | i as u64,
            );
            if let Some(bus) = d.bus {
                let _ = sys::waitset_add(waitset, bus, signal::READABLE, KEY_BUS | i as u64);
            }
            d.instance = Some(inst);
        }
        Err(why) => {
            println!("devmgr: cannot start {}: {why}", d.spec.name);
            schedule_restart(d);
        }
    }
}

fn spawn(given: &Given, d: &mut Drv) -> Result<Instance, String> {
    let file = match given.archive.lookup(d.spec.image.as_bytes()) {
        Some(Node::File(f)) if f.flags & vros_archive::EXECUTABLE != 0 => f,
        _ => {
            return Err(format!(
                "{} is not a program in the boot archive",
                d.spec.image
            ));
        }
    };
    // A fresh domain for every instance: nothing the last one mapped stays
    // reachable by the device.
    let mut bus_theirs: Option<Handle> = None;
    if d.domain.is_none() && d.legacy.is_none() && d.usb.is_none() {
        let domain =
            sys::iommu_domain_create(given.root).map_err(|e| format!("no domain: {e:?}"))?;
        if let Err(e) = sys::iommu_attach(domain, d.device) {
            let _ = sys::handle_close(domain);
            return Err(format!("cannot attach to the domain: {e:?}"));
        }
        d.domain = Some(domain);
    }
    if d.reservation.is_none()
        && let Some(r) = d.spec.reserve
    {
        let control = given
            .sched_control
            .ok_or("a reservation is granted but devmgr has no sched-control")?;
        // The last CPU: the one least busy with interrupts and boot work.
        let cpu = vros_rt::thread::cpus().saturating_sub(1) as u32;
        let reservation =
            sys::reservation_create(control, cpu, r.budget_us * 1000, r.period_us * 1000)
                .map_err(|e| format!("no reservation: {e:?}"))?;
        d.reservation = Some(reservation);
    }
    let mut names: Vec<&[u8]> = Vec::new();
    let mut extra: Vec<Handle> = Vec::new();
    // Closed when this function returns: what the new process got are
    // copies.
    let mut session = None;
    match (d.legacy, &d.usb) {
        (Some(legacy), _) => {
            names.extend([&b"VROS_CAP_status"[..], b"VROS_CAP_data", b"VROS_CAP_irq"]);
            extra.extend(legacy);
        }
        (None, Some(u)) => {
            // A new session with the controller, sent through the opener.
            let (ours, theirs) =
                sys::channel_create().map_err(|e| format!("no session channel: {e:?}"))?;
            if let Err(e) = sys::channel_send(u.opener, usbproto::SESSION, &[theirs]) {
                let _ = sys::handle_close(ours);
                let _ = sys::handle_close(theirs);
                return Err(format!("the controller takes no session: {e:?}"));
            }
            names.push(b"VROS_CAP_usb");
            extra.push(ours);
            session = Some(ours);
        }
        (None, None) => {
            names.extend([&b"VROS_CAP_device"[..], b"VROS_CAP_domain"]);
            extra.extend([d.device, d.domain.unwrap_or_default()]);
        }
    }
    if d.spec.bus.is_some() {
        // A fresh bus channel: announcements of the last instance are
        // stale.
        if let Some(old) = d.bus.take() {
            let _ = sys::handle_close(old);
        }
        let (ours, theirs) = sys::channel_create().map_err(|e| format!("no bus channel: {e:?}"))?;
        names.push(b"VROS_CAP_bus");
        extra.push(theirs);
        d.bus = Some(ours);
        bus_theirs = Some(theirs);
    }
    names.push(b"VROS_CAP_accept");
    extra.push(d.accept.1);
    if let Some(r) = d.reservation {
        names.push(b"VROS_CAP_reservation");
        extra.push(r);
    }
    let image = sys::mo_copy(given.archive_mo, file.offset as u64, file.data.len() as u64)
        .map_err(|e| format!("cannot load {}: {e:?}", d.spec.image))?;
    let mut s = Spawn {
        image,
        image_len: file.data.len() as u64,
        account: d.account,
        name: d.spec.name.as_bytes(),
        reason: b"driver for a device devmgr found",
        args: &[],
        env: &[],
        stdio: [Stdio::Null, given.stdout, given.stdout],
        namespace: None,
        spawn_account: None,
        network: None,
        extra: &extra,
        intent: None,
    };
    let numbers: Vec<String> = (0..extra.len())
        .map(|n| format!("{}", s.extra_number(n)))
        .collect();
    let restarts = format!("{}", d.restarts);
    let mut env: Vec<(&[u8], &[u8])> = names
        .iter()
        .zip(&numbers)
        .map(|(n, v)| (*n, v.as_bytes()))
        .collect();
    env.push((b"VROS_RESTARTS", restarts.as_bytes()));
    let instance = instance_name(d);
    env.push((b"VROS_INSTANCE", instance.as_bytes()));
    let mut args: Vec<&[u8]> = alloc::vec![d.spec.image.as_bytes()];
    args.extend(d.spec.args.iter().map(|a| a.as_bytes()));
    s.env = &env;
    s.args = &args;
    let process = process::spawn(&s);
    let _ = sys::handle_close(image);
    for h in session.into_iter().chain(bus_theirs) {
        let _ = sys::handle_close(h);
    }
    let process = process.map_err(|e| format!("process_spawn: {e:?}"))?;
    Ok(Instance {
        process,
        pid: process::id(process).unwrap_or(0),
        started_ns: vros_rt::clock_ns(),
    })
}

fn schedule_restart(d: &mut Drv) -> u64 {
    let delay = d.backoff_ms;
    d.backoff_ms = if delay == 0 {
        BACKOFF_FIRST_MS
    } else {
        (delay * 2).min(BACKOFF_MAX_MS)
    };
    d.restart_at = Some(vros_rt::clock_ns() + delay * 1_000_000);
    delay
}

/// A driver ended: say why, take its domain away, reset the function and
/// plan the restart.
fn ended(d: &mut Drv, inst: Instance) {
    let code = process::try_wait(inst.process).ok().flatten().unwrap_or(-1);
    let _ = sys::handle_close(inst.process);
    let why = match code {
        0 => String::from("exited"),
        process::KILLED => String::from("was killed"),
        c if c <= -1000 => format!("faulted (exception {})", -1000 - c),
        c => format!("exited with {c}"),
    };
    if let Some(domain) = d.domain.take() {
        let _ = sys::handle_close(domain);
    }
    let reset = match d
        .address
        .map_or(Err(Error::NotFound), |_| sys::pci_reset(d.device))
    {
        Ok(()) => "function reset",
        Err(Error::NotFound) => {
            if d.address.is_some() && !core::mem::replace(&mut d.no_reset, true) {
                println!(
                    "devmgr: {} has no function level reset; the driver resets the device itself",
                    bdf(d.address)
                );
            }
            "no reset"
        }
        Err(_) => "reset failed",
    };
    let ran_ms = (vros_rt::clock_ns() - inst.started_ns) / 1_000_000;
    if d.usb.as_ref().is_some_and(|u| u.gone) {
        println!(
            "devmgr: {} (pid {}) {why} after {ran_ms} ms; its device left",
            instance_name(d),
            inst.pid
        );
        return;
    }
    if d.stopped {
        println!(
            "devmgr: {} (pid {}) {why} after {ran_ms} ms; {reset}; stopped as asked",
            d.spec.name, inst.pid
        );
        return;
    }
    if ran_ms >= STABLE_MS {
        d.backoff_ms = 0;
    }
    let delay = schedule_restart(d);
    d.restarts += 1;
    println!(
        "devmgr: {} (pid {}) {why} after {ran_ms} ms; {reset}; restarting in {delay} ms",
        d.spec.name, inst.pid
    );
}

fn run(given: &Given, drivers: &mut Vec<Drv>, waitset: Handle) -> i32 {
    let mut clients: Vec<Option<Client>> = Vec::new();
    let mut results = [WaitResult::default(); 16];
    let mut watchers: Vec<Handle> = Vec::new();
    loop {
        let next = drivers
            .iter()
            .filter_map(|d| d.restart_at)
            .min()
            .unwrap_or(0);
        let n = match sys::waitset_wait(waitset, &mut results, next) {
            Ok(n) => n,
            Err(Error::TimedOut) => 0,
            Err(e) => {
                println!("devmgr: waitset_wait: {e:?}");
                return 1;
            }
        };
        for r in &results[..n] {
            let index = (r.key & 0xFFFF_FFFF) as usize;
            match r.key & !0xFFFF_FFFF {
                KEY_ACCEPT => {
                    if r.bits & signal::PEER_CLOSED != 0 && r.bits & signal::READABLE == 0 {
                        let _ = sys::waitset_remove(waitset, KEY_ACCEPT);
                        continue;
                    }
                    accept(given, &mut clients, waitset);
                }
                KEY_DRIVER => {
                    let Some(d) = drivers.get_mut(index) else {
                        continue;
                    };
                    let _ = sys::waitset_remove(waitset, r.key);
                    if let Some(inst) = d.instance.take() {
                        ended(d, inst);
                    }
                    // A controller that ended takes its devices along.
                    if let Some(bus) = drivers[index].bus.take() {
                        let _ = sys::waitset_remove(waitset, KEY_BUS | index as u64);
                        let _ = sys::handle_close(bus);
                        let children: Vec<usize> = (0..drivers.len())
                            .filter(|&c| {
                                drivers[c]
                                    .usb
                                    .as_ref()
                                    .is_some_and(|u| u.host == index && !u.gone)
                            })
                            .collect();
                        for c in children {
                            gone(drivers, c, waitset);
                        }
                        notify(&mut watchers);
                    }
                }
                KEY_BUS => {
                    if bus(given, drivers, index, waitset) {
                        notify(&mut watchers);
                    }
                }
                KEY_OPENER => {
                    if drivers
                        .get(index)
                        .and_then(|d| d.usb.as_ref())
                        .is_some_and(|u| !u.gone)
                    {
                        gone(drivers, index, waitset);
                        notify(&mut watchers);
                    }
                }
                _ => serve(given, drivers, &mut clients, &mut watchers, index, waitset),
            }
        }
        let now = vros_rt::clock_ns();
        for i in 0..drivers.len() {
            if drivers[i].restart_at.is_some_and(|t| t <= now) {
                drivers[i].restart_at = None;
                start(given, drivers, i, waitset);
            }
        }
    }
}

/// A new client from the supervisor: its name and its channel.
fn accept(given: &Given, clients: &mut Vec<Option<Client>>, waitset: Handle) {
    let mut name = [0u8; 64];
    let mut handles = [0; 1];
    while let Ok(got) = sys::channel_recv(given.accept, &mut name, &mut handles, 1) {
        if got.handles != 1 {
            continue;
        }
        let slot = clients.iter().position(Option::is_none).unwrap_or_else(|| {
            clients.push(None);
            clients.len() - 1
        });
        let client = Client {
            channel: handles[0],
            name: String::from_utf8_lossy(&name[..got.bytes]).into_owned(),
        };
        let _ = sys::waitset_add(
            waitset,
            client.channel,
            signal::READABLE | signal::PEER_CLOSED,
            KEY_CLIENT | slot as u64,
        );
        clients[slot] = Some(client);
    }
}

fn serve(
    given: &Given,
    drivers: &mut [Drv],
    clients: &mut [Option<Client>],
    watchers: &mut Vec<Handle>,
    index: usize,
    waitset: Handle,
) {
    let Some(client) = clients.get(index).and_then(Option::as_ref) else {
        return;
    };
    let mut buf = [0u8; 128];
    loop {
        let got = match sys::channel_recv(client.channel, &mut buf, &mut [], 1) {
            Ok(got) => got,
            Err(Error::ShouldWait | Error::TimedOut) => return,
            Err(_) => {
                let _ = sys::waitset_remove(waitset, KEY_CLIENT | index as u64);
                let _ = sys::handle_close(client.channel);
                clients[index] = None;
                return;
            }
        };
        let request = &buf[..got.bytes];
        let mut body = Vec::new();
        let (status, handle) = if let Some(class) = request.strip_prefix(devproto::OPEN) {
            match open(drivers, class, &client.name) {
                Ok(h) => (Ok(()), Some(h)),
                Err(e) => (Err(e), None),
            }
        } else if request == devproto::WATCH {
            match sys::channel_create() {
                Ok((ours, theirs)) => {
                    watchers.push(ours);
                    (Ok(()), Some(theirs))
                }
                Err(e) => (Err(e), None),
            }
        } else if let Some(class) = request.strip_prefix(devproto::LIST) {
            for d in drivers.iter().filter(|d| selects(d, class)) {
                body.extend_from_slice(instance_name(d).as_bytes());
                body.push(b'\n');
            }
            (Ok(()), None)
        } else if let Some(name) = request.strip_prefix(devproto::KILL)
            && given.test_controls
        {
            (kill(drivers, name, false), None)
        } else if let Some(name) = request.strip_prefix(devproto::STOP)
            && given.test_controls
        {
            (kill(drivers, name, true), None)
        } else {
            (Err(Error::InvalidArgument), None)
        };
        let code = status.err().map_or(0, Error::code);
        let mut reply = code.to_le_bytes().to_vec();
        reply.extend_from_slice(&body);
        let handles: Vec<Handle> = handle.into_iter().collect();
        if sys::channel_reply(client.channel, got.call_id, &reply, &handles).is_err() {
            for h in handles {
                let _ = sys::handle_close(h);
            }
        }
    }
}

/// The driver's instance name: its name, and `@` and the PCI function for
/// a PCI driver.
fn instance_name(d: &Drv) -> String {
    if let Some(u) = &d.usb {
        return format!(
            "{}@{}-{}",
            d.spec.name,
            u.host_name,
            String::from_utf8_lossy(u.attach.path())
        );
    }
    match d.address {
        Some(_) => format!("{}@{}", d.spec.name, bdf(d.address)),
        None => d.spec.name.clone(),
    }
}

/// Whether `selector` (a class, driver name or instance name) names `d`.
fn selects(d: &Drv, selector: &[u8]) -> bool {
    !d.usb.as_ref().is_some_and(|u| u.gone)
        && (d.spec.provides.as_bytes() == selector
            || d.spec.name.as_bytes() == selector
            || instance_name(d).as_bytes() == selector)
}

/// A channel to the first driver `class` selects (a class, driver name or
/// instance name); its other end waits in the driver's accept channel.
fn open(drivers: &[Drv], class: &[u8], client: &str) -> Result<Handle, Error> {
    let d = drivers
        .iter()
        .find(|d| selects(d, class))
        .ok_or(Error::NotFound)?;
    let (ours, theirs) = sys::channel_create()?;
    if let Err(e) = sys::channel_send(d.accept.0, client.as_bytes(), &[theirs]) {
        let _ = sys::handle_close(ours);
        let _ = sys::handle_close(theirs);
        return Err(e);
    }
    Ok(ours)
}

/// Announcements on host controller `host`'s bus: a driver instance for
/// each interface a manifest entry matches. Whether any was added.
fn bus(given: &Given, drivers: &mut Vec<Drv>, host: usize, waitset: Handle) -> bool {
    let Some(channel) = drivers.get(host).and_then(|d| d.bus) else {
        return false;
    };
    let host_name = bdf(drivers[host].address);
    let mut added = false;
    let mut b = [0u8; Attach::SIZE];
    let mut h = [0; 1];
    while let Ok(got) = sys::channel_recv(channel, &mut b, &mut h, 1) {
        if got.handles != 1 {
            continue;
        }
        let opener = h[0];
        let Some(a) = Attach::decode(&b[..got.bytes]) else {
            let _ = sys::handle_close(opener);
            continue;
        };
        let path = String::from_utf8_lossy(a.path()).into_owned();
        let what = format!(
            "{host_name}-{path} ({:04x}:{:04x}, class {:02x}/{:02x}/{:02x}, {})",
            a.vendor,
            a.product,
            a.class,
            a.subclass,
            a.protocol,
            usbproto::speed::name(a.speed)
        );
        let Some(spec) = given.manifest_usb.iter().find(|d| {
            d.enabled
                && d.usb
                    .is_some_and(|m| m.matches(a.class, a.subclass, a.protocol))
        }) else {
            println!("devmgr: USB {what}: no driver");
            let _ = sys::handle_close(opener);
            continue;
        };
        let mut d = match new_drv(given, spec, 0) {
            Ok(d) => d,
            Err(e) => {
                println!("devmgr: USB {what}: cannot prepare {}: {e:?}", spec.name);
                let _ = sys::handle_close(opener);
                continue;
            }
        };
        d.usb = Some(UsbDev {
            host,
            host_name: host_name.clone(),
            opener,
            attach: a,
            gone: false,
        });
        println!("devmgr: USB {what}: {}", instance_name(&d));
        let i = drivers.len();
        let _ = sys::waitset_add(waitset, opener, signal::PEER_CLOSED, KEY_OPENER | i as u64);
        drivers.push(d);
        start(given, drivers, i, waitset);
        added = true;
    }
    added
}

/// USB driver instance `i`'s device left: end it for good.
fn gone(drivers: &mut [Drv], i: usize, waitset: Handle) {
    let d = &mut drivers[i];
    let Some(u) = d.usb.as_mut() else {
        return;
    };
    if core::mem::replace(&mut u.gone, true) {
        return;
    }
    let _ = sys::waitset_remove(waitset, KEY_OPENER | i as u64);
    let _ = sys::handle_close(u.opener);
    d.restart_at = None;
    println!("devmgr: {} gone (its device left)", instance_name(d));
    if let Some(inst) = &d.instance {
        let _ = process::kill(inst.process);
    }
}

/// Tells every watcher that the set of drivers changed, dropping those
/// that went away.
fn notify(watchers: &mut Vec<Handle>) {
    watchers.retain(|&w| match sys::channel_send(w, b"changed", &[]) {
        Ok(()) | Err(Error::ShouldWait) => true,
        Err(_) => {
            let _ = sys::handle_close(w);
            false
        }
    });
}

/// Ends a driver; `stop`: for good.
fn kill(drivers: &mut [Drv], name: &[u8], stop: bool) -> Result<(), Error> {
    let d = drivers
        .iter_mut()
        .find(|d| d.spec.name.as_bytes() == name)
        .ok_or(Error::NotFound)?;
    let inst = d.instance.as_ref().ok_or(Error::NotFound)?;
    println!(
        "devmgr: {} {} (pid {}) as asked",
        if stop { "stopping" } else { "killing" },
        d.spec.name,
        inst.pid
    );
    d.stopped |= stop;
    process::kill(inst.process)
}
