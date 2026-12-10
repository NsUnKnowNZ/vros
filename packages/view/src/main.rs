//! `view`: an image viewer (docs/plans/M16.md step 5). PNG, JPEG and QOI
//! files in the home directory (permission `home`), fitted to the window
//! or zoomed. Uses the decoders the tree already has (`png`, `zune-jpeg`,
//! `vros-qoi`).
//!
//! `view [FILE]`: that picture, then the others in its folder. Keys: n or
//! Right next, p or Left previous, + and - zoom, 0 fit, h j k l pan.
#![forbid(unsafe_code)]

use std::fs;
use vros_app::{Face, Input, Paint, Painter, Rect, Size, Window, usage};

fn main() {
    if let Err(why) = run() {
        println!("view: {why}");
        std::process::exit(1);
    }
}

/// A decoded picture: width, height, pixels as 0xAARRGGBB (opaque).
struct Picture {
    w: u32,
    h: u32,
    px: Vec<u32>,
}

fn is_picture(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".qoi"]
        .iter()
        .any(|e| l.ends_with(e))
}

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

fn decode(data: &[u8]) -> Result<Picture, String> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => {
            let mut d = png::Decoder::new(std::io::Cursor::new(data));
            d.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
            let mut r = d.read_info().map_err(|e| e.to_string())?;
            let mut buf = vec![0; r.output_buffer_size().ok_or("PNG too large")?];
            let f = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
            let buf = &buf[..f.buffer_size()];
            // Transparent parts over a mid grey.
            let over = |c: u8, a: u8| {
                ((u32::from(c) * u32::from(a) + 128 * (255 - u32::from(a))) / 255) as u8
            };
            let px: Vec<u32> = match f.color_type {
                png::ColorType::Rgb => buf
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|p| rgb(p[0], p[1], p[2]))
                    .collect(),
                png::ColorType::Rgba => buf
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| rgb(over(p[0], p[3]), over(p[1], p[3]), over(p[2], p[3])))
                    .collect(),
                png::ColorType::Grayscale => buf.iter().map(|&g| rgb(g, g, g)).collect(),
                png::ColorType::GrayscaleAlpha => buf
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| {
                        let g = over(p[0], p[1]);
                        rgb(g, g, g)
                    })
                    .collect(),
                png::ColorType::Indexed => return Err("indexed PNG not expanded".into()),
            };
            Ok(Picture {
                w: f.width,
                h: f.height,
                px,
            })
        }
        [0xFF, 0xD8, ..] => {
            let options = zune_jpeg::zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB)
                .set_max_width(1 << 14)
                .set_max_height(1 << 14);
            let mut d = zune_jpeg::JpegDecoder::new_with_options(
                zune_jpeg::zune_core::bytestream::ZCursor::new(data),
                options,
            );
            let out = d.decode().map_err(|e| format!("{e:?}"))?;
            let (w, h) = d.dimensions().ok_or("no size")?;
            let px = out
                .as_chunks::<3>()
                .0
                .iter()
                .map(|p| rgb(p[0], p[1], p[2]))
                .collect();
            Ok(Picture {
                w: w as u32,
                h: h as u32,
                px,
            })
        }
        [b'q', b'o', b'i', b'f', ..] => {
            let mut d = vros_qoi::Decoder::new(data).ok_or("bad QOI")?;
            let hd = d.header();
            let n = hd.width as usize * hd.height as usize;
            let px = (0..n)
                .map(|_| {
                    let [r, g, b, _] = d.next_rgba();
                    rgb(r, g, b)
                })
                .collect();
            Ok(Picture {
                w: hd.width,
                h: hd.height,
                px,
            })
        }
        _ => Err("not a PNG, JPEG or QOI picture".into()),
    }
}

/// `pic` scaled by `k` (box filter down, nearest up), the part that
/// shows in `w` x `h` with its top-left at `(ox, oy)` of the scaled
/// picture.
fn scaled(pic: &Picture, k: f32, w: i32, h: i32, ox: i32, oy: i32) -> (Vec<u32>, i32, i32) {
    let sw = ((pic.w as f32 * k) as i32).max(1);
    let sh = ((pic.h as f32 * k) as i32).max(1);
    let vw = sw.min(w);
    let vh = sh.min(h);
    let mut out = vec![0u32; (vw * vh) as usize];
    let inv = 1.0 / k;
    for y in 0..vh {
        let sy0 = ((y + oy) as f32 * inv) as u32;
        let sy1 = (((y + oy + 1) as f32 * inv) as u32).clamp(sy0 + 1, pic.h);
        for x in 0..vw {
            let sx0 = ((x + ox) as f32 * inv) as u32;
            let sx1 = (((x + ox + 1) as f32 * inv) as u32).clamp(sx0 + 1, pic.w);
            let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
            // At most 4x4 samples per pixel: enough for a clean fit.
            let step_y = ((sy1 - sy0) / 4).max(1);
            let step_x = ((sx1 - sx0) / 4).max(1);
            let mut yy = sy0.min(pic.h - 1);
            while yy < sy1.min(pic.h) {
                let mut xx = sx0.min(pic.w - 1);
                while xx < sx1.min(pic.w) {
                    let p = pic.px[(yy * pic.w + xx) as usize];
                    r += p >> 16 & 0xFF;
                    g += p >> 8 & 0xFF;
                    b += p & 0xFF;
                    n += 1;
                    xx += step_x;
                }
                yy += step_y;
            }
            let n = n.max(1);
            out[(y * vw + x) as usize] = 0xFF00_0000 | (r / n) << 16 | (g / n) << 8 | (b / n);
        }
    }
    (out, vw, vh)
}

