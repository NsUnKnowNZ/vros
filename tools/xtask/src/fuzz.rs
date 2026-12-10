//! `cargo xtask fuzz [TARGET...] [--seconds N] [--seed S]` and `cargo xtask
//! fuzz --replay FILE` (docs/plans/M18.md §3): broken input for the
//! readers that take bytes from outside the machine: HTML and HTTP, TLS
//! and certificates, FAT, VRFS, packages. Each reader may refuse its
//! input; it must not panic, run out of stack, take longer than
//! [`CASE_LIMIT`] or ask for more memory than a reader should.
//!
//! No coverage feedback and no outside tool (roadmap decision R11): inputs
//! come from a seed, as valid samples with a few changes or as plain
//! random bytes. Each target runs in a child process, so a crash that
//! cannot be caught (stack overflow, failed allocation) is seen by the
//! parent, which runs the same seed again slowly, writing every input to
//! `build/fuzz/` first: the last one written is the one that crashed.

use crate::{Result, root};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Longest one input may take (debug build, shared CI machine).
const CASE_LIMIT: Duration = Duration::from_secs(5);
/// Longest input made.
const INPUT_MAX: usize = 256 << 10;
/// Memory a target's process may have (Unix: `ulimit -v`), in KiB.
const MEMORY_KIB: u64 = 2 << 20;
/// Stack of the thread the readers run on.
const STACK: usize = 1 << 20;

/// Inputs that got past a target's first check (an answer that parses, a
/// volume that mounts, a handshake that connects): how deep the run went.
static DEEP: AtomicU64 = AtomicU64::new(0);

fn deep() {
    DEEP.fetch_add(1, Ordering::Relaxed);
}

