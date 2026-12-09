//! Packages (docs/plans/M14.md): the formats the `store` service, the shell
//! and `cargo xtask package` share.
//!
//! - A **package** is a `vros-archive` file with `package.toml` at its root
//!   ([`Package::parse`]); its id is the BLAKE3 hash of the whole file.
//! - A repository's **index** (`index.toml`, [`Index`]) lists packages with
//!   their hash and permissions; `index.sig` is its Ed25519 signature
//!   ([`verify_index`]).
//! - **`system.toml`** ([`SystemConfig`]) says which packages this machine
//!   should have; **`system.lock`** ([`Lock`]) pins each to exact bytes and
//!   records the permissions approved for it. [`resolve`] turns the first
//!   into the second against an index.
//! - A **store entry** is `<hash>-<name>-<version>` under `/volume/store`
//!   ([`entry_name`]); a **generation** keeps both files.
//!
//! Every rule a file breaks is reported, named, as [`Problem`]s, as
//! `vros theme check` does. Unknown keys are errors.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use serde::Deserialize;

#[cfg(test)]
mod tests;

/// Permissions a package may ask for (the shell's app capabilities,
/// `system/apps.toml`). `app` and `boot-archive` every app gets anyway.
pub const PERMISSIONS: [&str; 7] = [
    "display", "home", "network", "audio", "inspect", "control", "spawn",
];

/// What every app gets without asking.
pub const ALWAYS: [&str; 2] = ["app", "boot-archive"];

/// The file at the root of every package.
pub const PACKAGE_TOML: &str = "package.toml";

/// One rule a file breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// Which file (`package.toml`, `index.toml`, ...).
    pub file: &'static str,
    /// What is wrong, naming the key or entry.
    pub what: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.what)
    }
}

fn problem(file: &'static str, what: impl Into<String>) -> Problem {
    Problem {
        file,
        what: what.into(),
    }
}

/// A version: `major.minor.patch`, compared numerically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// Parses `1.2.3` (exactly three numbers).
    pub fn parse(s: &str) -> Option<Version> {
        let mut parts = s.split('.').map(|p| {
            (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse().ok())
                .flatten()
        });
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Which versions `system.toml` accepts: `*`, `1`, `1.2` or `1.2.3` (the
/// newest version starting with those numbers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Requirement {
    major: Option<u32>,
    minor: Option<u32>,
    patch: Option<u32>,
}

impl Requirement {
    /// Parses a requirement.
    pub fn parse(s: &str) -> Option<Requirement> {
        if s == "*" {
            return Some(Requirement {
                major: None,
                minor: None,
                patch: None,
            });
        }
        let nums: Vec<u32> = s
            .split('.')
            .map(|p| {
                (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| p.parse().ok())
                    .flatten()
            })
            .collect::<Option<_>>()?;
        if nums.is_empty() || nums.len() > 3 {
            return None;
        }
        Some(Requirement {
            major: nums.first().copied(),
            minor: nums.get(1).copied(),
            patch: nums.get(2).copied(),
        })
    }

    /// Whether `v` meets it.
    pub fn matches(&self, v: Version) -> bool {
        self.major.is_none_or(|m| m == v.0)
            && self.minor.is_none_or(|m| m == v.1)
            && self.patch.is_none_or(|m| m == v.2)
    }
}

/// Whether `name` is a package or app name: 1-32 of `a-z`, `0-9`, `-`,
/// starting with a letter.
pub fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Lowercase hex of a hash.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    s
}

fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A package's id: the BLAKE3 hash of its file, in hex.
pub fn package_hash(file: &[u8]) -> String {
    hex(&vros_blake3::hash(file))
}

/// The store entry directory of a package: `<hash>-<name>-<version>`.
pub fn entry_name(hash: &str, name: &str, version: Version) -> String {
    format!("{hash}-{name}-{version}")
}

