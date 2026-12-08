//! A text console on the boot framebuffer.
//!
//! Colours follow the default "graphite" theme in DESIGN.md §9.3 (converted
//! from OKLCH to sRGB): kernel lines in `text.secondary`, user output in
//! `text.primary`, on `surface.base`. Spacing uses the token scale: 24 px
//! margins, 20 px line height for the 16 px font.
//!
//! Lines logged before the framebuffer is attached are kept (up to 8 KiB) and
//! replayed, so the whole boot log is visible.
//!
//! Drawing goes to a copy of the screen in RAM as well as to the framebuffer,
//! so scrolling never reads the framebuffer (slow device memory), and the
//! console scrolls by half a screen at a time, so a full-screen copy happens
//! once every few dozen lines rather than on every line. The console lock
//! masks interrupts, so this bounds how long printing holds them off.

use crate::log::Source;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};
use vros_bootinfo::pixel;
use vros_keel::clock;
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
    /// Copy of the framebuffer's pixels (empty if it could not be allocated).
    shadow: Vec<u32>,
    col: usize,
    row: usize,
    early: Early,
}

static CONSOLE: SpinLock<Console> = SpinLock::new(Console {
    fb: None,
    shadow: Vec::new(),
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

    fn clear(fb: &mut FrameBuffer, shadow: &mut [u32]) {
        let bg = pack(fb, BACKGROUND);
        fb.pixels.fill(bg);
        shadow.fill(bg);
    }

    /// Moves the text up by `lines` lines and clears the space below it.
    fn scroll(fb: &mut FrameBuffer, shadow: &mut [u32], lines: usize) {
        let stride = fb.stride;
        let top = MARGIN * stride;
        let shift = lines * LINE_HEIGHT * stride;
        let end = (MARGIN + Self::rows(fb) * LINE_HEIGHT) * stride;
        let bg = pack(fb, BACKGROUND);
        if shadow.len() == fb.pixels.len() {
            shadow.copy_within(top + shift..end, top);
            shadow[end - shift..end].fill(bg);
            fb.pixels[top..end].copy_from_slice(&shadow[top..end]);
        } else {
            fb.pixels.copy_within(top + shift..end, top);
            fb.pixels[end - shift..end].fill(bg);
        }
    }

    fn newline(&mut self) {
        self.col = 0;
        self.row += 1;
        if let Some(fb) = self.fb.as_mut()
            && self.row >= Self::rows(fb)
        {
            let lines = (Self::rows(fb) / 2).max(1);
            Self::scroll(fb, &mut self.shadow, lines);
            self.row -= lines;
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
                let value = pack_with(fb.format, blend(BACKGROUND, color, alpha));
                if let Some(px) = fb.pixels.get_mut(index) {
                    *px = value;
                }
                if let Some(px) = self.shadow.get_mut(index) {
                    *px = value;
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
    let mut shadow = Vec::new();
    if shadow.try_reserve_exact(fb.pixels.len()).is_ok() {
        shadow.resize(fb.pixels.len(), 0);
    }
    Console::clear(&mut fb, &mut shadow);
    let mut console = CONSOLE.lock();
    console.fb = Some(fb);
    console.shadow = shadow;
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

/// Longest time one `write` took, in TSC ticks.
static WORST_WRITE_TSC: AtomicU64 = AtomicU64::new(0);

/// Writes text to the console.
pub fn write(source: Source, s: &str) {
    let mut console = CONSOLE.lock();
    let start = clock::raw_tsc();
    console.put(source, s);
    WORST_WRITE_TSC.fetch_max(clock::raw_tsc().saturating_sub(start), Ordering::Relaxed);
}

/// Longest time one `write` took so far, in microseconds (interrupts are
/// masked for that long).
pub fn worst_write_us() -> u64 {
    crate::sched::tsc_to_ns(WORST_WRITE_TSC.load(Ordering::Relaxed)) / 1000
}
