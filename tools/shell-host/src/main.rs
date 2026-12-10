//! `shell-host`: the shell on `platform-host`, in a window on Windows or
//! Linux (`cargo xtask shell-host [--scale 1.5] [--size 1920x1080]`).
//! `--headless <file.png>` composes one frame without a window and saves
//! it; the tests compare that with the VROS golden screenshots, so the
//! window shows exactly what VROS shows.
#![forbid(unsafe_code)]

use platform_host::HostPlatform;
use vros_shell::{Fonts, NoApps, Shell};
use vros_ui::Paint;
use vros_ui::platform::{Event, Platform};
use vros_ui::text::Font;
use vros_ui::tokens::Tokens;

const SANS: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexSans-Variable.ttf");
const MONO: &[u8] = include_bytes!("../../../assets/fonts/IBMPlexMono-Regular.ttf");
const APPS: &str = include_str!("../../../system/apps.toml");

struct Args {
    scale: f32,
    size: (u32, u32),
    headless: Option<String>,
    /// With `--headless`: `Super` held, so the frame shows the peek.
    peek: bool,
    /// With `--headless`: a first start, so the frame shows the welcome lines.
    welcome: bool,
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        scale: 1.0,
        size: (1920, 1080),
        headless: None,
        peek: false,
        welcome: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--scale" => {
                a.scale = value()?.parse().map_err(|_| "--scale takes a number")?;
                if !(1.0..=3.0).contains(&a.scale) {
                    return Err("--scale is 1 to 3".into());
                }
            }
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').ok_or("--size is WIDTHxHEIGHT")?;
                a.size = (
                    w.parse().map_err(|_| "bad width")?,
                    h.parse().map_err(|_| "bad height")?,
                );
            }
            "--headless" => a.headless = Some(value()?),
            "--peek" => a.peek = true,
            "--welcome" => a.welcome = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

/// The shell's frame at `size` and `scale`, composed without a window.
pub fn headless_frame(size: (u32, u32), scale: f32) -> Result<Vec<u32>, String> {
    frame(size, scale, false, false)
}

/// The frame at start, or (`peek`) with Command closed and `Super` held
/// long enough for the peek: the spine, the ground strip and the keys.
fn frame(size: (u32, u32), scale: f32, peek: bool, welcome: bool) -> Result<Vec<u32>, String> {
    let tokens = Tokens::base();
    let background = Paint::from(&tokens.surface.sunken);
    let mut p = HostPlatform::headless(size.0, size.1, scale, background);
    let fonts = fonts()?;
    let mut shell =
        Shell::start(&mut p, tokens, fonts, Vec::new(), true).map_err(|e| format!("{e:?}"))?;
    if welcome {
        shell.first_start(&mut p);
    }
    if peek {
        use vros_shell::usage;
        use vros_ui::platform::modifier;
        let key = |usage, modifiers, pressed| {
            Event::Key(vros_ui::platform::Key {
                usage,
                modifiers,
                ch: None,
                pressed,
                repeat: false,
                time_ns: 0,
            })
        };
        shell.handle(&mut p, &mut NoApps, key(usage::ESCAPE, 0, true));
        shell.handle(&mut p, &mut NoApps, key(usage::ESCAPE, 0, false));
        shell.handle(
            &mut p,
            &mut NoApps,
            key(usage::LEFT_SUPER, modifier::SUPER, true),
        );
        let later = p.now_ns() + 2 * vros_shell::lens::PEEK_NS;
        shell.tick(&mut p, later);
    }
    p.request_frame();
    p.next_event(Some(0));
    Ok(p.frame().to_vec())
}

fn fonts() -> Result<Fonts<'static>, String> {
    Ok(Fonts {
        sans: Font::new(SANS).ok_or("IBM Plex Sans is not a font")?,
        mono: Font::new(MONO).ok_or("IBM Plex Mono is not a font")?,
    })
}

fn save_png(path: &str, size: (u32, u32), frame: &[u32]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), size.0, size.1);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let rgb: Vec<u8> = frame
        .iter()
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
        .collect();
    encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(&rgb))
        .map_err(|e| e.to_string())
}

fn run() -> Result<(), String> {
    let a = args()?;
    if let Some(path) = a.headless {
        let frame = frame(a.size, a.scale, a.peek, a.welcome)?;
        return save_png(&path, a.size, &frame);
    }
    let tokens = Tokens::base();
    let background = Paint::from(&tokens.surface.sunken);
    let title = format!("VROS shell ({}x{}, scale {})", a.size.0, a.size.1, a.scale);
    let mut p = HostPlatform::window(&title, a.size.0, a.size.1, a.scale, background)?;
    // The apps list shows in the Command surface; starting one needs VROS.
    let apps = vros_shell::command::parse_apps(APPS)?;
    let mut shell =
        Shell::start(&mut p, tokens, fonts()?, apps, true).map_err(|e| format!("{e:?}"))?;
    loop {
        let deadline = shell.deadline(p.now_ns());
        match p.next_event(deadline) {
            Some(Event::Close) => return Ok(()),
            Some(e) => {
                if !shell.handle(&mut p, &mut NoApps, e) {
                    return Ok(());
                }
            }
            None => {}
        }
        let now = p.now_ns();
        shell.tick(&mut p, now);
    }
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("shell-host: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden(name: &str) -> (u32, u32, Vec<u8>) {
        let path = format!("{}/../../tests/golden/{name}", env!("CARGO_MANIFEST_DIR"));
        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    /// The host window shows exactly what VROS shows: the headless frame
    /// equals the golden screenshots taken in QEMU.
    #[test]
    fn host_frame_matches_vros_goldens() {
        for (scale, name) in [(1.0, "shell-1.0.png"), (1.5, "shell-1.5.png")] {
            let (w, h, want) = golden(name);
            let frame = headless_frame((w, h), scale).unwrap();
            let got: Vec<u8> = frame
                .iter()
                .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8])
                .collect();
            let differ = got
                .chunks(3)
                .zip(want.chunks(3))
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(differ, 0, "{name}: {differ} pixels differ");
        }
    }
}
