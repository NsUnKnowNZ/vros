//! The boot framebuffer, mapped write-combining at `FRAMEBUFFER_VIRT`.

use crate::layout::FRAMEBUFFER_VIRT;
use core::sync::atomic::{AtomicBool, Ordering};
use vros_bootinfo::{BootInfo, region};

static TAKEN: AtomicBool = AtomicBool::new(false);

/// Exclusive access to the screen's pixels.
#[derive(Debug)]
pub struct FrameBuffer {
    /// Visible width in pixels.
    pub width: usize,
    /// Visible height in pixels.
    pub height: usize,
    /// Pixels per row in memory.
    pub stride: usize,
    /// `vros_bootinfo::pixel` layout.
    pub format: u32,
    /// `stride * height` pixels.
    pub pixels: &'static mut [u32],
}

/// Takes the framebuffer. Returns `None` the second time, if there is none, or
/// if its range overlaps memory the kernel allocates from.
pub fn take(info: &BootInfo) -> Option<FrameBuffer> {
    let fb = info.framebuffer;
    let len = fb.stride as usize * fb.height as usize;
    let fits = fb.stride >= fb.width && (len as u64) * 4 <= fb.size && fb.phys.is_multiple_of(4);
    let overlaps_ram = info
        .regions()
        .iter()
        .any(|r| r.kind == region::USABLE && r.start < fb.phys + fb.size && fb.phys < r.end());
    if fb.size == 0 || !fits || overlaps_ram || TAKEN.swap(true, Ordering::AcqRel) {
        return None;
    }
    let ptr = (FRAMEBUFFER_VIRT + (fb.phys & 0xFFF)) as *mut u32;
    // SAFETY: `paging::init` mapped `fb.size` bytes of the framebuffer at
    // `FRAMEBUFFER_VIRT` (write-combining). It is device memory outside RAM the
    // kernel allocates from (checked above), any `u32` is a valid pixel, and
    // `TAKEN` guarantees this slice is created only once.
    let pixels = unsafe { core::slice::from_raw_parts_mut(ptr, len) };
    Some(FrameBuffer {
        width: fb.width as usize,
        height: fb.height as usize,
        stride: fb.stride as usize,
        format: fb.format,
        pixels,
    })
}
