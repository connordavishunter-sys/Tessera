//! Thread-local keys: a table of slots per thread. A kiln task has no thread
//! pointer, so a thread finds its row by asking the kernel which thread it is
//! (`task_info`).

use crate::ptr;
use crate::sync::atomic::{Atomic, AtomicPtr, AtomicUsize, Ordering};
use crate::sys::pal::abi;

pub type Key = usize;

const KEYS: usize = 128;
const THREADS: usize = abi::MAX_THREADS + 1;

static NEXT: Atomic<usize> = AtomicUsize::new(1);
/// Each key's destructor (0: none), as an address.
static DTORS: [AtomicUsize; KEYS] = [const { AtomicUsize::new(0) }; KEYS];
static SLOTS: [[AtomicPtr<u8>; KEYS]; THREADS] =
    [const { [const { AtomicPtr::new(ptr::null_mut()) }; KEYS] }; THREADS];

fn row() -> &'static [AtomicPtr<u8>; KEYS] {
    let mut info = abi::TaskInfo::default();
    abi::syscall(abi::SYS_TASK_INFO, abi::TASK_SELF, &mut info as *mut _ as u64);
    &SLOTS[(info.thread as usize).min(THREADS - 1)]
}

#[inline]
pub fn create(dtor: Option<unsafe extern "C" fn(*mut u8)>) -> Key {
    let key = NEXT.fetch_add(1, Ordering::Relaxed);
    if key >= KEYS {
        rtabort!("out of thread-local keys");
    }
    DTORS[key].store(dtor.map_or(0, |f| f as usize), Ordering::Relaxed);
    key
}

/// Run the destructors of the values the calling thread has set, as pthreads
/// does at a thread's end: a few rounds, since a destructor may set more.
pub unsafe fn run_dtors() {
    for _ in 0..4 {
        let mut ran = false;
        for key in 1..NEXT.load(Ordering::Relaxed).min(KEYS) {
            let value = row()[key].swap(ptr::null_mut(), Ordering::Relaxed);
            let dtor = DTORS[key].load(Ordering::Relaxed);
            if !value.is_null() && dtor != 0 {
                ran = true;
                unsafe { crate::mem::transmute::<usize, unsafe extern "C" fn(*mut u8)>(dtor)(value) };
            }
        }
        if !ran {
            break;
        }
    }
}

#[inline]
pub unsafe fn set(key: Key, value: *mut u8) {
    row()[key].store(value, Ordering::Relaxed);
}

#[inline]
pub unsafe fn get(key: Key) -> *mut u8 {
    row()[key].load(Ordering::Relaxed)
}

#[inline]
pub unsafe fn destroy(_key: Key) {}
