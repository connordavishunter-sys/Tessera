//! The early console: COM1, a 16550 UART, polled. The kernel writes its log
//! here (`crate::platform::serial`); the console driver, a user task, takes the port
//! over for its own input and output later.

use super::{inb, outb};

const COM1: u16 = 0x3F8;

/// Set COM1 up for the log; false if there is no UART there.
pub fn console_init() -> bool {
    // The scratch register holds what is written to it only if a UART is
    // there; without one every port reads back 0xFF.
    let present = [0x5A, 0xA5].iter().all(|&v| {
        outb(COM1 + 7, v);
        inb(COM1 + 7) == v
    });
    if !present {
        return false;
    }
    outb(COM1 + 1, 0x00); // no interrupts (the console driver enables them)
    outb(COM1 + 3, 0x80); // DLAB
    outb(COM1, 0x01); // 115200 baud
    outb(COM1 + 1, 0x00);
    outb(COM1 + 3, 0x03); // 8N1
    outb(COM1 + 2, 0xC7); // FIFO
    outb(COM1 + 4, 0x03); // DTR | RTS
    true
}

pub fn console_putc(b: u8) {
    while inb(COM1 + 5) & 0x20 == 0 {}
    outb(COM1, b);
}
