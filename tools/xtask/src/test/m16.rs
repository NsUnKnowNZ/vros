//! `cargo xtask test --m16`: everyday apps (docs/plans/M16.md step 7).
//!
//! A USB stick carries a signed repository with the M16 packages. One
//! boot installs them from it, approves, and drives each app with keys:
//!
//! - `edit`: opens in a window from Command (`vros run edit`), takes
//!   text in insert mode, writes it with `:w hello.txt`, quits with `:q`.
//! - `tools` in a terminal: `ls -l`, `cat`, `grep -n`, `mkdir`, `cp`,
//!   `find -name`, `wc` on the home directory, by name.
//! - `files`: makes a folder, then opens `hello.txt` in `edit` (`vros run
//!   edit -- /hello.txt` through `control`).
//! - `view`: shows a picture copied from the stick
//!   (`vros run view -- /pic.png`).
//! - `web`: loads a page from a server on the host (10.0.2.2 to the
//!   guest), follows a link by its hint letters (a redirect to a chunked
//!   page), goes back, then reads a page over HTTPS from `openssl
//!   s_server` on the host (a test chain whose root is copied into the
//!   home directory's `certs/`). Without `openssl` on the host the HTTPS
//!   step is skipped and says so.
//!
//! Screens of each app are kept in `build/m16-<app>.png` (not compared:
//! they are for looking at).

use super::m13::{command, lines, open_command, quit, settled, typed};
use super::m14::{answer, drive, has, line_steps, plug_stick};
use super::{Check, accel_label, print_report, session_report};
use crate::screen::Rgb;
use crate::{Result, build, package, qemu, root, volume};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;

type Step = super::m13::Step;

/// The M16 packages.
const PACKAGES: [&str; 5] = ["edit", "files", "tools", "view", "web"];

/// The repository on the stick: (path, bytes).
pub(super) fn repository() -> Result<Vec<(String, Vec<u8>)>> {
    let out = root().join("build").join("m16-packages");
    let _ = std::fs::remove_dir_all(&out);
    let dir = out.join("repo");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{e}"))?;
    for p in PACKAGES {
        let built = package::build_in(&Path::new("packages").join(p), &out, &|t: &str| {
            t.to_string()
        })?;
        let file = built.path.file_name().unwrap_or_default();
        std::fs::copy(&built.path, dir.join(file)).map_err(|e| format!("{e}"))?;
    }
    package::sign_index(&dir, &root().join(package::TEST_KEY))?;
    let mut files = Vec::new();
    for e in std::fs::read_dir(&dir)
        .map_err(|e| format!("{e}"))?
        .flatten()
    {
        let n = e.file_name().to_string_lossy().into_owned();
        let data = std::fs::read(e.path()).map_err(|e| format!("{e}"))?;
        files.push((format!("repo/{n}"), data));
    }
    // A picture for `view`: a 640x400 gradient.
    let (w, h) = (640, 400);
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            data.extend([(x * 255 / w) as u8, (y * 255 / h) as u8, 160]);
        }
    }
    let pic = root().join("build").join("m16-pic.png");
    Rgb {
        width: w,
        height: h,
        data,
    }
    .save_png(&pic)?;
    files.push((
        "pic.png".into(),
        std::fs::read(&pic).map_err(|e| format!("{e}"))?,
    ));
    files.push((
        "test-root.der".into(),
        std::fs::read(root().join("shared/tls/src/testdata/root.der"))
            .map_err(|e| format!("{e}"))?,
    ));
    files.sort();
    Ok(files)
}

/// A screendump step to `build/<name>.ppm`; the path.
pub(super) fn dump(name: &str) -> (std::path::PathBuf, String) {
    let ppm = root().join("build").join(format!("{name}.ppm"));
    let _ = std::fs::remove_file(&ppm);
    let file = ppm.to_string_lossy().replace('\\', "\\\\");
    (
        ppm,
        format!("{{\"execute\":\"screendump\",\"arguments\":{{\"filename\":\"{file}\"}}}}"),
    )
}

/// The shell's answer line for `vros exec LINE` (a command typed in a
/// terminal).
fn answered_exec(line: &str) -> Box<dyn Fn(&str) -> bool> {
    let at = format!("shell: vros exec {line} ");
    Box::new(move |l: &str| l.contains(&at) && (l.contains("answered:") || l.contains("refused:")))
}

