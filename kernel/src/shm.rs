//! Memory objects: pages two tasks can map at once, so a server and its
//! client move whole blocks without copying them through 192-byte messages.
//!
//! An object is a set of zeroed frames with a reference count: one for
//! every handle to it (`cap::Kind::Memory`), in any table, and one for
//! every mapping. Handles are passed in messages like client handles (they
//! need `R_GRANT`) and narrowed with `handle_dup` (without `R_MEM_WRITE`,
//! a mapping is read-only). When the count reaches zero the frames go back
//! to the allocator.
//!
//! Mapping slot `n` of a task is at `SHM_VADDR + n * SHM_STRIDE` (with
//! unmapped space after it, so running off the end faults), never executable, with the page tables' "not mine to free" bit
//! (`mm::PTE_DEVICE`) so that freeing the address space leaves the frames
//! alone: `task_gone` drops the mappings' references instead.

use crate::KCell;
use crate::mm::{self, PAGE};
use crate::task;
use abi::{E_BADHANDLE, E_FULL, E_INVAL, E_NOSPACE, MEM_MAPS, MEM_MAX_PAGES, MEM_OBJECTS};

/// Objects in the system at once.
pub const MAX_OBJECTS: usize = 64;
const MAX_PAGES: usize = MEM_MAX_PAGES as usize;
pub const SHM_VADDR: u64 = 0x6_0000_0000;
/// Twice the largest object.
pub const SHM_STRIDE: u64 = 2 * MEM_MAX_PAGES * PAGE;

struct Object {
    pages: usize,
    refs: u32,
    /// The task that made it (and the serial of that load of the task):
    /// each may have `MEM_OBJECTS` alive, wherever their handles went, so
    /// no task can take the whole table.
    creator: (usize, u64),
    frames: [u64; MAX_PAGES],
}

static OBJECTS: KCell<[Object; MAX_OBJECTS]> =
    KCell::new([const { Object { pages: 0, refs: 0, creator: (0, 0), frames: [0; MAX_PAGES] } }; MAX_OBJECTS]);

/// One of a task's mappings.
#[derive(Clone, Copy)]
pub struct Mapping {
    pub va: u64,
    /// Object number + 1 (0: the slot is free).
    pub obj: u16,
    pub pages: u16,
}

impl Mapping {
    pub const NONE: Mapping = Mapping { va: 0, obj: 0, pages: 0 };
}

fn objects() -> &'static mut [Object; MAX_OBJECTS] {
    OBJECTS.get()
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
    let Some(i) = objects().iter().position(|o| o.refs == 0) else { return Err(E_NOSPACE) };
    let o = &mut objects()[i];
    for n in 0..pages as usize {
        match mm::alloc_frame() {
            Some(f) => o.frames[n] = f,
            None => {
                for f in &mut o.frames[..n] {
                    mm::free_frame(*f);
                    *f = 0;
                }
                return Err(E_FULL);
            }
        }
    }
    o.pages = pages as usize;
    o.refs = 1;
    o.creator = me;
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
        for f in &mut o.frames[..o.pages] {
            mm::free_frame(*f);
            *f = 0;
        }
        o.pages = 0;
    }
}

/// Map object `i` into `tid` (the current task), writable or not. Returns
/// the address.
pub fn map(tid: usize, i: usize, writable: bool) -> u64 {
    let t = &mut task::k().tasks[tid];
    let Some(slot) = t.shm_maps.iter().position(|m| m.obj == 0) else { return E_NOSPACE };
    let pages = objects()[i].pages;
    let va = SHM_VADDR + slot as u64 * SHM_STRIDE;
    let flags = mm::PTE_U | mm::PTE_DEVICE | mm::nx() | if writable { mm::PTE_W } else { 0 };
    for n in 0..pages {
        if !mm::map(t.pml4, va + n as u64 * PAGE, objects()[i].frames[n], flags) {
            // Out of memory for a page table: undo what was mapped.
            unmap_pages(t.pml4, va, n);
            return E_FULL;
        }
    }
    t.shm_maps[slot] = Mapping { va, obj: i as u16 + 1, pages: pages as u16 };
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

const _: () = assert!(MEM_MAPS as u64 * SHM_STRIDE <= mm::WINDOW_SIZE);