fn check_permissions(file: &'static str, at: &str, caps: &[String], out: &mut Vec<Problem>) {
    let mut seen = Vec::new();
    for c in caps {
        if ALWAYS.contains(&c.as_str()) {
            out.push(problem(
                file,
                format!("{at}: \"{c}\" is given to every app; do not ask for it"),
            ));
        } else if !PERMISSIONS.contains(&c.as_str()) {
            out.push(problem(
                file,
                format!(
                    "{at}: unknown permission \"{c}\" (known: {})",
                    PERMISSIONS.join(", ")
                ),
            ));
        } else if seen.contains(&c) {
            out.push(problem(file, format!("{at}: \"{c}\" asked for twice")));
        }
        seen.push(c);
    }
}

fn syntax(file: &'static str, e: toml::de::Error) -> Problem {
    problem(file, format!("{e}").trim_end().replace('\n', " "))
}

/// `package.toml`'s `[package]` table.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Info {
    /// Package name ([`valid_name`]).
    pub name: String,
    /// `major.minor.patch`.
    pub version: String,
    /// One line.
    pub description: String,
    /// SPDX licence expression.
    pub license: String,
    /// Where the source lives (a repository URL).
    pub source: String,
    /// The commit it was built from.
    pub commit: String,
    /// The Rust toolchain it was built with.
    pub toolchain: String,
}

/// An app a package brings: offered in the Command surface.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// What is typed and shown.
    pub name: String,
    /// One line, shown next to the name.
    pub description: String,
    /// The program, a path inside the package.
    pub image: String,
    /// Permissions, from [`PERMISSIONS`] (`app` and `boot-archive` it gets
    /// anyway).
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// `package.toml`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    /// What the package is.
    pub package: Info,
    /// Its apps (at least one).
    #[serde(default)]
    pub app: Vec<App>,
}

impl Meta {
    /// Parses and checks `package.toml` (without looking at the files).
    pub fn parse(text: &str) -> Result<Meta, Vec<Problem>> {
        const F: &str = PACKAGE_TOML;
        let meta: Meta = toml::from_str(text).map_err(|e| alloc::vec![syntax(F, e)])?;
        let mut out = Vec::new();
        let info = &meta.package;
        if !valid_name(&info.name) {
            out.push(problem(
                F,
                format!(
                    "name \"{}\": 1-32 of a-z, 0-9 and -, starting with a letter",
                    info.name
                ),
            ));
        }
        if Version::parse(&info.version).is_none() {
            out.push(problem(
                F,
                format!("version \"{}\": not major.minor.patch", info.version),
            ));
        }
        if meta.app.is_empty() && info.name != BASE {
            out.push(problem(F, "no [[app]]: a package brings at least one app"));
        }
        let mut names = Vec::new();
        for a in &meta.app {
            let at = format!("app \"{}\"", a.name);
            if !valid_name(&a.name) {
                out.push(problem(
                    F,
                    format!("{at}: name: 1-32 of a-z, 0-9 and -, starting with a letter"),
                ));
            }
            if names.contains(&&a.name) {
                out.push(problem(F, format!("{at}: listed twice")));
            }
            names.push(&a.name);
            if !vros_archive::valid_path(a.image.as_bytes()) {
                out.push(problem(
                    F,
                    format!("{at}: image \"{}\" is not a path", a.image),
                ));
            }
            check_permissions(F, &at, &a.permissions, &mut out);
        }
        if out.is_empty() { Ok(meta) } else { Err(out) }
    }

    /// `package.toml` as written in a source tree: `[package]` without
    /// `commit` and `toolchain`, which `cargo xtask package` fills in.
    /// Checked as [`Meta::parse`] checks the result.
    pub fn from_template(text: &str, commit: &str, toolchain: &str) -> Result<Meta, Vec<Problem>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct TemplateInfo {
            name: String,
            version: String,
            description: String,
            license: String,
            source: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Template {
            package: TemplateInfo,
            #[serde(default)]
            app: Vec<App>,
        }
        let t: Template = toml::from_str(text).map_err(|e| alloc::vec![syntax(PACKAGE_TOML, e)])?;
        let meta = Meta {
            package: Info {
                name: t.package.name,
                version: t.package.version,
                description: t.package.description,
                license: t.package.license,
                source: t.package.source,
                commit: commit.to_string(),
                toolchain: toolchain.to_string(),
            },
            app: t.app,
        };
        Meta::parse(&meta.to_toml())
    }

