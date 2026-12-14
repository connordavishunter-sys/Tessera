//! abi::heap: the allocator ulib makes global, against memory from a pretend
//! system: classes and alignment, page runs that split and join again, a
//! system that hands out chunks with gaps between them (other users of
//! `mem_alloc`) or runs out, and thousands of random allocations checked
//! against each other's contents.

use abi::heap::*;

/// Page-aligned memory the heap grows into: `grow` hands out the next
/// pages, leaving `gap` pages between chunks, until `limit` pages are gone.
struct System {
    _buf: Vec<u8>,
    base: usize,
    used: usize,
    limit: usize,
    gap: usize,
    calls: usize,
}

impl System {
    fn new(pages: usize, gap: usize) -> System {
        let buf = vec![0u8; (pages + 1) * PAGE];
        let base = (buf.as_ptr() as usize).next_multiple_of(PAGE);
        System { _buf: buf, base, used: 0, limit: pages, gap, calls: 0 }
    }

    fn grow(&mut self) -> impl FnMut(usize) -> Option<usize> + '_ {
        move |pages| {
            if self.used + pages > self.limit {
                return None;
            }
            let at = self.base + self.used * PAGE;
            self.used += pages + self.gap;
            self.calls += 1;
            Some(at)
        }
    }

    fn contains(&self, p: usize, len: usize) -> bool {
        p >= self.base && p + len <= self.base + self.limit * PAGE
    }
}

fn alloc(h: &mut Heap, s: &mut System, size: usize, align: usize) -> *mut u8 {
    let mut g = s.grow();
    unsafe { h.alloc(size, align, &mut g) }
}

/// A small xorshift generator: the same sequence every run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn runs(h: &Heap) -> Vec<(usize, usize)> {
    let mut out = [(0, 0); 256];
    let n = h.runs(&mut out);
    out[..n].to_vec()
}

#[test]
fn block_sizes_and_classes() {
    assert_eq!(block_size(1, 1), 16);
    assert_eq!(block_size(16, 8), 16);
    assert_eq!(block_size(17, 1), 32);
    assert_eq!(block_size(24, 32), 32); // the alignment decides
    assert_eq!(block_size(100, 256), 256);
    assert_eq!(block_size(2048, 8), 2048);
    assert_eq!(block_size(2049, 8), PAGE);
    assert_eq!(block_size(8, 4096), PAGE);
    assert_eq!(block_size(5 * PAGE + 1, 16), 6 * PAGE);
    assert!(Heap::fits_in_place(20, 30, 8)); // both 32
    assert!(!Heap::fits_in_place(20, 40, 8));
    assert!(Heap::fits_in_place(5000, 8000, 8)); // both two pages
    assert!(!Heap::fits_in_place(2000, 3000, 8)); // a class, then a page
}

#[test]
fn small_blocks_share_a_page_in_order_and_come_back() {
    let mut s = System::new(64, 0);
    let mut h = Heap::new();
    let a: Vec<usize> = (0..PAGE / 64).map(|_| alloc(&mut h, &mut s, 50, 8) as usize).collect();
    for (i, &p) in a.iter().enumerate() {
        assert_eq!(p % 64, 0, "a 64-byte block aligned to 64");
        assert_eq!(p, a[0] + i * 64, "a page carved in address order");
    }
    assert_eq!(a[0] % PAGE, 0);
    assert_eq!(s.calls, 1, "one chunk from the system");
    assert_eq!(h.stats.in_use, PAGE);
    // The next one needs another page, from the same chunk.
    let b = alloc(&mut h, &mut s, 64, 64) as usize;
    assert_ne!(b / PAGE, a[0] / PAGE);
    assert_eq!(s.calls, 1);
    // Freed blocks are handed out again, most recent first.
    unsafe { h.dealloc(a[3] as *mut u8, 50, 8) };
    unsafe { h.dealloc(a[7] as *mut u8, 50, 8) };
    assert_eq!(alloc(&mut h, &mut s, 33, 1) as usize, a[7]);
    assert_eq!(alloc(&mut h, &mut s, 60, 4) as usize, a[3]);
    assert_eq!(h.stats.allocs, PAGE as u64 / 64 + 3);
    assert_eq!(h.stats.frees, 2);
}

