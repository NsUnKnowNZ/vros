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
        .args(["-hide_banner", "-loglevel", "error", "-c:v", "libvpx-vp9", "-i"])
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
        .map_err(|e| format!("cannot run {} ({e}): media-check needs ffmpeg with libvpx", ffmpeg()))?;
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
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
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
    Ok(())
}
