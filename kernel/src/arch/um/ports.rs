//! The I/O ports, as user mode emulates them: what the kernel and the
//! console driver use of a PC's. Everything else reads as nothing there
//! (all ones) and ignores writes, like an empty ISA bus.
//!
//!   0x3F8-0x3FF  COM1, a 16550 UART on the terminal (`uart.rs`)
//!   0xF4         QEMU's isa-debug-exit: the process exits with (v << 1) | 1
//!   0x604        QEMU's ACPI PM1a control: S5 (SLP_EN) powers off

use super::uart;

const COM1: u16 = 0x3F8;

fn read(port: u16, size: u8) -> u32 {
    match port {
        COM1..=0x3FF if size == 1 => uart::read(port - COM1) as u32,
        _ => match size {
            1 => 0xFF,
            2 => 0xFFFF,
            _ => 0xFFFF_FFFF,
        },
    }
}

fn write(port: u16, size: u8, v: u32) {
    match port {
        COM1..=0x3FF if size == 1 => uart::write(port - COM1, v as u8),
        0xF4 => super::qemu_exit(v as u8),
        0x604 if v & (1 << 13) != 0 => super::power::off_now(),
        _ => {}
    }
}

/// One port access, as `in`/`out` of `size` bytes (1, 2 or 4) would do it.
pub fn access(port: u16, size: u8, write_value: Option<u32>) -> u32 {
    match write_value {
        Some(v) => {
            write(port, size, v);
            0
        }
        None => read(port, size),
    }
}

pub fn outb(port: u16, v: u8) {
    write(port, 1, v as u32)
}
pub fn inb(port: u16) -> u8 {
    read(port, 1) as u8
}
pub fn outw(port: u16, v: u16) {
    write(port, 2, v as u32)
}
pub fn inw(port: u16) -> u16 {
    read(port, 2) as u16
}
pub fn outl(port: u16, v: u32) {
    write(port, 4, v)
}
pub fn inl(port: u16) -> u32 {
    read(port, 4)
}
