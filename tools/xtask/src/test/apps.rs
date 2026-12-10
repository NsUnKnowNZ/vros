//! `cargo xtask test --apps`: the everyday apps as a person meets them
//! (docs/plans/apps-friendly.md). No stick, no install command.
//!
//! The volume carries the system's own packages in `system/bundled`, as
//! `cargo xtask run` leaves them. Two boots of it:
//!
//! 1. A virtio tablet. The store installs the five packages at its start
//!    (generation 1, nothing typed, nothing to approve); `web` opens a
//!    page from a server on the host; a click follows the link under the
//!    pointer; the wheel scrolls so the same click lands on the next
//!    link; a page with a picture, a table and a form: the picture comes
//!    over the connection the page came on, the form is filled by its
//!    hint letters and sent, the answer (gzip) shows what was typed and
//!    that the cookie set earlier came back; a link within the page.
//!    Then `vros remove view`.
//! 2. A USB tablet (the wheel through `usb-hid`). Nothing is installed
//!    again: `view` stays removed. The wheel and the click as before.
//!
//! Then a second volume, as a person had it before the apps came with
//! the system: older apps installed by hand from a stick (`--unsigned`,
//! approved). The bundle is written onto it and it starts again: the
//! store moves them to the system's own versions in one new generation.
//!
//! Screens are kept in `build/apps-*.png` (not compared).

use super::m13::{command, lines, open_command, quit, settled, typed};
use super::m14::{answer, drive, has, line_steps, plug_stick};
use super::m16::{dump, keep_png};
use super::{Check, Session, accel_label, print_report, session_report};
use crate::screen::Rgb;
use crate::{Result, build, package, qemu, root, volume};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

type Step = super::m13::Step;

/// Where the test clicks: the middle of the screen, a quarter down
/// (of 0-32767). Both big links of [`rich`] cover it in turn.
const CLICK: (u32, u32) = (16384, 7282);
/// Wheel notches between the two clicks: a notch moves the page three
/// lines of body text (66 pixels here); the first link is eleven
/// heading lines of 42, and six notches bring a line of the second
/// one under the pointer.
const NOTCHES: usize = 6;

/// A page whose first screen is one big link, with a second big link
/// below it and text after that.
fn rich() -> String {
    let big = |word: &str, to: &str| {
        format!(
            "<h1><a href=\"{to}\">{}</a></h1>",
            vec![word; 260].join(" ")
        )
    };
    let filler: String = (1..=60)
        .map(|i| format!("<p>Line {i} of the text below the two links.</p>"))
        .collect();
    format!(
        "<!doctype html><html><head><title>Rich page</title></head><body>{}{}{filler}</body></html>",
        big("ONE", "/one"),
        big("TWO", "/two"),
    )
}