    /// As TOML, the form packages carry.
    pub fn to_toml(&self) -> String {
        let p = &self.package;
        let mut out = format!(
            "[package]\nname = {}\nversion = {}\ndescription = {}\nlicense = {}\nsource = {}\ncommit = {}\ntoolchain = {}\n",
            quoted(&p.name),
            quoted(&p.version),
            quoted(&p.description),
            quoted(&p.license),
            quoted(&p.source),
            quoted(&p.commit),
            quoted(&p.toolchain)
        );
        for a in &self.app {
            out.push_str(&format!(
                "\n[[app]]\nname = {}\ndescription = {}\nimage = {}\npermissions = {}\n",
                quoted(&a.name),
                quoted(&a.description),
                quoted(&a.image),
                list(&a.permissions)
            ));
        }
        out
    }

    /// The version (checked by [`Meta::parse`]).
    pub fn version(&self) -> Version {
        Version::parse(&self.package.version).unwrap_or(Version(0, 0, 0))
    }

    /// Every permission any of its apps asks for, sorted, once each.
    pub fn permissions(&self) -> Vec<String> {
        let mut all: Vec<String> = self
            .app
            .iter()
            .flat_map(|a| a.permissions.iter().cloned())
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

/// A checked package file.
#[derive(Debug)]
pub struct Package<'a> {
    /// Its `package.toml`.
    pub meta: Meta,
    /// The archive.
    pub archive: vros_archive::Archive<'a>,
    /// BLAKE3 of the file, hex.
    pub hash: String,
}

impl<'a> Package<'a> {
    /// Checks a package file: a valid archive, `package.toml` valid, every
    /// app's image in it.
    pub fn parse(file: &'a [u8]) -> Result<Package<'a>, Vec<Problem>> {
        const F: &str = PACKAGE_TOML;
        let archive = vros_archive::Archive::parse(file)
            .ok_or_else(|| alloc::vec![problem("package", "not a VROS archive")])?;
        let text = find(&archive, PACKAGE_TOML)
            .ok_or_else(|| alloc::vec![problem(F, "missing at the package's root")])?;
        let text =
            core::str::from_utf8(text.data).map_err(|_| alloc::vec![problem(F, "not UTF-8")])?;
        let meta = Meta::parse(text)?;
        let missing: Vec<Problem> = meta
            .app
            .iter()
            .filter_map(|a| match find(&archive, &a.image) {
                None => Some(problem(
                    F,
                    format!(
                        "app \"{}\": image \"{}\" is not in the package",
                        a.name, a.image
                    ),
                )),
                Some(f) if f.flags & vros_archive::EXECUTABLE == 0 => Some(problem(
                    F,
                    format!(
                        "app \"{}\": image \"{}\" is not marked executable",
                        a.name, a.image
                    ),
                )),
                Some(_) => None,
            })
            .collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        Ok(Package {
            meta,
            archive,
            hash: package_hash(file),
        })
    }
}

/// The file at `path` in `archive`.
pub fn find<'a>(archive: &vros_archive::Archive<'a>, path: &str) -> Option<vros_archive::File<'a>> {
    match archive.lookup(path.as_bytes())? {
        vros_archive::Node::File(f) => Some(f),
        vros_archive::Node::Dir => None,
    }
}

/// One package in a repository's index.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IndexEntry {
    /// Package name.
    pub name: String,
    /// `major.minor.patch`.
    pub version: String,
    /// One line, from `package.toml`.
    pub description: String,
    /// The file, relative to the index.
    pub file: String,
    /// Its size in bytes.
    pub size: u64,
    /// BLAKE3 of the file, hex.
    pub blake3: String,
    /// Every permission its apps ask for.
    pub permissions: Vec<String>,
}

impl IndexEntry {
    /// The version (checked by [`Index::parse`]).
    pub fn version(&self) -> Version {
        Version::parse(&self.version).unwrap_or(Version(0, 0, 0))
    }

    /// The entry for a checked package stored as `file`.
    pub fn of(package: &Package<'_>, file: &str, size: u64) -> IndexEntry {
        IndexEntry {
            name: package.meta.package.name.clone(),
            version: package.meta.package.version.clone(),
            description: package.meta.package.description.clone(),
            file: file.to_string(),
            size,
            blake3: package.hash.clone(),
            permissions: package.meta.permissions(),
        }
    }
}