/// xorshift64*: the same numbers for the same seed on every machine.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    /// A generator that depends on every byte of `data` (FNV-1a).
    pub fn from_bytes(data: &[u8]) -> Rng {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in data {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
        Rng::new(h)
    }

    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number below `n` (0 when `n` is 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// One change to `v`.
fn change(rng: &mut Rng, v: &mut Vec<u8>, samples: &[Vec<u8>]) {
    let len = v.len();
    match rng.below(9) {
        0 if len > 0 => v[rng.below(len)] ^= 1 << rng.below(8),
        1 if len > 0 => v[rng.below(len)] = [0, 0xff, 0x7f, 0x80, b'<', b'"', b'\n'][rng.below(7)],
        2 if len > 0 => v.truncate(rng.below(len)),
        3 if len > 0 => {
            let at = rng.below(len);
            let n = 1 + rng.below((len - at).min(64));
            v.drain(at..at + n);
        }
        4 if len > 0 && len < INPUT_MAX => {
            // A piece repeated: deep nesting, long runs.
            let at = rng.below(len);
            let n = 1 + rng.below((len - at).min(32));
            let piece = v[at..at + n].to_vec();
            let most = [2, 16, 300, 4000][rng.below(4)];
            let times = 1 + rng.below(most);
            let all: Vec<u8> = piece
                .iter()
                .copied()
                .cycle()
                .take((n * times).min(INPUT_MAX - len))
                .collect();
            v.splice(at..at, all);
        }
        5 if !samples.is_empty() => {
            let other = &samples[rng.below(samples.len())];
            if !other.is_empty() {
                let from = rng.below(other.len());
                let n = 1 + rng.below((other.len() - from).min(256));
                let at = rng.below(len + 1);
                v.splice(at..at, other[from..from + n].iter().copied());
            }
        }
        6 if len >= 4 => {
            // A length or count field at an extreme, either byte order.
            let at = rng.below(len - 3);
            let value = [
                0u32,
                1,
                0x7fff_ffff,
                0x8000_0000,
                0xffff_ffff,
                0xffff,
                0x1_0000,
            ][rng.below(7)];
            let bytes = if rng.chance(2) {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            let n = [2, 3, 4][rng.below(3)];
            let part = if rng.chance(2) {
                &bytes[..n]
            } else {
                &bytes[4 - n..]
            };
            v[at..at + n].copy_from_slice(part);
        }
        7 => {
            let at = rng.below(len + 1);
            let n = 1 + rng.below(16);
            let more = rng.bytes(n);
            v.splice(at..at, more);
        }
        _ if len > 1 => {
            let (a, b) = (rng.below(len), rng.below(len));
            v.swap(a, b);
        }
        _ => v.push(rng.next() as u8),
    }
    v.truncate(INPUT_MAX);
}

/// The next input: mostly a sample with one to four changes.
fn input(rng: &mut Rng, samples: &[Vec<u8>]) -> Vec<u8> {
    if samples.is_empty() || rng.chance(12) {
        let most = [8, 64, 600, 5000][rng.below(4)];
        let n = rng.below(most);
        return rng.bytes(n);
    }
    let mut v = samples[rng.below(samples.len())].clone();
    for _ in 0..1 + rng.below(4) {
        change(rng, &mut v, samples);
    }
    v
}

struct Target {
    name: &'static str,
    about: &'static str,
    samples: fn() -> Vec<Vec<u8>>,
    run: fn(&[u8]),
}

const TARGETS: &[Target] = &[
    Target {
        name: "html",
        about: "vros-html: pages, HTTP answers, addresses",
        samples: html_samples,
        run: html,
    },
    Target {
        name: "codec",
        about: "vros-codec: PNG and JPEG pictures, gzip, zlib and bare deflate data",
        samples: codec_samples,
        run: codec,
    },
    Target {
        name: "vp9",
        about: "vros-vp9: frames and superframes of VP9 video",
        samples: vp9_samples,
        run: vp9,
    },
    Target {
        name: "webm",
        about: "vros-media: WebM files, pushed to the reader in pieces",
        samples: webm_samples,
        run: webm,
    },
    Target {
        name: "tls",
        about: "vros-tls: certificates, chains, the client against a server that sends changed messages",
        samples: tls_samples,
        run: tls,
    },
    Target {
        name: "fat",
        about: "vros-fat: a FAT32 stick with changed bytes, read and written",
        samples: patch_samples,
        run: fat,
    },
    Target {
        name: "vrfs",
        about: "vros-vrfs: a volume with changed bytes; the decoders behind the checksums",
        samples: patch_samples,
        run: vrfs,
    },
    Target {
        name: "pkg",
        about: "vros-pkg and vros-archive: package files, index, lock, system.toml",
        samples: pkg_samples,
        run: pkg,
    },
];

// ---------------------------------------------------------------- html

const PAGE: &str = "<!doctype html><html><head><title>Test &amp; page</title><style>p{color:red}</style></head>\
<body><h1>Heading</h1><p>Some <b>bold <i>and italic</i></b> text with a <a href=\"/next?a=1&amp;b=2#frag\">link</a>.</p>\
<ul><li>one<li>two<ul><li>nested</ul></ul><pre>  kept\n   as is</pre><!-- a comment -->\
<table><tr><td>cell</td><td>&#x263a; &#9731; &nbsp;</td></tr></table><img src=x alt='picture'>\
<script>if (a < b) { document.write('</p>'); }</script><br/><blockquote>quoted</blockquote></body></html>";

fn html_samples() -> Vec<Vec<u8>> {
    let answers: [&[u8]; 4] = [
        b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 12\r\n\r\n<p>hello</p>",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n<p>ab\r\n6;x=y\r\ncd</p>\r\n0\r\nTrailer: 1\r\n\r\n",
        b"HTTP/1.1 302 Found\r\nLocation: /moved/page2.html\r\nContent-Length: 0\r\n\r\n",
        b"HTTP/1.0 404 Not Found\r\nServer: test\r\n\r\nnothing here",
    ];
    let mut v: Vec<Vec<u8>> = answers.iter().map(|a| a.to_vec()).collect();
    v.push(PAGE.as_bytes().to_vec());
    v.push(b"http://user@example.com:8080/a/b/../c/./d.html?q=1#top\n../../x/y?z#w".to_vec());
    v.push(b"https://[::1]/\n//other.test/path".to_vec());
    v
}

fn html(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let doc = vros_html::parse(&text);
    lay_out(&doc, &text);
    let _ = vros_html::tokens(&text);
    if let Ok(r) = vros_html::http::parse(data) {
        deep();
        let _ = r.redirect().map(str::len);
        let body = r.text();
        let _ = vros_html::parse(&body);
    }
    let mut lines = text.lines();
    if let Some(u) = lines.next().and_then(vros_html::url::Url::parse) {
        let _ = u.to_string();
        for link in lines.take(4) {
            if let Some(j) = u.join(link) {
                // What an address prints as reads back as an address.
                assert!(
                    vros_html::url::Url::parse(&j.to_string()).is_some(),
                    "{j} does not read back"
                );
            }
        }
    }
}

// ----------------------------------------------------------------- vp9

/// The clips the crate's own tests decode, as IVF files.
fn vp9_samples() -> Vec<Vec<u8>> {
    let dir = root().join("shared/vp9/tests/data");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|d| d.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    names.sort();
    names
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "ivf"))
        .filter_map(|p| std::fs::read(p).ok())
        .filter(|d| d.len() < 40_000)
        .collect()
}

/// Most samples a fuzzed picture may have.
const VP9_MAX: usize = 1 << 18;

fn vp9(data: &[u8]) {
    // An IVF file's chunks one after the other, as a player gives them;
    // anything else as one chunk.
    let chunks = vros_vp9::ivf::chunks(data).unwrap_or_else(|| vec![data]);
    let mut decoder = vros_vp9::Decoder::with_limit(VP9_MAX);
    let mut shown = Vec::new();
    let mut good = 0;
    for chunk in chunks.iter().take(40) {
        if decoder.decode(chunk, &mut shown).is_ok() {
            good += 1;
        }
        for picture in shown.drain(..) {
            assert!(picture.width * picture.height <= VP9_MAX);
            assert!(picture.planes[0].data.len() >= picture.width * picture.height);
        }
    }
    if good > 1 {
        deep();
    }
}

// ---------------------------------------------------------------- webm

/// The files the crate's own tests read.
fn webm_samples() -> Vec<Vec<u8>> {
    let dir = root().join("shared/media/tests/data");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|d| d.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    names.sort();
    names
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "webm"))
        .filter_map(|p| std::fs::read(p).ok())
        .collect()
}

/// Most bytes the fuzzed reader may hold of one element.
const WEBM_HELD: usize = 1 << 16;

