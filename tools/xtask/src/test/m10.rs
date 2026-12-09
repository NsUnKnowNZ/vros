//! `cargo xtask test --m10`: the M10 exit criterion (docs/plans/M10.md
//! step 6).
//!
//! The M10 image (`tools/m10/manifest.toml`) runs `audio` (10 ms period, in
//! a CPU reservation) and `m10check`: one instance plays 1 kHz at half
//! scale for 600 s (`VROS_M10_SECONDS` to shorten it while developing),
//! another, named `shell`, sets its volume to 50% halfway through and
//! prints the audio panel at the end. QEMU writes the sound card's output
//! to `build/m10.wav`. The harness analyses it in 10 ms windows (exactly
//! ten cycles each): the amplitude and phase of 1 kHz and what is left
//! after taking the sine out. Checks: the tone's length is exactly the
//! frames played (nothing dropped or repeated); every window is the sine
//! (a gap, a repeat or a click leaves a residual), except one at the volume
//! change; the frequency from the phase drift is within 1 Hz of 1 kHz; the
//! amplitude halves once, near the scripted change; both under-run counters
//! are 0.

use super::{Check, Session, accel_label, boot_with, print_report, session_report};
use crate::{Result, build, qemu, root};
use std::f64::consts::PI;
use std::time::Duration;

const RATE: u32 = 48_000;
/// Analysis window: 10 ms, exactly ten cycles of 1 kHz.
const WINDOW: usize = 480;
/// The tone's amplitude before the change.
const AMPLITUDE: f64 = 16384.0;

fn line<'a>(session: &'a Session, text: &str) -> Option<&'a str> {
    session
        .lines
        .iter()
        .rev()
        .find(|(_, l)| l.contains(text))
        .map(|(_, l)| l.as_str())
}

/// The left and right samples of a 48 kHz, 16-bit stereo WAV file. The
/// header's sizes are not trusted (QEMU writes them only when it closes the
/// file): the data runs to the end of the file.
fn read_wav(path: &std::path::Path) -> Result<(Vec<i16>, Vec<i16>)> {
    let b = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if b.len() < 44 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(format!("{} is not a WAV file", path.display()));
    }
    let mut at = 12;
    let mut format = None;
    let mut data = None;
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let size = u32::from_le_bytes([b[at + 4], b[at + 5], b[at + 6], b[at + 7]]) as usize;
        let body = at + 8;
        if id == b"fmt " && body + 16 <= b.len() {
            let u16_at = |i: usize| u16::from_le_bytes([b[body + i], b[body + i + 1]]);
            let rate = u32::from_le_bytes([b[body + 4], b[body + 5], b[body + 6], b[body + 7]]);
            format = Some((u16_at(2), rate, u16_at(14)));
        } else if id == b"data" {
            data = Some(body);
            break;
        }
        at = body + size + (size & 1);
    }
    match format {
        Some((2, RATE, 16)) => {}
        other => {
            return Err(format!(
                "WAV format {other:?}, wanted 2 channels, 48 kHz, 16-bit"
            ));
        }
    }
    let data = data.ok_or("the WAV file has no data")?;
    let frames = (b.len() - data) / 4;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for f in b[data..data + frames * 4].as_chunks::<4>().0 {
        left.push(i16::from_le_bytes([f[0], f[1]]));
        right.push(i16::from_le_bytes([f[2], f[3]]));
    }
    Ok((left, right))
}

/// One window's fit: `x ≈ a·sin + b·cos`, and the RMS of what remains.
#[derive(Clone, Copy, Debug)]
struct Fit {
    a: f64,
    b: f64,
    residual: f64,
}

fn fit(x: &[i16]) -> Fit {
    let n = x.len() as f64;
    let (mut a, mut b) = (0.0, 0.0);
    for (i, &v) in x.iter().enumerate() {
        let t = 2.0 * PI * i as f64 / 48.0;
        a += f64::from(v) * t.sin();
        b += f64::from(v) * t.cos();
    }
    a *= 2.0 / n;
    b *= 2.0 / n;
    let mut r = 0.0;
    for (i, &v) in x.iter().enumerate() {
        let t = 2.0 * PI * i as f64 / 48.0;
        let e = f64::from(v) - a * t.sin() - b * t.cos();
        r += e * e;
    }
    Fit {
        a,
        b,
        residual: (r / n).sqrt(),
    }
}

