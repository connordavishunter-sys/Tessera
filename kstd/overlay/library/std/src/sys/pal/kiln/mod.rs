//! The platform layer for kiln, a tiny x86_64 microkernel (see kstd/).
//!
//! What a kiln program is: a static position-independent executable the
//! kernel loads at a random base and enters at `_start`, with no libc and no
//! environment (the thread pointer is made at `_start`: tls.rs). Everything std needs from the system
//! is a system call (`abi`) or a message to a server through a handle the
//! program's spawner gave it (the console, for standard input and output).

#![deny(unsafe_op_in_unsafe_fn)]

pub mod abi;
pub mod tls;

use crate::io as std_io;

unsafe extern "C" {
    /// The `main` rustc generates for a `fn main()`: it starts std's runtime.
    fn main(argc: i32, argv: *const *const u8) -> i32;
}

/// Where the kernel enters a program (`ENTRY(_start)` in user/pie.ld, which
/// puts this section first). Arguments come from `task_args`, not argv.
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text._start")]
pub extern "C" fn _start() -> ! {
    // The first thread's block lasts as long as the program.
    crate::mem::forget(unsafe { tls::init_thread() });
    let code = unsafe { main(0, crate::ptr::null()) };
    abi::exit(code as u8)
}

// SAFETY: must be called only once during runtime initialization.
// NOTE: this is not guaranteed to run, for example when Rust code is called externally.
pub unsafe fn init(_argc: isize, _argv: *const *const u8, _sigpipe: u8) {}

// SAFETY: must be called only once during runtime cleanup.
// NOTE: this is not guaranteed to run, for example when the program aborts.
pub unsafe fn cleanup() {}

pub fn unsupported<T>() -> std_io::Result<T> {
    Err(unsupported_err())
}

pub fn unsupported_err() -> std_io::Error {
    std_io::Error::UNSUPPORTED_PLATFORM
}

/// A panic aborts (kstd builds std with panic=abort, as kiln's programs
/// are), and so does `process::abort`: both end the task with Rust's status
/// for a panic, 101, as ulib's panic handler does.
pub fn abort_internal() -> ! {
    abi::exit(101)
}