fn webm(data: &[u8]) {
    use vros_media::webm::{Event, Reader};
    // The first byte says how large the pieces are.
    let piece = 1 + usize::from(data.first().copied().unwrap_or(0)) * 37;
    let mut reader = Reader::with_limit(WEBM_HELD);
    let (mut packets, mut bytes) = (0usize, 0usize);
    for part in data.chunks(piece) {
        reader.push(part);
        loop {
            match reader.pull() {
                Ok(Some(Event::Packet(packet))) => {
                    packets += 1;
                    bytes += packet.data.len();
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        // It holds one element's start and no more than it may.
        assert!(reader.held() <= WEBM_HELD + piece + 16);
        assert!(reader.position() <= data.len() as u64);
    }
    // No packet's data comes from nowhere.
    assert!(bytes <= data.len());
    if packets > 1 {
        deep();
    }
}

// --------------------------------------------------------------- codec

/// The pictures and packed streams the crate's own tests read.
fn codec_samples() -> Vec<Vec<u8>> {
    let dir = root().join("shared/codec/tests/data");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|d| d.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    names.sort();
    names
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e != "md" && e != "raw"))
        .filter_map(|p| std::fs::read(p).ok())
        .filter(|d| d.len() < 8000)
        .collect()
}

/// Most a fuzzed picture or stream may come out as: pixels, bytes.
const CODEC_MAX: usize = 1 << 20;

fn codec(data: &[u8]) {
    use vros_codec::inflate;
    // A PNG's parts each carry a CRC, which a changed byte breaks before
    // the decoder proper sees it: the CRCs are made right again first, so
    // the changes reach the inflater, the filters and the pixel code.
    let mended;
    let mut data = data;
    if data.starts_with(&[0x89, b'P', b'N', b'G']) && data.len() >= 8 {
        let mut out = data[..8].to_vec();
        let mut at = 8;
        while let Some(head) = data.get(at..at + 8) {
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let end = at.saturating_add(8).saturating_add(len).min(data.len());
            out.extend_from_slice(&((end - at - 8) as u32).to_be_bytes());
            out.extend_from_slice(&data[at + 4..end]);
            out.extend_from_slice(&inflate::crc32(0, &data[at + 4..end]).to_be_bytes());
            at = end.saturating_add(4);
        }
        mended = out;
        data = &mended;
    }
    if let Some(Ok(p)) = vros_codec::picture(data, CODEC_MAX as u64) {
        deep();
        assert_eq!(
            p.pixels.len() as u64,
            u64::from(p.width) * u64::from(p.height)
        );
        assert!(p.pixels.len() <= CODEC_MAX);
        assert!(!p.opaque || p.pixels.iter().all(|px| px >> 24 == 255));
    }
    for out in [
        inflate::gzip(data, CODEC_MAX),
        inflate::zlib(data, CODEC_MAX),
        inflate::inflate(data, CODEC_MAX).map(|(out, _)| out),
    ]
    .into_iter()
    .flatten()
    {
        deep();
        assert!(out.len() <= CODEC_MAX);
    }
    // In pieces, the same bytes come out as all at once.
    if let Ok((whole, used)) = inflate::inflate(data, CODEC_MAX) {
        let mut inf = inflate::Inflater::new(data);
        let (mut got, mut at) = (Vec::new(), 0);
        loop {
            let done = inf.more(at + 1 + data.len() % 61).expect("in pieces");
            got.extend_from_slice(&inf.out()[at..]);
            at = inf.out().len();
            at -= inf.forget(at);
            if done {
                break;
            }
        }
        assert!(got == whole && inf.used() == used);
    }
}

/// A font for laying out without one: every letter half its size
/// wide.
struct Letters;

impl vros_layout::Host for Letters {
    fn width(&mut self, font: &vros_layout::Font, text: &str) -> f32 {
        text.chars().count() as f32 * font.size * 0.5
    }

    fn metrics(&mut self, font: &vros_layout::Font) -> (f32, f32) {
        (font.size * 0.8, font.size * 0.2)
    }

    fn image(&mut self, i: usize) -> vros_layout::Nat {
        match i % 3 {
            0 => vros_layout::Nat::Size(320, 200),
            1 => vros_layout::Nat::Waiting,
            _ => vros_layout::Nat::Missing,
        }
    }

    fn control(&mut self, _: usize, font: &vros_layout::Font) -> (f32, f32) {
        (font.size * 5.0, font.size * 1.5)
    }
}

/// Styles a page and lays it out as the browser does: its own style
/// sheets, and the whole input read as one more.
fn lay_out(doc: &vros_html::Document, text: &str) {
    use vros_css::sheet::Media;
    use vros_css::value::Color;
    let mut sheets: Vec<vros_css::sheet::Sheet> = doc
        .sheets
        .iter()
        .filter_map(|s| match s {
            vros_html::Sheet::Text(t, _) => Some(vros_css::parse(t)),
            vros_html::Sheet::Link(..) => None,
        })
        .collect();
    sheets.push(vros_css::parse(text));
    let refs: Vec<&vros_css::sheet::Sheet> = sheets.iter().collect();
    let user_agent = vros_css::default_sheet();
    for (width, dark) in [(800.0, false), (97.0, true)] {
        let env = vros_css::cascade::Env {
            media: Media {
                width,
                height: 600.0,
                dark,
            },
            text: Color::BLACK,
            link: Color::rgb(0, 0, 238),
        };
        let scene = vros_css::select::Scene {
            dom: &doc.dom,
            hover: None,
            focus: None,
            checked: &|_| false,
        };
        let styles = vros_css::cascade::cascade(&doc.dom, &user_agent, &refs, &env, &scene);
        let page = vros_layout::layout(doc, &styles, &mut Letters, width, 1.0);
        // Nothing is placed nowhere.
        for it in &page.items {
            assert!(
                it.x.is_finite() && it.y.is_finite() && it.w.is_finite() && it.h.is_finite(),
                "an item without a place: {it:?}"
            );
        }
    }
}

// ----------------------------------------------------------------- tls

const ROOT: &[u8] = include_bytes!("../../../shared/tls/src/testdata/root.der");
const INTER: &[u8] = include_bytes!("../../../shared/tls/src/testdata/inter.der");
const LEAF: &[u8] = include_bytes!("../../../shared/tls/src/testdata/leaf.der");
const PSS: &[u8] = include_bytes!("../../../shared/tls/src/testdata/pss.der");
const WEB_ROOTS: &[u8] = include_bytes!("../../../ui/fetch/roots.bin");
/// The key of `leaf.der` (tools/m16/test-tls.key, a test key).
const LEAF_KEY: [u8; 32] = [
    0xc9, 0xd8, 0x1d, 0x6b, 0xc3, 0x09, 0x82, 0x8f, 0xf2, 0xb0, 0x6b, 0x19, 0x04, 0x2e, 0x66, 0x55,
    0x27, 0xb9, 0x73, 0x1f, 0x43, 0x60, 0x23, 0x34, 0xdb, 0x1d, 0x5f, 0x9b, 0x36, 0x5b, 0xb6, 0x22,
];
/// A time the test chain is valid at.
const NOW: i64 = 1_796_860_800;

fn tls_samples() -> Vec<Vec<u8>> {
    let mut v = vec![ROOT.to_vec(), INTER.to_vec(), LEAF.to_vec(), PSS.to_vec()];
    // A few of Mozilla's roots: other names, key kinds and extensions.
    let mut rest = WEB_ROOTS;
    let mut n = 0;
    while rest.len() > 4 && rest[0] == 0x30 && rest[1] == 0x82 {
        let len = 4 + (usize::from(rest[2]) << 8 | usize::from(rest[3]));
        if len > rest.len() {
            break;
        }
        if n % 12 == 0 {
            v.push(rest[..len].to_vec());
        }
        n += 1;
        rest = &rest[len..];
    }
    v
}

fn tls(data: &[u8]) {
    use vros_tls::{client::Client, server::Server, x509};
    // Certificates and chains.
    if let Some(c) = x509::parse(data) {
        let _ = format!("{c:?}");
    }
    let _ = x509::verify_chain(&[data, INTER], "vros.test", Some(NOW), &[ROOT]);
    let _ = x509::verify_chain(&[LEAF, data], "vros.test", Some(NOW), &[ROOT]);
    let _ = x509::verify_chain(&[LEAF, INTER], "vros.test", None, &[data]);
    let _ = x509::verify_chain(&[data], "10.0.2.2", Some(NOW), &[data]);

    // The bytes as they are, as a server's answer.
    let roots: [&[u8]; 1] = [ROOT];
    let mut c = Client::new("vros.test", [5u8; 64], Some(NOW), &roots);
    let _ = c.take_output();
    let _ = c.received(data);

    // A server that speaks TLS, with messages changed as `data` says.
    let mut r = Rng::from_bytes(data);
    let samples = [data.to_vec(), LEAF.to_vec()];
    let mut c = Client::new("vros.test", [5u8; 64], Some(NOW), &roots);
    let mut s = Server::new(&[LEAF, INTER], LEAF_KEY, [9u8; 64]);
    let Ok(mut hello) = s.hello(&c.take_output()) else {
        panic!("the test server cannot read the client's hello");
    };
    // Half the time the handshake is left alone, to play with what
    // follows it; otherwise one message in five or so is changed.
    let alone = r.chance(2);
    let mut honest = true;
    if !alone && r.chance(5) {
        change(&mut r, &mut hello, &samples);
        honest = false;
    }
    // Sent in pieces of any size.
    let feed = |c: &mut Client<'_>, r: &mut Rng, bytes: &[u8]| -> bool {
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = (1 + r.below(1500)).min(rest.len());
            if c.received(&rest[..n]).is_err() {
                return false;
            }
            rest = &rest[n..];
        }
        true
    };
    let record = s.send_hello(&hello);
    if !feed(&mut c, &mut r, &record) {
        assert!(!honest, "an honest ServerHello was refused");
        return;
    }
    let makes: [fn(&Server) -> Vec<u8>; 4] = [
        Server::extensions,
        Server::certificate,
        Server::certificate_verify,
        Server::finished,
    ];
    for make in makes {
        let mut m = make(&s);
        match if alone { 11 } else { r.below(12) } {
            0..=2 => {
                for _ in 0..1 + r.below(3) {
                    change(&mut r, &mut m, &samples);
                }
                honest = false;
            }
            3 => {
                honest = false;
                continue; // left out
            }
            4 => {
                honest = false;
                let twice = s.send(&m);
                if !feed(&mut c, &mut r, &twice) {
                    return;
                }
            }
            _ => {}
        }
        let record = s.send(&m);
        if !feed(&mut c, &mut r, &record) {
            assert!(!honest, "an honest handshake was refused");
            return;
        }
    }
    s.established();
    if honest {
        assert!(c.connected(), "an honest handshake did not connect");
    }
    if !c.connected() {
        return;
    }
    deep();
    // Connected: what any site can send afterwards.
    let mut expected = Vec::new();
    for _ in 0..r.below(10) {
        let record = match r.below(9) {
            0 | 1 => {
                let n = r.below(3000);
                let body = r.bytes(n);
                expected.extend_from_slice(&body);
                s.data(&body)
            }
            2 => s.key_update(r.chance(2)),
            3 => {
                // A session ticket or any other handshake message.
                let kind = [4u8, 24, 8, 11, 20, 2, 0, 255][r.below(8)];
                let n = r.below(400);
                let body = r.bytes(n);
                honest = false;
                s.seal(22, &vros_tls::server::message(kind, &body))
            }
            4 => {
                honest = false;
                let n = r.below(40);
                s.seal(r.next() as u8, &r.bytes(n))
            }
            5 => {
                honest = false;
                let n = r.below(64);
                let mut raw = vec![[20u8, 21, 22, 23, 24, 0][r.below(6)], 3, 3];
                raw.extend_from_slice(&(n as u16).to_be_bytes());
                raw.extend(r.bytes(n));
                raw
            }
            6 => {
                honest = false;
                let mut rec = s.data(b"changed in transit");
                change(&mut r, &mut rec, &samples);
                rec
            }
            7 => {
                let rec = s.seal(21, &[1, 0]);
                let _ = feed(&mut c, &mut r, &rec);
                break;
            }
            _ => {
                c.send(b"GET / HTTP/1.1\r\n\r\n");
                let _ = s.open(&c.take_output());
                continue;
            }
        };
        if !feed(&mut c, &mut r, &record) {
            assert!(!honest, "honest data after the handshake was refused");
            return;
        }
    }
    if honest {
        assert!(
            c.take_plain() == expected,
            "the client's data differs from what was sent"
        );
    }
}

