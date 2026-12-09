//! A theme's icons (DESIGN.md §10.2; M13 step 5): the system glyphs in
//! `icons/` and app glyphs in `apps/` of an installed theme package, held
//! as a `vros-archive` (what the shell sends apps with `appproto::THEME`).
//! An icon is either one-colour SVG (drawn in the colour asked for) or
//! full-colour RGBA QOI (drawn as it is); each is made once per size and
//! kept.

use crate::{Canvas, Paint};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use vros_archive::{Archive, Node};

/// The theme package's `theme.toml` (`None` if `package` is not a theme
/// package).
pub fn package_toml(package: &[u8]) -> Option<&[u8]> {
    match Archive::parse(package)?.lookup(b"theme.toml")? {
        Node::File(f) => Some(f.data),
        _ => None,
    }
}

/// The icons of one theme, from its package `P` (bytes it owns, borrows
/// or maps).
pub struct Icons<P: AsRef<[u8]>> {
    package: P,
    /// Made icons by (name, size, colour): premultiplied ARGB.
    made: BTreeMap<(String, u32, u32), Option<Vec<u32>>>,
}

impl<P: AsRef<[u8]>> Icons<P> {
    /// The icons in a theme package (`vros-archive` bytes); none if it is
    /// not one.
    pub fn new(package: P) -> Self {
        Icons {
            package,
            made: BTreeMap::new(),
        }
    }

    /// The package back (to unmap it).
    pub fn into_package(self) -> P {
        self.package
    }

    /// The package's `theme.toml`.
    pub fn toml(&self) -> Option<&[u8]> {
        package_toml(self.package.as_ref())
    }

    /// Whether the theme has icon `name` (system glyph or app glyph).
    pub fn has(&self, name: &str) -> bool {
        self.file(name).is_some()
    }

    fn file(&self, name: &str) -> Option<(&[u8], bool)> {
        let archive = Archive::parse(self.package.as_ref())?;
        for dir in ["icons", "apps"] {
            for (ext, colour) in [("qoi", true), ("svg", false)] {
                let path = alloc::format!("{dir}/{name}.{ext}");
                if let Some(Node::File(f)) = archive.lookup(path.as_bytes()) {
                    return Some((f.data, colour));
                }
            }
        }
        None
    }

    /// Icon `name` at `size` × `size` px, one-colour icons in `color`.
    pub fn get(&mut self, name: &str, size: u32, color: Paint) -> Option<&[u32]> {
        let key = (String::from(name), size, color.0);
        if !self.made.contains_key(&key) {
            let made = self.file(name).and_then(|(data, colour)| {
                if colour {
                    qoi_icon(data, size)
                } else {
                    let svg = vros_svg::parse(core::str::from_utf8(data).ok()?).ok()?;
                    Some(svg.pixels(size, unpremultiply(color.0)))
                }
            });
            self.made.insert(key.clone(), made);
        }
        self.made.get(&key)?.as_deref()
    }

    /// Draws icon `name` at `(x, y)`, `size` px square; false if the theme
    /// has none (callers draw text or nothing instead).
    pub fn draw(
        &mut self,
        c: &mut Canvas<'_>,
        name: &str,
        x: i32,
        y: i32,
        size: u32,
        color: Paint,
    ) -> bool {
        match self.get(name, size, color) {
            Some(px) => {
                c.blit(
                    px,
                    size as i32,
                    size as i32,
                    size as usize,
                    x,
                    y,
                    255,
                    false,
                );
                true
            }
            None => false,
        }
    }
}

/// `0xAARRGGBB` premultiplied as straight RGB (for the SVG colour).
fn unpremultiply(p: u32) -> u32 {
    let a = p >> 24;
    if a == 0 {
        return 0;
    }
    let ch = |s: u32| (((p >> s) & 0xFF) * 255 / a).min(255);
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// A square RGBA QOI icon box-filtered to `size` (premultiplied, so edges
/// keep no fringe), as premultiplied ARGB.
fn qoi_icon(data: &[u8], size: u32) -> Option<Vec<u32>> {
    let mut d = vros_qoi::Decoder::new(data)?;
    let h = d.header();
    let (w, hh) = (h.width as usize, h.height as usize);
    if w == 0 || hh == 0 || size == 0 {
        return None;
    }
    // Premultiplied source.
    let mut src = Vec::with_capacity(w * hh);
    for _ in 0..w * hh {
        let [r, g, b, a] = d.next_rgba();
        let m = |c: u8| (u32::from(c) * u32::from(a) + 127) / 255;
        src.push([m(r), m(g), m(b), u32::from(a)]);
    }
    let size = size as usize;
    let mut out = Vec::with_capacity(size * size);
    for y in 0..size {
        let (y0, y1) = (y * hh / size, ((y + 1) * hh / size).max(y * hh / size + 1));
        for x in 0..size {
            let (x0, x1) = (x * w / size, ((x + 1) * w / size).max(x * w / size + 1));
            let mut sum = [0u32; 4];
            for sy in y0..y1 {
                for p in &src[sy * w + x0..sy * w + x1] {
                    for (s, v) in sum.iter_mut().zip(p) {
                        *s += v;
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)) as u32;
            let v = |i: usize| ((sum[i] + n / 2) / n).min(255);
            out.push((v(3) << 24) | (v(0) << 16) | (v(1) << 8) | v(2));
        }
    }
    Some(out)
}
