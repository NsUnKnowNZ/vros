//! Building the boot pieces with cargo, then the disk image.

use crate::{Result, image, root};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A built disk image.
pub struct Image {
    /// Where it was written.
    pub path: PathBuf,
    /// SHA-256 of its bytes, hex.
    pub sha256: String,
    /// Name, size and SHA-256 of each piece, for the summary.
    pub pieces: [(&'static str, usize, String); 3],
}

impl Image {
    /// One-paragraph description.
    pub fn summary(&self) -> String {
        let pieces: Vec<String> = self
            .pieces
            .iter()
            .map(|(n, s, h)| format!("\n  {n:<10} {:>4} KiB  sha256 {h}", s.div_ceil(1024)))
            .collect();
        format!(
            "{}\n  sha256 {}{}",
            self.path.display(),
            self.sha256,
            pieces.concat()
        )
    }
}

/// Flags that make the output independent of where and on which OS it was built.
pub fn reproducible_flags() -> Vec<String> {
    let mut flags = vec!["-Zlocation-detail=none".to_string()];
    flags.push(format!("--remap-path-prefix={}=/vros", root().display()));
    if let Some(home) = cargo_home() {
        flags.push(format!("--remap-path-prefix={}=/cargo", home.display()));
    }
    if let Some(sysroot) = sysroot() {
        flags.push(format!("--remap-path-prefix={sysroot}=/rust"));
    }
    flags
}

/// `$CARGO_HOME`, by default `~/.cargo`.
pub fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".cargo")))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// The toolchain's sysroot (holds the `core` sources that `init` is built from).
fn sysroot() -> Option<String> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(rustc)
        .current_dir(root())
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    let path = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !path.is_empty()).then_some(path)
}

/// Set when this program runs as cargo's `RUSTC_WRAPPER` (see `rustc_wrapper`).
pub const WRAPPER_ENV: &str = "VROS_XTASK_RUSTC_WRAPPER";

pub fn wrapper() -> Result<PathBuf> {
    std::env::current_exe().map_err(|e| format!("cannot find the xtask binary: {e}"))
}

/// Runs rustc with a host-independent `-C metadata` for target crates.
///
/// Cargo derives `-C metadata` partly from `rustc -vV`, which names the host
/// (`x86_64-pc-windows-msvc` or `x86_64-unknown-linux-gnu`). The value seeds
/// symbol hashes, which decide function order in the output, so the same
/// commit linked on Windows and on Linux differed. For crates built for a
/// `--target` (everything that goes into the image), the value is replaced
/// by a hash of what identifies the crate instance: name, version, target,
/// crate type and `--cfg` flags. Host crates (build scripts, proc macros) are
/// left alone.
pub fn rustc_wrapper() -> std::process::ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("xtask: rustc wrapper called without a compiler");
        return std::process::ExitCode::FAILURE;
    }
    let rustc = args.remove(0);
    let value_of = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone());
    if let Some(target) = value_of("--target") {
        let target = Path::new(&target)
            .file_stem()
            .map_or(target.clone(), |s| s.to_string_lossy().into_owned());
        let mut id = vec![
            value_of("--crate-name").unwrap_or_default(),
            std::env::var("CARGO_PKG_VERSION").unwrap_or_default(),
            target,
            value_of("--crate-type").unwrap_or_default(),
        ];
        id.extend(
            args.windows(2)
                .filter(|w| w[0] == "--cfg")
                .map(|w| w[1].clone()),
        );
        let metadata = &hex_sha256(id.join("\n").as_bytes())[..16];
        for i in 0..args.len() {
            if args[i] == "-C" && args.get(i + 1).is_some_and(|a| a.starts_with("metadata=")) {
                args[i + 1] = format!("metadata={metadata}");
            } else if args[i].starts_with("-Cmetadata=") {
                args[i] = format!("-Cmetadata={metadata}");
            }
        }
    }
    match Command::new(&rustc).args(&args).status() {
        Ok(status) if status.success() => std::process::ExitCode::SUCCESS,
        Ok(status) => std::process::ExitCode::from(
            status
                .code()
                .and_then(|c| u8::try_from(c).ok())
                .unwrap_or(1),
        ),
        Err(e) => {
            eprintln!("xtask: cannot run {rustc}: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn cargo(
    package: &str,
    target: &str,
    extra_flags: &[&str],
    extra_args: &[&str],
    envs: &[(&str, &Path)],
    target_dir: &Path,
) -> Result<PathBuf> {
    let mut flags = reproducible_flags();
    flags.extend(extra_flags.iter().map(|s| s.to_string()));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root())
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            package,
            "--target",
            target,
        ])
        .args(extra_args)
        .arg("--target-dir")
        .arg(target_dir)
        .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\x1f"))
        .env("RUSTC_WRAPPER", wrapper()?)
        .env(WRAPPER_ENV, "1")
        .env_remove("RUSTFLAGS")
        .envs(envs.iter().copied())
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !status.success() {
        return Err(format!("building {package} failed"));
    }
    let triple = Path::new(target)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(target);
    Ok(target_dir.join(triple).join("release"))
}