// ------------------------------------------------- disks: fat and vrfs

/// A disk image and the units (sectors or blocks) that hold something.
struct Base {
    image: Vec<u8>,
    used: Vec<u64>,
}

impl Base {
    fn new(image: Vec<u8>, unit: usize) -> Base {
        let used = image
            .chunks(unit)
            .enumerate()
            .filter(|(_, c)| c.iter().any(|b| *b != 0))
            .map(|(i, _)| i as u64)
            .collect();
        Base { image, used }
    }
}

/// The image with a few bytes changed, without copying it: changed and
/// written units are kept beside it.
struct Overlay {
    base: &'static Base,
    unit: usize,
    changed: HashMap<u64, Vec<u8>>,
}

impl Overlay {
    /// Patches from an input: five bytes each, which used unit (two
    /// bytes), where in it (two bytes), the new byte.
    fn new(base: &'static Base, unit: usize, input: &[u8]) -> Overlay {
        let mut o = Overlay {
            base,
            unit,
            changed: HashMap::new(),
        };
        for p in input.as_chunks::<5>().0.iter().take(64) {
            let which = usize::from(u16::from_le_bytes([p[0], p[1]])) % base.used.len().max(1);
            let at = usize::from(u16::from_le_bytes([p[2], p[3]])) % unit;
            if let Some(u) = base.used.get(which) {
                o.unit_mut(*u)[at] = p[4];
            }
        }
        o
    }