/// `index.toml`: a repository's packages.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Index {
    /// Packages, any order.
    #[serde(default)]
    pub package: Vec<IndexEntry>,
}

/// TOML basic string (quotes and escapes).
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| quoted(s)).collect();
    format!("[{}]", inner.join(", "))
}

impl Index {
    /// Parses and checks `index.toml`.
    pub fn parse(text: &str) -> Result<Index, Vec<Problem>> {
        const F: &str = "index.toml";
        let index: Index = toml::from_str(text).map_err(|e| alloc::vec![syntax(F, e)])?;
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for p in &index.package {
            let at = format!("package {} {}", p.name, p.version);
            if !valid_name(&p.name) || Version::parse(&p.version).is_none() {
                out.push(problem(F, format!("{at}: bad name or version")));
            }
            if seen.contains(&(&p.name, &p.version)) {
                out.push(problem(F, format!("{at}: listed twice")));
            }
            seen.push((&p.name, &p.version));
            if !valid_hash(&p.blake3) {
                out.push(problem(F, format!("{at}: blake3 is not 64 hex digits")));
            }
            if !vros_archive::valid_path(p.file.as_bytes()) {
                out.push(problem(
                    F,
                    format!("{at}: file \"{}\" is not a path", p.file),
                ));
            }
            check_permissions(F, &at, &p.permissions, &mut out);
        }
        if out.is_empty() { Ok(index) } else { Err(out) }
    }

    /// The index as TOML, packages sorted by name then version, so the same
    /// packages always give the same bytes (and signature).
    pub fn to_toml(&self) -> String {
        let mut entries: Vec<&IndexEntry> = self.package.iter().collect();
        entries.sort_by(|a, b| (&a.name, a.version()).cmp(&(&b.name, b.version())));
        let mut out =
            String::from("# VROS package index (docs/plans/M14.md); signed in index.sig.\n");
        for p in entries {
            out.push_str(&format!(
                "\n[[package]]\nname = {}\nversion = {}\ndescription = {}\nfile = {}\nsize = {}\nblake3 = {}\npermissions = {}\n",
                quoted(&p.name),
                quoted(&p.version),
                quoted(&p.description),
                quoted(&p.file),
                p.size,
                quoted(&p.blake3),
                list(&p.permissions)
            ));
        }
        out
    }

    /// The newest version of `name` that `req` accepts.
    pub fn newest(&self, name: &str, req: Requirement) -> Option<&IndexEntry> {
        self.package
            .iter()
            .filter(|p| p.name == name && req.matches(p.version()))
            .max_by_key(|p| p.version())
    }
}

/// The base system package (M15): kernel, init and boot archive, which
/// the bootloader starts from the store. The one package without apps.
pub const BASE: &str = "vros-base";

/// Length of an Ed25519 signature (`index.sig`).
pub const SIGNATURE_LEN: usize = 64;

#[cfg(feature = "signatures")]
/// Whether `sig` is `key`'s signature of `index` (the bytes of
/// `index.toml`).
pub fn verify_index(index: &[u8], sig: &[u8], key: &[u8; 32]) -> bool {
    let Ok(sig) = <&[u8; SIGNATURE_LEN]>::try_from(sig) else {
        return false;
    };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(key) else {
        return false;
    };
    key.verify_strict(index, &ed25519_dalek::Signature::from_bytes(sig))
        .is_ok()
}

#[cfg(feature = "signatures")]
/// Signs `index` with the secret key `seed` (on the development machine;
/// `cargo xtask sign-index`).
pub fn sign_index(index: &[u8], seed: &[u8; 32]) -> [u8; SIGNATURE_LEN] {
    use ed25519_dalek::Signer;
    ed25519_dalek::SigningKey::from_bytes(seed)
        .sign(index)
        .to_bytes()
}

#[cfg(feature = "signatures")]
/// The public key of the secret key `seed`.
pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(seed)
        .verifying_key()
        .to_bytes()
}

/// `system.toml`'s `[system]` table.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SystemSettings {
    /// Generations `vros gc` keeps besides the current one.
    #[serde(default = "default_keep")]
    pub keep: u32,
}

fn default_keep() -> u32 {
    5
}

