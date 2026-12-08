//! A text console on the boot framebuffer.
//!
//! Colours follow the default "graphite" theme in DESIGN.md §9.3 (converted
//! from OKLCH to sRGB): kernel lines in `text.secondary`, user output in
//! `text.primary`, on `surface.base`. Spacing uses the token scale: 24 px
//! margins, 20 px line height for the 16 px font.
//!
//! Lines logged before the framebuffer is attached are kept (up to 8 KiB) and
//! replayed, so the whole boot log is visible.

use crate::log::Source;
use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};
use vros_bootinfo::pixel;
use vros_keel::framebuffer::FrameBuffer;
use vros_keel::sync::SpinLock;

const MARGIN: usize = 24;
const LINE_HEIGHT: usize = 20;
const FONT: RasterHeight = RasterHeight::Size16;
const WEIGHT: FontWeight = FontWeight::Regular;
const GLYPH_WIDTH: usize = get_raster_width(WEIGHT, FONT);

/// `surface.base`, `text.primary`, `text.secondary` as sRGB.
const BACKGROUND: (u8, u8, u8) = (0x17, 0x16, 0x14);
const PRIMARY: (u8, u8, u8) = (0xF0, 0xEE, 0xEA);
const SECONDARY: (u8, u8, u8) = (0xB6, 0xB3, 0xAE);

const EARLY_BYTES: usize = 8192;
const EARLY_PIECES: usize = 128;

/// Text logged before the framebuffer exists. Fixed-size: the heap is not
/// available that early.
struct Early {
    bytes: [u8; EARLY_BYTES],
    len: usize,
    pieces: [(usize, Source); EARLY_PIECES],
    count: usize,
}

struct Console {
    fb: Option<FrameBuffer>,
    col: usize,
    row: usize,
    early: Early,
}

static CONSOLE: SpinLock<Console> = SpinLock::new(Console {
    fb: None,
    col: 0,
    row: 0,
    early: Early {
        bytes: [0; EARLY_BYTES],
        len: 0,
        pieces: [(0, Source::Kernel); EARLY_PIECES],
        count: 0,
    },
});

fn pack(fb: &FrameBuffer, (r, g, b): (u8, u8, u8)) -> u32 {
    let (r, g, b) = (u32::from(r), u32::from(g), u32::from(b));
    if fb.format == pixel::RGBX {
        r | g << 8 | b << 16
    } else {
        b | g << 8 | r << 16
    }
}

fn blend(bg: (u8, u8, u8), fg: (u8, u8, u8), alpha: u8) -> (u8, u8, u8) {
    let mix = |b: u8, f: u8| {
        ((u32::from(b) * (255 - u32::from(alpha)) + u32::from(f) * u32::from(alpha)) / 255) as u8
    };
    (mix(bg.0, fg.0), mix(bg.1, fg.1), mix(bg.2, fg.2))
}

impl Console {
    fn columns(fb: &FrameBuffer) -> usize {
        (fb.width.saturating_sub(2 * MARGIN) / GLYPH_WIDTH).max(1)
    }

    fn rows(fb: &FrameBuffer) -> usize {
        (fb.height.saturating_sub(2 * MARGIN) / LINE_HEIGHT).max(1)
    }

    fn clear(fb: &mut FrameBuffer) {
        let bg = pack(fb, BACKGROUND);
        fb.pixels.fill(bg);
    }

    fn scroll(fb: &mut FrameBuffer) {
        let stride = fb.stride;
        let top = MARGIN * stride;
        let shift = LINE_HEIGHT * stride;
        let end = (MARGIN + Self::rows(fb) * LINE_HEIGHT) * stride;
        fb.pixels.copy_within(top + shift..end, top);
        let bg = pack(fb, BACKGROUND);
        fb.pixels[end - shift..end].fill(bg);
    }

    fn newline(&mut self) {
        self.col = 0;
        self.row += 1;
        if let Some(fb) = self.fb.as_mut()
            && self.row >= Self::rows(fb)
        {
            Self::scroll(fb);
            self.row = Self::rows(fb) - 1;
        }
    }

    fn draw(&mut self, c: char, color: (u8, u8, u8)) {
        let Some(fb) = self.fb.as_mut() else { return };
        let raster = get_raster(c, WEIGHT, FONT).or_else(|| get_raster('?', WEIGHT, FONT));
        let Some(raster) = raster else { return };
        let x0 = MARGIN + self.col * GLYPH_WIDTH;
        let y0 = MARGIN + self.row * LINE_HEIGHT + (LINE_HEIGHT - raster.height()) / 2;
        for (dy, row) in raster.rows().enumerate() {
            for (dx, &alpha) in row.iter().enumerate() {
                let index = (y0 + dy) * fb.stride + x0 + dx;
                if let Some(px) = fb.pixels.get_mut(index) {
                    *px = pack_with(fb.format, blend(BACKGROUND, color, alpha));
                }
            }
        }
    }

    fn put(&mut self, source: Source, s: &str) {
        let Some(fb) = self.fb.as_ref() else {
            let e = &mut self.early;
            if e.len + s.len() <= EARLY_BYTES && e.count < EARLY_PIECES {
                e.pieces[e.count] = (e.len, source);
                e.count += 1;
                e.bytes[e.len..e.len + s.len()].copy_from_slice(s.as_bytes());
                e.len += s.len();
            }
            return;
        };
        let columns = Self::columns(fb);
        let color = if source == Source::Kernel {
            SECONDARY
        } else {
            PRIMARY
        };
        for c in s.chars() {
            match c {
                '\n' => self.newline(),
                '\r' => self.col = 0,
                c => {
                    if self.col >= columns {
                        self.newline();
                    }
                    self.draw(c, color);
                    self.col += 1;
                }
            }
        }
    }
}

fn pack_with(format: u32, (r, g, b): (u8, u8, u8)) -> u32 {
    let (r, g, b) = (u32::from(r), u32::from(g), u32::from(b));
    if format == pixel::RGBX {
        r | g << 8 | b << 16
    } else {
        b | g << 8 | r << 16
    }
}

/// Starts drawing on `fb`, replaying everything logged so far.
pub fn attach(mut fb: FrameBuffer) {
    Console::clear(&mut fb);
    let mut console = CONSOLE.lock();
    console.fb = Some(fb);
    let (bytes, len, pieces, count) = (
        console.early.bytes,
        console.early.len,
        console.early.pieces,
        console.early.count,
    );
    console.early.len = 0;
    console.early.count = 0;
    for i in 0..count {
        let (start, source) = pieces[i];
        let end = if i + 1 < count { pieces[i + 1].0 } else { len };
        // Pieces were whole `&str`s, so the boundaries are valid UTF-8.
        if let Ok(text) = core::str::from_utf8(&bytes[start..end]) {
            console.put(source, text);
        }
    }
}

/// Writes text to the console.
pub fn write(source: Source, s: &str) {
    CONSOLE.lock().put(source, s);
}