    fn units(&self) -> u64 {
        (self.base.image.len() / self.unit) as u64
    }

    fn unit_mut(&mut self, n: u64) -> &mut Vec<u8> {
        let (base, unit) = (self.base, self.unit);
        self.changed
            .entry(n)
            .or_insert_with(|| base.image[n as usize * unit..][..unit].to_vec())
    }

    fn get(&self, start: u64, buf: &mut [u8]) -> bool {
        if !buf.len().is_multiple_of(self.unit)
            || start
                .checked_add((buf.len() / self.unit) as u64)
                .is_none_or(|end| end > self.units())
        {
            return false;
        }
        for (i, part) in buf.chunks_mut(self.unit).enumerate() {
            let n = start + i as u64;
            match self.changed.get(&n) {
                Some(c) => part.copy_from_slice(c),
                None => {
                    part.copy_from_slice(&self.base.image[n as usize * self.unit..][..self.unit])
                }
            }
        }
        true
    }

    fn put(&mut self, start: u64, buf: &[u8]) -> bool {
        if !buf.len().is_multiple_of(self.unit)
            || start
                .checked_add((buf.len() / self.unit) as u64)
                .is_none_or(|end| end > self.units())
        {
            return false;
        }
        for (i, part) in buf.chunks(self.unit).enumerate() {
            self.changed.insert(start + i as u64, part.to_vec());
        }
        true
    }
}

impl vros_fat::Disk for Overlay {
    fn sectors(&self) -> u64 {
        self.units()
    }
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> core::result::Result<(), vros_fat::Error> {
        self.get(lba, buf).then_some(()).ok_or(vros_fat::Error::Io)
    }
    fn write(&mut self, lba: u64, buf: &[u8]) -> core::result::Result<(), vros_fat::Error> {
        self.put(lba, buf).then_some(()).ok_or(vros_fat::Error::Io)
    }
    fn flush(&mut self) -> core::result::Result<(), vros_fat::Error> {
        Ok(())
    }
}

impl vros_vrfs::BlockDevice for Overlay {
    fn blocks(&self) -> u64 {
        self.units()
    }
    fn read(&mut self, start: u64, buf: &mut [u8]) -> core::result::Result<(), vros_vrfs::Error> {
        self.get(start, buf)
            .then_some(())
            .ok_or(vros_vrfs::Error::Io)
    }
    fn write(&mut self, start: u64, buf: &[u8]) -> core::result::Result<(), vros_vrfs::Error> {
        self.put(start, buf)
            .then_some(())
            .ok_or(vros_vrfs::Error::Io)
    }
    fn flush(&mut self) -> core::result::Result<(), vros_vrfs::Error> {
        Ok(())
    }
}

/// Patch lists to start from: none, one, a few.
fn patch_samples() -> Vec<Vec<u8>> {
    vec![
        Vec::new(),
        vec![0, 0, 11, 0, 0],
        vec![0, 0, 13, 0, 0xff, 1, 0, 0, 0, 0x41, 2, 0, 4, 0, 0xff],
        vec![
            3, 0, 0, 0, 0xf8, 3, 0, 1, 0, 0xff, 3, 0, 8, 0, 3, 3, 0, 12, 0, 2,
        ],
        vec![
            8, 0, 11, 0, 0x10, 8, 0, 26, 0, 2, 8, 0, 28, 0, 0xff, 8, 0, 31, 0, 0x7f,
        ],
    ]
}

fn fat_base() -> &'static Base {
    static BASE: OnceLock<Base> = OnceLock::new();
    BASE.get_or_init(|| {
        use std::io::Write;
        let mut c = std::io::Cursor::new(vec![0u8; 40 << 20]);
        fatfs::format_volume(
            &mut c,
            fatfs::FormatVolumeOptions::new()
                .fat_type(fatfs::FatType::Fat32)
                .bytes_per_cluster(512)
                .volume_label(*b"FUZZ       "),
        )
        .expect("format");
        {
            let fs = fatfs::FileSystem::new(&mut c, fatfs::FsOptions::new()).expect("fat");
            let root = fs.root_dir();
            root.create_file("a.txt")
                .expect("a")
                .write_all(b"hello")
                .expect("write");
            root.create_file("A rather long name for a file.data")
                .expect("long")
                .write_all(&[7u8; 5000])
                .expect("write");
            let d = root.create_dir("folder").expect("dir");
            d.create_file("inside.bin")
                .expect("f")
                .write_all(&[9u8; 1500])
                .expect("write");
            d.create_dir("deeper")
                .expect("dir")
                .create_file("x")
                .expect("x");
            root.create_file("empty").expect("empty");
        }
        Base::new(c.into_inner(), vros_fat::SECTOR)
    })
}

