//! Text for the UI (ARCHITECTURE.md §14, risk "text"): a line of text is
//! shaped with `rustybuzz` (the OpenType shaping rules, ligatures, kerning,
//! `tnum`) and each glyph is rasterised with `swash` into an 8-bit coverage
//! mask, at a quarter-pixel horizontal offset so glyphs sit where shaping
//! put them. Masks are cached by font, size, weight, glyph and offset.
//!
//! Sizes here are physical pixels: callers scale logical sizes by the
//! output's scale first (DESIGN.md §9.2).
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use rustybuzz::ttf_parser::Tag;
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::{Format, Vector};

#[cfg(test)]
mod tests;

/// Horizontal glyph positions are kept to a quarter pixel.
const SUBPIXEL: f32 = 4.0;

/// A font file, checked once.
pub struct Font<'a> {
    data: &'a [u8],
    shaper: rustybuzz::Face<'a>,
    swash: swash::FontRef<'a>,
    variable_weight: bool,
}

impl core::fmt::Debug for Font<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Font")
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// Vertical metrics of a font at a size, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMetrics {
    /// Baseline to the top of the tallest glyphs (positive).
    pub ascent: f32,
    /// Baseline to the bottom of the lowest glyphs (positive).
    pub descent: f32,
    /// Height of capital letters.
    pub cap_height: f32,
}

impl<'a> Font<'a> {
    /// Reads a TrueType or OpenType font (the first face of a collection).
    pub fn new(data: &'a [u8]) -> Option<Self> {
        let shaper = rustybuzz::Face::from_slice(data, 0)?;
        let swash = swash::FontRef::from_index(data, 0)?;
        let variable_weight = swash
            .variations()
            .any(|v| v.tag() == swash::tag_from_bytes(b"wght"));
        Some(Font {
            data,
            shaper,
            swash,
            variable_weight,
        })
    }

    /// Ascent, descent and cap height at `size` pixels per em.
    pub fn metrics(&self, size: f32) -> LineMetrics {
        let m = self.swash.metrics(&[]).scale(size);
        LineMetrics {
            ascent: m.ascent,
            descent: m.descent,
            cap_height: m.cap_height,
        }
    }

    /// Whether the font has a weight axis (a variable font).
    pub fn has_weight_axis(&self) -> bool {
        self.variable_weight
    }
}

/// How to shape: size in pixels per em, weight (100-900; used by variable
/// fonts only) and whether numbers use tabular figures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Style {
    pub size: f32,
    pub weight: f32,
    pub tabular: bool,
}

/// One glyph of a shaped line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    /// Glyph index in the font.
    pub id: u16,
    /// Pen position of its origin from the line's start, in pixels.
    pub x: f32,
    /// Offset above the baseline, in pixels.
    pub y: f32,
    /// Byte index in the text of the cluster it belongs to.
    pub cluster: u32,
}

/// A shaped line of text.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    pub glyphs: Vec<Glyph>,
    /// Advance width of the whole line, in pixels.
    pub width: f32,
}

/// Shapes one line of left-to-right text.
pub fn shape(font: &Font<'_>, text: &str, style: Style) -> Line {
    let mut face = font.shaper.clone();
    if font.variable_weight {
        face.set_variations(&[rustybuzz::Variation {
            tag: Tag::from_bytes(b"wght"),
            value: style.weight,
        }]);
    }
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(text);
    buffer.set_direction(rustybuzz::Direction::LeftToRight);
    let features = [rustybuzz::Feature::new(Tag::from_bytes(b"tnum"), 1, ..)];
    let features: &[rustybuzz::Feature] = if style.tabular { &features } else { &[] };
    let shaped = rustybuzz::shape(&face, features, buffer);
    let scale = style.size / face.units_per_em() as f32;
    let mut pen = 0.0;
    let glyphs = shaped
        .glyph_infos()
        .iter()
        .zip(shaped.glyph_positions())
        .map(|(info, pos)| {
            let g = Glyph {
                id: info.glyph_id as u16,
                x: pen + pos.x_offset as f32 * scale,
                y: pos.y_offset as f32 * scale,
                cluster: info.cluster,
            };
            pen += pos.x_advance as f32 * scale;
            g
        })
        .collect();
    Line { glyphs, width: pen }
}

/// An 8-bit coverage mask and where it sits relative to the glyph origin.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mask {
    /// Left edge, in pixels right of the origin's whole pixel.
    pub left: i32,
    /// Top edge, in pixels above the baseline.
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// `width × height` coverage values, row by row.
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    font: usize,
    size: u32,
    weight: u32,
    glyph: u16,
    quarter: u8,
}

/// Rasterises glyphs and keeps their masks.
pub struct Rasterizer {
    context: ScaleContext,
    cache: BTreeMap<Key, Mask>,
    bytes: usize,
}

impl core::fmt::Debug for Rasterizer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Rasterizer")
            .field("glyphs", &self.cache.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self::new()
    }
}

/// Splits a pen position into whole pixels and quarter-pixel steps.
pub fn split_x(x: f32) -> (i32, u8) {
    let q = libm::floorf(x * SUBPIXEL + 0.5) as i32;
    (
        q.div_euclid(SUBPIXEL as i32),
        q.rem_euclid(SUBPIXEL as i32) as u8,
    )
}

impl Rasterizer {
    pub fn new() -> Self {
        Rasterizer {
            context: ScaleContext::new(),
            cache: BTreeMap::new(),
            bytes: 0,
        }
    }

    /// Glyphs and bytes held in the cache.
    pub fn cached(&self) -> (usize, usize) {
        (self.cache.len(), self.bytes)
    }

    /// The coverage mask of `glyph` at `style`, shifted right by `quarter`
    /// quarter pixels. `font_id` names the font in the cache.
    pub fn mask(
        &mut self,
        font_id: usize,
        font: &Font<'_>,
        style: Style,
        glyph: u16,
        quarter: u8,
    ) -> &Mask {
        let key = Key {
            font: font_id,
            size: (style.size * 64.0) as u32,
            weight: style.weight as u32,
            glyph,
            quarter,
        };
        if !self.cache.contains_key(&key) {
            let mut builder = self
                .context
                .builder(font.swash)
                .size(style.size)
                .hint(false);
            if font.variable_weight {
                builder = builder.variations([("wght", style.weight)]);
            }
            let mut scaler = builder.build();
            let image = Render::new(&[Source::Outline])
                .format(Format::Alpha)
                .offset(Vector::new(f32::from(quarter) / SUBPIXEL, 0.0))
                .render(&mut scaler, glyph);
            let mask = image.map_or_else(Mask::default, |i| Mask {
                left: i.placement.left,
                top: i.placement.top,
                width: i.placement.width,
                height: i.placement.height,
                data: i.data,
            });
            self.bytes += mask.data.len();
            self.cache.insert(key, mask);
        }
        &self.cache[&key]
    }
}
