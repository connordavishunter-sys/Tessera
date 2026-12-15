//! Client side of the console server protocol, plus `print!`/`println!`.
//!
//! `print!` writes to the task's output: the console, unless `set_output`
//! points it at another handle that takes WRITE (`proto::pipe::DATA`), such as the
//! first stage of a pipeline.

use crate::*;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};

static OUTPUT: AtomicU64 = AtomicU64::new(0);
static OUTPUT_ERR: AtomicU64 = AtomicU64::new(0);
/// My handle called `console` (0: none), found before `main`.
static CONSOLE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn start(h: u64) {
    CONSOLE.store(h, Ordering::Relaxed);
    OUTPUT.store(h, Ordering::Relaxed);
}

/// My console handle (`console`): input, and where `print!` goes unless
/// `set_output` says otherwise.
pub fn handle() -> u64 {
    CONSOLE.load(Ordering::Relaxed)
}

/// Send `print!` output through handle `h` from now on. Returns the
/// handle it went to before.
pub fn set_output(h: u64) -> u64 {
    OUTPUT_ERR.store(0, Ordering::Relaxed);
    OUTPUT.swap(h, Ordering::Relaxed)
}

/// The handle `print!` output goes to now.
pub fn output() -> u64 {
    OUTPUT.load(Ordering::Relaxed)
}

/// The first error a write to `output()` got since `set_output` (0 if
/// none): `print!`'s, or `write_to(output(), ..)`'s.
pub fn output_error() -> u64 {
    OUTPUT_ERR.load(Ordering::Relaxed)
}

/// Note the first error of a write through `h` for `output_error`, if
/// `h` is where output goes now and isn't my console (whose errors
/// nobody could be told of).
fn output_failed(h: u64, err: u64) {
    if h == output() && h != handle() {
        let _ = OUTPUT_ERR.compare_exchange(0, err, Ordering::Relaxed, Ordering::Relaxed);
    }
}

pub fn write(bytes: &[u8]) {
    write_to(handle(), bytes);
}

/// Write through console handle `h` (for a task that was passed one).
/// Returns 0, or the first error.
pub fn write_to(h: u64, bytes: &[u8]) -> u64 {
    for chunk in bytes.chunks(MSG_DATA) {
        if let Err(e) = proto::console::write(h, chunk) {
            output_failed(h, e.code);
            return e.code;
        }
    }
    0
}

/// Block until at least one byte of input is available; returns the count.
pub fn read(buf: &mut [u8]) -> usize {
    proto::console::read(handle(), buf).unwrap_or(0)
}

pub fn clear() {
    let _ = proto::console::clear(handle());
}
/// Reset the machine. Returns only if that failed, with the reason.
pub fn reboot() -> u64 {
    proto::console::reboot(handle()).code
}
/// Power off. Returns only if that failed, with the reason (E_UNSUPPORTED:
/// the kernel doesn't know how on this machine yet).
pub fn poweroff() -> u64 {
    proto::console::poweroff(handle()).code
}

/// Buffers formatted output into one message, flushing when full.
pub struct Writer {
    h: u64,
    m: Message,
}

impl Writer {
    /// Writes to the task's output (see `set_output`).
    pub fn new() -> Self {
        Writer { h: OUTPUT.load(Ordering::Relaxed), m: Message::new(proto::console::WRITE) }
    }
    /// Writes to the console whatever the output is (for echoing input).
    pub fn console() -> Self {
        Writer { h: handle(), m: Message::new(proto::console::WRITE) }
    }
    pub fn flush(&mut self) {
        if self.m.len > 0 {
            if let Err(e) = proto::console::write(self.h, self.m.bytes()) {
                output_failed(self.h, e.code);
            }
            self.m.len = 0;
        }
    }
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

impl Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.m.len as usize == MSG_DATA {
                self.flush();
            }
            self.m.data[self.m.len as usize] = b;
            self.m.len += 1;
        }
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments) {
    let mut w = Writer::new();
    let _ = w.write_fmt(args);
    w.flush();
}

#[macro_export]
macro_rules! print {
    ($($t:tt)*) => { $crate::console::_print(format_args!($($t)*)) };
}

#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($t:tt)*) => { $crate::console::_print(format_args!("{}\n", format_args!($($t)*))) };
}