pub fn user_target() -> String {
    root()
        .join("targets")
        .join("x86_64-unknown-vros.json")
        .to_string_lossy()
        .into_owned()
}

pub fn user_link_script() -> String {
    format!(
        "-Clink-arg=-T{}",
        root().join("targets").join("user.ld").display()
    )
}

/// Builds a `no_std` user program (`core` and `alloc`, `vros-rt` for the rest).
pub fn user_program(package: &str, target_dir: &Path) -> Result<PathBuf> {
    cargo(
        package,
        &user_target(),
        &[&user_link_script()],
        &[
            "-Zbuild-std=core,alloc",
            "-Zbuild-std-features=compiler-builtins-mem",
            "-Zjson-target-spec",
        ],
        &[],
        target_dir,
    )
    .map(|dir| dir.join(package))
}

/// Builds a std program against the patched std (`cargo xtask sysroot`),
/// in `<target>/std-<stamp>` (see `sysroot::std_stamp`).
/// Cargo flags that build std from the patched sources for the VROS target.
pub const STD_BUILD_FLAGS: [&str; 3] = [
    "-Zbuild-std=std,panic_abort",
    "-Zbuild-std-features=compiler-builtins-mem",
    "-Zjson-target-spec",
];

pub fn std_program(package: &str, target_dir: &Path) -> Result<PathBuf> {
    let library = crate::sysroot::prepare()?;
    let target_dir = std_target_dir(target_dir)?;
    cargo(
        package,
        &user_target(),
        &[&user_link_script()],
        &STD_BUILD_FLAGS,
        &[(crate::sysroot::SRC_ROOT_ENV, &library)],
        &target_dir,
    )
    .map(|dir| dir.join(package))
}

