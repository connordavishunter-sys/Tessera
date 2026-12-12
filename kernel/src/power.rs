//! Reset and power-off, for the `power` system call.
//!
//! Reset tries, in order: the FADT's reset register (on the development
//! laptop, 0xFB to the SMI port 0xB2: the firmware resets), the 8042
//! keyboard controller's reset line, the chipset's reset control register
//! at 0xCF9, and finally a triple fault, which resets every PC. So it never
//! returns.
//!
//! Power-off (ACPI S5) needs the sleep type from the DSDT's \_S5 object,
//! which is AML: the kernel doesn't run AML, so it only knows QEMU's (0).
//! Elsewhere power-off is unsupported until a user-space ACPI server can do
//! it.

use crate::acpi;
use crate::arch::{self, inb, outb};
use abi::acpi::{GAS_IO, GAS_MEMORY, GAS_PCI_CONFIG};

/// Give a reset method this long to take effect before trying the next.
const SETTLE_MS: u64 = 100;

fn settle() {
    let end = arch::rdtsc() + arch::tsc_hz() / 1000 * SETTLE_MS;
    while arch::rdtsc() < end {
        core::hint::spin_loop();
    }
}

fn outl(port: u16, v: u32) {
    unsafe { core::arch::asm!("out dx, eax", in("dx") port, in("eax") v, options(nomem, nostack)) };
}

fn outw(port: u16, v: u16) {
    unsafe { core::arch::asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack)) };
}

pub fn reset() -> ! {
    if let Some((g, v)) = acpi::fadt().and_then(|f| f.reset) {
        kprintln!("kiln: reset: writing {:#x} to the FADT reset register ({} {:#x})", v, acpi::space(g.space), g.address);
        match g.space {
            GAS_IO if g.address <= 0xFFFF => outb(g.address as u16, v),
            GAS_MEMORY if g.address < abi::PHYS_MAP_SIZE => unsafe {
                ((abi::PHYS_OFFSET + g.address) as *mut u8).write_volatile(v)
            },
            GAS_PCI_CONFIG => {
                // Bus 0; device in bits 32-47, function in 16-31, offset in 0-15.
                let (dev, func, off) = ((g.address >> 32) & 0x1F, (g.address >> 16) & 7, g.address & 0xFF);
                outl(0xCF8, 0x8000_0000 | (dev << 11 | func << 8 | (off & 0xFC)) as u32);
                outb(0xCFC + (off & 3) as u16, v);
            }
            _ => kprintln!("kiln: reset: can't use that register"),
        }
        settle();
    }
    if acpi::fadt().is_none_or(|f| f.has_8042()) && inb(0x64) != 0xFF {
        kprintln!("kiln: reset: pulsing the reset line through the 8042");
        for _ in 0..100_000 {
            if inb(0x64) & 2 == 0 {
                break;
            }
        }
        outb(0x64, 0xFE);
        settle();
    }
    kprintln!("kiln: reset: through the reset control register (0xCF9)");
    outb(0xCF9, 0x02);
    outb(0xCF9, 0x06);
    settle();
    kprintln!("kiln: reset: by triple fault");
    arch::triple_fault()
}

/// Returns only if the machine is still on: E_UNSUPPORTED if the kernel
/// doesn't know how, 0 if it asked and the machine hasn't gone off yet
/// (QEMU acts on it a moment later).
pub fn power_off() -> u64 {
    let Some(f) = acpi::fadt() else { return abi::E_UNSUPPORTED };
    let (Some(pm1a), true) = (f.pm1a_cnt, acpi::is_qemu()) else {
        kprintln!("kiln: power off needs ACPI's \\_S5 sleep type, which needs AML (not supported yet)");
        return abi::E_UNSUPPORTED;
    };
    const SLP_EN: u16 = 1 << 13;
    const S5_QEMU: u16 = 0; // SLP_TYP for S5 in QEMU's DSDT
    kprintln!("kiln: powering off (ACPI S5, PM1a control at port {:#x})", pm1a);
    outw(pm1a, S5_QEMU << 10 | SLP_EN);
    if let Some(pm1b) = f.pm1b_cnt {
        outw(pm1b, S5_QEMU << 10 | SLP_EN);
    }
    0
}