/// A page with a picture, a table, a form and a link to its own end.
fn form_page() -> String {
    let filler: String = (1..=60).map(|i| format!("<p>Filler {i}.</p>")).collect();
    format!(
        "<!doctype html><html><head><title>Form page</title></head><body>\
         <h1>A form</h1>\
         <p><img src=\"/pic.png\" width=\"64\" height=\"40\" alt=\"A gradient\"> beside words.</p>\
         <table border=\"1\"><tr><th>Name</th><th>Size</th></tr>\
         <tr><td>pic.png</td><td>64 by 40</td></tr></table>\
         <form action=\"/echo\" method=\"get\"><p>\
         <input type=\"text\" name=\"q\" size=\"20\" placeholder=\"Say something\"> \
         <input type=\"hidden\" name=\"from\" value=\"form\"> \
         <input type=\"submit\" value=\"Send\"></p></form>\
         <p><a href=\"#end\">To the end</a></p>{filler}\
         <p id=\"end\">The end.</p></body></html>"
    )
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// `data` as gzip (stored, not squeezed: what matters is that `web`
/// undoes it).
fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 0xFF];
    let mut chunks = data.chunks(0xFFFF).peekable();
    if chunks.peek().is_none() {
        out.extend([1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(c) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        out.extend((c.len() as u16).to_le_bytes());
        out.extend((!(c.len() as u16)).to_le_bytes());
        out.extend(c);
    }
    out.extend(crc32(data).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}

/// What the server saw: (connection number, request target).
type Seen = Arc<Mutex<Vec<(usize, String)>>>;

/// Serves the test pages on a free port of 127.0.0.1, keeping
/// connections open; the port and what was asked for.
fn server(pic: Vec<u8>) -> Result<(u16, Seen)> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("cannot listen: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("{e}"))?.port();
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().flatten().enumerate() {
            let (log, pic) = (log.clone(), pic.clone());
            std::thread::spawn(move || {
                let Ok(read) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(read);
                let mut out = stream;
                loop {
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let (mut cookie, mut length) = (String::new(), 0usize);
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                        let lower = h.to_ascii_lowercase();
                        if let Some(v) = lower.strip_prefix("cookie:") {
                            cookie = v.trim().to_string();
                        } else if let Some(v) = lower.strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let target = first.split_whitespace().nth(1).unwrap_or("").to_string();
                    if let Ok(mut l) = log.lock() {
                        l.push((n, target.clone()));
                    }
                    let page = |title: &str| {
                        format!(
                            "<html><head><title>{title}</title></head><body><p>{title}.</p></body></html>"
                        )
                        .into_bytes()
                    };
                    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                    let (status, kind, extra, body): (&str, &str, String, Vec<u8>) = match path {
                        "/rich" => (
                            "200 OK",
                            "text/html",
                            "Set-Cookie: seen=yes; Path=/\r\n".into(),
                            rich().into_bytes(),
                        ),
                        "/form" => (
                            "200 OK",
                            "text/html",
                            String::new(),
                            form_page().into_bytes(),
                        ),
                        "/pic.png" => ("200 OK", "image/png", String::new(), pic.clone()),
                        "/one" => ("200 OK", "text/html", String::new(), page("Page one")),
                        "/two" => ("200 OK", "text/html", String::new(), page("Page two")),
                        "/echo" => {
                            let said = query
                                .split('&')
                                .find_map(|p| p.strip_prefix("q="))
                                .unwrap_or("nothing");
                            let hidden = query.contains("from=form");
                            let title = format!(
                                "Echo {said} hidden {} cookie {}",
                                if hidden { "sent" } else { "lost" },
                                if cookie.contains("seen=yes") {
                                    "back"
                                } else {
                                    "lost"
                                }
                            );
                            (
                                "200 OK",
                                "text/html",
                                "Content-Encoding: gzip\r\n".into(),
                                gzip(&page(&title)),
                            )
                        }
                        _ => ("404 Not Found", "text/plain", String::new(), Vec::new()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{extra}\r\n",
                        body.len()
                    );
                    if out.write_all(head.as_bytes()).is_err() || out.write_all(&body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    Ok((port, seen))
}

/// QMP: the tablet to [`CLICK`], then the left button down and up.
fn click() -> Vec<String> {
    vec![
        super::qmp_move(CLICK.0, CLICK.1),
        "sleep:300".into(),
        super::qmp_button(true),
        "sleep:80".into(),
        super::qmp_button(false),
    ]
}

/// QMP: the wheel `n` notches towards the user (the page moves up).
fn wheel(n: usize) -> Vec<String> {
    let event = |down: bool| {
        format!(
            "{{\"execute\":\"input-send-event\",\"arguments\":{{\"events\":[{{\"type\":\"btn\",\"data\":{{\"button\":\"wheel-down\",\"down\":{down}}}}}]}}}}"
        )
    };
    let mut out = vec![super::qmp_move(CLICK.0, CLICK.1), "sleep:300".into()];
    for _ in 0..n {
        out.extend([event(true), event(false), "sleep:150".into()]);
    }
    out
}

pub fn run() -> Result<()> {
    let image = build::image(build::Kind::M14, None)?;
    println!("apps image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("apps-volume.img");
    volume::mkfs(&disk, Some(128))?;
    let bundled = package::bundled()?;
    if !volume::bundle(&disk, &bundled)? {
        return Err("the bundle was not written to the new volume".into());
    }
    // Writing it again changes nothing.
    if volume::bundle(&disk, &bundled)? {
        return Err("the same bundle was written twice".into());
    }
    // A picture for the form page: a 64x40 gradient.
    let (w, h) = (64, 40);
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            data.extend([(x * 255 / w) as u8, (y * 255 / h) as u8, 160]);
        }
    }
    let pic = build_dir.join("apps-pic.png");
    Rgb {
        width: w,
        height: h,
        data,
    }
    .save_png(&pic)?;
    let pic = std::fs::read(&pic).map_err(|e| format!("{e}"))?;
    let (port, seen) = server(pic)?;
    qemu::set_disks(vec![disk]);
    qemu::set_usb(None);
    let first = first_boot(&image, port, &seen);
    // The second boot has USB input: the wheel through `usb-hid`.
    qemu::set_usb(Some(qemu::Usb { stick: None }));
    let result = first.and_then(|(report, ok)| {
        let (again, ok2) = second_boot(&image, port)?;
        Ok((format!("{report}\n{again}"), ok && ok2))
    });
    // A volume someone installed the apps on by hand, then the bundle.
    let result = result.and_then(|(report, ok)| {
        let (old, ok3) = hand_installed(&image, &bundled, port)?;
        Ok((format!("{report}\n{old}"), ok && ok3))
    });
    qemu::set_disks(Vec::new());
    qemu::set_usb(None);
    let (report, ok) = result?;
    print_report("apps-report.txt", &report, ok);
    if ok {
        println!("apps checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("apps checks FAILED (reports in build/)".into())
    }
}

/// Steps that open `web` on the rich page and leave it with the keys:
/// from Command open and empty to Command closed.
fn open_rich(site: &str) -> Vec<Step> {
    vec![
        (settled("command open"), {
            let mut k = vec!["sleep:800".into()];
            k.extend(command(&format!("vros run web -- {site}/rich")));
            k
        }),
        (
            has(&format!("web: loaded {site}/rich (")),
            vec!["sleep:1000".into(), super::qmp_keys(&["esc"], 40)],
        ),
    ]
}

fn first_boot(image: &build::Image, port: u16, seen: &Seen) -> Result<(String, bool)> {
    let site = format!("http://10.0.2.2:{port}");
    let (rich_ppm, rich_dump) = dump("apps-web-rich");
    let (scrolled_ppm, scrolled_dump) = dump("apps-web-scrolled");
    let (form_ppm, form_dump) = dump("apps-web-form");
    let (help_ppm, help_dump) = dump("apps-web-keys");
    let mut steps = open_rich(&site);
    // A click on the big link.
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:1500".into(), rich_dump];
        k.extend(click());
        k
    }));
    steps.push((has(&format!("web: loaded {site}/one (")), {
        let mut k = vec!["sleep:800".into()];
        k.extend(typed("H"));
        k
    }));
    // The wheel, then the same click: the second link is there now.
    steps.push((has(&format!("web: back to {site}/rich")), {
        let mut k = vec!["sleep:800".into()];
        k.extend(wheel(NOTCHES));
        k.push("sleep:800".into());
        k.push(scrolled_dump);
        k.extend(click());
        k
    }));
    // The form page, typed into the address field.
    steps.push((has(&format!("web: loaded {site}/two (")), {
        let mut k = vec!["sleep:800".into()];
        k.extend(typed("o"));
        k.extend(command(&format!("{site}/form")));
        k
    }));
    // Its picture is in; F1 shows the keys; then the form by its letters:
    // the text field is the first stop.
    steps.push((has(&format!("web: pictures of {site}/form: ")), {
        let mut k = vec![
            "sleep:800".into(),
            form_dump,
            super::qmp_keys(&["f1"], 40),
            "sleep:800".into(),
            help_dump,
            super::qmp_keys(&["esc"], 40),
            "sleep:400".into(),
        ];
        k.extend(typed("fa"));
        k.push("sleep:300".into());
        k.extend(command("hello"));
        k
    }));
    steps.push((has(&format!("web: loaded {site}/echo?")), {
        let mut k = vec!["sleep:800".into()];
        k.extend(typed("H"));
        k.push("sleep:800".into());
        // The link to the end is the third stop.
        k.extend(typed("fd"));
        k
    }));
    steps.push((has("web: went to #end"), {
        let mut k = vec!["sleep:500".into()];
        k.extend(open_command());
        k
    }));
    steps.extend(line_steps("vros remove view"));
    steps.push((settled("command open \"\""), quit()));
    let (s, at, n) = drive(image, steps, 300)?;
    for (ppm, name) in [
        (&rich_ppm, "apps-web-rich"),
        (&scrolled_ppm, "apps-web-scrolled"),
        (&form_ppm, "apps-web-form"),
        (&help_ppm, "apps-web-keys"),
    ] {
        keep_png(ppm, name);
    }
    let store = lines(&s, "store: ").join(" / ");
    let web = lines(&s, "web: ").join(" / ");
    let mut checks = Vec::new();
    checks.push(Check {
        name: "the store installs the system's own packages at its start (generation 1, no key press)",
        ok: store.contains("store: the system's own packages: + edit 1.1.0; + files 1.1.0; + tools 1.0.0; + view 1.1.0; + web 1.1.0")
            && store.contains("store: generation 1 is current")
            && !store.contains("approved by a key press")
            && !store.contains("(unsigned)"),
        detail: lines(&s, "store: the system's own")
            .first()
            .map_or_else(|| "no such line".to_string(), |l| l.to_string()),
    });
    let offered = lines(&s, "shell: apps from the store:");
    checks.push(Check {
        name: "the shell offers edit, files, view and web from the first start",
        ok: offered
            .first()
            .is_some_and(|l| l.contains("apps from the store: edit files view web")),
        detail: offered
            .first()
            .copied()
            .unwrap_or("no such line")
            .to_string(),
    });
    checks.push(Check {
        name: "web runs without an install or approve command",
        ok: web.contains(&format!(
            "web: loaded {site}/rich (title Rich page, 2 links"
        )) && !lines(&s, "shell: vros install").iter().any(|_| true)
            && !lines(&s, "shell: vros approve").iter().any(|_| true),
        detail: web.clone(),
    });
    checks.push(Check {
        name: "a click follows the link under the pointer (virtio tablet)",
        ok: web.contains(&format!("web: following link 1 to {site}/one"))
            && web.contains(&format!("web: loaded {site}/one (title Page one")),
        detail: String::new(),
    });
    checks.push(Check {
        name: "the wheel scrolls: the same click follows the second link",
        ok: web.contains(&format!("web: following link 2 to {site}/two"))
            && web.contains(&format!("web: loaded {site}/two (title Page two")),
        detail: String::new(),
    });
    checks.push(Check {
        name: "the form page's picture is fetched and shown",
        ok: web.contains(&format!("web: pictures of {site}/form: 1 shown, 0 not")),
        detail: lines(&s, "web: pictures of").join(" / "),
    });
    let asked = seen.lock().map(|l| l.clone()).unwrap_or_default();
    let conn = |path: &str| asked.iter().find(|a| a.1 == path).map(|a| a.0);
    checks.push(Check {
        name: "the picture comes over the connection the page came on",
        ok: conn("/form").is_some() && conn("/form") == conn("/pic.png"),
        detail: format!(
            "{} connection(s) for {} request(s); /form on {:?}, /pic.png on {:?}",
            asked.iter().map(|a| a.0).max().map_or(0, |m| m + 1),
            asked.len(),
            conn("/form"),
            conn("/pic.png")
        ),
    });
    checks.push(Check {
        name: "the form is filled and sent; the gzip answer has the text, the hidden field and the cookie",
        ok: web.contains(&format!("web: sending a form to {site}/echo"))
            && web.contains("(title Echo hello hidden sent cookie back,"),
        detail: lines(&s, "web: loaded")
            .iter()
            .find(|l| l.contains("/echo"))
            .copied()
            .unwrap_or("no echo page")
            .to_string(),
    });
    checks.push(Check {
        name: "back shows the form page again and a link within it goes to its end",
        ok: web.contains(&format!("web: back to {site}/form")) && web.contains("web: went to #end"),
        detail: String::new(),
    });
    let removed = answer(&s, "vros remove view");
    checks.push(Check {
        name: "vros remove view takes a bundled app out (generation 2)",
        ok: removed.contains("- view 1.1.0") && removed.contains("generation 2 is current"),
        detail: removed,
    });
    checks.push(Check {
        name: "the first boot reached every step",
        ok: at == n,
        detail: format!("{at} of {n} steps"),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("apps, first boot: virtio tablet ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}

fn second_boot(image: &build::Image, port: u16) -> Result<(String, bool)> {
    let site = format!("http://10.0.2.2:{port}");
    let mut steps = open_rich(&site);
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:1500".into()];
        k.extend(wheel(NOTCHES));
        k.push("sleep:800".into());
        k.extend(click());
        k
    }));
    steps.push((has(&format!("web: loaded {site}/two (")), {
        let mut k = vec!["sleep:500".into()];
        k.extend(open_command());
        k
    }));
    steps.push((settled("command open \"\""), quit()));
    let (s, at, n): (Session, usize, usize) = drive(image, steps, 300)?;
    let store = lines(&s, "store: ").join(" / ");
    let web = lines(&s, "web: ").join(" / ");
    let offered = lines(&s, "shell: apps from the store:");
    let checks = vec![
        Check {
            name: "second start: nothing is installed again; view stays removed",
            ok: !store.contains("the system's own packages")
                && store.contains("store: generation 2 is current")
                && offered
                    .first()
                    .is_some_and(|l| l.contains("apps from the store: edit files web")),
            detail: offered
                .first()
                .copied()
                .unwrap_or("no apps line")
                .to_string(),
        },
        Check {
            name: "the wheel and the click work with a USB tablet",
            ok: web.contains(&format!("web: following link 2 to {site}/two")),
            detail: web,
        },
        Check {
            name: "the second boot reached every step",
            ok: at == n,
            detail: format!("{at} of {n} steps"),
        },
    ];
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("apps, second boot: USB tablet ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}

/// A volume as it was before the apps came with the system: the four
/// window apps in an older version and `tools`, installed by hand from a
/// stick (`--unsigned`, approved with a key press). The system's own
/// packages are then put on it, as the next `cargo xtask run` does, and
/// it is started again.
fn hand_installed(
    image: &build::Image,
    bundled: &[(String, Vec<u8>)],
    port: u16,
) -> Result<(String, bool)> {
    const ALL: &str =
        "vros install edit files tools view web hello --from /media/stick/repo --unsigned";
    let build_dir = root().join("build");
    let disk = build_dir.join("apps-old-volume.img");
    let stick = build_dir.join("apps-old-stick.img");
    volume::mkfs(&disk, Some(128))?;
    let out = build_dir.join("apps-old");
    let _ = std::fs::remove_dir_all(&out);
    let mut files = Vec::new();
    // `hello` is not one of the system's own: it has to stay as it is.
    for p in package::APPS.into_iter().chain(["hello"]) {
        let built = package::build_in(&Path::new("packages").join(p), &out, &|t: &str| {
            t.replace("version = \"1.1.0\"", "version = \"1.0.0\"")
        })?;
        if built.version != "1.0.0" {
            return Err(format!("{p}: the older package is {}", built.version));
        }
        let name = built
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let data = std::fs::read(&built.path)
            .map_err(|e| format!("cannot read {}: {e}", built.path.display()))?;
        files.push((format!("repo/{name}"), data));
    }
    let refs: Vec<(&str, Vec<u8>)> = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    volume::fat_media(&stick, 64, b"STICK      ", &refs)?;
    qemu::set_disks(vec![disk.clone()]);
    qemu::set_usb(Some(qemu::Usb { stick: Some(stick) }));
    let mut steps: Vec<Step> = vec![(
        settled("command open"),
        vec!["sleep:500".into(), plug_stick()],
    )];
    let mut first = line_steps(ALL);
    first[0].0 = has("fs: FAT32 on usb-storage");
    steps.extend(first);
    steps.extend(line_steps("vros approve"));
    steps.push((settled("command open \"\""), quit()));
    let (s, at, n) = drive(image, steps, 900)?;
    let approved = answer(&s, "vros approve");
    let checks = vec![
        Check {
            name: "by hand: the older apps are installed from a stick and approved (generation 1)",
            ok: approved.contains("generation 1 is current")
                && answer(&s, ALL).contains("edit 1.0.0 (unsigned)"),
            detail: approved,
        },
        Check {
            name: "the by-hand boot reached every step",
            ok: at == n,
            detail: format!("{at} of {n} steps"),
        },
    ];
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("apps, by hand: older apps from a stick ({})", accel_label()),
        &s,
        &checks,
    );
    // The next `cargo xtask run`: the bundle goes onto that volume.
    if !volume::bundle(&disk, bundled)? {
        return Err("the bundle was not written to the volume with apps on it".into());
    }
    qemu::set_usb(None);
    let site = format!("http://10.0.2.2:{port}");
    let mut steps = open_rich(&site);
    steps.push((settled("command closed"), {
        let mut k = vec!["sleep:800".into()];
        k.extend(open_command());
        k
    }));
    steps.extend(line_steps("vros generations"));
    steps.push((settled("command open \"\""), quit()));
    let (s, at, n) = drive(image, steps, 300)?;
    let store = lines(&s, "store: ").join(" / ");
    let moved = lines(&s, "store: the system's own");
    let offered = lines(&s, "shell: apps from the store:");
    let list = answer(&s, "vros generations");
    let now = list
        .split('|')
        .map(str::trim)
        .find(|l| l.starts_with("2 ") && l.contains("current"))
        .unwrap_or("no generation 2")
        .to_string();
    let checks = vec![
        Check {
            name: "the store moves hand-installed older apps to the system's own (generation 2, no key press)",
            ok: ["edit", "files", "view", "web"].iter().all(|a| {
                moved
                    .first()
                    .is_some_and(|l| l.contains(&format!("~ {a} 1.0.0 -> 1.1.0")))
            }) && moved
                .first()
                .is_some_and(|l| l.contains("= tools 1.0.0") && !l.contains("unsigned"))
                && store.contains("store: generation 2 is current")
                && !store.contains("approved by a key press"),
            detail: moved.first().copied().unwrap_or("no such line").to_string(),
        },
        Check {
            name: "the apps are offered and web runs with what it was allowed",
            ok: offered
                .first()
                .is_some_and(|l| l.contains("apps from the store: edit files view web"))
                && lines(&s, "web: ")
                    .iter()
                    .any(|l| l.contains(&format!("web: loaded {site}/rich (title Rich page"))),
            detail: offered
                .first()
                .copied()
                .unwrap_or("no apps line")
                .to_string(),
        },
        Check {
            name: "generation 2 has the five as the system's own; hello, installed by hand, is as it was",
            ok: ["edit@1.1.0 ", "files@1.1.0 ", "tools@1.0.0 ", "view@1.1.0 "]
                .iter()
                .all(|p| now.contains(p))
                && now.ends_with("web@1.1.0")
                && now.contains("hello@1.0.0(unsigned)"),
            detail: now,
        },
        Check {
            name: "the boot after the bundle reached every step",
            ok: at == n,
            detail: format!("{at} of {n} steps"),
        },
    ];
    let ok2 = checks.iter().all(|c| c.ok);
    let again = session_report(
        &format!(
            "apps, by hand: the same volume with the bundle ({})",
            accel_label()
        ),
        &s,
        &checks,
    );
    Ok((format!("{report}\n{again}"), ok && ok2))
}