fn fat(data: &[u8]) {
    fn walk(fat: &mut vros_fat::Fat<Overlay>, path: &mut Vec<String>, budget: &mut usize) {
        let names: Vec<&str> = path.iter().map(String::as_str).collect();
        let Ok(entries) = fat.readdir(&names) else {
            return;
        };
        for e in entries.into_iter().take(64) {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            path.push(e.name);
            let names: Vec<&str> = path.iter().map(String::as_str).collect();
            let _ = fat.stat(&names);
            if e.dir {
                if path.len() < 6 {
                    walk(fat, path, budget);
                }
            } else {
                let mut buf = vec![0u8; (e.size as usize).min(64 << 10)];
                let _ = fat.read(&names, 0, &mut buf);
                let tail = 8.min(buf.len());
                let _ = fat.read(&names, e.size.saturating_sub(3), &mut buf[..tail]);
            }
            path.pop();
        }
    }
    let Ok(mut fat) = vros_fat::Fat::mount(Overlay::new(fat_base(), vros_fat::SECTOR, data)) else {
        return;
    };
    deep();
    let _ = fat.label().len();
    let _ = fat.clusters();
    walk(&mut fat, &mut Vec::new(), &mut 300);
    // Writing to a damaged volume.
    let _ = fat.create(&["new.txt"], false);
    let _ = fat.write(&["new.txt"], 0, &[1u8; 3000]);
    let _ = fat.write(&["a.txt"], 700, b"past the end");
    let _ = fat.create(&["folder", "more"], true);
    let _ = fat.rename(&["a.txt"], &["folder", "moved.txt"]);
    let _ = fat.truncate(&["A rather long name for a file.data"], 10);
    let _ = fat.remove(&["folder", "inside.bin"]);
    let _ = fat.remove(&["empty"]);
    let _ = fat.flush();
    walk(&mut fat, &mut Vec::new(), &mut 100);
}

fn vrfs_base() -> &'static Base {
    struct Mem(Vec<u8>);
    impl vros_vrfs::BlockDevice for Mem {
        fn blocks(&self) -> u64 {
            (self.0.len() / vros_vrfs::BLOCK) as u64
        }
        fn read(
            &mut self,
            start: u64,
            buf: &mut [u8],
        ) -> core::result::Result<(), vros_vrfs::Error> {
            let at = start as usize * vros_vrfs::BLOCK;
            buf.copy_from_slice(self.0.get(at..at + buf.len()).ok_or(vros_vrfs::Error::Io)?);
            Ok(())
        }
        fn write(&mut self, start: u64, buf: &[u8]) -> core::result::Result<(), vros_vrfs::Error> {
            let at = start as usize * vros_vrfs::BLOCK;
            self.0
                .get_mut(at..at + buf.len())
                .ok_or(vros_vrfs::Error::Io)?
                .copy_from_slice(buf);
            Ok(())
        }
        fn flush(&mut self) -> core::result::Result<(), vros_vrfs::Error> {
            Ok(())
        }
    }
    static BASE: OnceLock<Base> = OnceLock::new();
    BASE.get_or_init(|| {
        use vros_vrfs::{Fs, Kind, ROOT};
        let mut fs = Fs::format(Mem(vec![0u8; 8 << 20]), [3u8; 16], 1_700_000_000).expect("format");
        let etc = fs.create(ROOT, "etc", Kind::Dir).expect("etc");
        let small = fs.create(etc, "settings.toml", Kind::File).expect("file");
        fs.write(small, 0, b"theme = \"graphite\"\n")
            .expect("write");
        let big = fs.create(ROOT, "big.bin", Kind::File).expect("file");
        fs.write(big, 0, &vec![5u8; 300_000]).expect("write");
        for i in 0..40 {
            let f = fs
                .create(etc, &format!("file-{i}"), Kind::File)
                .expect("file");
            fs.write(f, 0, &vec![i as u8; 100 * i]).expect("write");
        }
        fs.commit().expect("commit");
        // A second generation, so both superblocks and old blocks exist.
        fs.remove(etc, "file-3").expect("remove");
        fs.commit().expect("commit");
        Base::new(fs.into_device().0, vros_vrfs::BLOCK)
    })
}

fn vrfs(data: &[u8]) {
    use vros_vrfs::{BLOCK, Fs, Kind, ROOT};
    // The decoders behind the checksums: a used block with the input laid
    // over it, and the input alone.
    let base = vrfs_base();
    if let Some((first, rest)) = data.split_first() {
        let n = base.used[usize::from(*first) % base.used.len()];
        let mut block = base.image[n as usize * BLOCK..][..BLOCK].to_vec();
        for p in rest.as_chunks::<3>().0.iter().take(32) {
            block[usize::from(u16::from_le_bytes([p[0], p[1]])) % BLOCK] = p[2];
        }
        vros_vrfs::decode_block(n, &block);
        let mut raw = data.to_vec();
        raw.resize(BLOCK, 0);
        vros_vrfs::decode_block(0, &raw);
    }
    // The volume with changed bytes.
    fn walk(fs: &mut Fs<Overlay>, dir: u64, depth: usize, budget: &mut usize) {
        let Ok(entries) = fs.readdir(dir) else { return };
        for e in entries.into_iter().take(64) {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let size = fs.stat(e.id).map_or(0, |s| s.size);
            if e.kind == Kind::Dir {
                if depth < 6 {
                    walk(fs, e.id, depth + 1, budget);
                }
            } else {
                let mut buf = vec![0u8; (size as usize).min(64 << 10)];
                let _ = fs.read(e.id, 0, &mut buf);
            }
        }
    }
    let Ok(mut fs) = Fs::mount(Overlay::new(base, BLOCK, data)) else {
        return;
    };
    deep();
    let _ = fs.check(true);
    walk(&mut fs, ROOT, 0, &mut 200);
    if let Ok(f) = fs.create(ROOT, "new", Kind::File) {
        let _ = fs.write(f, 0, &[1u8; 20_000]);
        let _ = fs.truncate(f, 5);
    }
    if let Ok(etc) = fs.lookup(ROOT, "etc") {
        let _ = fs.remove(etc, "file-7");
        let _ = fs.rename(etc, "file-8", ROOT, "moved");
    }
    let _ = fs.commit();
    let _ = fs.check(false);
}

