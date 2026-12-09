//! The manifest (ARCHITECTURE.md §10.2): every service the supervisor
//! starts and every driver `devmgr` may start, in one TOML file
//! (`etc/manifest.toml` in the boot archive).
//!
//! ```toml
//! [[service]]
//! name = "devmgr"
//! image = "bin/devmgr"
//! reason = "finds devices and starts their drivers"
//! capabilities = ["pci-root", "boot-archive", "spawn", "accept"]
//! restart = "always"
//! memory_mib = 64
//!
//! [[driver]]
//! name = "blk-virtio"
//! image = "bin/blk-virtio"
//! pci = { vendor = 0x1af4, device = 0x1042 }
//! provides = "block"
//! ```
//!
//! Unknown keys are errors, so a typo cannot silently drop a setting.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use serde::Deserialize;

/// The whole manifest.
#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Services, started in dependency order.
    #[serde(default)]
    pub service: Vec<Service>,
    /// Drivers `devmgr` matches against the devices it finds.
    #[serde(default)]
    pub driver: Vec<Driver>,
}

/// When a service that ended is started again.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    /// Never.
    Never,
    /// When it exits with a code other than 0 (or is killed).
    #[default]
    OnFailure,
    /// Whenever it ends.
    Always,
}

/// Resource limits for the account a process runs in.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Most memory it may commit, MiB.
    #[serde(default = "default_memory")]
    pub memory_mib: u64,
    /// Most live threads.
    #[serde(default = "default_threads")]
    pub threads: u64,
    /// Most processes (itself and what it starts).
    #[serde(default = "default_processes")]
    pub processes: u64,
}

fn default_memory() -> u64 {
    32
}
fn default_threads() -> u64 {
    16
}
fn default_processes() -> u64 {
    1
}
fn default_log() -> u64 {
    256
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_mib: default_memory(),
            threads: default_threads(),
            processes: default_processes(),
        }
    }
}

/// One service.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// Unique name; also the process and account name.
    pub name: String,
    /// Program path in the boot archive.
    pub image: String,
    /// Why it runs, shown with the process (its provenance reason).
    pub reason: String,
    /// Arguments after the program name. `{capability}` is replaced by the
    /// number of the handle that capability arrived as.
    #[serde(default)]
    pub args: Vec<String>,
    /// What it is given: `pci-root`, `boot-archive`, `spawn` (its account,
    /// to start programs in), `accept` (a channel bringing client
    /// connections), `inspect` (a view of the system's accounts: the
    /// processes and statistics of everything the supervisor started),
    /// `sched-control` (the right to grant CPU reservations),
    /// `intent-mint` (the right to mint intents: the input service),
    /// `exec-grant` (the right to make memory executable: the `store`
    /// service, docs/plans/M14.md),
    /// `supervisor` (a channel to the supervisor: list services, read
    /// their logs, turn them on and off; `vros_abi::superproto`),
    /// `connect:<service>` (a client connection), `namespace:<service>`
    /// (a client connection given as the process's namespace, so std's
    /// `std::fs` uses it: `namespace:fs`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Services started before this one.
    #[serde(default)]
    pub depends: Vec<String>,
    /// Restart policy.
    #[serde(default)]
    pub restart: Restart,
    /// Account limits.
    #[serde(default, flatten)]
    pub limits: Limits,
    /// Size of its log ring, KiB.
    #[serde(default = "default_log")]
    pub log_kib: u64,
    /// The system shuts down when this service ends (test images).
    #[serde(default)]
    pub shutdown_on_exit: bool,
    /// A CPU reservation granted to it, handed over as capability
    /// `reservation` (the supervisor makes it from its `sched-control`).
    #[serde(default)]
    pub reserve: Option<Reserve>,
}

/// Which devices a driver is for.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PciMatch {
    /// Vendor ID.
    pub vendor: u16,
    /// Device ID.
    pub device: u16,
}

/// Which USB interfaces a driver is for (docs/plans/M11.md): the
/// interface class, and if given its subclass and protocol.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UsbMatch {
    pub class: u8,
    #[serde(default)]
    pub subclass: Option<u8>,
    #[serde(default)]
    pub protocol: Option<u8>,
}

impl UsbMatch {
    /// Whether an interface of `class`, `subclass`, `protocol` matches.
    pub fn matches(&self, class: u8, subclass: u8, protocol: u8) -> bool {
        self.class == class
            && self.subclass.is_none_or(|s| s == subclass)
            && self.protocol.is_none_or(|p| p == protocol)
    }
}

/// A CPU reservation (ARCHITECTURE.md §5.2, the Reserved class) granted to
/// a driver or service: `budget_us` of CPU time every `period_us`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Reserve {
    pub budget_us: u64,
    pub period_us: u64,
}

/// One driver.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Driver {
    /// Unique name; also the process name.
    pub name: String,
    /// Program path in the boot archive.
    pub image: String,
    /// The PCI functions it drives.
    #[serde(default)]
    pub pci: Option<PciMatch>,
    /// Or a legacy device: only `i8042` so far.
    #[serde(default)]
    pub legacy: Option<String>,
    /// Or USB interfaces a host controller driver announces.
    #[serde(default)]
    pub usb: Option<UsbMatch>,
    /// The bus whose devices it announces (`usb`): it gets a `bus`
    /// channel to `devmgr` (`vros_abi::usbproto`).
    #[serde(default)]
    pub bus: Option<String>,
    /// The service class it offers clients (`block`, `input`, `display`).
    pub provides: String,
    /// Arguments after the program name.
    #[serde(default)]
    pub args: Vec<String>,
    /// A CPU reservation granted to it (the user's grant: this file is the
    /// user's), handed over as capability `reservation`.
    #[serde(default)]
    pub reserve: Option<Reserve>,
    /// Off: never started.
    #[serde(default = "enabled")]
    pub enabled: bool,
    /// Account limits.
    #[serde(default, flatten)]
    pub limits: Limits,
}

