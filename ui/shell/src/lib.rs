//! The shell (DESIGN.md §6.1). Milestone 5 shows two of its surfaces: the
//! rail (a 4 px strip on the left edge, one segment per task, the current
//! one lit in its colour) and the Command surface, empty (its input line
//! with the placeholder). Everything is drawn from design tokens at the
//! output's scale, on any [`Platform`]: `platform-vros` on VROS,
//! `platform-host` in a window on the development machine.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use vros_ui::platform::{Error, Event, Output, Placement, Platform, SurfaceId};
use vros_ui::text::{Font, Rasterizer, Style, shape};
use vros_ui::tokens::{Color, Tokens};
use vros_ui::{Canvas, Paint, Rect, Scale};

#[cfg(test)]
mod tests;

/// What the input line shows while empty.
pub const PLACEHOLDER: &str = "Search apps, settings, processes, files and tasks";
/// The prompt before the input.
const PROMPT: &str = "\u{203A}";
/// Rail segment length, logical px.
const SEGMENT: f32 = 40.0;
/// The Command surface's top edge, as a fraction of the output's height.
const COMMAND_TOP: f32 = 0.2;
/// Font numbers in the glyph cache.
const SANS: usize = 0;

/// The fonts the shell draws with (IBM Plex, DESIGN.md §7).
pub struct Fonts<'a> {
    pub sans: Font<'a>,
    pub mono: Font<'a>,
}

/// Where the shell's surfaces go on an output, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub rail: Rect,
    pub command: Rect,
}

impl Layout {
    pub fn new(t: &Tokens, out: &Output) -> Self {
        let s = Scale(out.scale);
        let (w, h) = (out.width as i32, out.height as i32);
        let rail = Rect::new(0, 0, s.px(t.layout.rail_width), h);
        let margin = s.px(t.space[8]);
        let cw = s.px(t.layout.command_width).min(w - 2 * margin).max(1);
        let ch = s.px(2.0 * t.space[5] + t.scale.body.line_height);
        let top = libm::roundf(h as f32 * COMMAND_TOP) as i32;
        Layout {
            rail,
            command: Rect::new((w - cw) / 2, top, cw, ch),
        }
    }
}

/// The rail: `tasks` segments from the top, `current` lit in its task
/// colour, the others in `line.strong`.
pub fn draw_rail(c: &mut Canvas<'_>, t: &Tokens, scale: f32, tasks: usize, current: usize) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    c.fill(Rect::new(0, 0, w, h), Paint::from(&t.surface.sunken));
    let top = t.space[5];
    for i in 0..tasks {
        let y = top + i as f32 * (SEGMENT + t.space[2]);
        let r = s.rect(0.0, y, t.layout.rail_width, SEGMENT);
        let color = if i == current {
            t.task.color(i)
        } else {
            t.line.strong
        };
        c.fill(Rect::new(0, r.y, w, r.h), Paint::from(&color));
    }
}

