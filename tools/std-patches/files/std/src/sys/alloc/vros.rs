use crate::alloc::{GlobalAlloc, Layout};

// Each call forwards to `vros_rt::alloc::Heap`, whose `GlobalAlloc`
// contract is the one these functions are called under.

#[inline]
pub unsafe fn alloc(layout: Layout) -> *mut u8 {
    // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
    unsafe { vros_rt::alloc::Heap.alloc(layout) }
}

#[inline]
pub unsafe fn alloc_zeroed(layout: Layout) -> *mut u8 {
    // SAFETY: as in `alloc`.
    unsafe { vros_rt::alloc::Heap.alloc_zeroed(layout) }
}

#[inline]
pub unsafe fn dealloc(ptr: *mut u8, layout: Layout) {
    // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
    unsafe { vros_rt::alloc::Heap.dealloc(ptr, layout) }
}

#[inline]
pub unsafe fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
    unsafe { vros_rt::alloc::Heap.realloc(ptr, layout, new_size) }
}
