//! A heap allocator over page-aligned memory handed out in chunks that are
//! never taken back (a task's `mem_alloc`). ulib makes it the global
//! allocator, so programs can use `alloc` (`Vec`, `Box`, `String`); it is
//! here, apart from the system call, so the host can test it.
//!
//! Two kinds of block, told apart by the size and alignment `dealloc` is
//! given (as Rust's allocator interface always is), so blocks need no
//! header:
//!
//!   * Small (up to `SMALL_MAX` bytes, alignment included): eight
//!     power-of-two classes, 16 to 2048 bytes. Each class has a free list
//!     of blocks, carved from whole pages taken from the page runs. A
//!     block is aligned to its size, since a page holds a whole number of
//!     them.
//!   * Large: whole pages, from a list of free runs of pages kept in
//!     address order. A request takes the end of the first run big enough;
//!     a freed run joins its neighbours if they touch. When no run is big
//!     enough, the heap grows by at least `GROW_PAGES`, and that chunk
//!     joins the list too (touching the last run, if the memory was
//!     handed out next to it). Alignment above a page isn't offered.
//!
//! Pages carved into small blocks stay with their class. Nothing goes back
//! to the kernel: a task's memory is freed when it ends.
#![no_std]

use core::ptr::null_mut;

pub const PAGE: usize = 4096;
/// The smallest class; every block is at least this big and aligned.
pub const SMALL_MIN: usize = 16;
/// The largest small block; bigger requests get whole pages.
pub const SMALL_MAX: usize = 2048;
pub const CLASSES: usize = 8; // 16, 32, ..., 2048
/// The least the heap grows by, in pages (64 KiB).
pub const GROW_PAGES: usize = 16;

/// What the heap holds, for tests and reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes in blocks handed out, by their class or page-rounded size.
    pub in_use: usize,
    /// The most `in_use` has been.
    pub peak: usize,
    /// Bytes the heap got from the system.
    pub from_system: usize,
    /// Bytes of free page runs.
    pub free_pages: usize,
    pub allocs: u64,
    pub frees: u64,
    /// Requests the heap couldn't meet (the system had no more memory, or
    /// the alignment is above a page).
    pub failures: u64,
}

struct Free {
    next: *mut Free,
}

/// A free run of pages, written at its start.
struct Run {
    pages: usize,
    next: *mut Run,
}

pub struct Heap {
    small: [*mut Free; CLASSES],
    /// Free runs, in address order.
    runs: *mut Run,
    pub stats: Stats,
}

unsafe impl Send for Heap {}

/// The class for a request, or None for whole pages.
fn class(size: usize, align: usize) -> Option<usize> {
    let s = size.max(align).max(SMALL_MIN);
    if s > SMALL_MAX {
        return None;
    }
    Some(s.next_power_of_two().trailing_zeros() as usize - SMALL_MIN.trailing_zeros() as usize)
}

fn class_size(c: usize) -> usize {
    SMALL_MIN << c
}

/// The bytes a request really takes: its class's size or its pages.
pub fn block_size(size: usize, align: usize) -> usize {
    match class(size, align) {
        Some(c) => class_size(c),
        None => size.div_ceil(PAGE) * PAGE,
    }
}

impl Heap {
    pub const fn new() -> Heap {
        Heap { small: [null_mut(); CLASSES], runs: null_mut(), stats: Stats {
            in_use: 0, peak: 0, from_system: 0, free_pages: 0, allocs: 0, frees: 0, failures: 0 } }
    }

    /// A block of `size` bytes aligned to `align` (a power of two), or null.
    /// `grow(pages)` gets more page-aligned memory from the system: its
    /// address, or None.
    ///
    /// # Safety
    /// What `grow` returns must be `pages` pages of memory nothing else
    /// uses, for good.
    pub unsafe fn alloc(&mut self, size: usize, align: usize, grow: &mut dyn FnMut(usize) -> Option<usize>) -> *mut u8 {
        let p = match class(size, align) {
            Some(c) => unsafe { self.alloc_small(c, grow) },
            None if align <= PAGE => unsafe { self.alloc_pages(size.div_ceil(PAGE), grow) },
            None => null_mut(),
        };
        if p.is_null() {
            self.stats.failures += 1;
        } else {
            self.stats.allocs += 1;
            self.stats.in_use += block_size(size, align);
            self.stats.peak = self.stats.peak.max(self.stats.in_use);
        }
        p
    }