/// `<target>/std-<stamp>`; older `std-*` directories there are removed.
pub fn std_target_dir(target_dir: &Path) -> Result<PathBuf> {
    let name = format!("std-{}", crate::sysroot::std_stamp()?);
    if let Ok(entries) = std::fs::read_dir(target_dir) {
        for e in entries.flatten() {
            let other = e.file_name().to_string_lossy().into_owned();
            if other.starts_with("std-") && other != name {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    Ok(target_dir.join(name))
}

/// The boot archive of the std image (`fs`, `stdcheck`, test data it reads
/// back) or of the M3 exit image (`fs`, `m3exit`, the crate test suites).
/// `etc/run` lists what `runner` starts.
fn std_archive(target_dir: &Path, kind: Kind) -> Result<Vec<u8>> {
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let fs = read(&std_program("fs", target_dir)?)?;
    // 200 KiB of known bytes: reads cross the 64 KiB copy limit.
    let pattern: Vec<u8> = (0..200 * 1024u32).map(|i| (i % 251) as u8).collect();
    let mut owned: Vec<(String, u16, Vec<u8>)> = Vec::new();
    let mut run = String::new();
    if kind == Kind::Exit {
        let m3exit = read(&std_program("m3exit", target_dir)?)?;
        owned.push(("bin/m3exit".into(), vros_archive::EXECUTABLE, m3exit));
        run.push_str("bin/m3exit\n");
        for t in crate::crates::build()? {
            run.push_str(&format!("{} -q {}\n", t.path, t.args));
            owned.push((t.path, vros_archive::EXECUTABLE, t.bytes));
        }
    } else {
        let stdcheck = read(&std_program("stdcheck", target_dir)?)?;
        owned.push(("bin/stdcheck".into(), vros_archive::EXECUTABLE, stdcheck));
        run.push_str("bin/stdcheck alpha beta\n");
        owned.push((
            "data/hello.txt".into(),
            0,
            b"hello from the boot archive\n".to_vec(),
        ));
        owned.push(("data/sub/empty".into(), 0, Vec::new()));
    }
    owned.push(("bin/fs".into(), vros_archive::EXECUTABLE, fs));
    owned.push(("data/pattern.bin".into(), 0, pattern));
    owned.push(("etc/run".into(), 0, run.into_bytes()));
    owned.sort_by(|a, b| a.0.cmp(&b.0));
    let files: Vec<(&str, u16, &[u8])> = owned
        .iter()
        .map(|(p, f, b)| (p.as_str(), *f, b.as_slice()))
        .collect();
    vros_archive::build(&files)
}

/// The boot archive of the system (`system/manifest.toml`) or of the M4
/// image (`tools/m4/manifest.toml`): `init` starts `supervisor`, which
/// starts the manifest's services.
fn system_archive(target_dir: &Path, kind: Kind) -> Result<Vec<u8>> {
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let manifest = match kind {
        Kind::M4 => root().join("tools").join("m4").join("manifest.toml"),
        Kind::M5 => root().join("tools").join("m5").join("manifest.toml"),
        Kind::M5Shell(_) => root().join("tools").join("m5").join("shell.toml"),
        Kind::M6 => root().join("tools").join("m6").join("manifest.toml"),
        Kind::M6Shell => root().join("tools").join("m6").join("shell.toml"),
        Kind::M7 => root().join("tools").join("m7").join("manifest.toml"),
        Kind::M8Stress | Kind::M8Crash => root().join("tools").join("m8").join("manifest.toml"),
        Kind::M9 => root().join("tools").join("m9").join("manifest.toml"),
        Kind::M10 => root().join("tools").join("m10").join("manifest.toml"),
        Kind::M11 => root().join("tools").join("m11").join("manifest.toml"),
        Kind::M12 => root().join("tools").join("m12").join("manifest.toml"),
        Kind::M12Anim => root().join("tools").join("m12").join("anim.toml"),
        _ => root().join("system").join("manifest.toml"),
    };
    let mut manifest = read(&manifest)?;
    if kind == Kind::Soak {
        manifest.extend_from_slice(
            br#"
# Added for `cargo xtask soak` (vros-soak.img only).
[[service]]
name = "soak"
image = "bin/m10check"
reason = "the M13 soak: a short sound and every process's memory each minute"
args = ["soak"]
capabilities = ["connect:audio", "inspect"]
depends = ["audio"]
restart = "never"
memory_mib = 16
"#,
        );
    }
    if matches!(kind, Kind::M14 | Kind::M14NeverGood) {
        // The kill test: the store commits and pauses at each step of a
        // change, so kills land between any two of them.
        manifest = String::from_utf8_lossy(&manifest)
            .replace(
                "image = \"bin/store\"\n",
                "image = \"bin/store\"\nargs = [\"--step-pause-ms\", \"150\"]\n",
            )
            .into_bytes();
    }
    if kind == Kind::M14NeverGood {
        manifest = String::from_utf8_lossy(&manifest)
            .replace(
                "args = [\"--command-open\"]",
                "args = [\"--command-open\", \"--never-good\"]",
            )
            .into_bytes();
    }
    if let Kind::M5Shell(scale_milli) = kind {
        let scale = format!("\"{}.{:03}\"", scale_milli / 1000, scale_milli % 1000);
        manifest = String::from_utf8_lossy(&manifest)
            .replace("\"SCALE\"", &scale)
            .into_bytes();
    }
    if kind == Kind::M9 {
        // The harness's servers (docs/plans/M9.md step 7) listen on ports
        // it picks; the test sets them before building.
        let (http, dns, udp) = M9_PORTS
            .lock()
            .ok()
            .and_then(|p| *p)
            .unwrap_or((8080, 5353, 7777));
        manifest = String::from_utf8_lossy(&manifest)
            .replace("HTTPPORT", &http.to_string())
            .replace("DNSPORT", &dns.to_string())
            .replace("UDPPORT", &udp.to_string())
            .into_bytes();
    }
    if kind == Kind::M10 {
        // How long the tone plays, when its volume changes and how many
        // periods `audio` writes ahead (the test sets them; `cargo xtask
        // build --m10` plays 600 s, changes at 300, lead 4).
        let (seconds, change, lead) = M10_TIMES
            .lock()
            .ok()
            .and_then(|t| *t)
            .unwrap_or((600, 300, 4));
        manifest = String::from_utf8_lossy(&manifest)
            .replace("TONESECONDS", &seconds.to_string())
            .replace("CHANGESECONDS", &change.to_string())
            .replace("LEADPERIODS", &lead.to_string())
            .into_bytes();
    }
    if kind == Kind::M12Anim {
        // How long the animation runs (VROS_M12_SECONDS shortens it).
        let seconds = std::env::var("VROS_M12_SECONDS").unwrap_or_else(|_| "60".into());
        manifest = String::from_utf8_lossy(&manifest)
            .replace("SECONDS", &seconds)
            .into_bytes();
    }
    let role = match kind {
        Kind::M8Stress => Some("stress"),
        Kind::M8Crash => Some("crash"),
        _ => None,
    };
    if let Some(role) = role {
        manifest = String::from_utf8_lossy(&manifest)
            .replace("ROLE", role)
            .replace(
                "\"MIB\"",
                &format!(
                    "\"{}\"",
                    std::env::var("VROS_M8_STRESS_MIB").unwrap_or_else(|_| "1024".into())
                ),
            )
            .into_bytes();
    }
    let mut owned: Vec<(String, u16, Vec<u8>)> = vec![
        (
            "bin/fs".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("fs", target_dir)?)?,
        ),
        (
            "bin/mkfs".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("mkfs", target_dir)?)?,
        ),
        (
            "bin/blk-virtio".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("blk-virtio", target_dir)?)?,
        ),
        (
            "bin/net-virtio".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("net-virtio", target_dir)?)?,
        ),
        (
            "bin/audio-hda".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("audio-hda", target_dir)?)?,
        ),
        (
            "bin/audio".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("audio", target_dir)?)?,
        ),
        (
            "bin/usb-xhci".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("usb-xhci", target_dir)?)?,
        ),
        (
            "bin/usb-hid".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("usb-hid", target_dir)?)?,
        ),
        (
            "bin/usb-storage".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("usb-storage", target_dir)?)?,
        ),
        (
            "bin/input-ps2".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("input-ps2", target_dir)?)?,
        ),
        (
            "bin/input-virtio".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("input-virtio", target_dir)?)?,
        ),
        (
            "bin/net".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("net", target_dir)?)?,
        ),
        (
            "bin/input".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("input", target_dir)?)?,
        ),
        (
            "etc/keymaps/ro.toml".into(),
            0,
            read(&root().join("system").join("keymaps").join("ro.toml"))?,
        ),
        (
            "etc/keymaps/ru.toml".into(),
            0,
            read(&root().join("system").join("keymaps").join("ru.toml"))?,
        ),
        (
            "etc/keymaps/us.toml".into(),
            0,
            read(&root().join("system").join("keymaps").join("us.toml"))?,
        ),
        (
            "etc/apps.toml".into(),
            0,
            // The M7 image adds the CPU hog to the apps.
            read(&if kind == Kind::M7 {
                root().join("tools").join("m7").join("apps.toml")
            } else {
                root().join("system").join("apps.toml")
            })?,
        ),
        (
            "bin/hog".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("hog", target_dir)?)?,
        ),
        (
            "bin/display".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("display", target_dir)?)?,
        ),
        (
            "bin/devmgr".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("devmgr", target_dir)?)?,
        ),
        (
            "bin/m4check".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("m4check", target_dir)?)?,
        ),
        (
            "bin/term".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("term", target_dir)?)?,
        ),
        (
            "bin/monitor".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("monitor", target_dir)?)?,
        ),
        (
            "bin/settings".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("settings", target_dir)?)?,
        ),
        (
            "bin/vros".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("vros", target_dir)?)?,
        ),
        (
            "bin/shell".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("shell", target_dir)?)?,
        ),
        (
            "fonts/IBMPlexSans-Variable.ttf".into(),
            0,
            read(
                &root()
                    .join("assets")
                    .join("fonts")
                    .join("IBMPlexSans-Variable.ttf"),
            )?,
        ),
        (
            "fonts/IBMPlexMono-Regular.ttf".into(),
            0,
            read(
                &root()
                    .join("assets")
                    .join("fonts")
                    .join("IBMPlexMono-Regular.ttf"),
            )?,
        ),
        (
            "fonts/OFL.txt".into(),
            0,
            read(&root().join("assets").join("fonts").join("OFL.txt"))?,
        ),
        (
            "bin/m5check".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("m5check", target_dir)?)?,
        ),
        (
            "bin/m6check".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("m6check", target_dir)?)?,
        ),
        (
            "bin/supervisor".into(),
            vros_archive::EXECUTABLE,
            read(&user_program("supervisor", target_dir)?)?,
        ),
        ("etc/manifest.toml".into(), 0, manifest),
    ];
    if kind != Kind::M4 {
        owned.retain(|(path, _, _)| path != "bin/m4check");
    }
    if kind != Kind::M5 && kind != Kind::M12Anim {
        owned.retain(|(path, _, _)| path != "bin/m5check");
    }
    if kind != Kind::M6 {
        owned.retain(|(path, _, _)| path != "bin/m6check");
    }
    if kind != Kind::M7 {
        owned.retain(|(path, _, _)| path != "bin/hog");
    }
    if kind == Kind::M9 {
        owned.push((
            "bin/m9check".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("m9check", target_dir)?)?,
        ));
    }
    if kind == Kind::M10 || kind == Kind::Soak {
        owned.push((
            "bin/m10check".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("m10check", target_dir)?)?,
        ));
    }
    if role.is_some() {
        owned.push((
            "bin/m8check".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("m8check", target_dir)?)?,
        ));
    }
    if matches!(
        kind,
        Kind::Normal | Kind::Metrics | Kind::M13 | Kind::Soak | Kind::M14 | Kind::M14NeverGood
    ) {
        owned.push((
            "bin/store".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("store", target_dir)?)?,
        ));
        owned.push(("etc/store-keys".into(), 0, store_keys(kind)?));
    }
    if matches!(
        kind,
        Kind::Normal | Kind::Metrics | Kind::M13 | Kind::Soak | Kind::M14 | Kind::M14NeverGood
    ) {
        owned.extend(themes()?);
        owned.push((
            "bin/theme".into(),
            vros_archive::EXECUTABLE,
            read(&std_program("theme", target_dir)?)?,
        ));
    }
    owned.sort_by(|a, b| a.0.cmp(&b.0));
    let files: Vec<(&str, u16, &[u8])> = owned
        .iter()
        .map(|(p, f, b)| (p.as_str(), *f, b.as_slice()))
        .collect();
    vros_archive::build(&files)
}

