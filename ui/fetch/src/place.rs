//! Where a program keeps its files, and where it gets what a normal
//! desktop gives and VROS gives in another way: random numbers and the
//! proxy to go through.
//!
//! Inside VROS a package app's home directory is `/`. On a normal
//! desktop (Windows, Linux, macOS) it is a folder of the browser's own
//! among the user's application data, or the folder the environment
//! variable `VROS_BROWSER_HOME` names.

use std::path::PathBuf;

/// The folder the program keeps its own files in (`web/`, `certs/`).
pub fn home() -> PathBuf {
    #[cfg(target_os = "vros")]
    {
        PathBuf::from("/")
    }
    #[cfg(not(target_os = "vros"))]
    {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        if let Some(dir) = var("VROS_BROWSER_HOME") {
            return PathBuf::from(dir);
        }
        let mut dir = if cfg!(windows) {
            var("APPDATA").map(PathBuf::from)
        } else if cfg!(target_os = "macos") {
            var("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
        } else {
            var("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        }
        .unwrap_or_else(|| PathBuf::from("."));
        dir.push("vros-browser");
        dir
    }
}

/// The folder downloads are saved in: the home directory's `downloads/`
/// inside VROS, the user's own Downloads folder on a normal desktop when
/// there is one.
pub fn downloads() -> PathBuf {
    #[cfg(not(target_os = "vros"))]
    {
        let user = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        if let Some(dir) = std::env::var_os(user).filter(|v| !v.is_empty()) {
            let dir = PathBuf::from(dir).join("Downloads");
            if dir.is_dir() {
                return dir;
            }
        }
    }
    home().join("downloads")
}

/// 64 random bytes for a TLS handshake.
///
/// Inside VROS they come from the kernel. On a normal desktop the Rust
/// standard library has no call for random bytes, and this crate takes
/// no dependency and has no `unsafe` to make the system's call itself,
/// so they are gathered from the two places std does reach the system's
/// generator:
///
/// - `/dev/urandom`, where there is one (Linux, macOS);
/// - the keys of `RandomState`, which std draws from the system's
///   generator (`ProcessPrng` on Windows, `getrandom` on Linux) once for
///   each thread. The keys cannot be read, but hashing fixed words under
///   them gives numbers nobody can guess without them. Sixteen fresh
///   threads give 2048 bits drawn this way.
///
/// All of it goes through SHA-512 with the time and a count of calls, so
/// what leaves is 64 bytes that depend on every source.
pub fn random() -> Result<[u8; 64], String> {
    #[cfg(target_os = "vros")]
    {
        let mut random = [0u8; 64];
        std::os::vros::rt::sys::random_get(&mut random)
            .map_err(|e| format!("no random numbers: {e:?}"))?;
        Ok(random)
    }
    #[cfg(not(target_os = "vros"))]
    {
        use std::hash::{BuildHasher, Hasher};
        use std::io::Read;
        use std::sync::atomic::{AtomicU64, Ordering};
        static CALLS: AtomicU64 = AtomicU64::new(0);

        let mut pool = Vec::with_capacity(512);
        let mut sources = 0;
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let mut bytes = [0u8; 64];
            if f.read_exact(&mut bytes).is_ok() {
                pool.extend_from_slice(&bytes);
                sources += 1;
            }
        }
        let threads: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    // A new thread's first `RandomState` takes its keys
                    // from the system's generator.
                    let state = std::collections::hash_map::RandomState::new();
                    let mut out = [0u8; 16];
                    for (i, half) in out.chunks_mut(8).enumerate() {
                        let mut h = state.build_hasher();
                        h.write_u64(i as u64);
                        half.copy_from_slice(&h.finish().to_le_bytes());
                    }
                    out
                })
            })
            .collect();
        let mut keyed = 0;
        for t in threads {
            if let Ok(out) = t.join() {
                pool.extend_from_slice(&out);
                keyed += 1;
            }
        }
        if keyed >= 8 {
            sources += 1;
        }
        if sources == 0 {
            return Err("no random numbers from this system".into());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let call = CALLS.fetch_add(1, Ordering::Relaxed);
        Ok(vros_tls::sha2::sha512(&[
            b"vros-fetch random",
            &pool,
            &now.to_le_bytes(),
            &call.to_le_bytes(),
            &std::process::id().to_le_bytes(),
        ]))
    }
}

/// The proxy to reach an HTTPS server through, if the environment names
/// one (`HTTPS_PROXY`, and `NO_PROXY` for the servers to reach directly):
/// its host, port, and `user:password` if the address carries them.
/// VROS has no such setting.
pub fn proxy(host: &str) -> Option<(String, u16, Option<String>)> {
    if cfg!(target_os = "vros") {
        return None;
    }
    let var = |a: &str, b: &str| {
        std::env::var(a)
            .ok()
            .or_else(|| std::env::var(b).ok())
            .filter(|v| !v.is_empty())
    };
    proxy_from(
        &var("HTTPS_PROXY", "https_proxy")?,
        var("NO_PROXY", "no_proxy").as_deref(),
        host,
    )
}

/// [`proxy`] from the two settings' values.
pub(crate) fn proxy_from(
    proxy: &str,
    no: Option<&str>,
    host: &str,
) -> Option<(String, u16, Option<String>)> {
    if no.is_some_and(|no| no.split(',').any(|rule| spared(host, rule.trim()))) {
        return None;
    }
    let rest = proxy.strip_prefix("http://").unwrap_or(proxy);
    let rest = rest.split('/').next()?;
    let (user, at) = match rest.rsplit_once('@') {
        Some((user, at)) => (Some(user.to_string()), at),
        None => (None, rest),
    };
    let (name, port) = match at.rsplit_once(':') {
        Some((name, port)) => (name, port.parse().ok()?),
        None => (at, 80),
    };
    (!name.is_empty()).then(|| (name.to_string(), port, user))
}

/// Whether a `NO_PROXY` rule names `host`: the host itself, a domain it
/// is in (`.example.com`, `*.example.com`, `example.com`), or `*`.
fn spared(host: &str, rule: &str) -> bool {
    let rule = rule.trim_start_matches('*').trim_start_matches('.');
    if rule.is_empty() {
        return false;
    }
    host.eq_ignore_ascii_case(rule)
        || (host.len() > rule.len()
            && host[..host.len() - rule.len()].ends_with('.')
            && host[host.len() - rule.len()..].eq_ignore_ascii_case(rule))
}

/// Base64, for a proxy's `user:password`.
pub fn to_base64(data: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, &b| n << 8 | u32::from(b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(SET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
