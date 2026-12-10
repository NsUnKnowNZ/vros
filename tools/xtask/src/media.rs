//! `cargo xtask media-check [--bless] [--made FIRST LAST] [--frames N]
//! [--keep SEED...]`: the media decoders against reference decoders
//! (docs/plans/media.md).
//!
//! For VP9 the reference is libvpx, through an `ffmpeg` on this machine
//! (`VROS_FFMPEG` names another). It is a tool beside the build, like
//! QEMU: nothing of it is in VROS.
//!
//! - With no option: every clip of `shared/vp9/tests/data` is decoded by
//!   both, and all pictures must be the same, sample for sample.
//! - `--bless` also writes `expected.txt` there from the reference
//!   decoder's pictures; the crate's own tests hold to that file.
//! - `--made FIRST LAST` makes a stream from each seed with vros-vp9's
//!   stream writer (`--frames` long, 60 without it) and compares the two
//!   decoders on it.
//! - `--keep SEED` puts the stream of that seed in `tests/data` as
//!   `made-SEED.ivf`, if both decoders agree on it.
//!
//! For WebM the reference is ffmpeg's own reader, through `ffprobe`
//! beside it (`VROS_FFPROBE` names another): every file of
//! `shared/media/tests/data` must give the same packets from vros-media
//! (track, time, size, key or not, contents), and its video, read by
//! vros-media and decoded by vros-vp9, the pictures ffmpeg shows for the
//! file. `--bless` writes that folder's `expected.txt` too.

use crate::{Result, root};
use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg() -> String {
    std::env::var("VROS_FFMPEG").unwrap_or_else(|_| "ffmpeg".into())
}

