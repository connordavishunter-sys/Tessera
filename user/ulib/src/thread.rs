//! Threads: more than one flow of control in a task, sharing its memory,
//! handles and memory limit (`SYS_THREAD_CREATE`).
//!
//! ```ignore
//! let t = ulib::thread::spawn(16, move || { work(); 0 })?;
//! let status = t.join();
//! ```
//!
//! Each thread has a stack of its own, which the kernel maps with an
//! unmapped guard below it, so running off it faults. A thread that
//! returns from its closure ends with the status it returns; `exit`,
//! a panic or a fault in any thread ends the whole task. The kernel
//! preempts threads like tasks, so shared state needs atomics or `Lock`.
//! The heap and the console are safe to use from any thread; the rest of
//! ulib's state (a program's statics, `App`) is the program's to guard.

use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use abi::*;

use crate::arch::syscall3;

/// A thread `spawn` started: its task handle.
pub struct Thread {
    h: u64,
}

type Work = Box<dyn FnOnce() -> u8 + Send>;

/// Run `f` in a new thread with a stack of `stack_pages` pages (at most
/// `THREAD_STACK_MAX_PAGES`). Fails with the kernel's error: `E_NOSPACE`
/// (no thread or task slot, or no handle slot), `E_LIMIT` (the stack is
/// over the task's memory limit), `E_INVAL`.
pub fn spawn<F: FnOnce() -> u8 + Send + 'static>(stack_pages: u64, f: F) -> Result<Thread, u64> {
    let work: *mut Work = Box::into_raw(Box::new(Box::new(f)));
    let h = syscall3(SYS_THREAD_CREATE, start as *const () as u64, work as u64, stack_pages);
    if is_err(h) {
        drop(unsafe { Box::from_raw(work) });
        return Err(h);
    }
    Ok(Thread { h })
}

/// Where a thread starts: its work in its first argument.
extern "C" fn start(work: *mut Work) -> ! {
    let work = unsafe { Box::from_raw(work) };
    let status = work();
    exit(status)
}

/// End the calling thread with exit status `status`; from a task's first
/// thread, end the task.
pub fn exit(status: u8) -> ! {
    syscall3(SYS_THREAD_EXIT, status as u64, 0, 0);
    unreachable!()
}

impl Thread {
    /// Wait for it to end; returns its exit status (`EXIT_KILLED` if it was
    /// killed).
    pub fn join(self) -> u64 {
        let r = crate::task_wait(self.h, TIMEOUT_NEVER);
        crate::handle_close(self.h);
        core::mem::forget(self);
        r
    }

    /// Its task handle, for `task_wait` with a timeout or `task_kill`.
    pub fn handle(&self) -> u64 {
        self.h
    }
}

/// Dropped without `join`, it runs on, detached.
impl Drop for Thread {
    fn drop(&mut self) {
        crate::handle_close(self.h);
    }
}

/// A lock for data shared between threads. A thread that finds it taken
/// yields until it is free (the holder may have been preempted: there is
/// one CPU, so spinning would only waste the rest of the slice).
pub struct Lock<T> {
    taken: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Lock<T> {}
unsafe impl<T: Send> Send for Lock<T> {}

impl<T> Lock<T> {
    pub const fn new(v: T) -> Self {
        Lock { taken: AtomicBool::new(false), data: UnsafeCell::new(v) }
    }

    /// Run `f` with the data, the lock held.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        while self.taken.swap(true, Ordering::Acquire) {
            crate::yield_now();
        }
        let r = f(unsafe { &mut *self.data.get() });
        self.taken.store(false, Ordering::Release);
        r
    }
}
