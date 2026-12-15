//! The global allocator: `heap` (the crate) over `mem_alloc`, so every program can
//! use `alloc` (`ulib::alloc::vec::Vec`, `Box`, `String`, `BTreeMap`...).
//!
//! The heap takes memory from the kernel 64 KiB or more at a time, and
//! never gives it back; a task's memory goes when it ends (or restarts),
//! at most `HEAP_MAX` of it, shared with the program's own `mem_alloc`
//! calls. A task has one thread, so the heap needs no lock.
//!
//! Running out: `Vec::try_reserve` and the other `try_` methods return an
//! error; anything else panics with "memory allocation of N bytes failed",
//! which ends the task.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;

use ::heap::Heap;
pub use ::heap::Stats;

struct Global(UnsafeCell<Heap>);

// One thread per task.
unsafe impl Sync for Global {}

#[global_allocator]
static HEAP: Global = Global(UnsafeCell::new(Heap::new()));

fn grow(pages: usize) -> Option<usize> {
    let r = crate::mem_alloc(pages as u64);
    (!abi::is_err(r)).then_some(r as usize)
}

unsafe impl GlobalAlloc for Global {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe { (*self.0.get()).alloc(l.size(), l.align(), &mut grow) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { (*self.0.get()).dealloc(p, l.size(), l.align()) }
    }

    /// Memory from `mem_alloc` comes zeroed, but blocks are reused.
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { self.alloc(l) };
        if !p.is_null() {
            unsafe { core::ptr::write_bytes(p, 0, l.size()) };
        }
        p
    }

    /// Kept where it is if the block already holds the new size (same
    /// class, or the same pages).
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        if Heap::fits_in_place(l.size(), new, l.align()) {
            return p;
        }
        let Ok(nl) = Layout::from_size_align(new, l.align()) else { return core::ptr::null_mut() };
        let q = unsafe { self.alloc(nl) };
        if !q.is_null() {
            unsafe {
                core::ptr::copy_nonoverlapping(p, q, l.size().min(new));
                self.dealloc(p, l);
            }
        }
        q
    }
}

/// What the heap holds now.
pub fn stats() -> Stats {
    unsafe { (*HEAP.0.get()).stats }
}
