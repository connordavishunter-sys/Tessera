//! Threads are the kernel's (`thread_create`): they share the task's memory
//! and handles, each with a stack of its own. A thread's handle is a task
//! handle; `task_wait` on it is `join`. (There is one CPU.)

use crate::io;
use crate::num::NonZero;
use crate::sys::io::from_code;
use crate::sys::pal::abi;
use crate::thread::ThreadInit;
use crate::time::Duration;

pub struct Thread {
    handle: u64,
}

pub const DEFAULT_MIN_STACK_SIZE: usize = 256 * 1024;

impl Thread {
    // unsafe: see thread::Builder::spawn_unchecked for safety requirements
    pub unsafe fn new(stack: usize, init: Box<ThreadInit>) -> io::Result<Thread> {
        // The kernel maps whole pages, at most 1 MiB, with a guard below.
        let pages = stack.div_ceil(4096).clamp(2, abi::THREAD_STACK_MAX_PAGES as usize) as u64;
        let data = Box::into_raw(init);
        let handle = abi::syscall3(abi::SYS_THREAD_CREATE, thread_start as usize as u64, data as u64, pages);
        if abi::is_err(handle) {
            // The thread didn't start, so `data` wasn't consumed.
            drop(unsafe { Box::from_raw(data) });
            return Err(from_code(handle));
        }
        return Ok(Thread { handle });

        extern "C" fn thread_start(data: *mut ThreadInit) -> ! {
            let tls = unsafe { crate::sys::pal::tls::init_thread() };
            let init = unsafe { Box::from_raw(data) };
            let rust_start = init.init();
            rust_start();
            unsafe { crate::sys::thread_local::key::run_dtors() };
            crate::rt::thread_cleanup();
            unsafe { crate::sys::pal::tls::exit_thread(tls) };
            abi::syscall(abi::SYS_THREAD_EXIT, 0, 0);
            crate::sys::abort_internal()
        }
    }

    pub fn join(self) {
        let handle = self.handle;
        crate::mem::forget(self);
        abi::syscall3(abi::SYS_TASK_WAIT, handle, abi::TIMEOUT_NEVER, 0);
        abi::syscall(abi::SYS_HANDLE_CLOSE, handle, 0);
    }
}

/// A thread that isn't joined runs on, detached; its handle slot is freed.
impl Drop for Thread {
    fn drop(&mut self) {
        abi::syscall(abi::SYS_HANDLE_CLOSE, self.handle, 0);
    }
}

pub fn available_parallelism() -> io::Result<NonZero<usize>> {
    Ok(NonZero::new(1).unwrap())
}

pub fn sleep(dur: Duration) {
    // Whole milliseconds, rounded up: the kernel sleeps at least that long.
    let ms = dur.as_millis() + (dur.subsec_nanos() % 1_000_000 != 0) as u128;
    abi::sleep_ms(u64::try_from(ms).unwrap_or(u64::MAX - 1));
}

pub fn yield_now() {
    abi::yield_now();
}