struct Analysis {
    /// First frame of the tone, and its length in frames.
    start: usize,
    frames: usize,
    windows: usize,
    /// Windows that are not the sine: (index, fit).
    bad: Vec<(usize, Fit)>,
    /// Frames where the channels differ.
    channel_mismatch: usize,
    frequency: f64,
    before: f64,
    after: f64,
    /// Seconds into the tone where the amplitude fell, per fall.
    changes: Vec<f64>,
    worst_residual: f64,
}

fn analyse(left: &[i16], right: &[i16]) -> Option<Analysis> {
    // The tone is A·sin(2πk/48) from k = 0: its first frame is 0 and its
    // second the first non-zero one; its length is a whole number of
    // cycles, so its last frame is non-zero.
    let first = left.iter().position(|&v| v != 0)?;
    let last = left.iter().rposition(|&v| v != 0)?;
    let start = first.checked_sub(1)?;
    let frames = last + 1 - start;
    let windows = frames / WINDOW;
    let fits: Vec<Fit> = (0..windows)
        .map(|w| fit(&left[start + w * WINDOW..start + (w + 1) * WINDOW]))
        .collect();
    let level = |f: &Fit| f.a.hypot(f.b);
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    let before = median(fits.iter().take(windows / 4).map(level).collect());
    let after = median(fits.iter().skip(windows - windows / 4).map(level).collect());
    let mut changes = Vec::new();
    let mut high = true;
    for (w, f) in fits.iter().enumerate() {
        let l = level(f);
        if high && l < 0.75 * before {
            changes.push(w as f64 * WINDOW as f64 / f64::from(RATE));
            high = false;
        } else if !high && l > 0.9 * before {
            high = true;
        }
    }
    // A window is off the sine if the fit leaves a residual (a break
    // inside it), if its phase is not the previous window's (a break at
    // its start: frames dropped or repeated), or if it is too quiet.
    let wrap = |mut d: f64| {
        while d > PI {
            d -= 2.0 * PI;
        }
        while d < -PI {
            d += 2.0 * PI;
        }
        d
    };
    let mut bad = Vec::new();
    let mut worst_residual: f64 = 0.0;
    // Phase drift over the good windows, for the frequency.
    let mut drift = 0.0;
    let mut drift_windows = 0usize;
    let mut prev: Option<f64> = None;
    for (w, f) in fits.iter().enumerate() {
        let l = level(f);
        let p = f.b.atan2(f.a);
        let step = prev.map_or(0.0, |q| wrap(p - q));
        if f.residual > 0.01 * l || step.abs() > 0.01 || l < 0.25 * AMPLITUDE {
            bad.push((w, *f));
        } else {
            worst_residual = worst_residual.max(f.residual / l.max(1.0));
            drift += step;
            drift_windows += 1;
        }
        prev = Some(p);
    }
    let span = drift_windows as f64 * WINDOW as f64 / f64::from(RATE);
    let frequency = 1000.0 + (drift / (2.0 * PI)) / span.max(1e-9);
    let channel_mismatch = left[start..=last]
        .iter()
        .zip(&right[start..=last])
        .filter(|(l, r)| l != r)
        .count();
    Some(Analysis {
        start,
        frames,
        windows,
        bad,
        channel_mismatch,
        frequency,
        before,
        after,
        changes,
        worst_residual,
    })
}