/// `etc/store-keys`: the repository keys the store trusts
/// (`system/store-keys`); the M14 test image adds the test repository's
/// key (`tools/m14/test-repo.key`, public, so never in other images).
fn store_keys(kind: Kind) -> Result<Vec<u8>> {
    let path = root().join("system").join("store-keys");
    let mut text =
        std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if matches!(kind, Kind::M14 | Kind::M14NeverGood) {
        let seed = crate::package::read_key(&root().join(crate::package::TEST_KEY))?;
        text.extend_from_slice(
            format!(
                "{} M14 test repository (test image only)\n",
                vros_pkg::hex(&vros_pkg::public_key(&seed))
            )
            .as_bytes(),
        );
    }
    Ok(text)
}

/// Every theme under `system/themes/`, installed (`vros_theme::install`:
/// checked, wallpaper as QOI) under `themes/<name>/` in the archive.
fn themes() -> Result<Vec<(String, u16, Vec<u8>)>> {
    let dir = root().join("system").join("themes");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("cannot read {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let path = dir.join(&name);
        let package = vros_theme::Package::read_dir(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let installed = vros_theme::install(&package).map_err(|problems| {
            let list: Vec<String> = problems.iter().map(ToString::to_string).collect();
            format!("theme {name} does not pass its check: {}", list.join("; "))
        })?;
        for (file, data) in installed.files {
            out.push((format!("themes/{name}/{file}"), 0, data));
        }
    }
    Ok(out)
}

static M9_PORTS: std::sync::Mutex<Option<(u16, u16, u16)>> = std::sync::Mutex::new(None);

/// The host ports of the M9 harness's HTTP, DNS and UDP echo servers, for
/// the M9 image's manifest (`cargo xtask build --m9` uses 8080, 5353, 7777).
pub fn set_m9_ports(http: u16, dns: u16, udp: u16) {
    if let Ok(mut p) = M9_PORTS.lock() {
        *p = Some((http, dns, udp));
    }
}

static M10_TIMES: std::sync::Mutex<Option<(u32, u32, u32)>> = std::sync::Mutex::new(None);

/// How many seconds the M10 image's tone plays, after how many its volume
/// changes, and `audio`'s lead in periods.
pub fn set_m10_times(seconds: u32, change: u32, lead: u32) {
    if let Ok(mut t) = M10_TIMES.lock() {
        *t = Some((seconds, change, lead));
    }
}

/// Which disk image to build; they differ in `BOOT.CFG`, the first program
/// and the boot archive.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `build/vros.img`, for people: `init` starts `supervisor` with the
    /// default manifest (`system/manifest.toml`).
    Normal,
    /// `build/vros-test.img`: exits QEMU when `init` exits (M1 exit test).
    Test,
    /// `build/vros-suite.img`: runs the kernel test suite, then the user
    /// test program `suite` in place of `init`.
    Suite,
    /// `build/vros-idle.img`: `init` measures the idle system for 60 s.
    Idle,
    /// `build/vros-std.img`: `runner` in place of `init`, running the std
    /// program `stdcheck` from the boot archive.
    Std,
    /// `build/vros-m3.img`: like `Std`, running the M3 exit criterion's
    /// programs (`m3exit` and the crate test suites).
    Exit,
    /// `build/vros-m4.img`: `init` starts `supervisor` with the M4 test
    /// manifest (`tools/m4/manifest.toml`).
    M4,
    /// `build/vros-m5.img`: `init` starts `supervisor` with the M5 test
    /// manifest (`tools/m5/manifest.toml`).
    M5,
    /// `build/vros-m5-shell-<scale>.img`: the shell alone on a display of
    /// that scale (thousandths), for its golden screenshots
    /// (`tools/m5/shell.toml`).
    M5Shell(u32),
    /// `build/vros-m6.img`: `init` starts `supervisor` with the M6 test
    /// manifest (`tools/m6/manifest.toml`).
    M6,
    /// `build/vros-m6-shell.img`: the system with the real shell, driven
    /// by the harness (`tools/m6/shell.toml`, the M6 exit criterion).
    M6Shell,
    /// `build/vros-m7.img`: the system with the real shell and the CPU
    /// hog app, driven by the harness (`tools/m7/manifest.toml`, the M7
    /// exit criterion).
    M7,
    /// `build/vros-m8-stress.img` and `build/vros-m8-crash.img`: the root
    /// volume with `m8check` in that role (`tools/m8/manifest.toml`, the M8
    /// exit criterion).
    M8Stress,
    M8Crash,
    /// `build/vros-m9.img`: networking with `m9check` against the
    /// harness's HTTP, DNS and UDP servers (`tools/m9/manifest.toml`, the M9
    /// exit criterion).
    M9,
    /// `build/vros-m10.img`: audio with `m10check` playing a tone
    /// (`tools/m10/manifest.toml`, the M10 exit criterion).
    M10,
    /// `build/vros-m11.img`: the system with the real shell on a USB
    /// machine (`tools/m11/manifest.toml`, the M11 exit criterion).
    M11,
    /// `build/vros-m12.img`: the shell on two outputs
    /// (`tools/m12/manifest.toml`, the M12 exit criterion).
    M12,
    /// `build/vros-m12-anim.img`: `m5check --outputs`, an animation on
    /// two outputs at once (`tools/m12/anim.toml`).
    M12Anim,
    /// `build/vros-m13.img`: the default system (with its themes and
    /// `bin/theme`), for the M13 theme scenario.
    M13,
    /// `build/vros-m14.img`: the default system whose store also trusts
    /// the test repository's key, for the M14 exit test.
    M14,
    /// `build/vros-m14-nevergood.img`: as `M14`, but the shell never tells
    /// the store its generation started well (`--never-good`): the
    /// fall-back check.
    M14NeverGood,
    /// `build/vros-soak.img`: the default system plus the `soak` service
    /// (`m10check soak`: a sound and every process's memory each minute),
    /// for `cargo xtask soak` (M13 step 7).
    Soak,
    /// `build/vros-metrics.img`: the default system with the idle flag:
    /// `init` measures the settled desktop (ARCHITECTURE.md §12; M13).
    Metrics,
}