/// The pages `web` reads: `/` links to `/moved`, which redirects to
/// `/page2.html`, sent chunked.
const INDEX: &str = "<!doctype html><html><head><title>VROS test page</title>\
<style>p { color: red }</style></head><body><h1>Hello from the host</h1>\
<p>This page came over <b>plain HTTP</b> to <code>web</code>, a browser written for VROS.</p>\
<ul><li><a href=\"/moved\">The second page</a> (a redirect)</li>\
<li><a href=\"https://example.com/\">A secure page</a></li>\
<li><a href=\"page2.html\">The second page again</a></li></ul>\
<blockquote>Pages are blocks of text and links: no scripts, no styles.</blockquote>\
<pre>fn main() {\n    println!(\"hello\");\n}</pre><hr><p>The end.</p></body></html>";
const PAGE2: &str = "<html><head><title>Second page</title></head><body><h2>Second page</h2>\
<p>Sent in chunks. <a href=\"/\">Back to the start</a>.</p></body></html>";

/// Serves [`INDEX`] and [`PAGE2`] on a free port of 127.0.0.1; the port.
const SLOW: &str = "<html><head><title>Slow page</title></head><body>\
<p>It took a while.</p></body></html>";

pub(super) fn web_server() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("cannot listen: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("{e}"))?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(match stream.try_clone() {
                Ok(s) => s,
                Err(_) => continue,
            });
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            let target = first.split_whitespace().nth(1).unwrap_or("");
            let answer = match target {
                "/" => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{INDEX}",
                    INDEX.len()
                ),
                "/moved" => "HTTP/1.1 302 Found\r\nLocation: /page2.html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                "/page2.html" => {
                    let mut a = String::from(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                    );
                    for part in PAGE2.as_bytes().chunks(40) {
                        a.push_str(&format!("{:x}\r\n{}\r\n", part.len(), String::from_utf8_lossy(part)));
                    }
                    a + "0\r\n\r\n"
                }
                // A slow server (M17: web says when such a load ends).
                "/slow.html" => {
                    std::thread::sleep(std::time::Duration::from_secs(4));
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{SLOW}",
                        SLOW.len()
                    )
                }
                _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            };
            let mut s = stream;
            let _ = s.write_all(answer.as_bytes());
        }
    });
    Ok(port)
}

/// The real site read when `VROS_M16_INTERNET` is set.
const REAL_SITE: &str = "https://example.com";
const COPY_ROOT: &str = "vros copy /media/stick/test-root.der /volume/home/certs/test-root.der";
const SECURE: &str = "<html><head><title>Secure page</title></head><body>\
<h1>Over TLS 1.3</h1><p>Read with <code>vros-tls</code>.</p></body></html>";

