//! `cargo xtask test --browser [--bless]`: the browser's own engine
//! (docs/plans/browser.md, stage B1) on eleven pages (the last shows pictures of every kind the decoders of stage B2 read).
//!
//! The pages are in `tests/pages/`: written for this test after the
//! kinds of page people read (an article, a manual, a data table, an
//! encyclopedia entry, a link list built from tables, a form, lists,
//! type, boxes, a dark page), with their style sheets beside them. A
//! server on the host hands them out; `web` opens each in turn, and the
//! screen is compared with `tests/golden/b1-<page>.png`. Only the page
//! counts: the rows above it (the window's title and toolbar, which
//! show live numbers) and below it (the status line) are blanked.

use super::m13::{command, lines, open_command, quit, settled, typed};
use super::m14::{drive, has};
use super::m16::dump;
use super::{Check, accel_label, golden, print_report, session_report};
use crate::screen::Rgb;
use crate::{Result, build, package, qemu, root, volume};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;

type Step = super::m13::Step;

/// The pages, in the order they are opened.
const PAGES: [&str; 11] = [
    "01-article",
    "02-docs",
    "03-table",
    "04-wiki",
    "05-links",
    "06-form",
    "07-lists",
    "08-type",
    "09-boxes",
    "10-dark",
    "11-pictures",
];

/// Rows of the screen above and below the page, at the test's screen
/// (1920 by 1080, scale 1) with `web` as the only window.
const ABOVE: usize = 72;
const BELOW: usize = 38;

fn pages_dir() -> PathBuf {
    root().join("tests").join("pages")
}

fn pictures_dir() -> PathBuf {
    root()
        .join("shared")
        .join("codec")
        .join("tests")
        .join("data")
}

