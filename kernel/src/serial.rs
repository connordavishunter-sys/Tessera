//! Kernel log output: polled COM1, and the framebuffer log (`fbcon`).
//!
//! The console *driver* is a user task; the kernel only writes its own log
//! lines here (boot messages, task faults, panics). On a machine without
//! COM1 the port reads back 0xFF ("transmitter empty"), so `putc` never waits.

use crate::arch::{inb, outb};
use core::fmt::{self, Write};

const COM1: u16 = 0x3F8;

/// Is there a UART at COM1 (see `init`)? Without one, every byte of the log
/// would still cost a few port accesses, each slow on real hardware.
static PRESENT: crate::KCell<bool> = crate::KCell::new(false);

pub fn init() {
    // The scratch register holds what is written to it only if a UART is
    // there; without one every port reads back 0xFF.
    let present = [0x5A, 0xA5].iter().all(|&v| {
        outb(COM1 + 7, v);
        inb(COM1 + 7) == v
    });
    *PRESENT.get() = present;
    if !present {
        return;
    }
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

/// The last `LOG_SIZE` bytes of the log, for `klog_read`: a machine without
/// a serial port has no other copy once the console has the screen.
const LOG_SIZE: usize = 16 * 1024;
static LOG: crate::KCell<([u8; LOG_SIZE], u64)> = crate::KCell::new(([0; LOG_SIZE], 0));

/// Copy the log from byte `cursor` (counted from the first byte ever logged,
/// or from the oldest byte still kept if that is later) into `out`.
/// Returns how many bytes were copied.
pub fn log_read(cursor: u64, out: &mut [u8]) -> usize {
    let (buf, total) = LOG.get();
    let start = log_start(cursor);
    let n = (*total).saturating_sub(start).min(out.len() as u64) as usize;
    for (i, b) in out[..n].iter_mut().enumerate() {
        *b = buf[((start + i as u64) % LOG_SIZE as u64) as usize];
    }
    n
}

/// Where a read from `cursor` really starts: bytes older than the last
/// `LOG_SIZE` are gone.
pub fn log_start(cursor: u64) -> u64 {
    cursor.max(LOG.get().1.saturating_sub(LOG_SIZE as u64))
}

pub struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if *PRESENT.get() {
            for b in s.bytes() {
                if b == b'\n' {
                    putc(b'\r');
                }
                putc(b);
            }
        }
        crate::fbcon::write(s);
        let (buf, total) = LOG.get();
        for b in s.bytes() {
            buf[(*total % LOG_SIZE as u64) as usize] = b;
            *total += 1;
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

/// `kprint!` for what the kernel found and did, as opposed to what went
/// wrong: left out when kiln.kconfig's `KERNEL_LOG` is quiet.
#[macro_export]
macro_rules! kinfo_print {
    ($($t:tt)*) => {
        if !abi::config::KERNEL_LOG_QUIET {
            $crate::kprint!($($t)*)
        }
    };
}

/// `kprintln!` for what the kernel found and did (see `kinfo_print!`).
#[macro_export]
macro_rules! kinfo {
    ($($t:tt)*) => {
        if !abi::config::KERNEL_LOG_QUIET {
            $crate::kprintln!($($t)*)
        }
    };
}