    /// Give back a block `alloc` returned for this size and alignment.
    ///
    /// # Safety
    /// `p` came from `alloc(size, align)` on this heap and isn't used after.
    pub unsafe fn dealloc(&mut self, p: *mut u8, size: usize, align: usize) {
        self.stats.frees += 1;
        self.stats.in_use -= block_size(size, align);
        match class(size, align) {
            Some(c) => unsafe { self.push_small(c, p) },
            None => unsafe { self.free_pages(p as usize, size.div_ceil(PAGE)) },
        }
    }

    /// Does a block of `old` bytes already hold `new` (same alignment), so
    /// `realloc` can keep it? (Same class, or the same number of pages:
    /// nothing to account.)
    pub fn fits_in_place(old: usize, new: usize, align: usize) -> bool {
        block_size(old, align) == block_size(new, align)
    }

    unsafe fn push_small(&mut self, c: usize, p: *mut u8) {
        let f = p as *mut Free;
        unsafe { (*f).next = self.small[c] };
        self.small[c] = f;
    }

    unsafe fn alloc_small(&mut self, c: usize, grow: &mut dyn FnMut(usize) -> Option<usize>) -> *mut u8 {
        if self.small[c].is_null() {
            let page = unsafe { self.alloc_pages(1, grow) };
            if page.is_null() {
                return null_mut();
            }
            // Carve it, last block first, so the list hands them out in
            // address order.
            let n = PAGE / class_size(c);
            for i in (0..n).rev() {
                unsafe { self.push_small(c, page.add(i * class_size(c))) };
            }
        }
        let f = self.small[c];
        self.small[c] = unsafe { (*f).next };
        f as *mut u8
    }

    unsafe fn alloc_pages(&mut self, pages: usize, grow: &mut dyn FnMut(usize) -> Option<usize>) -> *mut u8 {
        if let Some(p) = unsafe { self.take_run(pages) } {
            return p;
        }
        let want = pages.max(GROW_PAGES);
        let Some(base) = grow(want) else { return null_mut() };
        self.stats.from_system += want * PAGE;
        unsafe {
            self.free_pages(base, want);
            self.take_run(pages).unwrap_or(null_mut())
        }
    }

    /// The end of the first free run of at least `pages` pages.
    unsafe fn take_run(&mut self, pages: usize) -> Option<*mut u8> {
        let mut link: *mut *mut Run = &mut self.runs;
        unsafe {
            while !(*link).is_null() {
                let r = *link;
                if (*r).pages >= pages {
                    self.stats.free_pages -= pages * PAGE;
                    if (*r).pages == pages {
                        *link = (*r).next;
                        return Some(r as *mut u8);
                    }
                    (*r).pages -= pages;
                    return Some((r as *mut u8).add((*r).pages * PAGE));
                }
                link = &mut (*r).next;
            }
        }
        None
    }

    /// Put `pages` pages at `at` on the free list, joined to the runs they
    /// touch.
    unsafe fn free_pages(&mut self, at: usize, pages: usize) {
        self.stats.free_pages += pages * PAGE;
        let mut prev: *mut Run = null_mut();
        let mut next = self.runs;
        unsafe {
            while !next.is_null() && (next as usize) < at {
                prev = next;
                next = (*next).next;
            }
            let end = |r: *mut Run| r as usize + (*r).pages * PAGE;
            // Join the run before, if it ends here.
            let me = if !prev.is_null() && end(prev) == at {
                (*prev).pages += pages;
                prev
            } else {
                let me = at as *mut Run;
                (*me).pages = pages;
                (*me).next = next;
                if prev.is_null() {
                    self.runs = me;
                } else {
                    (*prev).next = me;
                }
                me
            };
            // And the run after, if this ends where it starts.
            if !next.is_null() && end(me) == next as usize {
                (*me).pages += (*next).pages;
                (*me).next = (*next).next;
            }
        }
    }

    /// The free runs, as (address, pages), in order: for tests.
    pub fn runs(&self, out: &mut [(usize, usize)]) -> usize {
        let mut n = 0;
        let mut r = self.runs;
        while !r.is_null() && n < out.len() {
            unsafe {
                out[n] = (r as usize, (*r).pages);
                r = (*r).next;
            }
            n += 1;
        }
        n
    }
}

impl Default for Heap {
    fn default() -> Heap {
        Heap::new()
    }
}