/// Kernel ELF, init, and the boot archive when the kind has one.
pub type SystemFiles = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);

/// The system's files for `kind` (also what `vros-base` packs, M15).
pub fn system_files(kind: Kind, target_dir: &Path) -> Result<SystemFiles> {
    let kernel = cargo(
        "vros-kernel",
        "x86_64-unknown-none",
        &["-Crelocation-model=static"],
        &[],
        &[],
        target_dir,
    )?
    .join("vros-kernel");
    // The suite image runs the user test program as its first process, the
    // std image the test runner, which runs programs from the boot archive.
    let init = match kind {
        Kind::Suite => user_program("suite", target_dir)?,
        Kind::Std | Kind::Exit => user_program("runner", target_dir)?,
        _ => user_program("init", target_dir)?,
    };
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let archive = match kind {
        Kind::Std | Kind::Exit => Some(std_archive(target_dir, kind)?),
        Kind::Normal
        | Kind::M4
        | Kind::M5
        | Kind::M5Shell(_)
        | Kind::M6
        | Kind::M6Shell
        | Kind::M7
        | Kind::M8Stress
        | Kind::M8Crash
        | Kind::M9
        | Kind::M10
        | Kind::M11
        | Kind::M12
        | Kind::M12Anim
        | Kind::M13
        | Kind::M14
        | Kind::M14NeverGood
        | Kind::Soak
        | Kind::Metrics => Some(system_archive(target_dir, kind)?),
        _ => None,
    };
    Ok((read(&kernel)?, read(&init)?, archive))
}

