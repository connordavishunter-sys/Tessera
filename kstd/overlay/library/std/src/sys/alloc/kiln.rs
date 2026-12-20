//! The heap: lib/heap (copied here by kstd/setup.sh as `kiln_heap.rs`) over
//! `mem_alloc`, which only ever grows; a task's memory goes when it ends.
//! One lock, taken by yielding, since the kernel has no futex yet.

use crate::alloc::Layout;
use crate::cell::UnsafeCell;
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::sys::pal::abi;

#[path = "kiln_heap.rs"]
mod heap;

struct Global {
    locked: AtomicBool,
    heap: UnsafeCell<heap::Heap>,
}

unsafe impl Sync for Global {}

static HEAP: Global = Global { locked: AtomicBool::new(false), heap: UnsafeCell::new(heap::Heap::new()) };

fn grow(pages: usize) -> Option<usize> {
    let p = abi::mem_alloc(pages as u64);
    (!p.is_null()).then_some(p as usize)
}

fn with<R>(f: impl FnOnce(&mut heap::Heap) -> R) -> R {
    while HEAP.locked.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        abi::yield_now();
    }
    let r = f(unsafe { &mut *HEAP.heap.get() });
    HEAP.locked.store(false, Ordering::Release);
    r
}

#[inline]
pub unsafe fn alloc(layout: Layout) -> *mut u8 {
    with(|h| unsafe { h.alloc(layout.size(), layout.align(), &mut grow) })
}

#[inline]
pub unsafe fn dealloc(ptr: *mut u8, layout: Layout) {
    with(|h| unsafe { h.dealloc(ptr, layout.size(), layout.align()) })
}

#[inline]
pub unsafe fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // The block stays where it is if it already holds the new size.
    if heap::Heap::fits_in_place(layout.size(), new_size, layout.align()) {
        return ptr;
    }
    let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
    let new = unsafe { alloc(new_layout) };
    if !new.is_null() {
        unsafe {
            crate::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
            dealloc(ptr, layout);
        }
    }
    new
}
