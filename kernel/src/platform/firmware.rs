//! What the ACPI server needs from the kernel to run the firmware's AML:
//! memory that grows (its namespace), the firmware's memory, I/O ports and
//! PCI configuration space wherever the tables say, and the SCI.
//!
//! The server is trusted with the machine's power and its embedded
//! controller, but not with the rest of the kernel: it never gets memory
//! the kernel hands out, the interrupt controllers, PCI configuration
//! space as memory (ECAM), the registers of a device another task claimed,
//! or the ports of the interrupt controllers, the timer, the console's
//! devices and PCI configuration.

use crate::mm::{self, PAGE, PTE_DEVICE, PTE_U, PTE_UC, PTE_W};
use crate::task;
use abi::*;

/// Most one `phys_map` maps.
const MAX_PHYS_MAP: u64 = 64 << 20;

/// `mem_alloc`: grow the calling task's heap by `pages` zeroed pages.
pub fn mem_alloc(pages: u64) -> u64 {
    let k = task::k();
    let t = &mut k.tasks[task::me()];
    if pages == 0 || pages > HEAP_MAX / PAGE || t.heap_used + pages * PAGE > HEAP_MAX {
        return E_NOSPACE;
    }
    if !t.mem_fits(pages) {
        return E_LIMIT;
    }
    // Leave some memory for page tables and restarts.
    if mm::frame_stats().0 < pages + 256 {
        return E_NOSPACE;
    }
    let start = mm::HEAP_VADDR + t.heap_used;
    for i in 0..pages {
        let Some(f) = mm::alloc_frame() else { return E_NOSPACE };
        unsafe { core::ptr::write_bytes(mm::p2v::<u8>(f), 0, PAGE as usize) };
        if !mm::map(t.pml4, start + i * PAGE, f, PTE_U | PTE_W | mm::nx()) {
            mm::free_frame(f);
            return E_NOSPACE;
        }
        // Counted as it goes: on failure the pages mapped so far stay
        // mapped, and are freed with the task.
        t.heap_used += PAGE;
        t.user_pages += 1;
    }
    start
}

fn acpi_call(f: impl FnOnce(usize) -> u64) -> u64 {
    let cur = task::me();
    if !task::k().tasks[cur].acpi {
        return E_PERM;
    }
    f(cur)
}

/// Why the page at `pa` can't be given to the ACPI server, if it can't.
fn forbidden(cur: usize, pa: u64) -> bool {
    let overlaps = |base: u64, size: u64| pa < base + size && base < pa + PAGE;
    // Memory the kernel hands out, and the kernel itself. The first MiB
    // is never handed out (the firmware's data areas are there).
    if pa >= 0x10_0000 && matches!(mm::mem_kind(pa), Some(MemKind::Usable | MemKind::Loader)) {
        return true;
    }
    if let Some(a) = crate::platform::acpi::get() {
        if let Some(m) = &a.madt {
            if overlaps(m.lapic_addr, PAGE) || m.ioapics().iter().any(|io| overlaps(io.addr as u64, PAGE)) {
                return true;
            }
        }
        if let Some(m) = &a.mcfg {
            if m.entries().iter().any(|e| overlaps(e.base, (e.bus_end as u64 + 1) << 20)) {
                return true;
            }
        }
    }
    if let Some(fb) = task::k().fb {
        if overlaps(fb.phys, fb.size) {
            return true;
        }
    }
    crate::platform::pci::bar_claimed_by_other(cur, pa, PAGE)
}

/// `phys_map`: map `[addr, addr + len)` into the ACPI server.
pub fn phys_map(addr: u64, len: u64) -> u64 {
    acpi_call(|cur| {
        if len == 0 || len > MAX_PHYS_MAP || addr.checked_add(len).is_none_or(|e| e > 1 << 52) {
            return E_INVAL;
        }
        let first = addr & !(PAGE - 1);
        let size = (addr + len).next_multiple_of(PAGE) - first;
        let t = &mut task::k().tasks[cur];
        if t.phys_used + size > mm::WINDOW_SIZE {
            return E_NOSPACE;
        }
        let pages = size / PAGE;
        if (0..pages).any(|i| forbidden(cur, first + i * PAGE)) {
            return E_PERM;
        }
        let va = mm::PHYS_VADDR + t.phys_used;
        for i in 0..pages {
            let pa = first + i * PAGE;
            // Reserved memory (ACPI tables and NVS, firmware data) write-back:
            // the MTRRs still make any device registers among it uncached.
            // A hole in the map is device registers: uncached.
            let cache = if mm::mem_kind(pa).is_some() { 0 } else { PTE_UC };
            if !mm::map(t.pml4, va + i * PAGE, pa, PTE_U | PTE_W | cache | PTE_DEVICE | mm::nx()) {
                return E_NOSPACE;
            }
        }
        t.phys_used += size;
        va + (addr - first)
    })
}

/// Ports that stay with the kernel (interrupt controllers, timer, PCI
/// configuration, the 8259s' edge/level control) or the console (the PS/2
/// controller, COM1).
const KEPT_PORTS: [(u16, u16); 9] = [
    (0x20, 0x21),
    (0x40, 0x43),
    (0x60, 0x60),
    (0x64, 0x64),
    (0xA0, 0xA1),
    (0x3F8, 0x3FF),
    (0x4D0, 0x4D1),
    (0xCF8, 0xCFF),
    (0x22, 0x23), // IMCR (the PIC/APIC interrupt mode)
];

/// `port_io`: one I/O port access for the ACPI server.
pub fn port_io(arg: u64, value: u64) -> u64 {
    acpi_call(|_| {
        let port = (arg & 0xFFFF) as u16;
        let size = ((arg >> 16) & 0xFF) as u16;
        let write = (arg >> 24) & 1 != 0;
        if !matches!(size, 1 | 2 | 4) || port as u32 + size as u32 > 0x10000 {
            return E_INVAL;
        }
        let last = port + (size - 1);
        if KEPT_PORTS.iter().any(|&(lo, hi)| port <= hi && lo <= last) {
            return E_PERM;
        }
        use crate::arch::{inb, inl, inw, outb, outl, outw};
        match (size, write) {
            (1, false) => inb(port) as u64,
            (2, false) => inw(port) as u64,
            (4, false) => inl(port) as u64,
            (1, true) => {
                outb(port, value as u8);
                0
            }
            (2, true) => {
                outw(port, value as u16);
                0
            }
            _ => {
                outl(port, value as u32);
                0
            }
        }
    })
}

/// `pci_addr_config`: configuration space by address, for the ACPI server.
pub fn pci_addr_config(arg: u64, value: u64) -> u64 {
    acpi_call(|cur| {
        let bdf = (arg & 0xFFFF) as u16;
        let off = ((arg >> 16) & 0xFFFF) as u16;
        let size = ((arg >> 32) & 0xFF) as u8;
        let write = (arg >> 40) & 1 != 0;
        crate::platform::pci::addr_config(cur, bdf, off, size, write, value as u32)
    })
}
