//! The kernel heap: power-of-two size classes carved from frames, with large
//! allocations taken as contiguous frames.

use crate::frames::{self, FRAME_SIZE};
use crate::layout::PHYS_OFFSET;
use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};

const CLASSES: usize = 8; // 16, 32, ..., 2048 bytes
const MIN_CLASS: usize = 16;

/// The kernel's `#[global_allocator]`.
pub struct KernelHeap {
    free: SpinLock<[u64; CLASSES]>,
}

impl KernelHeap {
    /// An empty heap; memory is taken from the frame allocator on demand.
    pub const fn new() -> Self {
        Self {
            free: SpinLock::new([0; CLASSES]),
        }
    }
}

impl Default for KernelHeap {
    fn default() -> Self {
        Self::new()
    }
}

fn class_of(layout: Layout) -> Option<usize> {
    let size = layout
        .size()
        .max(layout.align())
        .max(MIN_CLASS)
        .next_power_of_two();
    let index = size.trailing_zeros() as usize - MIN_CLASS.trailing_zeros() as usize;
    (index < CLASSES).then_some(index)
}

// SAFETY: every block handed out is exclusively owned until `dealloc`, is at
// least `layout.size()` bytes, and is aligned to `layout.align()` (blocks of a
// power-of-two class are aligned to their size inside page-aligned frames;
// large allocations are page aligned and refuse alignments above a page).
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(class) = class_of(layout) else {
            if layout.align() > FRAME_SIZE as usize {
                return core::ptr::null_mut();
            }
            let pages = (layout.size() as u64).div_ceil(FRAME_SIZE);
            return frames::alloc_contiguous(pages)
                .map_or(core::ptr::null_mut(), |p| (PHYS_OFFSET + p) as *mut u8);
        };
        let block = MIN_CLASS << class;
        let mut free = self.free.lock();
        if free[class] == 0 {
            let Some(frame) = frames::alloc() else {
                return core::ptr::null_mut();
            };
            let base = PHYS_OFFSET + frame;
            // Thread every block of the new frame onto the free list.
            for offset in (0..FRAME_SIZE as usize).step_by(block).rev() {
                let node = (base + offset as u64) as *mut u64;
                // SAFETY: the frame is freshly allocated and exclusively ours.
                unsafe { node.write(free[class]) };
                free[class] = base + offset as u64;
            }
        }
        let head = free[class];
        let node = head as *const u64;
        // SAFETY: `head` is a free block whose first word links to the next one.
        free[class] = unsafe { node.read() };
        head as *mut u8
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let Some(class) = class_of(layout) else {
            let pages = (layout.size() as u64).div_ceil(FRAME_SIZE);
            let phys = ptr as u64 - PHYS_OFFSET;
            for i in 0..pages {
                frames::free(phys + i * FRAME_SIZE);
            }
            return;
        };
        let mut free = self.free.lock();
        let node = ptr.cast::<u64>();
        // SAFETY: the caller returns a block it owned, of this class, so we may
        // reuse its first word as a free-list link.
        unsafe { node.write(free[class]) };
        free[class] = ptr as u64;
    }
}
