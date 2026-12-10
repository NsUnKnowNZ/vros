//! Pictures and the per-block information kept beside them.

use alloc::vec;
use alloc::vec::Vec;

/// A motion vector in eighths of a sample.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Mv {
    pub row: i16,
    pub col: i16,
}

impl Mv {
    pub const ZERO: Mv = Mv { row: 0, col: 0 };
}

/// What is remembered about each 8x8 block of a frame ("mode info").
#[derive(Clone, Copy)]
pub struct Mi {
    /// The size of the block this 8x8 belongs to.
    pub size: u8,
    pub y_mode: u8,
    pub skip: bool,
    pub tx_size: u8,
    pub segment_id: u8,
    pub interp_filter: u8,
    pub ref_frame: [i8; 2],
    /// Intra modes of the four 4x4 blocks.
    pub sub_modes: [u8; 4],
    /// Motion vectors of the four 4x4 blocks, for each reference; the
    /// fourth is the block's own.
    pub mvs: [[Mv; 4]; 2],
}

impl Default for Mi {
    fn default() -> Self {
        Self {
            size: 0,
            y_mode: 0,
            skip: false,
            tx_size: 0,
            segment_id: 0,
            interp_filter: 0,
            ref_frame: [0, -1],
            sub_modes: [0; 4],
            mvs: [[Mv::ZERO; 4]; 2],
        }
    }
}

/// One plane of samples. `data` covers whole 64x64 superblocks, so it is
/// larger than the visible `width` x `height`.
#[derive(Clone)]
pub struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane {
    fn new(width: usize, height: usize, stride: usize, rows: usize) -> Self {
        Self {
            data: vec![0; stride * rows],
            stride,
            width,
            height,
        }
    }

    /// Row `y` of the visible picture.
    pub fn row(&self, y: usize) -> &[u8] {
        &self.data[y * self.stride..y * self.stride + self.width]
    }
}

/// A decoded picture: luma and two chroma planes at half size (4:2:0).
#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// The size the stream asks the picture to be shown at.
    pub render_width: usize,
    pub render_height: usize,
    /// The specification's `color_space` (2 is BT.709, 1 BT.601).
    pub color_space: u8,
    /// Whether samples use the full 0..=255 range.
    pub full_range: bool,
    pub planes: [Plane; 3],
}

impl Frame {
    /// Adds the picture to `out` as raw 4:2:0: every row of luma, then
    /// of each chroma plane, without the padding.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        for plane in &self.planes {
            for y in 0..plane.height {
                out.extend_from_slice(plane.row(y));
            }
        }
    }

    pub(crate) fn new(width: usize, height: usize) -> Self {
        let sb_cols = (width + 63) >> 6;
        let sb_rows = (height + 63) >> 6;
        let chroma = |n: usize| (n + 1) >> 1;
        Self {
            width,
            height,
            render_width: width,
            render_height: height,
            color_space: 2,
            full_range: false,
            planes: [
                Plane::new(width, height, sb_cols * 64, sb_rows * 64),
                Plane::new(chroma(width), chroma(height), sb_cols * 32, sb_rows * 32),
                Plane::new(chroma(width), chroma(height), sb_cols * 32, sb_rows * 32),
            ],
        }
    }
}
