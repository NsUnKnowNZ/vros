//! The terminal (DESIGN.md §6.5; M6, docs/plans/M6.md step 5): what it
//! shows and how it is drawn, on any platform. Output is kept as logical
//! lines (wrapped to the grid's width when drawn, so a new size needs no
//! reflow); the last line is the prompt and the line being edited. The
//! commands themselves are the program's (`user/term`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(test)]
mod tests;

use alloc::string::String;
use alloc::vec::Vec;
use vros_ui::text::{Font, Rasterizer, Style, shape};
use vros_ui::tokens::Tokens;
use vros_ui::{Canvas, Paint, Rect, Scale};

/// The prompt before each input line.
pub const PROMPT: &str = "$ ";
/// Output lines kept.
const KEEP: usize = 1000;
/// Font number in the glyph cache.
const MONO: usize = 0;
/// HID usages the line editor acts on.
const ENTER: u16 = 0x28;
const BACKSPACE: u16 = 0x2A;

/// What a key did to the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// Nothing.
    None,
    /// The input line changed.
    Line,
    /// `Enter`: this line was entered (now part of the output).
    Entered(String),
}

/// The terminal's text.
#[derive(Debug, Default)]
pub struct Term {
    /// Finished lines, oldest first.
    lines: Vec<String>,
    /// The line being edited (after the prompt).
    input: String,
}

impl Term {
    pub fn new() -> Self {
        Self::default()
    }

    /// A key press: a character is typed, Backspace deletes, Enter
    /// enters the line.
    pub fn key(&mut self, usage: u16, ch: Option<char>) -> Edit {
        match (usage, ch) {
            (ENTER, _) => {
                let line = core::mem::take(&mut self.input);
                self.push(alloc::format!("{PROMPT}{line}"));
                Edit::Entered(line)
            }
            (BACKSPACE, _) => {
                if self.input.pop().is_some() {
                    Edit::Line
                } else {
                    Edit::None
                }
            }
            (_, Some(c)) if !c.is_control() => {
                self.input.push(c);
                Edit::Line
            }
            _ => Edit::None,
        }
    }

    /// Text pasted at the end of the input line: its first line, without
    /// control characters.
    pub fn paste(&mut self, text: &str) {
        let line = text.lines().next().unwrap_or("");
        self.input.extend(line.chars().filter(|c| !c.is_control()));
    }

    /// The line being edited.
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Adds output (lines split at `\n`).
    pub fn write(&mut self, text: &str) {
        for line in text.split('\n') {
            self.push(line.into());
        }
    }

    /// Clears the output.
    pub fn clear(&mut self) {
        self.lines.clear();
    }

    fn push(&mut self, line: String) {
        if self.lines.len() == KEEP {
            self.lines.remove(0);
        }
        self.lines.push(line);
    }

    /// The prompt line as shown.
    pub fn prompt_line(&self) -> String {
        alloc::format!("{PROMPT}{}", self.input)
    }

    /// The last `rows` rows of the grid `cols` wide: the output wrapped,
    /// then the prompt line; and the cursor's (column, row).
    pub fn rows(&self, cols: usize, rows: usize) -> (Vec<String>, (usize, usize)) {
        let cols = cols.max(1);
        let mut out: Vec<String> = Vec::new();
        let prompt = self.prompt_line();
        // Walk back from the newest line until the grid is full.
        for line in core::iter::once(&prompt).chain(self.lines.iter().rev()) {
            let mut wrapped = wrap(line, cols);
            while let Some(row) = wrapped.pop() {
                out.push(row);
            }
            if out.len() >= rows {
                break;
            }
        }
        out.truncate(rows);
        out.reverse();
        let prompt_rows = wrap(&prompt, cols);
        let last = prompt_rows.last().map_or(0, |r| r.chars().count());
        // The cursor goes after the last character; at a full row, to the
        // start of the next (drawn there once it exists).
        let row = out.len().saturating_sub(1);
        (out, (last.min(cols), row))
    }
}

/// `line` in rows of at most `cols` characters (at least one row).
fn wrap(line: &str, cols: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return alloc::vec![String::new()];
    }
    chars.chunks(cols).map(|c| c.iter().collect()).collect()
}

/// The grid on a surface: cell size and padding, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub cell_w: f32,
    pub cell_h: i32,
    pub pad: i32,
    pub cols: usize,
    pub rows: usize,
    pub style: Style,
    pub baseline: i32,
}

impl Grid {
    /// The grid for a `width × height` surface at `scale`.
    pub fn new(t: &Tokens, font: &Font<'_>, scale: f32, width: u32, height: u32) -> Self {
        let s = Scale(scale);
        let mono = t.scale.mono;
        let style = Style {
            size: mono.size * scale,
            weight: mono.weight,
            tabular: true,
        };
        let cell_w = shape(font, "M", style).width.max(1.0);
        let cell_h = s.px(mono.line_height).max(1);
        let pad = s.px(t.space[3]);
        let m = font.metrics(style.size);
        let baseline = libm::roundf((cell_h as f32 + m.ascent - m.descent) / 2.0) as i32;
        let cols = ((width as i32 - 2 * pad).max(0) as f32 / cell_w) as usize;
        let rows = ((height as i32 - 2 * pad).max(0) / cell_h) as usize;
        Grid {
            cell_w,
            cell_h,
            pad,
            cols: cols.max(1),
            rows: rows.max(1),
            style,
            baseline,
        }
    }

    /// The pixels of grid row `row`.
    pub fn row_rect(&self, row: usize, width: i32) -> Rect {
        Rect::new(0, self.pad + row as i32 * self.cell_h, width, self.cell_h)
    }
}

/// Draws rows `which` (all if `None`) of `term` on `c`: the surface's
/// background, the text in `text.primary`, the cursor as a block in
/// the task's colour.
#[allow(clippy::too_many_arguments)]
pub fn draw(
    c: &mut Canvas<'_>,
    t: &Tokens,
    grid: &Grid,
    font: &Font<'_>,
    raster: &mut Rasterizer,
    term: &Term,
    task: usize,
    which: Option<core::ops::Range<usize>>,
) {
    let width = c.width();
    let (rows, (ccol, crow)) = term.rows(grid.cols, grid.rows);
    let range = which.unwrap_or(0..grid.rows);
    let bg = Paint::from(&t.surface.base);
    if range.start == 0 && range.end >= grid.rows {
        c.fill(Rect::new(0, 0, width, c.height()), bg);
    }
    for r in range {
        let rect = grid.row_rect(r, width);
        c.fill(rect, bg);
        if let Some(text) = rows.get(r) {
            let line = shape(font, text, grid.style);
            c.text(
                raster,
                MONO,
                font,
                grid.style,
                &line,
                grid.pad as f32,
                rect.y + grid.baseline,
                Paint::from(&t.text.primary),
            );
        }
        if r == crow {
            let x = grid.pad + libm::roundf(ccol as f32 * grid.cell_w) as i32;
            let w = (libm::roundf(grid.cell_w) as i32).max(1);
            c.fill(
                Rect::new(x, rect.y, w, grid.cell_h),
                Paint::from(&t.task.color(task)),
            );
        }
    }
}