/// The pictures libvpx shows for the IVF file at `path`, as raw 4:2:0,
/// each at its own size.
fn reference(path: &Path) -> Result<Vec<u8>> {
    let out = Command::new(ffmpeg())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-c:v",
            "libvpx-vp9",
            "-i",
        ])
        .arg(path)
        .args([
            "-noautoscale",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .map_err(|e| {
            format!(
                "cannot run {} ({e}): media-check needs ffmpeg with libvpx",
                ffmpeg()
            )
        })?;
    if !out.status.success() {
        return Err(format!(
            "the reference decoder failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

/// The pictures vros-vp9 shows for an IVF file, and how many.
fn ours(file: &[u8]) -> Result<(Vec<u8>, usize)> {
    let chunks = vros_vp9::ivf::chunks(file).ok_or("not an IVF file")?;
    let mut decoder = vros_vp9::Decoder::new();
    let mut shown = Vec::new();
    let mut raw = Vec::new();
    let mut pictures = 0;
    for (i, chunk) in chunks.iter().enumerate() {
        decoder
            .decode(chunk, &mut shown)
            .map_err(|e| format!("chunk {i}: {e}"))?;
        pictures += shown.len();
        for picture in shown.drain(..) {
            picture.write_to(&mut raw);
        }
    }
    Ok((raw, pictures))
}

/// FNV-1a, 64 bits: the checksum of `expected.txt`.
fn checksum(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn ffprobe() -> String {
    std::env::var("VROS_FFPROBE").unwrap_or_else(|_| "ffprobe".into())
}

/// What vros-media reads from a WebM file.
struct Read {
    head: vros_media::webm::Head,
    packets: Vec<vros_media::webm::Packet>,
}

fn read_webm(file: &[u8]) -> Result<Read> {
    use vros_media::webm::{Event, Reader};
    let mut reader = Reader::new();
    let mut read = Read {
        head: Default::default(),
        packets: Vec::new(),
    };
    reader.push(file);
    while let Some(event) = reader
        .pull()
        .map_err(|e| format!("at byte {}: {e}", reader.position()))?
    {
        match event {
            Event::Head(head) => read.head = *head,
            Event::Packet(packet) => read.packets.push(packet),
            Event::Cues(_) => {}
        }
    }
    if reader.held() != 0 {
        return Err(format!("{} bytes at the end were not read", reader.held()));
    }
    Ok(read)
}

/// The checksum `expected.txt` keeps of a file's packets: FNV-1a over
/// each packet's track, time, duration (all ones for none), key flag,
/// discard, length (each as eight little-endian bytes, the flag as one)
/// and data. `shared/media/src/tests.rs` computes the same.
fn packets_checksum(packets: &[vros_media::webm::Packet]) -> u64 {
    let mut bytes = Vec::new();
    for p in packets {
        bytes.extend(p.track.to_le_bytes());
        bytes.extend(p.time.to_le_bytes());
        bytes.extend(p.duration.unwrap_or(u64::MAX).to_le_bytes());
        bytes.push(u8::from(p.key));
        bytes.extend(p.discard.to_le_bytes());
        bytes.extend((p.data.len() as u64).to_le_bytes());
        bytes.extend(&p.data);
    }
    checksum(&bytes)
}

/// One WebM file against ffmpeg's reader and decoder; its line for
/// `expected.txt`.
fn webm(path: &Path) -> Result<String> {
    use vros_media::webm::{Codec, Kind};
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let file = std::fs::read(path).map_err(|e| e.to_string())?;
    let read = read_webm(&file).map_err(|e| format!("{name}: {e}"))?;

    // The packets, as ffprobe lists them.
    let out = Command::new(ffprobe())
        .args([
            "-v",
            "error",
            "-show_packets",
            "-show_data_hash",
            "crc32",
            "-of",
            "compact=p=0",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("cannot run {} ({e}): media-check needs ffprobe", ffprobe()))?;
    if !out.status.success() {
        return Err(format!(
            "{name}: ffprobe failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let listing = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = listing.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() != read.packets.len() {
        return Err(format!(
            "{name}: {} packets, the reference reader finds {}",
            read.packets.len(),
            lines.len()
        ));
    }
    let scale = read.head.scale as i64;
    for (i, (line, packet)) in lines.iter().zip(&read.packets).enumerate() {
        let field = |key: &str| {
            line.split('|')
                .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))
                .ok_or(format!("{name}: no {key} in ffprobe's line {i}"))
        };
        let index = read
            .head
            .tracks
            .iter()
            .position(|t| t.number == packet.track)
            .ok_or(format!(
                "{name}: packet {i} is of a track the file does not have"
            ))?;
        let track = &read.head.tracks[index];
        // ffmpeg takes an Opus track's start-up delay off its times,
        // rounded to the file's unit.
        let delay = (track.codec_delay as i64 + scale / 2) / scale;
        let ours = format!(
            "track {index} time {} size {} key {} crc {:08x}",
            packet.time / scale - delay,
            packet.data.len(),
            packet.key,
            vros_codec::inflate::crc32(0, &packet.data)
        );
        let theirs = format!(
            "track {} time {} size {} key {} crc {}",
            field("stream_index")?,
            field("pts")?,
            field("size")?,
            field("flags")?.starts_with('K'),
            field("data_hash")?.trim_start_matches("CRC32:")
        );
        if ours != theirs {
            return Err(format!(
                "{name}: packet {i}: {ours}; the reference reader: {theirs}"
            ));
        }
        // Samples to drop from the end, which ffprobe counts in samples.
        if let (Ok(samples), Kind::Audio(audio)) = (
            field("side_datum/skip_samples:discard_padding"),
            &track.kind,
        ) {
            let ours = (packet.discard as f64 * audio.rate / 1e9).round() as i64;
            if samples.parse() != Ok(ours) {
                return Err(format!(
                    "{name}: packet {i} drops {ours} samples, the reference reader says {samples}"
                ));
            }
        }
    }

    // The pictures of its first VP9 track, through vros-vp9.
    let video = read
        .head
        .tracks
        .iter()
        .find(|t| t.codec == Codec::Vp9)
        .map(|t| t.number);
    let mut pictures = 0;
    let mut raw = Vec::new();
    if let Some(video) = video {
        let mut decoder = vros_vp9::Decoder::new();
        let mut shown = Vec::new();
        for packet in read.packets.iter().filter(|p| p.track == video) {
            decoder
                .decode(&packet.data, &mut shown)
                .map_err(|e| format!("{name}: packet at {} ns: {e}", packet.time))?;
            pictures += shown.len();
            for picture in shown.drain(..) {
                picture.write_to(&mut raw);
            }
        }
        let theirs = reference(path)?;
        if theirs != raw {
            return Err(format!("{name}: {}", first_difference(&theirs, &raw)));
        }
    }
    Ok(format!(
        "{name} {} {:016x} {pictures} {:016x}\n",
        read.packets.len(),
        packets_checksum(&read.packets),
        checksum(&raw)
    ))
}

/// Every WebM file kept for the tests.
fn webm_files(bless: bool) -> Result<()> {
    let dir = root().join("shared/media/tests/data");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "webm"))
        .collect();
    names.sort();
    let mut expected = String::from(
        "# File, packets, checksum of the packets, pictures its video shows,\n\
         # checksum of their samples (FNV-1a 64; see tests.rs for what goes in).\n\
         # Written by `cargo xtask media-check --bless` once ffmpeg's reader and\n\
         # decoder gave the same.\n",
    );
    for path in &names {
        expected.push_str(&webm(path)?);
    }
    println!(
        "media-check: {} WebM files: vros-media and the reference reader find the same packets and pictures",
        names.len()
    );
    if bless {
        let path = dir.join("expected.txt");
        std::fs::write(&path, expected).map_err(|e| e.to_string())?;
        println!("media-check: wrote {}", path.display());
    }
    Ok(())
}

fn data_dir() -> PathBuf {
    root().join("shared/vp9/tests/data")
}

/// Where the two decoders' pictures first differ, in words.
fn first_difference(a: &[u8], b: &[u8]) -> String {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(at) => format!("the pictures differ from byte {at}"),
        None => format!("{} bytes of pictures against {}", a.len(), b.len()),
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let flag = |name: &str| args.iter().any(|a| a == name);
    let values = |name: &str| -> Vec<u64> {
        args.iter()
            .position(|a| a == name)
            .map(|at| {
                args[at + 1..]
                    .iter()
                    .map_while(|v| v.parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    };
    let frames = values("--frames").first().copied().unwrap_or(60) as usize;
    let scratch = root().join("build/media");
    std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;

    // A made-up stream of a seed, compared; its file is returned.
    let made = |seed: u64| -> Result<Vec<u8>> {
        let (chunks, pictures, _) = vros_vp9::made_stream(seed, frames);
        let size = pictures.first().map_or((0, 0), |f| (f.width, f.height));
        let file = vros_vp9::ivf::write(size.0, size.1, &chunks);
        let path = scratch.join(format!("made-{seed}.ivf"));
        std::fs::write(&path, &file).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        for picture in &pictures {
            picture.write_to(&mut raw);
        }
        let theirs = reference(&path)?;
        if theirs != raw {
            return Err(format!(
                "seed {seed}: {} ({} kept)",
                first_difference(&theirs, &raw),
                path.display()
            ));
        }
        let _ = std::fs::remove_file(&path);
        Ok(file)
    };

    // Files named on the command line are checked on their own.
    let named: Vec<&String> = args
        .iter()
        .filter(|a| a.ends_with(".webm") || a.ends_with(".mkv"))
        .collect();
    if !named.is_empty() {
        for name in &named {
            webm(Path::new(name))?;
        }
        println!(
            "media-check: {} files: vros-media and the reference reader find the same packets and pictures",
            named.len()
        );
        return Ok(());
    }

    let range = values("--made");
    if let [first, last] = range[..] {
        for seed in first..=last {
            made(seed)?;
        }
        println!(
            "media-check: {} made-up streams of {frames} frames: both decoders show the same pictures",
            last + 1 - first
        );
        return Ok(());
    }
    let keep = values("--keep");
    for seed in &keep {
        let file = made(*seed)?;
        let path = data_dir().join(format!("made-{seed}.ivf"));
        std::fs::write(&path, file).map_err(|e| e.to_string())?;
        println!("media-check: wrote {}", path.display());
    }

    let mut names: Vec<PathBuf> = std::fs::read_dir(data_dir())
        .map_err(|e| e.to_string())?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "ivf"))
        .collect();
    names.sort();
    let mut expected = String::from(
        "# Clip, pictures shown, checksum (FNV-1a 64) of their samples as the\n\
         # reference decoder gives them. Written by `cargo xtask media-check --bless`.\n",
    );
    let mut total = 0;
    for path in &names {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let file = std::fs::read(path).map_err(|e| e.to_string())?;
        let theirs = reference(path)?;
        let (raw, pictures) = ours(&file).map_err(|e| format!("{name}: {e}"))?;
        if theirs != raw {
            return Err(format!("{name}: {}", first_difference(&theirs, &raw)));
        }
        total += pictures;
        expected.push_str(&format!("{name} {pictures} {:016x}\n", checksum(&theirs)));
    }
    println!(
        "media-check: {} clips, {total} pictures: vros-vp9 and the reference decoder show the same",
        names.len()
    );
    if flag("--bless") {
        let path = data_dir().join("expected.txt");
        std::fs::write(&path, expected).map_err(|e| e.to_string())?;
        println!("media-check: wrote {}", path.display());
    }
    webm_files(flag("--bless"))
}
