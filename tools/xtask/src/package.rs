//! Packages on the development machine (docs/plans/M14.md step 3).
//!
//! ```text
//! cargo xtask package <dir>...            build packages/<name> into build/packages/<name>-<version>.vpkg
//! cargo xtask package-base                 build the base system (system/base.toml) into build/packages/vros-base-<version>.vpkg
//! cargo xtask sign-index <dir> [--key F]  index.toml + index.sig for every *.vpkg in <dir>
//! cargo xtask serve <dir> [--port N]      plain HTTP for a repository on the local network
//! ```
//!
//! A package is built the same on Windows and Linux (the std program is
//! reproducible; `commit` and `toolchain` come from the checkout), so CI
//! compares the bytes from both.

use crate::{Result, root};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The test repository's key (public: only test images trust it).
pub const TEST_KEY: &str = "tools/m14/test-repo.key";

/// Where `cargo xtask package` writes packages.
pub fn out_dir() -> PathBuf {
    root().join("build").join("packages")
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    std::fs::write(path, data).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The checkout's commit (`git rev-parse HEAD`).
fn commit() -> Result<String> {
    let out = Command::new("git")
        .current_dir(root())
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err("git rev-parse HEAD failed".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `rust-toolchain.toml`'s channel.
fn toolchain() -> Result<String> {
    let text = String::from_utf8_lossy(&read(&root().join("rust-toolchain.toml"))?).into_owned();
    text.lines()
        .find_map(|l| {
            let v = l.trim().strip_prefix("channel")?.trim().strip_prefix('=')?;
            Some(v.trim().trim_matches('"').to_string())
        })
        .ok_or_else(|| "rust-toolchain.toml names no channel".into())
}

/// A built package.
pub struct Built {
    pub name: String,
    pub version: String,
    pub path: PathBuf,
    pub hash: String,
    pub size: usize,
}

/// Builds the package whose source is `dir` (a std program crate named
/// as the directory, with a `package.toml` template). Every app's image
/// must be `bin/<crate>`.
pub fn build(dir: &Path) -> Result<Built> {
    build_in(dir, &out_dir(), &|t| t.to_string())
}

/// [`build`] into `out`, with `edit` applied to the template first (the
/// M14 test makes a later version that asks for more this way).
pub fn build_in(dir: &Path, out: &Path, edit: &dyn Fn(&str) -> String) -> Result<Built> {
    let dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        root().join(dir)
    };
    let krate = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{}: not a package directory", dir.display()))?
        .to_string();
    let template = edit(&String::from_utf8_lossy(&read(
        &dir.join(vros_pkg::PACKAGE_TOML),
    )?));
    let meta = vros_pkg::Meta::from_template(&template, &commit()?, &toolchain()?)
        .map_err(|p| problems(&dir, &p))?;
    let image = format!("bin/{krate}");
    if let Some(a) = meta.app.iter().find(|a| a.image != image) {
        return Err(format!(
            "{}: app \"{}\": image must be \"{image}\" (the crate's program)",
            dir.display(),
            a.name
        ));
    }
    let program = read(&crate::build::std_program(&krate, &root().join("target"))?)?;
    let text = meta.to_toml();
    let file = vros_archive::build(&[
        (vros_pkg::PACKAGE_TOML, 0, text.as_bytes()),
        (&image, vros_archive::EXECUTABLE, &program),
    ])?;
    let package = vros_pkg::Package::parse(&file).map_err(|p| problems(&dir, &p))?;
    std::fs::create_dir_all(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    let version = meta.package.version.clone();
    let path = out.join(format!("{}-{version}.vpkg", meta.package.name));
    write(&path, &file)?;
    Ok(Built {
        name: meta.package.name.clone(),
        version,
        path,
        hash: package.hash,
        size: file.len(),
    })
}

/// The base system's `package.toml` template (M15).
pub const BASE_TEMPLATE: &str = "system/base.toml";

/// Builds `vros-base` (docs/plans/M15.md) for `kind`'s system into `out`,
/// with `edit` applied to the template first: `package.toml` plus
/// `base/KERNEL`, `base/INIT` and `base/ARCHIVE`, what the bootloader
/// starts from the store. `init` replaces init (the M15 test's base
/// whose init cannot start).
pub fn build_base(
    kind: crate::build::Kind,
    out: &Path,
    edit: &dyn Fn(&str) -> String,
    init: Option<&[u8]>,
) -> Result<Built> {
    let path = root().join(BASE_TEMPLATE);
    let template = edit(&String::from_utf8_lossy(&read(&path)?));
    let meta = vros_pkg::Meta::from_template(&template, &commit()?, &toolchain()?)
        .map_err(|p| problems(&path, &p))?;
    if meta.package.name != "vros-base" || !meta.app.is_empty() {
        return Err(format!(
            "{}: the base package is named vros-base and lists no apps",
            path.display()
        ));
    }
    let (kernel, built_init, archive) = crate::build::system_files(kind, &root().join("target"))?;
    let init = init.map_or(built_init, <[u8]>::to_vec);
    let archive = archive.ok_or("this image kind has no boot archive")?;
    let text = meta.to_toml();
    let file = vros_archive::build(&[
        (vros_pkg::PACKAGE_TOML, 0, text.as_bytes()),
        ("base/ARCHIVE", 0, &archive),
        ("base/INIT", 0, &init),
        ("base/KERNEL", 0, &kernel),
    ])?;
    let package = vros_pkg::Package::parse(&file).map_err(|p| problems(&path, &p))?;
    std::fs::create_dir_all(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    let version = meta.package.version.clone();
    let to = out.join(format!("vros-base-{version}.vpkg"));
    write(&to, &file)?;
    Ok(Built {
        name: meta.package.name.clone(),
        version,
        path: to,
        hash: package.hash,
        size: file.len(),
    })
}

/// `cargo xtask package-base`.
pub fn package_base_cmd(args: &[String]) -> Result<()> {
    if !args.is_empty() {
        return Err("usage: cargo xtask package-base".into());
    }
    let b = build_base(
        crate::build::Kind::Normal,
        &out_dir(),
        &|t| t.to_string(),
        None,
    )?;
    println!(
        "package: {} {} {} bytes blake3 {} -> {}",
        b.name,
        b.version,
        b.size,
        b.hash,
        b.path.display()
    );
    Ok(())
}

fn problems(dir: &Path, p: &[vros_pkg::Problem]) -> String {
    let lines: Vec<String> = p.iter().map(|p| format!("  {p}")).collect();
    format!(
        "{}: {} problem(s):\n{}",
        dir.display(),
        p.len(),
        lines.join("\n")
    )
}

/// `cargo xtask package <dir>...`.
pub fn package_cmd(args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Err("usage: cargo xtask package <dir>...".into());
    }
    for a in args {
        let b = build(Path::new(a))?;
        println!(
            "package: {} {} {} bytes blake3 {} -> {}",
            b.name,
            b.version,
            b.size,
            b.hash,
            b.path.display()
        );
    }
    Ok(())
}

/// Reads a key file: `#` comment lines, then 64 hex digits (the Ed25519
/// secret seed).
pub fn read_key(path: &Path) -> Result<[u8; 32]> {
    let text = String::from_utf8_lossy(&read(path)?).into_owned();
    let hex: String = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(|l| l.chars())
        .filter(|c| !c.is_whitespace())
        .collect();
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| {
            hex.get(i..i + 2)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        })
        .collect();
    bytes
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| format!("{}: not 64 hex digits", path.display()))
}

/// Writes `index.toml` and `index.sig` for every `*.vpkg` in `dir`;
/// returns the public key.
pub fn sign_index(dir: &Path, key: &Path) -> Result<[u8; 32]> {
    let seed = read_key(key)?;
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot list {}: {e}", dir.display()))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".vpkg"))
        .collect();
    names.sort();
    let mut index = vros_pkg::Index::default();
    for n in &names {
        let file = read(&dir.join(n))?;
        let p = vros_pkg::Package::parse(&file).map_err(|p| problems(&dir.join(n), &p))?;
        index
            .package
            .push(vros_pkg::IndexEntry::of(&p, n, file.len() as u64));
    }
    let text = index.to_toml();
    vros_pkg::Index::parse(&text).map_err(|p| problems(dir, &p))?;
    write(&dir.join("index.toml"), text.as_bytes())?;
    write(
        &dir.join("index.sig"),
        &vros_pkg::sign_index(text.as_bytes(), &seed),
    )?;
    for p in &index.package {
        println!("sign-index: {} {} {}", p.name, p.version, p.blake3);
    }
    Ok(vros_pkg::public_key(&seed))
}

/// `cargo xtask sign-index <dir> [--key FILE]`.
pub fn sign_index_cmd(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .ok_or("usage: cargo xtask sign-index <dir> [--key FILE]")?;
    let key = flag_value(args, "--key").map_or_else(|| root().join(TEST_KEY), PathBuf::from);
    let public = sign_index(Path::new(dir), &key)?;
    println!(
        "sign-index: wrote index.toml and index.sig in {dir}; public key {}",
        vros_pkg::hex(&public)
    );
    Ok(())
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// `cargo xtask serve <dir> [--port N] [--bind ADDR]`: plain HTTP/1.1 GET
/// and HEAD for the files directly in `dir`, until stopped. Integrity
/// comes from the signed index, so no TLS (decision D4).
pub fn serve_cmd(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .ok_or("usage: cargo xtask serve <dir> [--port N] [--bind ADDR]")?;
    let port = flag_value(args, "--port").unwrap_or_else(|| "8080".into());
    let bind = flag_value(args, "--bind").unwrap_or_else(|| "0.0.0.0".into());
    let listener = TcpListener::bind(format!("{bind}:{port}"))
        .map_err(|e| format!("cannot listen on {bind}:{port}: {e}"))?;
    println!("serve: {dir} on http://{bind}:{port}/ (Ctrl+C stops)");
    serve(listener, PathBuf::from(dir))
}

/// Serves `dir` on `listener`, one thread per connection.
pub fn serve(listener: TcpListener, dir: PathBuf) -> Result<()> {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let dir = dir.clone();
        std::thread::spawn(move || {
            if let Err(e) = answer(stream, &dir) {
                println!("serve: {e}");
            }
        });
    }
    Ok(())
}

fn answer(mut stream: TcpStream, dir: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    // Skip the headers.
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let name = target.strip_prefix('/').unwrap_or("");
    let ok_name = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && !name.starts_with('.');
    let file = if ok_name && (method == "GET" || method == "HEAD") {
        std::fs::read(dir.join(name)).ok()
    } else {
        None
    };
    let peer = stream
        .peer_addr()
        .map(|a| a.to_string())
        .unwrap_or_default();
    match file {
        Some(data) => {
            println!("serve: {peer} {method} /{name} 200 {} bytes", data.len());
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                data.len()
            )?;
            if method == "GET" {
                stream.write_all(&data)?;
            }
        }
        None => {
            println!("serve: {peer} {method} {target} 404");
            stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
        }
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_key_reads() {
        let seed = read_key(&root().join(TEST_KEY)).unwrap();
        assert_eq!(vros_pkg::public_key(&seed).len(), 32);
    }

    #[test]
    fn serves_files_and_refuses_others() {
        use std::io::Read;
        let dir = std::env::temp_dir().join(format!("vros-serve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.toml"), b"hello").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let d = dir.clone();
        std::thread::spawn(move || serve(listener, d));
        let get = |path: &str| {
            let mut s = TcpStream::connect(addr).unwrap();
            write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };
        let ok = get("/index.toml");
        assert!(
            ok.starts_with("HTTP/1.1 200 OK\r\n") && ok.ends_with("\r\n\r\nhello"),
            "{ok}"
        );
        assert!(get("/../Cargo.toml").starts_with("HTTP/1.1 404"));
        assert!(get("/missing").starts_with("HTTP/1.1 404"));
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The everyday app packages (docs/plans/M16.md).
pub const APPS: [&str; 5] = ["edit", "files", "tools", "view", "web"];

/// Builds the [`APPS`] as the packages that come with the system
/// (docs/plans/apps-friendly.md): each file and an `index.toml` naming
/// them, for `system/bundled` of a volume ([`crate::volume::bundle`]).
pub fn bundled() -> Result<Vec<(String, Vec<u8>)>> {
    let out = root().join("build").join("apps");
    let mut files = Vec::new();
    let mut index = vros_pkg::Index::default();
    for p in APPS {
        let built = build_in(&Path::new("packages").join(p), &out, &|t: &str| {
            t.to_string()
        })?;
        let name = built
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file = read(&built.path)?;
        let parsed = vros_pkg::Package::parse(&file).map_err(|e| problems(&built.path, &e))?;
        index
            .package
            .push(vros_pkg::IndexEntry::of(&parsed, &name, file.len() as u64));
        files.push((name, file));
    }
    let text = index.to_toml();
    vros_pkg::Index::parse(&text).map_err(|p| problems(&out, &p))?;
    files.push(("index.toml".into(), text.into_bytes()));
    Ok(files)
}

/// Builds the [`APPS`] and writes `build/apps-stick.img`, a FAT stick with
/// them in `repo/` (for `cargo xtask run --apps`; installed with
/// `--unsigned`, as the default image trusts no repository key).
pub fn apps_stick() -> Result<std::path::PathBuf> {
    let out = root().join("build").join("apps");
    let mut files = Vec::new();
    for p in APPS {
        let built = build_in(&Path::new("packages").join(p), &out, &|t: &str| {
            t.to_string()
        })?;
        let name = built
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        files.push((format!("repo/{name}"), read(&built.path)?));
    }
    // FAT32 (what `fs` reads) wants at least 64 MiB; the label names the
    // folder, /media/stick.
    let size: u64 = files.iter().map(|(_, d)| d.len() as u64).sum();
    let mib = ((size >> 20) + 16).max(64);
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    let stick = root().join("build").join("apps-stick.img");
    crate::volume::fat_media(&stick, mib, b"STICK      ", &refs)?;
    Ok(stick)
}
