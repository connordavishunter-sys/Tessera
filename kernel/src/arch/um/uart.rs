//! COM1 for user mode: a 16550 UART whose wire is this process's terminal.
//! What is written to it goes to standard output; what is typed comes in
//! from standard input and raises IRQ 4, as the serial port of a PC does
//! under QEMU's `-serial stdio`. The kernel's log and the console driver
//! both use it, unchanged.
//!
//! On a terminal, input is raw (every key goes to kiln, Ctrl-C included);
//! Ctrl-A then X quits, as in QEMU, and Ctrl-A twice sends one Ctrl-A.

use crate::KCell;
use std::collections::VecDeque;

pub const IRQ: u8 = 4;
/// Input waiting to be read (the 16550's FIFO is 16 bytes; this one is
/// deeper, so a paste isn't dropped while the console driver is busy).
const RX_MAX: usize = 4096;

struct Uart {
    rx: VecDeque<u8>,
    tx: Vec<u8>,
    ier: u8,
    lcr: u8,
    mcr: u8,
    scratch: u8,
    /// New input since the last IRQ (the line is edge-triggered).
    irq: bool,
    /// Standard input, until it ends.
    input: Option<i32>,
    /// Ctrl-A was typed: the next key is a command.
    escape: bool,
    /// The terminal's settings before raw mode, to put back at exit.
    saved: Option<libc::termios>,
}

static UART: KCell<Uart> = KCell::new(Uart {
    rx: VecDeque::new(),
    tx: Vec::new(),
    ier: 0,
    lcr: 0,
    mcr: 0,
    scratch: 0,
    irq: false,
    input: Some(0),
    escape: false,
    saved: None,
});

/// Put a terminal on standard input into raw mode (restored by `restore`).
pub fn init_terminal() {
    let u = UART.get();
    unsafe {
        if libc::isatty(0) == 0 {
            return;
        }
        let mut t: libc::termios = core::mem::zeroed();
        if libc::tcgetattr(0, &mut t) != 0 {
            return;
        }
        u.saved = Some(t);
        libc::cfmakeraw(&mut t);
        libc::tcsetattr(0, libc::TCSANOW, &t);
    }
}

pub fn restore_terminal() {
    flush();
    if let Some(t) = UART.get().saved.take() {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
    }
}

/// Standard input's fd while there is room for more input, else -1 (poll
/// ignores it).
pub fn input_fd() -> i32 {
    let u = UART.get();
    match u.input {
        Some(fd) if u.rx.len() < RX_MAX => fd,
        _ => -1,
    }
}

/// Standard input has something: take it in.
pub fn input_ready() {
    let u = UART.get();
    let Some(fd) = u.input else { return };
    let mut buf = [0u8; 512];
    let room = (RX_MAX - u.rx.len()).min(buf.len());
    let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, room) };
    if n <= 0 {
        if n == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            u.input = None; // end of input: nothing more will come
        }
        return;
    }
    for &b in &buf[..n as usize] {
        if u.saved.is_some() {
            if u.escape {
                u.escape = false;
                match b {
                    b'x' | b'X' => {
                        let msg = b"\r\nkiln: quit (Ctrl-A X)\r\n";
                        u.tx.extend_from_slice(msg);
                        super::boot::exit(0);
                    }
                    0x01 => {}
                    _ => continue,
                }
            } else if b == 0x01 {
                u.escape = true;
                continue;
            }
        }
        u.rx.push_back(b);
    }
    if !u.rx.is_empty() {
        u.irq = true;
    }
}

/// Take the UART's interrupt, if it is raised (and enabled: IER bit 0 for
/// received data, and OUT2, which gates the line on a PC).
pub fn take_irq() -> bool {
    let u = UART.get();
    if u.irq && u.ier & 1 != 0 && u.mcr & 0x08 != 0 && !u.rx.is_empty() {
        u.irq = false;
        return true;
    }
    false
}

/// Write what is waiting to standard output.
pub fn flush() {
    let u = UART.get();
    let mut off = 0;
    while off < u.tx.len() {
        let n = unsafe { libc::write(1, u.tx[off..].as_ptr() as *const libc::c_void, u.tx.len() - off) };
        if n <= 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break; // nowhere to write: drop it
        }
        off += n as usize;
    }
    u.tx.clear();
}

const DLAB: u8 = 0x80;

/// A read of register `reg` (port COM1 + reg).
pub fn read(reg: u16) -> u8 {
    let u = UART.get();
    match reg {
        0 if u.lcr & DLAB == 0 => u.rx.pop_front().unwrap_or(0),
        0 => 0x01, // divisor latch, low byte (115200 baud)
        1 if u.lcr & DLAB == 0 => u.ier,
        1 => 0,
        // IIR: received data pending, or no interrupt; FIFOs on.
        2 if u.ier & 1 != 0 && !u.rx.is_empty() => 0xC4,
        2 => 0xC1,
        3 => u.lcr,
        4 => u.mcr,
        // LSR: data ready, and the transmitter is always empty.
        5 => 0x60 | !u.rx.is_empty() as u8,
        6 => 0xB0, // MSR: CTS, DSR, DCD
        _ => u.scratch,
    }
}

/// A write of `v` to register `reg`.
pub fn write(reg: u16, v: u8) {
    let u = UART.get();
    match reg {
        0 if u.lcr & DLAB == 0 => {
            u.tx.push(v);
            if u.tx.len() >= 4096 {
                flush();
            }
        }
        1 if u.lcr & DLAB == 0 => {
            // Enabling the interrupt with input waiting raises it.
            if v & 1 != 0 && u.ier & 1 == 0 && !u.rx.is_empty() {
                u.irq = true;
            }
            u.ier = v & 0x0F;
        }
        3 => u.lcr = v,
        4 => u.mcr = v,
        7 => u.scratch = v,
        _ => {} // divisor, FCR
    }
}