// ----------------------------------------------------------------- pkg

const PACKAGE_TOML: &str = "[package]\nname = \"hello\"\nversion = \"1.0.0\"\n\
description = \"Prints a greeting\"\nlicense = \"MIT OR Apache-2.0\"\n\
source = \"https://example.test/hello\"\ncommit = \"0123456789abcdef0123456789abcdef01234567\"\n\
toolchain = \"nightly-2026-01-01\"\n\n[[app]]\nname = \"hello\"\ndescription = \"Prints a greeting\"\n\
image = \"bin/hello\"\npermissions = [\"home\", \"network\"]\n";

fn pkg_samples() -> Vec<Vec<u8>> {
    let mut v = Vec::new();
    let files: [(&str, u16, &[u8]); 4] = [
        (
            "bin/hello",
            vros_archive::EXECUTABLE,
            &[0x7f, b'E', b'L', b'F', 2, 1, 1, 0],
        ),
        ("package.toml", 0, PACKAGE_TOML.as_bytes()),
        ("share/doc/readme.txt", 0, b"read me"),
        ("share/empty", 0, b""),
    ];
    if let Ok(archive) = vros_archive::build(&files) {
        if let Ok(p) = vros_pkg::Package::parse(&archive) {
            let index = vros_pkg::Index {
                package: vec![vros_pkg::IndexEntry::of(
                    &p,
                    "hello-1.0.0.vpkg",
                    archive.len() as u64,
                )],
            };
            v.push(index.to_toml().into_bytes());
            v.push(
                format!(
                    "[[package]]\nname = \"hello\"\nversion = \"1.0.0\"\nblake3 = \"{}\"\n\
                     permissions = [\"home\"]\nunsigned = true\n",
                    p.hash
                )
                .into_bytes(),
            );
        }
        v.push(archive);
    }
    v.push(PACKAGE_TOML.as_bytes().to_vec());
    v.push(
        b"[system]\nkeep = 5\n\n[packages]\nhello = \"*\"\nnotes = \"0.3\"\nedit = \"1.2.3\"\n"
            .to_vec(),
    );
    v
}

fn pkg(data: &[u8]) {
    if let Some(a) = vros_archive::Archive::parse(data) {
        deep();
        let mut seen = 0;
        for f in a.files().take(2000) {
            seen += f.data.len();
            let _ = a.lookup(f.path);
        }
        let _ = seen;
        let _ = a.list(b"").take(2000).count();
        let _ = a.list(b"bin").take(2000).count();
        let _ = a.lookup(b"package.toml");
    }
    if let Ok(p) = vros_pkg::Package::parse(data) {
        let _ = p.meta.permissions();
        let _ = p.meta.version();
        // What a package says about itself writes out and reads back.
        let again = vros_pkg::Meta::parse(&p.meta.to_toml());
        assert!(
            again.as_ref() == Ok(&p.meta),
            "package.toml does not read back: {again:?}"
        );
    }
    let text = String::from_utf8_lossy(data);
    let _ = vros_pkg::Meta::parse(&text);
    if let Ok(i) = vros_pkg::Index::parse(&text) {
        assert!(
            vros_pkg::Index::parse(&i.to_toml()).as_ref() == Ok(&i),
            "index.toml does not read back"
        );
    }
    if let Ok(l) = vros_pkg::Lock::parse(&text) {
        assert!(
            vros_pkg::Lock::parse(&l.to_toml()).as_ref() == Ok(&l),
            "system.lock does not read back"
        );
    }
    if let Ok(c) = vros_pkg::SystemConfig::parse(&text) {
        assert!(
            vros_pkg::SystemConfig::parse(&c.to_toml()).as_ref() == Ok(&c),
            "system.toml does not read back"
        );
    }
    for line in text.lines().take(8) {
        let _ = vros_pkg::Version::parse(line);
        let _ = vros_pkg::Requirement::parse(line);
        let _ = vros_pkg::valid_name(line);
    }
}

// ------------------------------------------------------------ running

fn dir() -> PathBuf {
    root().join("build").join("fuzz")
}

fn target(name: &str) -> Result<&'static Target> {
    TARGETS.iter().find(|t| t.name == name).ok_or_else(|| {
        let names: Vec<&str> = TARGETS.iter().map(|t| t.name).collect();
        format!("no fuzz target {name:?} (targets: {})", names.join(", "))
    })
}

/// What the child is doing now, for the watchdog and the panic hook.
struct Now {
    case: u64,
    since: Instant,
    input: Vec<u8>,
}

fn keep(t: &Target, seed: u64, case: u64, what: &str, input: &[u8]) -> PathBuf {
    let path = dir().join(format!("{}-{seed}-{case}-{what}.bin", t.name));
    let _ = std::fs::create_dir_all(dir());
    let _ = std::fs::write(&path, input);
    path
}