/// `openssl`, if the host has it.
fn openssl() -> Option<std::path::PathBuf> {
    let mut places = vec![std::path::PathBuf::from("openssl")];
    places.push("C:\\Program Files\\OpenSSL\\bin\\openssl.exe".into());
    places.push("C:\\Program Files\\Git\\usr\\bin\\openssl.exe".into());
    places.into_iter().find(|p| {
        std::process::Command::new(p)
            .arg("version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// The suite the server inside the boot insists on: the client offers
/// ChaCha20 first, so only a server without it shows the AES-GCM side
/// (and SHA-384 in the key schedule) working inside VROS.
const BOOT_SUITE: &str = "TLS_AES_256_GCM_SHA384";

/// From the host, `vros-tls` against `openssl s_server` once for each
/// cipher suite: the page must arrive under the suite asked for.
/// `None` without `openssl`.
fn host_suites() -> Option<(bool, String)> {
    use std::io::{Read, Write};
    use vros_tls::client::{Client, Suite};
    openssl()?;
    let root_der = std::fs::read(root().join("shared/tls/src/testdata/root.der")).ok()?;
    let roots: [&[u8]; 1] = [&root_der];
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let mut ok = true;
    let mut said = Vec::new();
    for (n, suite) in Suite::ALL.into_iter().enumerate() {
        let (mut child, port) = tls_server(suite.name())?;
        let one = || -> std::result::Result<String, String> {
            // The server needs a moment to listen.
            let mut stream = None;
            for _ in 0..50 {
                match std::net::TcpStream::connect(("127.0.0.1", port)) {
                    Ok(s) => {
                        stream = Some(s);
                        break;
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
                }
            }
            let mut stream = stream.ok_or("no connection")?;
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .map_err(|e| e.to_string())?;
            let mut random = [0u8; 64];
            for (i, b) in random.iter_mut().enumerate() {
                *b = (i as u8)
                    .wrapping_mul(37)
                    .wrapping_add(now as u8)
                    .wrapping_add(n as u8);
            }
            let mut client = Client::new("10.0.2.2", random, Some(now), &roots);
            let mut buf = [0u8; 4096];
            let mut asked = false;
            let mut page = Vec::new();
            loop {
                let out = client.take_output();
                stream.write_all(&out).map_err(|e| e.to_string())?;
                if client.connected() && !asked {
                    client.send(b"GET /index.html HTTP/1.0\r\n\r\n");
                    asked = true;
                    continue;
                }
                page.extend(client.take_plain());
                if client.closed() {
                    break;
                }
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => client.received(&buf[..k])?,
                }
            }
            page.extend(client.take_plain());
            let text = String::from_utf8_lossy(&page);
            if client.suite() != suite {
                return Err(format!("came under {}", client.suite().name()));
            }
            if !text.contains("Over TLS 1.3") {
                return Err(format!("the page did not arrive ({} bytes)", page.len()));
            }
            Ok(format!("{} bytes", page.len()))
        };
        let result = one();
        let _ = child.kill();
        let _ = child.wait();
        match result {
            Ok(d) => said.push(format!("{}: {d}", suite.name())),
            Err(e) => {
                ok = false;
                said.push(format!("{}: {e}", suite.name()));
            }
        }
    }
    Some((ok, said.join("; ")))
}

/// `openssl s_server` with the test chain (tools/m16) on a free port,
/// serving [`SECURE`] as `/index.html`, speaking only `suite`.
fn tls_server(suite: &str) -> Option<(std::process::Child, u16)> {
    let openssl = openssl()?;
    let www = root().join("build").join("m16-www");
    std::fs::create_dir_all(&www).ok()?;
    std::fs::write(www.join("index.html"), SECURE).ok()?;
    let port = TcpListener::bind("127.0.0.1:0")
        .ok()?
        .local_addr()
        .ok()?
        .port();
    let dir = root().join("tools").join("m16");
    let child = std::process::Command::new(openssl)
        .current_dir(&www)
        .args(["s_server", "-quiet", "-WWW", "-tls1_3"])
        .args(["-ciphersuites", suite])
        .arg("-accept")
        .arg(format!("127.0.0.1:{port}"))
        .arg("-cert")
        .arg(dir.join("test-tls-leaf.pem"))
        .arg("-cert_chain")
        .arg(dir.join("test-tls-chain.pem"))
        .arg("-key")
        .arg(dir.join("test-tls.key"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    Some((child, port))
}

pub(super) fn keep_png(ppm: &Path, name: &str) {
    if let Some(rgb) = std::fs::read(ppm)
        .ok()
        .and_then(|b| Rgb::parse_ppm(&b).ok())
    {
        let _ = rgb.save_png(&root().join("build").join(format!("{name}.png")));
    }
}

const INSTALL: &str = "vros install edit files tools view web --from /media/stick/repo";
const COPY: &str = "vros copy /media/stick/pic.png /volume/home/pic.png";
/// What is typed in the terminal, and the line the shell logs for it.
const TERM: [&str; 9] = [
    "ls -l",
    "cat hello.txt",
    "grep -n main hello.txt",
    "mkdir notes",
    "mkdir certs",
    "cp hello.txt notes",
    "find -name *.txt",
    "wc hello.txt",
    "date",
];

pub fn run() -> Result<()> {
    let image = build::image(build::Kind::M14, None)?;
    println!("M16 image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("m16-volume.img");
    let stick = build_dir.join("m16-stick.img");
    volume::mkfs(&disk, Some(96))?;
    let files = repository()?;
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 64, b"STICK      ", &refs)?;
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb {
        stick: Some(stick.clone()),
    }));
    let port = web_server()?;
    let suites = host_suites();
    let mut tls = tls_server(BOOT_SUITE);
    let result = scenario(&image, port, tls.as_ref().map(|t| t.1), suites);
    if let Some((child, _)) = tls.as_mut() {
        let _ = child.kill();
    }
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    let (report, ok) = result?;
    print_report("m16-report.txt", &report, ok);
    if ok {
        println!("M16 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M16 checks FAILED (reports in build/)".into())
    }
}

fn scenario(
    image: &build::Image,
    port: u16,
    tls: Option<u16>,
    suites: Option<(bool, String)>,
) -> Result<(String, bool)> {
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec!["sleep:500".into(), plug_stick()],
    )];
    let mut first = line_steps(INSTALL);
    first[0].0 = has("fs: FAT32 on usb-storage");
    steps.extend(first);
    steps.extend(line_steps("vros approve"));
    // edit: a window from Command; once Command is closed the window
    // has the keys.
    let mut run = line_steps("vros run edit");
    run.pop();
    steps.extend(run);
    let (edit_ppm, edit_dump) = dump("m16-edit");
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:2000".into()];
        k.extend(typed("i"));
        k.extend(typed("hello from vros"));
        k.push(super::qmp_keys(&["ret"], 40));
        k.extend(typed("fn main() {}"));
        k.push(super::qmp_keys(&["esc"], 40));
        k.push("sleep:300".into());
        k.extend(command(":w hello.txt"));
        k
    }));
    steps.push((has("edit: wrote hello.txt"), {
        let mut k = vec!["sleep:800".into(), edit_dump.clone()];
        k.extend(command(":q"));
        k
    }));
    steps.push((has("edit: quit"), {
        let mut k = vec!["sleep:500".into()];
        k.extend(open_command());
        k
    }));
    // A picture into the home directory, then the tools in a terminal.
    steps.extend(line_steps(COPY));
    let mut run = line_steps("vros run term");
    run.pop();
    steps.extend(run);
    let mut wait: Box<dyn Fn(&str) -> bool> = settled("command closed");
    for (i, t) in TERM.iter().enumerate() {
        let mut k = vec![if i == 0 { "sleep:2000" } else { "sleep:300" }.to_string()];
        k.extend(command(t));
        steps.push((wait, k));
        wait = answered_exec(t);
    }
    let (term_ppm, term_dump) = dump("m16-term");
    steps.push((wait, {
        let mut k = vec!["sleep:800".into(), term_dump];
        k.extend(open_command());
        k
    }));
    // files: a new folder, then hello.txt opens in edit.
    let mut run = line_steps("vros run files");
    run.pop();
    steps.extend(run);
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:2000".into()];
        k.extend(typed("n"));
        k.extend(command("docs"));
        k
    }));
    let (files_ppm, files_dump) = dump("m16-files");
    steps.push((has("files: made folder docs"), {
        // certs/ docs/ notes/ hello.txt pic.png, on the new docs/:
        // hello.txt is two down.
        let mut k = vec!["sleep:500".into()];
        k.extend(typed("jj"));
        k.push("sleep:500".into());
        k.push(files_dump);
        k.push(super::qmp_keys(&["ret"], 40));
        k
    }));
    steps.push((has("edit: opened /hello.txt"), {
        let mut k = vec!["sleep:1500".into()];
        k.extend(open_command());
        k
    }));
    // view: the picture (the logged line gains `--task 1`, so wait for
    // view itself).
    let (view_ppm, view_dump) = dump("m16-view");
    steps.push((
        settled("command open \"\""),
        command("vros run view -- /pic.png"),
    ));
    steps.push((
        has("view: started"),
        vec!["sleep:1500".into(), super::qmp_keys(&["esc"], 40)],
    ));
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:2500".into(), view_dump, "sleep:500".into()];
        k.extend(open_command());
        k
    }));
    // The test root into certs/ for web.
    steps.extend(line_steps(COPY_ROOT));
    // web: a page from the host, a link by its letters, back, HTTPS.
    let site = format!("http://10.0.2.2:{port}");
    let secure = tls.map(|p| format!("https://10.0.2.2:{p}/index.html"));
    let (web_ppm, web_dump) = dump("m16-web");
    let (web2_ppm, web2_dump) = dump("m16-web2");
    steps.push((
        settled("command open \"\""),
        command(&format!("vros run web -- {site}/")),
    ));
    steps.push((
        has(&format!("web: loaded {site}/ (")),
        vec!["sleep:1000".into(), super::qmp_keys(&["esc"], 40)],
    ));
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:2000".into(), web_dump];
        k.extend(typed("f"));
        k.push("sleep:500".into());
        k.push(web2_dump);
        k.extend(typed("a"));
        k
    }));
    steps.push((has(&format!("web: loaded {site}/page2.html (")), {
        let mut k = vec!["sleep:1000".into()];
        k.extend(typed("H"));
        k
    }));
    let (web3_ppm, web3_dump) = dump("m16-web-https");
    let internet = std::env::var_os("VROS_M16_INTERNET").is_some();
    let mut real_ppm = None;
    match &secure {
        Some(url) => {
            steps.push((has(&format!("web: back to {site}/")), {
                let mut k = vec!["sleep:1500".into()];
                k.extend(typed("o"));
                k.extend(typed(url));
                k.push(super::qmp_keys(&["ret"], 40));
                k
            }));
            if internet {
                // A real site over the internet, checked against the
                // built-in roots (CI: VROS_M16_INTERNET=1).
                steps.push((has(&format!("web: loaded {url} (")), {
                    let mut k = vec!["sleep:1500".into(), web3_dump];
                    k.extend(typed("o"));
                    k.extend(typed(REAL_SITE));
                    k.push(super::qmp_keys(&["ret"], 40));
                    k
                }));
                let (web4_ppm, web4_dump) = dump("m16-web-internet");
                real_ppm = Some(web4_ppm);
                let at = format!("{REAL_SITE}/");
                steps.push((
                    Box::new(move |l: &str| {
                        l.contains(&format!("web: loaded {at} ("))
                            || l.contains(&format!("web: {at}:"))
                    }),
                    {
                        let mut k = vec!["sleep:2000".into(), web4_dump];
                        k.extend(open_command());
                        k
                    },
                ));
            } else {
                steps.push((has(&format!("web: loaded {url} (")), {
                    let mut k = vec!["sleep:1500".into(), web3_dump];
                    k.extend(open_command());
                    k
                }));
            }
        }
        None => steps.push((has(&format!("web: back to {site}/")), {
            let mut k = vec!["sleep:500".into()];
            k.extend(open_command());
            k
        })),
    }
    steps.push((settled("command open \"\""), quit()));
    let (s, at, n) = drive(image, steps, 300)?;
    for (ppm, name) in [
        (&edit_ppm, "m16-edit"),
        (&term_ppm, "m16-term"),
        (&files_ppm, "m16-files"),
        (&view_ppm, "m16-view"),
        (&web_ppm, "m16-web"),
        (&web2_ppm, "m16-web-hints"),
        (&web3_ppm, "m16-web-https"),
    ] {
        keep_png(ppm, name);
    }
    if let Some(p) = &real_ppm {
        keep_png(p, "m16-web-internet");
    }
    let mut checks = Vec::new();
    let install = answer(&s, INSTALL);
    checks.push(Check {
        name: "the M16 packages install from the signed USB repository",
        ok: ["edit 1.1.0", "files 1.1.0", "tools 1.0.0", "view 1.1.0"]
            .iter()
            .all(|p| install.contains(&format!("+ {p}"))),
        detail: install,
    });
    let approve = answer(&s, "vros approve");
    checks.push(Check {
        name: "approved (display, home, control, network)",
        ok: approve.contains("generation 1 is current"),
        detail: approve,
    });
    let apps = lines(&s, "shell: apps from the store").join(" / ");
    checks.push(Check {
        name: "Command offers the installed apps with a window",
        ok: ["edit", "files", "view"].iter().all(|a| apps.contains(a)) && !apps.contains(" ls"),
        detail: apps,
    });
    let started = lines(&s, "shell: started edit").join(" / ");
    checks.push(Check {
        name: "vros run edit opens it in a window, from the store",
        ok: started.contains("as window"),
        detail: started,
    });
    let wrote = lines(&s, "edit: wrote").join(" / ");
    checks.push(Check {
        name: "edit takes text in insert mode and writes it with :w (2 lines, 29 bytes)",
        ok: wrote.contains("edit: wrote hello.txt (29 bytes)"),
        detail: wrote,
    });
    checks.push(Check {
        name: "edit quits with :q",
        ok: !lines(&s, "edit: quit").is_empty(),
        detail: String::new(),
    });
    let t = |l: &str| answer(&s, &format!("vros exec {l}"));
    let ls = t("ls -l");
    checks.push(Check {
        name: "ls -l in a terminal lists the home directory",
        ok: ls.contains("29  hello.txt") && ls.contains("pic.png"),
        detail: ls,
    });
    let cat = t("cat hello.txt");
    checks.push(Check {
        name: "cat prints the file edit wrote",
        ok: cat.contains("hello from vros | fn main() {}"),
        detail: cat,
    });
    let grep = t("grep -n main hello.txt");
    checks.push(Check {
        name: "grep -n finds the line",
        ok: grep.contains("2:fn main() {}"),
        detail: grep,
    });
    let made = [t("mkdir notes"), t("cp hello.txt notes")].join(" / ");
    checks.push(Check {
        name: "mkdir and cp into a folder",
        ok: made.contains("made notes") && made.contains("copied hello.txt to notes (29 bytes)"),
        detail: made,
    });
    let find = t("find -name *.txt");
    checks.push(Check {
        name: "find -name finds both copies",
        ok: find.contains("/hello.txt") && find.contains("/notes/hello.txt"),
        detail: find,
    });
    let wc = t("wc hello.txt");
    checks.push(Check {
        name: "wc counts 2 lines, 6 words, 29 bytes",
        ok: wc.contains("2       6        29 hello.txt"),
        detail: wc,
    });
    if internet {
        let real = lines(&s, &format!("web: loaded {REAL_SITE}/"))
            .into_iter()
            .chain(lines(&s, &format!("web: {REAL_SITE}/:")))
            .collect::<Vec<_>>()
            .join(" / ");
        checks.push(Check {
            name: "web reads a real site over HTTPS (Mozilla's roots, dates checked)",
            ok: real.contains("web: loaded") && !real.contains("not checked"),
            detail: real,
        });
    }
    let date = t("date");
    let host_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let near = (-600..=600).step_by(60).any(|off: i64| {
        let s = host_now + off;
        let (y, m, d) = civil(s.div_euclid(86_400));
        let t = s.rem_euclid(86_400);
        date.contains(&format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02}",
            t / 3600,
            t / 60 % 60
        ))
    });
    checks.push(Check {
        name: "date tells the time from the firmware clock (within 10 minutes of the host's)",
        ok: near,
        detail: date,
    });
    let files = lines(&s, "files: ").join(" / ");
    checks.push(Check {
        name: "files makes a folder and opens hello.txt in edit (vros run edit -- /hello.txt)",
        ok: files.contains("made folder docs")
            && files.contains("opened /hello.txt in edit")
            && !lines(&s, "edit: opened /hello.txt (2 lines)").is_empty(),
        detail: files,
    });
    let view = lines(&s, "view: ").join(" / ");
    checks.push(Check {
        name: "view shows the picture from the stick (640x400)",
        ok: view.contains("view: /pic.png 640x400"),
        detail: view,
    });
    let web = lines(&s, "web: ").join(" / ");
    let loaded = |page: &str| lines(&s, &format!("web: loaded {site}{page} (")).len();
    checks.push(Check {
        name: "web loads a page over HTTP from the host (title, 3 links)",
        ok: web.contains(&format!(
            "web: loaded {site}/ (title VROS test page, 3 links"
        )),
        detail: web.clone(),
    });
    checks.push(Check {
        name: "f a follows the first link; the redirect leads to a chunked page",
        ok: web.contains(&format!("web: following link 1 to {site}/moved"))
            && web.contains(&format!(
                "web: loaded {site}/page2.html (title Second page, 1 links"
            )),
        detail: String::new(),
    });
    checks.push(Check {
        name: "H goes back to the first page, which is still there (not read again)",
        ok: web.contains(&format!("web: back to {site}/")) && loaded("/") == 1,
        detail: format!("{} loads of /", loaded("/")),
    });
    if let Some((ok, detail)) = suites {
        checks.push(Check {
            name: "on the host, vros-tls reads a page from OpenSSL under each of its three cipher suites",
            ok,
            detail,
        });
    }
    checks.push(match &secure {
        Some(url) => Check {
            name: "web reads a page over HTTPS from a server that speaks only AES-256-GCM (TLS 1.3, chain checked against certs/)",
            ok: web.contains(&format!("web: loaded {url} (title Secure page"))
                && web.contains(&format!("web: 10.0.2.2 speaks {BOOT_SUITE}"))
                && !web.contains("not checked"),
            detail: format!(
                "{} / {}",
                lines(&s, "web: 10.0.2.2 speaks").join(" / "),
                lines(&s, "web: loaded https").join(" / ")
            ),
        },
        None => Check {
            name: "HTTPS: skipped, the host has no openssl for a test server",
            ok: true,
            detail: String::new(),
        },
    });
    checks.push(Check {
        name: "the boot reached every step",
        ok: at == n,
        detail: format!("{at} of {n} steps"),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("M16 everyday apps ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}

/// Year, month, day of a day count since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}