struct View {
    dir: String,
    files: Vec<String>,
    at: usize,
    pic: Option<Picture>,
    /// Zoom (None: fit).
    zoom: Option<f32>,
    pan: (i32, i32),
    message: String,
}

impl View {
    fn path(&self) -> Option<String> {
        let f = self.files.get(self.at)?;
        Some(if self.dir == "/" {
            format!("/{f}")
        } else {
            format!("{}/{f}", self.dir)
        })
    }

    fn load(&mut self) {
        self.pic = None;
        self.zoom = None;
        self.pan = (0, 0);
        let Some(path) = self.path() else {
            self.message = "no pictures here".into();
            return;
        };
        match fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|d| decode(&d))
        {
            Ok(p) => {
                println!("view: {path} {}x{}", p.w, p.h);
                self.message = format!(
                    "{path}  {}x{}  ({} of {})",
                    p.w,
                    p.h,
                    self.at + 1,
                    self.files.len()
                );
                self.pic = Some(p);
            }
            Err(e) => {
                println!("view: {path}: {e}");
                self.message = format!("{path}: {e}");
            }
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut file = None;
    while let Some(a) = args.next() {
        if a == "--task" {
            args.next();
        } else {
            file = Some(a);
        }
    }
    let (dir, name) = match file
        .as_deref()
        .map(|f| f.rsplit_once('/').unwrap_or(("", f)))
    {
        Some(("", n)) => ("/".to_string(), Some(n.to_string())),
        Some((d, n)) => (d.to_string(), Some(n.to_string())),
        None => ("/".to_string(), None),
    };
    let mut files: Vec<String> = fs::read_dir(&dir)
        .map_err(|e| format!("cannot read {dir}: {e}"))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_picture(n))
        .collect();
    files.sort();
    let at = name
        .as_ref()
        .and_then(|n| files.iter().position(|f| f == n))
        .unwrap_or(0);
    let mut v = View {
        dir,
        files,
        at,
        pic: None,
        zoom: None,
        pan: (0, 0),
        message: String::new(),
    };
    let mut w = Window::open("view")?;
    v.load();
    println!("view: started, {} picture(s)", v.files.len());
    loop {
        match w.next(None) {
            Some(Input::Key(k)) => {
                let n = v.files.len().max(1);
                let step = 64;
                match (k.usage, k.ch) {
                    (usage::RIGHT, _) | (_, Some('n')) | (_, Some(' ')) => {
                        v.at = (v.at + 1) % n;
                        v.load();
                    }
                    (usage::LEFT, _) | (_, Some('p')) => {
                        v.at = (v.at + n - 1) % n;
                        v.load();
                    }
                    (_, Some('+' | '=')) => v.zoom = Some(v.zoom.unwrap_or(1.0) * 1.25),
                    (_, Some('-')) => v.zoom = Some(v.zoom.unwrap_or(1.0) / 1.25),
                    (_, Some('0')) => {
                        v.zoom = None;
                        v.pan = (0, 0);
                    }
                    (_, Some('1')) => v.zoom = Some(1.0),
                    (_, Some('h')) => v.pan.0 -= step,
                    (_, Some('l')) => v.pan.0 += step,
                    (_, Some('k')) => v.pan.1 -= step,
                    (_, Some('j')) => v.pan.1 += step,
                    _ => continue,
                }
                if let Some(path) = v.path() {
                    w.set_title(&format!("view {path}"));
                }
                w.paint(|p| paint(p, &mut v));
            }
            Some(Input::Redraw) => w.paint(|p| paint(p, &mut v)),
            Some(Input::Pasted) => {}
            Some(Input::Close) | None => return Ok(()),
        }
    }
}

fn paint(p: &mut Painter<'_, '_>, v: &mut View) {
    let t = p.t;
    let (w, h) = (p.width(), p.height());
    p.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.sunken));
    let line = p.line(Size::Small);
    let area_h = h - line - p.px(t.space[2]);
    if let Some(pic) = &v.pic {
        let fit = (w as f32 / pic.w as f32)
            .min(area_h as f32 / pic.h as f32)
            .min(1.0);
        let k = v.zoom.unwrap_or(fit).clamp(0.01, 16.0);
        let (sw, sh) = ((pic.w as f32 * k) as i32, (pic.h as f32 * k) as i32);
        // Keep the pan inside the picture.
        v.pan.0 = v.pan.0.clamp(0, (sw - w).max(0));
        v.pan.1 = v.pan.1.clamp(0, (sh - area_h).max(0));
        let (buf, bw, bh) = scaled(pic, k, w, area_h, v.pan.0, v.pan.1);
        let x = ((w - bw) / 2).max(0);
        let y = ((area_h - bh) / 2).max(0);
        p.c.blit(&buf, bw, bh, bw as usize, x, y, 255, true);
    }
    let pad = p.px(t.space[2]);
    let mw = p.text(
        Face::Sans,
        Size::Small,
        pad as f32,
        h - line,
        &v.message,
        Paint::from(&t.text.secondary),
    );
    let keys = "n/p next   +/- zoom   0 fit   h j k l move";
    let kw = p.measure(Face::Sans, Size::Small, keys);
    if mw + kw + 3.0 * pad as f32 <= w as f32 {
        p.text(
            Face::Sans,
            Size::Small,
            w as f32 - kw - pad as f32,
            h - line,
            keys,
            Paint::from(&t.text.muted),
        );
    }
}