/// One target in this process, for `seconds`. Ends the process itself on
/// a panic (2) or a case that takes too long (3).
fn child(t: &'static Target, seed: u64, seconds: u64, slow: bool) -> Result<()> {
    let now = Arc::new(Mutex::new(Now {
        case: 0,
        since: Instant::now(),
        input: Vec::new(),
    }));
    let hook = now.clone();
    std::panic::set_hook(Box::new(move |info| {
        let (case, input) = hook
            .lock()
            .map(|n| (n.case, n.input.clone()))
            .unwrap_or_default();
        let path = keep(t, seed, case, "panic", &input);
        println!(
            "fuzz {}: PANIC at case {case} of seed {seed}: {info}",
            t.name
        );
        println!("fuzz {}: input kept in {}", t.name, path.display());
        std::process::exit(2);
    }));
    let watch = now.clone();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let Ok(n) = watch.lock() else { continue };
            if n.case > 0 && n.since.elapsed() > CASE_LIMIT {
                let path = keep(t, seed, n.case, "slow", &n.input);
                println!(
                    "fuzz {}: case {} of seed {seed} takes more than {} s",
                    t.name,
                    n.case,
                    CASE_LIMIT.as_secs()
                );
                println!("fuzz {}: input kept in {}", t.name, path.display());
                std::process::exit(3);
            }
        }
    });
    let worker = std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let samples = (t.samples)();
            // The first run of a target builds its disk image: not timed.
            (t.run)(&[]);
            DEEP.store(0, Ordering::Relaxed);
            let mut rng = Rng::new(seed ^ Rng::from_bytes(t.name.as_bytes()).next());
            let end = Instant::now() + Duration::from_secs(seconds);
            let current = dir().join(format!("{}-current.bin", t.name));
            let mut case = 0u64;
            while Instant::now() < end {
                case += 1;
                let data = input(&mut rng, &samples);
                if slow {
                    let _ = std::fs::write(&current, &data);
                }
                if let Ok(mut n) = now.lock() {
                    n.case = case;
                    n.since = Instant::now();
                    n.input.clone_from(&data);
                }
                (t.run)(&data);
            }
            if let Ok(mut n) = now.lock() {
                n.case = 0;
            }
            case
        })
        .map_err(|e| format!("fuzz thread: {e}"))?;
    let cases = worker
        .join()
        .map_err(|_| "the fuzz thread ended badly".to_string())?;
    println!(
        "fuzz {}: {cases} inputs in {seconds} s ({} past the first check), seed {seed}: nothing found",
        t.name,
        DEEP.load(Ordering::Relaxed)
    );
    Ok(())
}

/// Runs this program again as the child for one target; its exit code
/// (`None`: ended by a signal).
fn spawn(t: &Target, seed: u64, seconds: u64, slow: bool) -> Result<Option<i32>> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let args = [
        "fuzz".to_string(),
        "--child".to_string(),
        t.name.to_string(),
        "--seed".to_string(),
        seed.to_string(),
        "--seconds".to_string(),
        seconds.to_string(),
    ];
    let mut cmd = if cfg!(unix) {
        // A memory ceiling, so a reader that asks for gigabytes fails.
        let mut c = std::process::Command::new("sh");
        c.arg("-c")
            .arg(format!("ulimit -v {MEMORY_KIB}; exec \"$0\" \"$@\""))
            .arg(&exe);
        c
    } else {
        std::process::Command::new(&exe)
    };
    cmd.args(&args);
    if slow {
        cmd.arg("--slow");
    }
    let status = cmd
        .status()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    Ok(status.code())
}

fn replay(file: &Path) -> Result<()> {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('-').next())
        .unwrap_or_default();
    let t = target(name)?;
    let data = std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
    println!("fuzz {}: {} ({} bytes)", t.name, file.display(), data.len());
    (t.run)(&data);
    println!("fuzz {}: the input is read without a failure", t.name);
    Ok(())
}

fn value(args: &[String], name: &str) -> Result<Option<u64>> {
    match args.iter().position(|a| a == name) {
        None => Ok(None),
        Some(i) => args
            .get(i + 1)
            .and_then(|v| v.parse().ok())
            .map(Some)
            .ok_or_else(|| format!("{name} needs a number")),
    }
}

pub fn run(args: &[String]) -> Result<()> {
    if let Some(i) = args.iter().position(|a| a == "--replay") {
        let file = args.get(i + 1).ok_or("--replay needs a file")?;
        return replay(Path::new(file));
    }
    let seconds = value(args, "--seconds")?.unwrap_or(20);
    let seed = match value(args, "--seed")? {
        Some(s) => s,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs()),
    };
    if let Some(i) = args.iter().position(|a| a == "--child") {
        let name = args.get(i + 1).ok_or("--child needs a target")?;
        return child(
            target(name)?,
            seed,
            seconds,
            args.iter().any(|a| a == "--slow"),
        );
    }
    let mut names: Vec<&str> = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
        } else if a == "--seconds" || a == "--seed" {
            skip = true;
        } else if a == "--list" {
            for t in TARGETS {
                println!("{:5} {}", t.name, t.about);
            }
            return Ok(());
        } else {
            names.push(a);
        }
    }
    let chosen: Vec<&Target> = if names.is_empty() {
        TARGETS.iter().collect()
    } else {
        names.iter().map(|n| target(n)).collect::<Result<_>>()?
    };
    std::fs::create_dir_all(dir()).map_err(|e| format!("{}: {e}", dir().display()))?;
    println!("fuzz: seed {seed}, {seconds} s a target (replay with --seed {seed})");
    let mut failed = Vec::new();
    for t in chosen {
        match spawn(t, seed, seconds, false)? {
            Some(0) => {}
            Some(2 | 3) => failed.push(t.name),
            other => {
                // Not a panic and not slow: the stack or the memory
                // ceiling. The same inputs again, each written first.
                println!(
                    "fuzz {}: the process ended ({}); running seed {seed} again to find the input",
                    t.name,
                    other.map_or("by a signal".to_string(), |c| format!("code {c}"))
                );
                let _ = spawn(t, seed, seconds * 4, true)?;
                let current = dir().join(format!("{}-current.bin", t.name));
                let kept = dir().join(format!("{}-{seed}-crash.bin", t.name));
                match std::fs::rename(&current, &kept) {
                    Ok(()) => println!("fuzz {}: input kept in {}", t.name, kept.display()),
                    Err(e) => println!("fuzz {}: no input was written ({e})", t.name),
                }
                failed.push(t.name);
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "fuzz: failures in {} (inputs in build/fuzz/; `cargo xtask fuzz --replay FILE` runs one)",
            failed.join(", ")
        ))
    }
}