fn enabled() -> bool {
    true
}

/// Why a manifest was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// Not valid TOML, or not the manifest's shape.
    Syntax(String),
    /// A name is used twice.
    Duplicate(String),
    /// A dependency or `connect:` names no service.
    UnknownService(String),
    /// Dependencies form a cycle through this service.
    Cycle(String),
    /// An unknown capability.
    UnknownCapability(String),
    /// A driver names neither a PCI match, a legacy device nor a USB
    /// match (or more than one), or an unknown bus.
    NoDevice(String),
    /// A driver's reservation has no budget, or more budget than period.
    BadReserve(String),
    /// A service asks for more capabilities than one start can pass.
    TooManyCapabilities(String),
}

/// Most handles one process start passes (`vros_abi::SPAWN_HANDLES_MAX`).
pub const SPAWN_HANDLES_MAX: usize = 16;

/// Handles the supervisor passes when it starts `s`: the start-up block,
/// the log channel, and one per capability (`spawn` passes the service's
/// account; `namespace:` the directory).
pub fn passed_handles(s: &Service) -> usize {
    2 + s.capabilities.len() + usize::from(s.reserve.is_some())
}

/// The service a `connect:<service>` or `namespace:<service>` capability
/// names (`network` is a connection to `net`).
pub fn connect_target(capability: &str) -> Option<&str> {
    if capability == "network" {
        return Some("net");
    }
    capability
        .strip_prefix("connect:")
        .or_else(|| capability.strip_prefix("namespace:"))
}

/// Capabilities a service may ask for (besides `connect:<service>` and
/// `namespace:<service>`).
pub const CAPABILITIES: [&str; 9] = [
    "pci-root",
    "boot-archive",
    "spawn",
    "accept",
    "inspect",
    "sched-control",
    "intent-mint",
    "exec-grant",
    "supervisor",
];

impl Manifest {
    /// Parses and checks a manifest.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let m: Manifest =
            toml::from_str(text).map_err(|e| ManifestError::Syntax(alloc::format!("{e}")))?;
        let mut names = BTreeSet::new();
        for name in m
            .service
            .iter()
            .map(|s| &s.name)
            .chain(m.driver.iter().map(|d| &d.name))
        {
            if !names.insert(name.as_str()) {
                return Err(ManifestError::Duplicate(name.clone()));
            }
        }
        let services: BTreeSet<&str> = m.service.iter().map(|s| s.name.as_str()).collect();
        for s in &m.service {
            for d in &s.depends {
                if !services.contains(d.as_str()) {
                    return Err(ManifestError::UnknownService(d.clone()));
                }
            }
            if passed_handles(s) > SPAWN_HANDLES_MAX {
                return Err(ManifestError::TooManyCapabilities(s.name.clone()));
            }
            if let Some(r) = s.reserve
                && (r.budget_us == 0 || r.budget_us > r.period_us)
            {
                return Err(ManifestError::BadReserve(s.name.clone()));
            }
            for c in &s.capabilities {
                match connect_target(c) {
                    Some(target) if services.contains(target) => {}
                    Some(target) => return Err(ManifestError::UnknownService(target.into())),
                    None if CAPABILITIES.contains(&c.as_str()) => {}
                    None => return Err(ManifestError::UnknownCapability(c.clone())),
                }
            }
        }
        for d in &m.driver {
            let kinds = usize::from(d.pci.is_some())
                + usize::from(d.legacy.is_some())
                + usize::from(d.usb.is_some());
            if kinds != 1
                || d.legacy.as_deref().is_some_and(|l| l != "i8042")
                || d.bus.as_deref().is_some_and(|b| b != "usb")
            {
                return Err(ManifestError::NoDevice(d.name.clone()));
            }
            if let Some(r) = d.reserve
                && (r.budget_us == 0 || r.budget_us > r.period_us)
            {
                return Err(ManifestError::BadReserve(d.name.clone()));
            }
        }
        m.start_order()?;
        Ok(m)
    }

    /// Indices of the services in an order that starts every dependency
    /// (and every service it connects to) first.
    pub fn start_order(&self) -> Result<Vec<usize>, ManifestError> {
        let index = |name: &str| self.service.iter().position(|s| s.name == name);
        let mut order = Vec::new();
        // 0 = not visited, 1 = in progress, 2 = done.
        let mut state = alloc::vec![0u8; self.service.len()];
        fn visit(
            m: &Manifest,
            i: usize,
            state: &mut [u8],
            order: &mut Vec<usize>,
            index: &dyn Fn(&str) -> Option<usize>,
        ) -> Result<(), ManifestError> {
            match state[i] {
                2 => return Ok(()),
                1 => return Err(ManifestError::Cycle(m.service[i].name.clone())),
                _ => {}
            }
            state[i] = 1;
            let s = &m.service[i];
            let before = s
                .depends
                .iter()
                .map(String::as_str)
                .chain(s.capabilities.iter().filter_map(|c| connect_target(c)));
            for name in before {
                let j = index(name).ok_or_else(|| ManifestError::UnknownService(name.into()))?;
                visit(m, j, state, order, index)?;
            }
            state[i] = 2;
            order.push(i);
            Ok(())
        }
        for i in 0..self.service.len() {
            visit(self, i, &mut state, &mut order, &index)?;
        }
        Ok(order)
    }
}

#[cfg(test)]
mod tests;
