//! The `Platform` trait (ARCHITECTURE.md §9.3): what a UI component needs
//! from the system, so the same component runs on VROS (`platform-vros`,
//! talking to `display` and `input`) and in a window on the development
//! machine (`platform-host`, dev-only).

use crate::Rect;
use crate::canvas::Canvas;
use alloc::vec::Vec;

/// The output a component draws for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    /// Physical pixels.
    pub width: u32,
    pub height: u32,
    /// Logical-to-physical factor, 1.0 to 3.0 (DESIGN.md §6.6).
    pub scale: f32,
    /// Refresh rate in millihertz (60 Hz = 60000).
    pub refresh_mhz: u32,
}

/// An output and where it sits in the plane surfaces are placed in
/// (outputs side by side; docs/plans/M12.md).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputAt {
    /// The output's number (the display's).
    pub index: u32,
    pub x: i32,
    pub y: i32,
    pub output: Output,
}

/// A mode an output can show: size and refresh rate (millihertz).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

/// An output's frame-time record since the display started it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameStats {
    pub frames: u64,
    pub missed: u64,
    pub p50_us: u32,
    pub p99_us: u32,
    pub max_us: u32,
    /// Frames up to 1, 2, 4, 8, 16.7 and 33.3 ms, then more.
    pub histogram: [u32; 7],
}

/// A surface the platform made, by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceId(pub u32);

/// Where and how a surface is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    /// 0-255.
    pub opacity: u8,
    /// Higher is in front.
    pub z: i32,
}

/// Modifier bits of [`Key::modifiers`] (the same as the input service's).
pub mod modifier {
    pub const SHIFT: u8 = 1;
    pub const CTRL: u8 = 2;
    pub const ALT: u8 = 4;
    pub const SUPER: u8 = 8;
}

/// A key going down, repeating, or up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Key {
    /// HID usage (keyboard page 7).
    pub usage: u16,
    pub pressed: bool,
    /// An auto-repeat of a held key.
    pub repeat: bool,
    /// [`modifier`] bits held.
    pub modifiers: u8,
    /// The character it types (none for keys that type none, and with
    /// Ctrl, Alt or Super held).
    pub ch: Option<char>,
    /// When it happened, on the platform clock.
    pub time_ns: u64,
}

/// Something that happened.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// Time to draw the next frame; `time_ns` is when it will be shown
    /// (the next vblank), on the platform clock.
    Frame { time_ns: u64 },
    /// A key went down, repeated, or went up.
    Key(Key),
    /// The pointer moved to (`x`, `y`), output pixels.
    Pointer { x: i32, y: i32 },
    /// A pointer button (1 left, 2 right, 3 middle) went down or up.
    Button { button: u8, pressed: bool },
    /// The wheel turned `dy` notches where the pointer is; positive is
    /// away from the user (the view moves up).
    Scroll { dy: i32 },
    /// The output changed (size or scale).
    Output(Output),
    /// Something the component asked the platform to watch is ready
    /// (platform-specific; the number is the component's).
    Wake(u64),
    /// The platform wants the component to end (window closed).
    Close,
}

/// Why a platform call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The display or window went away.
    Disconnected,
    /// Out of memory or surfaces.
    NoResources,
    /// No such surface, or bad arguments.
    Invalid,
}

/// What a UI component runs on.
pub trait Platform {
    /// The output being drawn for (the first, with several).
    fn output(&self) -> Output;

    /// Every output, left to right.
    fn outputs(&self) -> Vec<OutputAt> {
        alloc::vec![OutputAt {
            index: 0,
            x: 0,
            y: 0,
            output: self.output(),
        }]
    }

    /// The modes output `index` can show, largest first.
    fn modes(&self, _index: u32) -> Vec<Mode> {
        Vec::new()
    }

    /// Sets output `index`'s mode (or keeps it, with 0s) and scale
    /// (thousandths; 0 keeps it). Window manager only.
    fn configure(&mut self, _index: u32, _mode: Mode, _scale_milli: u32) -> Result<(), Error> {
        Err(Error::Invalid)
    }

    /// Output `index`'s frame-time record.
    fn frame_stats(&self, _index: u32) -> Option<FrameStats> {
        None
    }

    /// The platform clock in nanoseconds (monotonic).
    fn now_ns(&self) -> u64;

    /// A new surface of `width × height` physical pixels, not yet shown.
    fn create_surface(&mut self, width: u32, height: u32, opaque: bool)
    -> Result<SurfaceId, Error>;

    /// Draws into the surface's back buffer with `draw`, then shows it with
    /// `damage` (the changed rectangles, in surface pixels).
    fn draw(
        &mut self,
        surface: SurfaceId,
        damage: &[Rect],
        draw: &mut dyn FnMut(&mut Canvas<'_>),
    ) -> Result<(), Error>;

    /// What shows where no surface is (opaque `0xFFRRGGBB`). Window
    /// manager only; platforms without such a colour ignore it.
    fn set_background(&mut self, _color: u32) -> Result<(), Error> {
        Ok(())
    }

    /// Draws into the surface's back buffer without showing it: the next
    /// [`Platform::draw`] shows it, with damage that covers what was drawn
    /// here. For work spread over many short steps (scaling a wallpaper).
    /// Platforms that show only damage need nothing more than a draw
    /// without damage.
    fn draw_unshown(
        &mut self,
        surface: SurfaceId,
        draw: &mut dyn FnMut(&mut Canvas<'_>),
    ) -> Result<(), Error> {
        self.draw(surface, &[], draw)
    }

    /// Removes a surface (from the screen at the next frame).
    fn destroy_surface(&mut self, surface: SurfaceId) -> Result<(), Error>;

    /// Places (or moves, or fades) a surface. Takes effect on the next frame.
    fn place(&mut self, surface: SurfaceId, placement: Placement) -> Result<(), Error>;

    /// Moves a placed surface from where it is to (`x`, `y`) by the clock,
    /// over `duration_ms`, along the cubic Bézier `curve` (`x1, y1, x2,
    /// y2`, the motion tokens' form; DESIGN.md §8). A platform that cannot
    /// animate places it there at once.
    fn move_to(
        &mut self,
        surface: SurfaceId,
        x: i32,
        y: i32,
        duration_ms: u32,
        curve: [f32; 4],
    ) -> Result<(), Error>;

    /// Asks for an `Event::Frame` before the next vblank.
    fn request_frame(&mut self);

    /// The next event, waiting until `deadline_ns` (platform clock) at most.
    fn next_event(&mut self, deadline_ns: Option<u64>) -> Option<Event>;
}
