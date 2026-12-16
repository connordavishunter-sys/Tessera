//! Memory objects: pages two tasks can map at once, so a server and its
//! client move whole blocks without copying them through 192-byte messages.
//!
//! An object is a set of zeroed frames with a reference count: one for
//! every handle to it (`cap::Kind::Memory`), in any table, and one for
//! every mapping. Handles are passed in messages like client handles (they
//! need `R_GRANT`) and narrowed with `handle_dup` (without `R_MEM_WRITE`,
//! a mapping is read-only). When the count reaches zero the frames go back
//! to the allocator. The frames are listed in pages of their own (512 to a
//! page), so the table of objects stays small whatever their size.
//!
//! A task maps objects, or runs of their pages, into its shared-memory
//! window (`SHM_WINDOW` bytes from `SHM_VADDR`): each mapping at the lowest
//! address with room for it and `MEM_GUARD` unmapped bytes after it, so
//! running off its end faults. The window is big enough that the largest
//! object always fits, however the other mappings lie (the assertion at the
//! end). Mappings are never executable, and carry the page tables' "not
//! mine to free" bit (`mm::PTE_DEVICE`) so that freeing the address space
//! leaves the frames alone: `task_gone` drops the mappings' references
//! instead.
//!
//! `revoke_maps` takes an object's mappings away from every task but one;
//! `cap::mem_revoke` does the same to its handles.

use crate::KCell;
use crate::mm::{self, PAGE};
use crate::task;
use abi::{E_BADHANDLE, E_FULL, E_INVAL, E_LIMIT, E_NOSPACE, MEM_GUARD, MEM_MAPS, MEM_MAX_PAGES, MEM_OBJECTS};

/// Objects in the system at once.
pub const MAX_OBJECTS: usize = abi::config::KERNEL_MEM_OBJECTS as usize;
/// Frame numbers in a page of an object's frame list.
const PER_LIST: usize = (PAGE / 8) as usize;
const LIST_PAGES: usize = (MEM_MAX_PAGES as usize).div_ceil(PER_LIST);
pub const SHM_VADDR: u64 = 0x6_0000_0000;
pub const SHM_WINDOW: u64 = 8 << 30;

struct Object {
    pages: usize,
    refs: u32,
    /// The task that made it (and the serial of that load of the task):
    /// each may have `MEM_OBJECTS` alive, wherever their handles went, so
    /// no task can take the whole table.
    creator: (usize, u64),
    /// The pages listing its frames (0 past the last one).
    lists: [u64; LIST_PAGES],
}

static OBJECTS: KCell<[Object; MAX_OBJECTS]> =
    KCell::new([const { Object { pages: 0, refs: 0, creator: (0, 0), lists: [0; LIST_PAGES] } }; MAX_OBJECTS]);

/// One of a task's mappings: `pages` pages of an object.
#[derive(Clone, Copy)]
pub struct Mapping {
    pub va: u64,
    /// Object number + 1 (0: the slot is free).
    pub obj: u16,
    pub pages: u32,
}

impl Mapping {
    pub const NONE: Mapping = Mapping { va: 0, obj: 0, pages: 0 };

    /// The address space it takes: itself and the guard after it.
    fn end(&self) -> u64 {
        self.va + self.pages as u64 * PAGE + MEM_GUARD
    }
}

fn objects() -> &'static mut [Object; MAX_OBJECTS] {
    OBJECTS.get()
}

/// Where object `o` lists the frame of its page `n`.
fn frame(o: &Object, n: usize) -> &'static mut u64 {
    unsafe { &mut *mm::p2v::<u64>(o.lists[n / PER_LIST]).add(n % PER_LIST) }
}

/// Free the first `n` frames of `o` and its list pages.
fn free_frames(o: &mut Object, n: usize) {
    for k in 0..n {
        mm::free_frame(*frame(o, k));
    }
    for l in o.lists.iter_mut().filter(|l| **l != 0) {
        mm::free_frame(*l);
        *l = 0;
    }
    o.pages = 0;
}

/// A new object of `pages` zeroed pages, made by `tid`, with one reference
/// (the handle the caller is about to make). Its number, or an error.
pub fn create(tid: usize, pages: u64) -> Result<usize, u64> {
    if pages == 0 || pages > MEM_MAX_PAGES {
        return Err(E_INVAL);
    }
    let me = (tid, task::k().tasks[tid].serial);
    if objects().iter().filter(|o| o.refs > 0 && o.creator == me).count() >= MEM_OBJECTS {
        return Err(E_FULL);
    }
    if !task::k().tasks[tid].mem_fits(pages) {
        return Err(E_LIMIT);
    }
    let Some(i) = objects().iter().position(|o| o.refs == 0) else { return Err(E_NOSPACE) };
    let o = &mut objects()[i];
    for l in 0..(pages as usize).div_ceil(PER_LIST) {
        match mm::alloc_frame() {
            Some(f) => o.lists[l] = f,
            None => {
                free_frames(o, 0);
                return Err(E_FULL);
            }
        }
    }
    for n in 0..pages as usize {
        match mm::alloc_frame() {
            Some(f) => *frame(o, n) = f,
            None => {
                free_frames(o, n);
                return Err(E_FULL);
            }
        }
    }
    o.pages = pages as usize;
    o.refs = 1;
    o.creator = me;
    // Counted against its maker's limit while it lives.
    task::k().tasks[tid].obj_pages += pages;
    Ok(i)
}