/// The empty Command surface: a raised panel with a hairline edge, the
/// prompt, the caret in the current task's colour, and the placeholder.
pub fn draw_command(
    c: &mut Canvas<'_>,
    t: &Tokens,
    scale: f32,
    fonts: &Fonts<'_>,
    raster: &mut Rasterizer,
    task: usize,
) {
    let s = Scale(scale);
    let (w, h) = (c.width(), c.height());
    let all = Rect::new(0, 0, w, h);
    c.fill(all, Paint(0));
    let radius = s.px(t.radius.large);
    let hair = 1;
    c.fill_rounded(all, radius, Paint::from(&t.line.hairline));
    c.fill_rounded(
        Rect::new(hair, hair, w - 2 * hair, h - 2 * hair),
        (radius - hair).max(0),
        Paint::from(&t.surface.overlay),
    );

    let body = t.scale.body;
    let style = Style {
        size: body.size * scale,
        weight: body.weight,
        tabular: false,
    };
    let m = fonts.sans.metrics(style.size);
    let pad = s.px(t.space[5]);
    let line_h = s.px(body.line_height);
    // Centre the ascent-to-descent box in the line.
    let baseline = pad + libm::roundf((line_h as f32 + m.ascent - m.descent) / 2.0) as i32;
    let mut x = pad as f32;
    let prompt = shape(&fonts.sans, PROMPT, style);
    c.text(
        raster,
        SANS,
        &fonts.sans,
        style,
        &prompt,
        x,
        baseline,
        Paint::from(&t.text.secondary),
    );
    x += prompt.width + s.px(t.space[3]) as f32;
    // The caret: focus stroke wide, cap height plus a little above and
    // below, in the task's colour (focus ring = "task").
    let caret_w = s.px(t.stroke_focus).max(1);
    let caret_h = libm::roundf(m.ascent + m.descent) as i32;
    let caret_x = libm::roundf(x) as i32;
    c.fill(
        Rect::new(
            caret_x,
            baseline - libm::roundf(m.ascent) as i32,
            caret_w,
            caret_h,
        ),
        Paint::from(&caret_color(t, task)),
    );
    x = (caret_x + caret_w + s.px(t.space[2])) as f32;
    let placeholder = shape(&fonts.sans, PLACEHOLDER, style);
    c.text(
        raster,
        SANS,
        &fonts.sans,
        style,
        &placeholder,
        x,
        baseline,
        Paint::from(&t.text.muted),
    );
}

fn caret_color(t: &Tokens, task: usize) -> Color {
    t.task.color(task)
}

/// The running shell: its surfaces on one platform.
pub struct Shell<'a> {
    tokens: Tokens,
    fonts: Fonts<'a>,
    raster: Rasterizer,
    output: Output,
    rail: SurfaceId,
    command: SurfaceId,
    tasks: usize,
    current: usize,
}

impl<'a> Shell<'a> {
    /// Makes, draws and places the shell's surfaces.
    pub fn start(p: &mut dyn Platform, tokens: Tokens, fonts: Fonts<'a>) -> Result<Self, Error> {
        let output = p.output();
        let layout = Layout::new(&tokens, &output);
        let rail = p.create_surface(layout.rail.w as u32, layout.rail.h as u32, true)?;
        let command = p.create_surface(layout.command.w as u32, layout.command.h as u32, false)?;
        let mut shell = Shell {
            tokens,
            fonts,
            raster: Rasterizer::new(),
            output,
            rail,
            command,
            tasks: 1,
            current: 0,
        };
        shell.draw(p)?;
        p.place(
            rail,
            Placement {
                x: layout.rail.x,
                y: layout.rail.y,
                opacity: 255,
                z: 1000,
            },
        )?;
        p.place(
            command,
            Placement {
                x: layout.command.x,
                y: layout.command.y,
                opacity: 255,
                z: 2000,
            },
        )?;
        Ok(shell)
    }

    fn draw(&mut self, p: &mut dyn Platform) -> Result<(), Error> {
        let layout = Layout::new(&self.tokens, &self.output);
        let scale = self.output.scale;
        let (t, tasks, current) = (&self.tokens, self.tasks, self.current);
        let full = |r: Rect| Rect::new(0, 0, r.w, r.h);
        p.draw(self.rail, &[full(layout.rail)], &mut |c| {
            draw_rail(c, t, scale, tasks, current);
        })?;
        let (fonts, raster) = (&self.fonts, &mut self.raster);
        p.draw(self.command, &[full(layout.command)], &mut |c| {
            draw_command(c, t, scale, fonts, raster, current);
        })
    }

    /// Handles one event; false once the shell should end. (Output
    /// changes come with multi-output support; M5 has one fixed output.)
    pub fn handle(&mut self, _p: &mut dyn Platform, event: Event) -> bool {
        !matches!(event, Event::Close)
    }
}