/// Hands out the files of `tests/pages/` and `/pic.png` on a free port
/// of 127.0.0.1; the port.
fn server(pic: Vec<u8>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("cannot listen: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("{e}"))?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let pic = pic.clone();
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
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                    }
                    let target = first.split_whitespace().nth(1).unwrap_or("");
                    let name = target.trim_start_matches('/');
                    let plain = !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
                    let body = if name == "pic.png" {
                        Some(pic.clone())
                    } else if plain {
                        // A page's own files, or one of the pictures the
                        // decoders' tests read (page 11 shows those).
                        std::fs::read(pages_dir().join(name))
                            .or_else(|_| std::fs::read(pictures_dir().join(name)))
                            .ok()
                    } else {
                        None
                    };
                    let kind = match name.rsplit('.').next() {
                        Some("html") => "text/html; charset=utf-8",
                        Some("css") => "text/css",
                        Some("png") => "image/png",
                        Some("jpg") => "image/jpeg",
                        _ => "text/plain",
                    };
                    let (status, body) = match body {
                        Some(b) => ("200 OK", b),
                        None => ("404 Not Found", Vec::new()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    if out.write_all(head.as_bytes()).is_err() || out.write_all(&body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    Ok(port)
}

pub fn run(bless: bool) -> Result<()> {
    let image = build::image(build::Kind::M14, None)?;
    println!("browser image: {}", image.summary());
    let build_dir = root().join("build");
    let disk = build_dir.join("browser-volume.img");
    volume::mkfs(&disk, Some(128))?;
    if !volume::bundle(&disk, &package::bundled()?)? {
        return Err("the bundle was not written to the new volume".into());
    }
    // The picture two of the pages show: a 320x200 gradient.
    let (w, h) = (320, 200);
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            data.extend([(x * 255 / w) as u8, 120, (y * 255 / h) as u8]);
        }
    }
    let pic = build_dir.join("browser-pic.png");
    Rgb {
        width: w,
        height: h,
        data,
    }
    .save_png(&pic)?;
    let port = server(std::fs::read(&pic).map_err(|e| format!("{e}"))?)?;
    qemu::set_disks(vec![disk]);
    qemu::set_usb(None);
    let result = pages(&image, port, bless);
    qemu::set_disks(Vec::new());
    let (report, ok) = result?;
    print_report("browser-report.txt", &report, ok);
    if ok {
        println!("browser checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("browser checks FAILED (reports in build/)".into())
    }
}

fn pages(image: &build::Image, port: u16, bless: bool) -> Result<(String, bool)> {
    let site = format!("http://10.0.2.2:{port}");
    let url = |page: &str| format!("{site}/{page}.html");
    let shots: Vec<(PathBuf, String)> = PAGES.iter().map(|p| dump(&format!("b1-{p}"))).collect();
    let mut steps: Vec<Step> = vec![
        (settled("command open"), {
            let mut k = vec!["sleep:800".into()];
            k.extend(command(&format!("vros run web -- {}", url(PAGES[0]))));
            k
        }),
        (
            has(&format!("web: loaded {} (", url(PAGES[0]))),
            vec!["sleep:1000".into(), super::qmp_keys(&["esc"], 40)],
        ),
    ];
    // Each page is looked at once its pictures have had time to come,
    // then the next address is typed.
    for (i, shot) in shots.iter().enumerate() {
        let wait: Box<dyn Fn(&str) -> bool> = if i == 0 {
            settled("command closed")
        } else {
            has(&format!("web: loaded {} (", url(PAGES[i])))
        };
        let mut k = vec!["sleep:3000".into(), shot.1.clone(), "sleep:300".into()];
        match PAGES.get(i + 1) {
            Some(next) => {
                k.extend(typed("o"));
                k.extend(typed(&url(next)));
                k.push(super::qmp_keys(&["ret"], 40));
            }
            None => k.extend(open_command()),
        }
        steps.push((wait, k));
    }
    steps.push((settled("command open \"\""), quit()));
    let (s, at, n) = drive(image, steps, 400)?;

    let web = lines(&s, "web: ").join(" / ");
    let mut checks = Vec::new();
    for (page, shot) in PAGES.iter().zip(&shots) {
        let name = format!("b1-{page}");
        let regions = match std::fs::read(&shot.0)
            .map_err(|e| e.to_string())
            .and_then(|b| Rgb::parse_ppm(&b))
        {
            Ok(screen) => vec![
                (0, 0, screen.width, ABOVE),
                (0, screen.height.saturating_sub(BELOW), screen.width, BELOW),
            ],
            Err(_) => Vec::new(),
        };
        let (ok, detail) = golden(&name, &shot.0, &regions, bless)?;
        checks.push(Check {
            name: Box::leak(format!("{page}.html looks like its golden screen").into_boxed_str()),
            ok,
            detail,
        });
    }
    checks.push(Check {
        name: "a linked style sheet is fetched and read (site.css)",
        ok: lines(&s, "web: 1 style sheets, ")
            .iter()
            .any(|l| !l.contains(" 0 rules")),
        detail: lines(&s, "web: 1 style sheets, ").join(" / "),
    });
    checks.push(Check {
        name: "a style sheet brought in with @import comes before the one that asks for it",
        ok: web.contains("web: 3 style sheets, "),
        detail: lines(&s, "web: 3 style sheets, ").join(" / "),
    });
    let laid = lines(&s, "web: laid out ");
    let slowest = laid
        .iter()
        .map(|l| {
            // "... styles N ms, layout M ms": both count.
            l.split(" ms")
                .filter_map(|part| part.rsplit(' ').next()?.parse::<u64>().ok())
                .sum::<u64>()
        })
        .max()
        .unwrap_or(0);
    checks.push(Check {
        name: "every page is laid out (styles and layout, reported)",
        ok: laid.len() >= PAGES.len(),
        detail: format!(
            "{} layouts, the slowest {slowest} ms ({})",
            laid.len(),
            accel_label()
        ),
    });
    checks.push(Check {
        name: "the boot reached every step",
        ok: at == n,
        detail: format!("{at} of {n} steps"),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!("browser, eleven pages ({})", accel_label()),
        &s,
        &checks,
    );
    Ok((report, ok))
}