/// Another reference: a handle copied or a mapping made.
pub fn hold(i: usize) {
    let o = &mut objects()[i];
    debug_assert!(o.refs > 0);
    o.refs += 1;
}

/// One reference fewer; the last one frees the pages.
pub fn release(i: usize) {
    let o = &mut objects()[i];
    assert!(o.refs > 0, "memory object {i} released more often than held");
    o.refs -= 1;
    if o.refs == 0 {
        let n = o.pages;
        // No longer counted against its maker, if that is still the same
        // instance (a restart or a new task in the slot starts at 0).
        let (tid, serial) = o.creator;
        let t = &mut task::k().tasks[tid];
        if t.serial == serial {
            t.obj_pages = t.obj_pages.saturating_sub(n as u64);
        }
        free_frames(o, n);
    }
}

/// The lowest address in the window where `len` bytes and the guard after
/// them fit between `maps`. Each step moves past a mapping in the way, so
/// it takes at most one per mapping.
fn place(maps: &[Mapping], len: u64) -> Option<u64> {
    let mut at = SHM_VADDR;
    loop {
        let end = at + len + MEM_GUARD;
        let in_the_way = maps.iter().filter(|m| m.obj != 0 && m.va < end && at < m.end());
        match in_the_way.map(Mapping::end).max() {
            None => return (end <= SHM_VADDR + SHM_WINDOW).then_some(at),
            Some(past) => at = past,
        }
    }
}

/// Map pages `first..first + pages` of object `i` (`pages` 0: to its end)
/// into `tid` (the current task), writable or not. Returns the address.
pub fn map(tid: usize, i: usize, first: u64, pages: u64, writable: bool) -> u64 {
    let size = objects()[i].pages as u64;
    let pages = if pages == 0 { size.saturating_sub(first) } else { pages };
    if first >= size || pages == 0 || pages > size - first {
        return E_INVAL;
    }
    let t = &mut task::k().tasks[tid];
    let Some(slot) = t.shm_maps.iter().position(|m| m.obj == 0) else { return E_NOSPACE };
    let Some(va) = place(&t.shm_maps, pages * PAGE) else { return E_NOSPACE };
    let flags = mm::PTE_U | mm::PTE_DEVICE | mm::nx() | if writable { mm::PTE_W } else { 0 };
    for n in 0..pages {
        if !mm::map(t.pml4, va + n * PAGE, *frame(&objects()[i], (first + n) as usize), flags) {
            // Out of memory for a page table: undo what was mapped.
            unmap_pages(t.pml4, va, n as usize);
            return E_FULL;
        }
    }
    t.shm_maps[slot] = Mapping { va, obj: i as u16 + 1, pages: pages as u32 };
    hold(i);
    va
}

fn unmap_pages(pml4: u64, va: u64, pages: usize) {
    for n in 0..pages as u64 {
        mm::unmap_user_page(pml4, va + n * PAGE);
    }
}

/// Remove `tid`'s (the current task's) mapping at `va`.
pub fn unmap(tid: usize, va: u64) -> u64 {
    let t = &mut task::k().tasks[tid];
    let Some(m) = t.shm_maps.iter_mut().find(|m| m.obj != 0 && m.va == va) else { return E_BADHANDLE };
    let mapping = *m;
    *m = Mapping::NONE;
    unmap_pages(t.pml4, mapping.va, mapping.pages as usize);
    release(mapping.obj as usize - 1);
    0
}

/// Remove every mapping of object `i` in every task but `keep`; returns how
/// many went. (Another task's address space isn't loaded, so its TLB holds
/// nothing to drop: `unmap_user_page`'s `invlpg` only costs the current
/// task an entry. With more than one CPU this would need a shootdown.)
pub fn revoke_maps(i: usize, keep: usize) -> u64 {
    let mut n = 0;
    for (_, t) in task::k().tasks.iter_mut().enumerate().filter(|(tid, _)| *tid != keep) {
        for m in t.shm_maps.iter_mut().filter(|m| m.obj as usize == i + 1) {
            let mapping = *m;
            *m = Mapping::NONE;
            unmap_pages(t.pml4, mapping.va, mapping.pages as usize);
            release(i);
            n += 1;
        }
    }
    n
}

/// `tid`'s address space is about to be freed (it died, or is being
/// reloaded): its mappings' references go. (The page tables don't free the
/// frames: they are marked as not the task's.)
pub fn task_gone(tid: usize) {
    let t = &mut task::k().tasks[tid];
    for m in t.shm_maps.iter_mut() {
        if m.obj != 0 {
            release(m.obj as usize - 1);
            *m = Mapping::NONE;
        }
    }
}

/// Objects in use and the pages they hold, for `sysinfo`.
pub fn stats() -> (u64, u64) {
    let live = objects().iter().filter(|o| o.refs > 0);
    let (n, p) = live.fold((0, 0), |(n, p), o| (n + 1, p + o.pages as u64));
    (n, p)
}

// With `MEM_MAPS - 1` mappings of at most the largest object in place,
// their guards included, the free space between them is in at most
// `MEM_MAPS` gaps; if none held the largest object and its guard, the
// window would be smaller than this.
const _: () = assert!(SHM_WINDOW >= (2 * MEM_MAPS as u64 - 1) * (MEM_MAX_PAGES * PAGE + MEM_GUARD));
const _: () = assert!(MAX_OBJECTS <= u16::MAX as usize);