#[test]
fn page_runs_split_and_join() {
    let mut s = System::new(64, 0);
    let mut h = Heap::new();
    let a = alloc(&mut h, &mut s, 3 * PAGE, 8) as usize;
    let b = alloc(&mut h, &mut s, 2 * PAGE, 8) as usize;
    let c = alloc(&mut h, &mut s, PAGE + 1, 8) as usize;
    assert_eq!(s.calls, 1, "all from the first chunk of {GROW_PAGES} pages");
    // Taken from the end of the run: c below b below a.
    assert_eq!(b + 2 * PAGE, a);
    assert_eq!(c + 2 * PAGE, b);
    assert_eq!(runs(&h), vec![(s.base, GROW_PAGES - 7)]);
    assert_eq!(h.stats.free_pages, (GROW_PAGES - 7) * PAGE);
    // Free them in an order that joins on each side.
    unsafe { h.dealloc(a as *mut u8, 3 * PAGE, 8) };
    assert_eq!(runs(&h), vec![(s.base, GROW_PAGES - 7), (a, 3)]);
    unsafe { h.dealloc(c as *mut u8, PAGE + 1, 8) };
    assert_eq!(runs(&h), vec![(s.base, GROW_PAGES - 5), (a, 3)], "joined the run before it");
    unsafe { h.dealloc(b as *mut u8, 2 * PAGE, 8) };
    assert_eq!(runs(&h), vec![(s.base, GROW_PAGES)], "joined on both sides");
    assert_eq!(h.stats.in_use, 0);
    assert_eq!(h.stats.free_pages, GROW_PAGES * PAGE);
}

#[test]
fn growth_joins_the_last_run_or_starts_a_new_one() {
    // Chunks handed out next to each other join.
    let mut s = System::new(256, 0);
    let mut h = Heap::new();
    let a = alloc(&mut h, &mut s, (GROW_PAGES - 1) * PAGE, 8);
    let b = alloc(&mut h, &mut s, 20 * PAGE, 8); // more than a chunk: grows by that much
    assert_eq!(s.calls, 2);
    assert_eq!(h.stats.from_system, (GROW_PAGES + 20) * PAGE);
    unsafe { h.dealloc(a, (GROW_PAGES - 1) * PAGE, 8) };
    unsafe { h.dealloc(b, 20 * PAGE, 8) };
    assert_eq!(runs(&h), vec![(s.base, GROW_PAGES + 20)]);
    // With something else's pages between the chunks, they stay apart.
    let mut s = System::new(256, 3);
    let mut h = Heap::new();
    let a = alloc(&mut h, &mut s, GROW_PAGES * PAGE, 8);
    let b = alloc(&mut h, &mut s, GROW_PAGES * PAGE, 8);
    assert_eq!(b as usize, a as usize + (GROW_PAGES + 3) * PAGE);
    unsafe { h.dealloc(b, GROW_PAGES * PAGE, 8) };
    unsafe { h.dealloc(a, GROW_PAGES * PAGE, 8) };
    assert_eq!(runs(&h), vec![(a as usize, GROW_PAGES), (b as usize, GROW_PAGES)]);
}

#[test]
fn refusals_leave_the_heap_as_it_was() {
    let mut s = System::new(2 * GROW_PAGES, 0);
    let mut h = Heap::new();
    assert!(alloc(&mut h, &mut s, 64, 2 * PAGE).is_null(), "alignment above a page");
    let a = alloc(&mut h, &mut s, 10 * PAGE, 8);
    assert!(!a.is_null());
    assert!(alloc(&mut h, &mut s, 3 * GROW_PAGES * PAGE, 8).is_null(), "more than the system has");
    assert_eq!(h.stats.failures, 2);
    assert_eq!(h.stats.allocs, 1);
    assert_eq!(h.stats.in_use, 10 * PAGE);
    // What's there still works, up to the system's limit.
    let b = alloc(&mut h, &mut s, 6 * PAGE, 8);
    let c = alloc(&mut h, &mut s, GROW_PAGES * PAGE, 8);
    assert!(!b.is_null() && !c.is_null());
    assert!(alloc(&mut h, &mut s, 16, 8).is_null(), "every page is taken");
    unsafe { h.dealloc(b, 6 * PAGE, 8) };
    assert!(!alloc(&mut h, &mut s, 16, 8).is_null(), "a freed page carved for small blocks");
}