/// `cargo xtask test --m10`.
pub fn run() -> Result<()> {
    let seconds: u32 = std::env::var("VROS_M10_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    let change = seconds / 2;
    // TCG delays a thread's wake-up by up to ~70 ms at times (M5's
    // reservation checks saw 56-70 ms on Windows CI), so there `audio`
    // writes further ahead; the period stays 10 ms.
    let lead = if qemu::accelerated() { 4 } else { 12 };
    build::set_m10_times(seconds, change, lead);
    let image = build::image(build::Kind::M10, None)?;
    println!("M10 image: {}", image.summary());
    let wav = root().join("build").join("m10.wav");
    let _ = std::fs::remove_file(&wav);
    qemu::set_audio_wav(Some(&wav));
    println!(
        "M10: playing {seconds} s of tone (QEMU writes {})",
        wav.display()
    );
    let session = boot_with(
        &image.path,
        4,
        false,
        Duration::from_secs(u64::from(seconds) + 180),
        &mut |_| Vec::new(),
    );
    qemu::set_audio_wav(None);
    let session = session?;
    let mut checks = Vec::new();
    let driver = line(&session, "audio-hda: controller");
    let service = line(&session, "audio: controller");
    checks.push(Check {
        name: "audio-hda finds the codec's output path; audio runs in its reservation",
        ok: driver.is_some() && service.is_some_and(|l| l.contains("reserved CPU time")),
        detail: format!(
            "{}; {}",
            driver.unwrap_or("no driver line"),
            service.unwrap_or("no audio line")
        ),
    });
    let total = seconds as usize * RATE as usize;
    // Where QEMU must pace the codec by its own timer, it drops its 8 KiB
    // buffer (2048 frames) whole when the host stalls, and traces it.
    let overruns = session.qemu_errors.matches("hda_audio_overrun").count();
    let dropped = overruns * 2048;
    let qemu_note = if overruns > 0 {
        format!("; QEMU dropped {overruns} x 2048 frames itself (its hda_audio_overrun trace)")
    } else {
        String::new()
    };
    let analysis = read_wav(&wav).map(|(l, r)| analyse(&l, &r));
    let (a, wav_error) = match analysis {
        Ok(Some(a)) => (Some(a), String::new()),
        Ok(None) => (None, "no tone in the WAV file".into()),
        Err(e) => (None, e),
    };
    checks.push(Check {
        name: "the captured tone is exactly as long as what was played (no frame dropped or repeated)",
        ok: a.as_ref().is_some_and(|a| a.frames + dropped == total),
        detail: match &a {
            Some(a) => format!(
                "{} frames ({:.3} s) from frame {} of the WAV file; played {total}{qemu_note}",
                a.frames,
                a.frames as f64 / f64::from(RATE),
                a.start
            ),
            None => wav_error.clone(),
        },
    });
    checks.push(Check {
        name: "1 kHz ± 1 Hz",
        ok: a
            .as_ref()
            .is_some_and(|a| (a.frequency - 1000.0).abs() <= 1.0),
        detail: a.as_ref().map_or(wav_error.clone(), |a| {
            format!(
                "{:.4} Hz from the phase over {:.1} s",
                a.frequency,
                a.frames as f64 / f64::from(RATE)
            )
        }),
    });
    // The one window allowed to be off the sine is the one where the
    // volume changed.
    let change_window = |a: &Analysis| {
        a.changes
            .first()
            .map(|s| (s * f64::from(RATE) / WINDOW as f64).round() as usize)
    };
    checks.push(Check {
        name: "no gaps: every 10 ms window is the sine (one allowed at the volume change)",
        ok: a.as_ref().is_some_and(|a| {
            let cw = change_window(a);
            let elsewhere = a
                .bad
                .iter()
                .filter(|(w, _)| !cw.is_some_and(|c| w.abs_diff(c) <= 1))
                .count();
            a.channel_mismatch == 0
                && a.bad.len() - elsewhere <= 1
                && elsewhere <= 2 * overruns
        }),
        detail: a.as_ref().map_or(wav_error.clone(), |a| {
            let shown: Vec<String> = a
                .bad
                .iter()
                .take(5)
                .map(|(w, f)| {
                    format!(
                        "window {w} ({:.2} s): sin {:.0} cos {:.0} residual {:.1}",
                        *w as f64 * WINDOW as f64 / f64::from(RATE),
                        f.a,
                        f.b,
                        f.residual
                    )
                })
                .collect();
            format!(
                "{} windows, {} off the sine{}{}; worst residual elsewhere {:.4}% of the level; channels differ in {} frames{qemu_note}",
                a.windows,
                a.bad.len(),
                if shown.is_empty() { "" } else { ": " },
                shown.join("; "),
                a.worst_residual * 100.0,
                a.channel_mismatch
            )
        }),
    });
    checks.push(Check {
        name: "the scripted volume change (50%) appears in the captured amplitude",
        ok: a.as_ref().is_some_and(|a| {
            let at = a.changes.first().copied().unwrap_or(-1.0);
            (a.before / AMPLITUDE - 1.0).abs() < 0.01
                && (a.after / (AMPLITUDE / 2.0) - 1.0).abs() < 0.01
                && a.changes.len() == 1
                && at >= f64::from(change) - 1.0
                && at <= f64::from(change) + 10.0
        }),
        detail: a.as_ref().map_or(wav_error.clone(), |a| {
            format!(
                "amplitude {:.0} before, {:.0} after; fell {} time(s), first at {:.2} s into the tone (volume set after {change} s)",
                a.before,
                a.after,
                a.changes.len(),
                a.changes.first().copied().unwrap_or(-1.0)
            )
        }),
    });
    let played = line(&session, "m10check: tone played ");
    let panel = line(&session, "m10check: panel: under-runs device ");
    let count = |l: Option<&str>, after: &str| -> Option<u64> {
        l?.split(after)
            .nth(1)?
            .split([' ', ','])
            .next()?
            .parse()
            .ok()
    };
    let stream_underruns = count(played, "s, ");
    let device = count(panel, "under-runs device ");
    let streams = count(panel, " streams ");
    let period =
        line(&session, "m10check: panel: running").or(line(&session, "m10check: panel: idle"));
    checks.push(Check {
        name: "0 under-runs with a 10 ms period",
        ok: device == Some(0)
            && streams == Some(0)
            && stream_underruns == Some(0)
            && period.is_some_and(|l| l.contains("period 10 ms")),
        detail: format!(
            "{}; {}; {}",
            played.unwrap_or("no tone line"),
            panel.unwrap_or("no panel line"),
            period.unwrap_or("no period line")
        ),
    });
    let shown: Vec<&str> = session
        .lines
        .iter()
        .filter_map(|(_, l)| l.split("m10check: panel: ").nth(1))
        .collect();
    checks.push(Check {
        name: "the audio panel shows the device, the stream and its volume",
        ok: shown.iter().any(|l| l.starts_with("device "))
            && shown
                .iter()
                .any(|l| l.starts_with("stream m10tone/tone volume 50%")),
        detail: shown.join(" | "),
    });
    checks.push(Check {
        name: "m10check ends cleanly",
        ok: session.failure.is_none()
            && line(&session, "supervisor: m10tone (pid")
                .is_some_and(|l| l.contains("exited with 0"))
            && line(&session, "supervisor: shell (pid")
                .is_some_and(|l| l.contains("exited with 0")),
        detail: session
            .failure
            .clone()
            .unwrap_or_else(|| format!("{:.0} s", session.elapsed)),
    });
    let ok = checks.iter().all(|c| c.ok);
    let report = session_report(
        &format!(
            "VROS M10 audio, 4 CPU(s) ({}), {seconds} s tone, lead {lead} periods\nimage sha256 {}",
            accel_label(),
            image.sha256
        ),
        &session,
        &checks,
    );
    print_report("m10-report.txt", &report, ok);
    if ok {
        println!("M10 checks: PASSED (reports in build/)");
        Ok(())
    } else {
        Err("M10 checks FAILED (reports in build/)".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, drop_at: Option<usize>, half_from: usize) -> Vec<i16> {
        let mut out = vec![0i16; 960];
        let mut k = 0;
        while k < frames {
            if Some(k) == drop_at {
                k += 2048;
                continue;
            }
            let a = if k >= half_from {
                AMPLITUDE / 2.0
            } else {
                AMPLITUDE
            };
            out.push((a * (2.0 * PI * k as f64 / 48.0).sin()).round() as i16);
            k += 1;
        }
        out.extend([0i16; 960]);
        out
    }

    #[test]
    fn a_clean_tone_has_no_bad_window() {
        let t = tone(480_000, None, 240_000);
        let a = analyse(&t, &t).unwrap();
        assert_eq!(a.frames, 480_000);
        assert_eq!(a.changes.len(), 1);
        assert!(a.bad.len() <= 1, "{:?}", a.bad);
        assert!((a.frequency - 1000.0).abs() < 0.01);
    }

    #[test]
    fn a_dropped_chunk_is_found() {
        let t = tone(480_000, Some(150_000 + 100), 240_000);
        let a = analyse(&t, &t).unwrap();
        assert_eq!(a.frames + 2048, 480_000);
        let near = |w: usize, at: usize| w.abs_diff(at / WINDOW) <= 1;
        assert!(a.bad.iter().any(|(w, _)| near(*w, 150_000)), "{:?}", a.bad);
        assert!(a.bad.len() <= 3);
        assert!((a.frequency - 1000.0).abs() < 1.0);
    }
}
