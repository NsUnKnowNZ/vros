//! The heap: `dlmalloc` over memory objects mapped with `vm_map`
//! (ARCHITECTURE.md §9.2). std's `System` allocator forwards here; a
//! `no_std` program can use it with `#[global_allocator]`.

use crate::lock::Lock;
use crate::{perm, sys};
use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use dlmalloc::Dlmalloc;

const PAGE: usize = 4096;

/// Where dlmalloc gets memory: one memory object per request, mapped
/// read-write. The mapping holds the object, so its handle is closed at
/// once.
struct Pages;

// SAFETY: `alloc` returns page-aligned, zeroed, writable memory that no one
// else uses (a fresh object mapped at a free address) or null; `free`
// unmaps only a whole range `alloc` returned (dlmalloc passes back what it
// got); `remap` and `free_part` refuse, which the trait allows.
unsafe impl dlmalloc::Allocator for Pages {
    fn alloc(&self, size: usize) -> (*mut u8, usize, u32) {
        let size = size.next_multiple_of(PAGE);
        let Ok(mo) = sys::mo_create(size as u64) else {
            return (ptr::null_mut(), 0, 0);
        };
        let mapped = sys::vm_map(mo, 0, size, perm::READ | perm::WRITE);
        let _ = sys::handle_close(mo);
        match mapped {
            Ok(m) => {
                let (addr, len) = m.into_raw();
                (ptr::with_exposed_provenance_mut(addr), len, 0)
            }
            Err(_) => (ptr::null_mut(), 0, 0),
        }
    }

    fn remap(&self, _ptr: *mut u8, _old: usize, _new: usize, _can_move: bool) -> *mut u8 {
        ptr::null_mut()
    }

    fn free_part(&self, _ptr: *mut u8, _old: usize, _new: usize) -> bool {
        false
    }

    fn free(&self, ptr: *mut u8, size: usize) -> bool {
        sys::vm_unmap(ptr.expose_provenance(), size).is_ok()
    }

    fn can_release_part(&self, _flags: u32) -> bool {
        false
    }

    fn allocates_zeros(&self) -> bool {
        true
    }

    fn page_size(&self) -> usize {
        PAGE
    }
}

static HEAP: Lock<Dlmalloc<Pages>> = Lock::new(Dlmalloc::new_with_allocator(Pages));

/// The process heap.
#[derive(Clone, Copy, Debug, Default)]
pub struct Heap;

// SAFETY: every method forwards to dlmalloc under `HEAP`'s lock, so calls
// never overlap; dlmalloc's `malloc`/`calloc`/`free`/`realloc` have the
// same contracts as `GlobalAlloc`'s methods (size and alignment as given at
// allocation, null on failure).
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `GlobalAlloc::alloc`'s caller passes a non-zero size,
        // which is all `malloc` needs.
        unsafe { HEAP.lock().malloc(layout.size(), layout.align()) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as in `alloc`.
        unsafe { HEAP.lock().calloc(layout.size(), layout.align()) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller passes a block this heap allocated with `layout`.
        unsafe { HEAP.lock().free(ptr, layout.size(), layout.align()) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as in `dealloc`, and `new_size` is non-zero.
        unsafe {
            HEAP.lock()
                .realloc(ptr, layout.size(), layout.align(), new_size)
        }
    }
}