/// Builds the bootloader, kernel and init, and assembles the disk image.
pub fn image(kind: Kind, target_dir: Option<&Path>) -> Result<Image> {
    let target_dir = target_dir.map_or_else(|| root().join("target"), Path::to_path_buf);
    // /Brepro: hash-based PE timestamp instead of the build time; /DEBUG:NONE: no
    // PDB reference (its GUID depends on build paths).
    let boot = cargo(
        "vros-boot",
        "x86_64-unknown-uefi",
        &["-Clink-arg=/Brepro", "-Clink-arg=/DEBUG:NONE"],
        &[],
        &[],
        &target_dir,
    )?
    .join("vros-boot.efi");
    let (kernel, init, archive) = system_files(kind, &target_dir)?;
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()));
    let boot = read(&boot)?;

    let mut config = String::from("resolution = 1280x800\n");
    if kind != Kind::Normal {
        config.push_str("test_exit = true\n");
    }
    if kind == Kind::Suite {
        config.push_str("kernel_tests = true\n");
    }
    if kind == Kind::Idle || kind == Kind::Metrics {
        config.push_str("idle_check = true\n");
    }
    if kind == Kind::Soak {
        config.push_str("soak = true\n");
    }
    let pieces = [
        ("bootloader", boot.len(), hex_sha256(&boot)),
        ("kernel", kernel.len(), hex_sha256(&kernel)),
        ("init", init.len(), hex_sha256(&init)),
    ];
    let mut files = vec![
        ("EFI/BOOT/BOOTX64.EFI", boot),
        ("VROS/KERNEL", kernel),
        ("VROS/INIT", init),
        ("VROS/BOOT.CFG", config.into_bytes()),
    ];
    if let Some(archive) = archive {
        files.push(("VROS/ARCHIVE", archive));
    }
    let disk = image::disk(&files)?;

    let out_dir = root().join("build");
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("cannot create build/: {e}"))?;
    // The individual files too, so CI can compare them across build machines
    // (not for the suite image, whose INIT is the test program).
    if matches!(kind, Kind::Normal | Kind::Test | Kind::Idle) {
        let pieces_dir = out_dir.join("pieces");
        std::fs::create_dir_all(&pieces_dir)
            .map_err(|e| format!("cannot create build/pieces/: {e}"))?;
        for (name, bytes) in &files[..3] {
            let file = pieces_dir.join(name.rsplit('/').next().unwrap_or(name));
            std::fs::write(&file, bytes)
                .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
        }
    }
    let name: String = match kind {
        Kind::M5Shell(s) => format!("vros-m5-shell-{}.{}.img", s / 1000, s % 1000 / 100),
        Kind::Normal => "vros.img".into(),
        Kind::Metrics => "vros-metrics.img".into(),
        Kind::Test => "vros-test.img".into(),
        Kind::Suite => "vros-suite.img".into(),
        Kind::Idle => "vros-idle.img".into(),
        Kind::Std => "vros-std.img".into(),
        Kind::Exit => "vros-m3.img".into(),
        Kind::M4 => "vros-m4.img".into(),
        Kind::M5 => "vros-m5.img".into(),
        Kind::M6 => "vros-m6.img".into(),
        Kind::M6Shell => "vros-m6-shell.img".into(),
        Kind::M7 => "vros-m7.img".into(),
        Kind::M8Stress => "vros-m8-stress.img".into(),
        Kind::M8Crash => "vros-m8-crash.img".into(),
        Kind::M9 => "vros-m9.img".into(),
        Kind::M10 => "vros-m10.img".into(),
        Kind::M11 => "vros-m11.img".into(),
        Kind::M12 => "vros-m12.img".into(),
        Kind::M12Anim => "vros-m12-anim.img".into(),
        Kind::M13 => "vros-m13.img".into(),
        Kind::M14 => "vros-m14.img".into(),
        Kind::M14NeverGood => "vros-m14-nevergood.img".into(),
        Kind::Soak => "vros-soak.img".into(),
    };
    let path = out_dir.join(&name);
    std::fs::write(&path, &disk).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let sha256 = hex_sha256(&disk);
    let sha_path = out_dir.join(format!("{name}.sha256"));
    std::fs::write(&sha_path, format!("{sha256}  {name}\n"))
        .map_err(|e| format!("cannot write {}: {e}", sha_path.display()))?;
    Ok(Image {
        path,
        sha256,
        pieces,
    })
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Builds the test image twice from empty target directories and compares.
pub fn repro() -> Result<()> {
    let base = root().join("build").join("repro");
    let mut hashes = Vec::new();
    for run in ["a", "b"] {
        let dir = base.join(run);
        let _ = std::fs::remove_dir_all(&dir);
        let img = image(Kind::Test, Some(&dir))?;
        println!("build {run}: {}", img.sha256);
        hashes.push(img.sha256);
    }
    if hashes[0] == hashes[1] {
        println!("repro: OK, both clean builds produced the same image");
        Ok(())
    } else {
        Err("repro: the two clean builds differ".into())
    }
}