impl Default for SystemSettings {
    fn default() -> Self {
        SystemSettings {
            keep: default_keep(),
        }
    }
}

/// `/volume/etc/system.toml`: what this machine should have.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SystemConfig {
    /// Settings.
    #[serde(default)]
    pub system: SystemSettings,
    /// Package name to version requirement (`"*"`, `"1"`, `"1.2"`, ...).
    #[serde(default)]
    pub packages: BTreeMap<String, String>,
}

impl SystemConfig {
    /// Parses and checks `system.toml`.
    pub fn parse(text: &str) -> Result<SystemConfig, Vec<Problem>> {
        const F: &str = "system.toml";
        let c: SystemConfig = toml::from_str(text).map_err(|e| alloc::vec![syntax(F, e)])?;
        let mut out = Vec::new();
        for (name, req) in &c.packages {
            if !valid_name(name) {
                out.push(problem(
                    F,
                    format!("packages: \"{name}\" is not a package name"),
                ));
            }
            if Requirement::parse(req).is_none() {
                out.push(problem(
                    F,
                    format!("packages.{name}: \"{req}\" is not *, 1, 1.2 or 1.2.3"),
                ));
            }
        }
        if c.system.keep == 0 {
            out.push(problem(F, "system.keep: at least 1"));
        }
        if out.is_empty() { Ok(c) } else { Err(out) }
    }

    /// As TOML (what `vros install` and `vros remove` write).
    pub fn to_toml(&self) -> String {
        let mut out = format!(
            "# What this machine should have (docs/plans/M14.md). `vros apply`\n# makes it so; `vros install NAME` and `vros remove NAME` edit it.\n\n[system]\nkeep = {}\n\n[packages]\n",
            self.system.keep
        );
        for (name, req) in &self.packages {
            out.push_str(&format!("{name} = {}\n", quoted(req)));
        }
        out
    }
}

/// One package pinned in `system.lock`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Locked {
    /// Package name.
    pub name: String,
    /// Exact version.
    pub version: String,
    /// BLAKE3 of the package file, hex: its store entry.
    pub blake3: String,
    /// Permissions approved for it (with an `Intent` key press).
    pub permissions: Vec<String>,
    /// Installed without a signed index (`--unsigned`, D5).
    #[serde(default)]
    pub unsigned: bool,
}

impl Locked {
    /// The version (checked by [`Lock::parse`]).
    pub fn version(&self) -> Version {
        Version::parse(&self.version).unwrap_or(Version(0, 0, 0))
    }

    /// Its store entry's name.
    pub fn entry(&self) -> String {
        entry_name(&self.blake3, &self.name, self.version())
    }
}

/// `system.lock`: exact packages and approved permissions.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    /// Packages, sorted by name.
    #[serde(default)]
    pub package: Vec<Locked>,
}

impl Lock {
    /// Parses and checks `system.lock`.
    pub fn parse(text: &str) -> Result<Lock, Vec<Problem>> {
        const F: &str = "system.lock";
        let l: Lock = toml::from_str(text).map_err(|e| alloc::vec![syntax(F, e)])?;
        let mut out = Vec::new();
        for (i, p) in l.package.iter().enumerate() {
            let at = format!("package {}", p.name);
            if !valid_name(&p.name) || Version::parse(&p.version).is_none() {
                out.push(problem(F, format!("{at}: bad name or version")));
            }
            if !valid_hash(&p.blake3) {
                out.push(problem(F, format!("{at}: blake3 is not 64 hex digits")));
            }
            if l.package[..i].iter().any(|q| q.name == p.name) {
                out.push(problem(F, format!("{at}: listed twice")));
            }
            check_permissions(F, &at, &p.permissions, &mut out);
        }
        if out.is_empty() { Ok(l) } else { Err(out) }
    }

    /// As TOML, sorted by name.
    pub fn to_toml(&self) -> String {
        let mut entries: Vec<&Locked> = self.package.iter().collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let mut out = String::from(
            "# Written by `vros apply` (docs/plans/M14.md): exact packages and the\n# permissions approved for each. Do not edit.\n",
        );
        for p in entries {
            out.push_str(&format!(
                "\n[[package]]\nname = {}\nversion = {}\nblake3 = {}\npermissions = {}\n",
                quoted(&p.name),
                quoted(&p.version),
                quoted(&p.blake3),
                list(&p.permissions)
            ));
            if p.unsigned {
                out.push_str("unsigned = true\n");
            }
        }
        out
    }

