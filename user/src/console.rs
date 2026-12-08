//! Client side of the console server protocol, plus `print!`/`println!`.

use crate::*;
use core::fmt::{self, Write};

fn simple(label: u64) -> u64 {
    let mut m = Message::new(label);
    call(H_CONSOLE, &mut m)
}

pub fn write(bytes: &[u8]) {
    write_to(H_CONSOLE, bytes);
}

/// Write through console handle `h` (for a task that was passed one).
/// Returns 0, or the first error.
pub fn write_to(h: u64, bytes: &[u8]) -> u64 {
    for chunk in bytes.chunks(MSG_DATA) {
        let mut m = Message::new(CON_WRITE);
        m.set_bytes(chunk);
        let r = call(h, &mut m);
        if is_err(r) {
            return r;
        }
    }
    0
}

/// Block until at least one byte of input is available; returns the count.
pub fn read(buf: &mut [u8]) -> usize {
    let mut m = Message::new(CON_READ);
    m.args[0] = buf.len() as u64;
    if is_err(call(H_CONSOLE, &mut m)) || is_err(m.label) {
        return 0;
    }
    let b = m.bytes();
    let n = b.len().min(buf.len());
    buf[..n].copy_from_slice(&b[..n]);
    n
}

pub fn clear() {
    simple(CON_CLEAR);
}
pub fn reboot() {
    simple(CON_REBOOT);
}
pub fn poweroff() {
    simple(CON_POWEROFF);
}

/// Buffers formatted output into one message, flushing when full.
pub struct Writer {
    m: Message,
}

impl Writer {
    pub fn new() -> Self {
        Writer { m: Message::new(CON_WRITE) }
    }
    pub fn flush(&mut self) {
        if self.m.len > 0 {
            call(H_CONSOLE, &mut self.m);
            self.m = Message::new(CON_WRITE);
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