/// Random sizes (mostly small), alignments and lifetimes; each block filled
/// with its own byte and checked before it is freed, so two blocks that
/// overlap show up.
fn churn(h: &mut Heap, s: &mut System, rng: &mut Rng, rounds: usize) {
    let mut live: Vec<(usize, usize, usize, u8)> = Vec::new();
    for i in 0..rounds {
        if live.is_empty() || rng.below(100) < 55 {
            let size = match rng.below(10) {
                0..=6 => 1 + rng.below(SMALL_MAX as u64) as usize,
                7..=8 => 1 + rng.below(4 * PAGE as u64) as usize,
                _ => 1 + rng.below(40 * PAGE as u64) as usize,
            };
            let align = 1 << rng.below(13); // 1 to 4096
            let p = alloc(h, s, size, align);
            assert!(!p.is_null(), "round {i}: {size} bytes, aligned to {align}");
            assert_eq!(p as usize % align, 0, "round {i}: alignment");
            assert!(s.contains(p as usize, size));
            let tag = (i % 251) as u8 + 1;
            unsafe { core::ptr::write_bytes(p, tag, size) };
            live.push((p as usize, size, align, tag));
        } else {
            let (p, size, align, tag) = live.swap_remove(rng.below(live.len() as u64) as usize);
            let bytes = unsafe { core::slice::from_raw_parts(p as *const u8, size) };
            assert!(bytes.iter().all(|&b| b == tag), "round {i}: a block was written by another");
            unsafe { h.dealloc(p as *mut u8, size, align) };
        }
        assert!(h.stats.in_use <= h.stats.from_system);
    }
    for (p, size, align, tag) in live {
        let bytes = unsafe { core::slice::from_raw_parts(p as *const u8, size) };
        assert!(bytes.iter().all(|&b| b == tag), "a block was written by another");
        unsafe { h.dealloc(p as *mut u8, size, align) };
    }
}

#[test]
fn random_churn() {
    let mut s = System::new(16384, 0);
    let mut h = Heap::new();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    churn(&mut h, &mut s, &mut rng, 20000);
    assert_eq!(h.stats.in_use, 0);
    assert_eq!(h.stats.allocs, h.stats.frees);
    assert!(h.stats.peak > 0);
    let grown = h.stats.from_system;
    // Every page is either free in a run or carved for small blocks, and no
    // two free runs touch (they would have joined).
    let carved = grown - h.stats.free_pages;
    assert_eq!(carved % PAGE, 0);
    // Pages carved for a class stay with it; at most what the peak held.
    assert!(carved <= h.stats.peak, "{} pages carved for small blocks, peak {} bytes", carved / PAGE, h.stats.peak);
    let r = runs(&h);
    assert_eq!(r.iter().map(|&(_, p)| p * PAGE).sum::<usize>(), h.stats.free_pages);
    for w in r.windows(2) {
        assert!(w[0].0 + w[0].1 * PAGE < w[1].0, "runs in order, not touching: {w:?}");
    }
    // The same again reuses that memory: little more from the system.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    churn(&mut h, &mut s, &mut rng, 20000);
    assert_eq!(h.stats.in_use, 0);
    assert!(h.stats.from_system <= grown + grown / 4, "grew from {grown} to {}", h.stats.from_system);
}

#[test]
fn random_churn_with_gaps_and_a_tight_system() {
    // Chunks apart from each other, and a system barely bigger than the peak.
    let mut s = System::new(4096, 2);
    let mut h = Heap::new();
    let mut rng = Rng(12345);
    churn(&mut h, &mut s, &mut rng, 5000);
    assert_eq!(h.stats.in_use, 0);
    assert_eq!(h.stats.failures, 0);
}