    /// The pinned package called `name`.
    pub fn get(&self, name: &str) -> Option<&Locked> {
        self.package.iter().find(|p| p.name == name)
    }
}

/// What [`resolve`] found: the next lock, and what it needs first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The lock to write once everything is in the store (permissions as
    /// asked for; approved only once [`Plan::to_approve`] is).
    pub lock: Lock,
    /// Index entries whose files are not in the store yet.
    pub fetch: Vec<IndexEntry>,
    /// Packages whose permissions go beyond what the current lock approved
    /// (new packages included), with the new permissions: these need a key
    /// press.
    pub to_approve: Vec<(String, Vec<String>)>,
    /// Packages whose version changes: name, from, to.
    pub changed: Vec<(String, Option<Version>, Version)>,
    /// Packages the current lock has and the next does not.
    pub removed: Vec<String>,
}

/// Turns `config` into the next lock against `index`. `current` is the
/// lock in use; `in_store` says whether a store entry exists. With
/// `upgrade`, every package moves to the newest version its requirement
/// allows; without, a package the current lock pins stays where it is if
/// the requirement still accepts it.
pub fn resolve(
    config: &SystemConfig,
    index: &Index,
    current: &Lock,
    upgrade: bool,
    in_store: &dyn Fn(&str) -> bool,
) -> Result<Plan, Vec<Problem>> {
    const F: &str = "system.toml";
    let mut lock = Lock::default();
    let mut plan_fetch = Vec::new();
    let mut to_approve = Vec::new();
    let mut changed = Vec::new();
    let mut out = Vec::new();
    for (name, req) in &config.packages {
        let Some(req) = Requirement::parse(req) else {
            out.push(problem(F, format!("packages.{name}: bad requirement")));
            continue;
        };
        let old = current.get(name);
        let keep = old.filter(|o| !upgrade && req.matches(o.version()));
        let (version, hash, perms, unsigned) = match (keep, index.newest(name, req)) {
            (Some(o), _) => (
                o.version(),
                o.blake3.clone(),
                o.permissions.clone(),
                o.unsigned,
            ),
            (None, Some(e)) => {
                if !in_store(&entry_name(&e.blake3, &e.name, e.version())) {
                    plan_fetch.push(e.clone());
                }
                (e.version(), e.blake3.clone(), e.permissions.clone(), false)
            }
            (None, None) => {
                out.push(problem(
                    F,
                    format!("packages.{name}: no version in the index matches"),
                ));
                continue;
            }
        };
        let approved: &[String] = old.map_or(&[], |o| &o.permissions);
        let new: Vec<String> = perms
            .iter()
            .filter(|p| !approved.contains(p))
            .cloned()
            .collect();
        if old.is_none() || !new.is_empty() {
            to_approve.push((name.clone(), new));
        }
        if old.map(Locked::version) != Some(version) {
            changed.push((name.clone(), old.map(Locked::version), version));
        }
        lock.package.push(Locked {
            name: name.clone(),
            version: version.to_string(),
            blake3: hash,
            permissions: perms,
            unsigned,
        });
    }
    if !out.is_empty() {
        return Err(out);
    }
    let removed = current
        .package
        .iter()
        .filter(|p| !config.packages.contains_key(&p.name))
        .map(|p| p.name.clone())
        .collect();
    Ok(Plan {
        lock,
        fetch: plan_fetch,
        to_approve,
        changed,
        removed,
    })
}

/// Store entries no kept generation uses: what `vros gc` deletes.
/// `entries` are the store's directory names; `kept` the locks of the
/// generations kept.
pub fn unused<'a>(entries: &'a [String], kept: &[Lock]) -> Vec<&'a String> {
    entries
        .iter()
        .filter(|e| {
            !kept
                .iter()
                .any(|l| l.package.iter().any(|p| &p.entry() == *e))
        })
        .collect()
}

/// The generation number in `/volume/system/current` (`"12\n"`).
pub fn parse_current(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|&n| n > 0)
}
