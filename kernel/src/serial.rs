//! Polled COM1 output for kernel log messages.
//!
//! The console *driver* is a user task; the kernel only writes its own log
//! lines here (boot messages, task faults, panics).

use crate::arch::{inb, outb};
use core::fmt::{self, Write};

const COM1: u16 = 0x3F8;

pub fn init() {
    outb(COM1 + 1, 0x00); // no interrupts (the console driver enables them)
    outb(COM1 + 3, 0x80); // DLAB
    outb(COM1, 0x01); // 115200 baud
    outb(COM1 + 1, 0x00);
    outb(COM1 + 3, 0x03); // 8N1
    outb(COM1 + 2, 0xC7); // FIFO
    outb(COM1 + 4, 0x03); // DTR | RTS
}

fn putc(b: u8) {
    while inb(COM1 + 5) & 0x20 == 0 {}
    outb(COM1, b);
}

pub struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! kprint {
    ($($t:tt)*) => {{ let _ = core::fmt::Write::write_fmt(&mut $crate::serial::Serial, format_args!($($t)*)); }};
}

#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($t:tt)*) => {{ $crate::kprint!($($t)*); $crate::kprint!("\n"); }};
}
