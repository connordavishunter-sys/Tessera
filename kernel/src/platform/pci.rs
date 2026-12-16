//! PCI: the devices on the buses, and what a user-space driver may do with
//! the one it claims.
//!
//! The kernel reads configuration space through the window the ACPI MCFG
//! gives (ECAM), mapped uncached, or through ports 0xCF8/0xCFC without one.
//! At boot it lists every function and sizes its BARs. A task with the PCI
//! privilege may then claim a device; only the owner may read and write its
//! configuration space (never its BARs or MSI registers, which stay the
//! kernel's), map its memory BARs (the pages holding an MSI-X table or
//! PBA read-only), have its MSI or MSI-X delivered as messages, and
//! allocate DMA memory. When the owner dies the kernel turns the device's
//! bus mastering and MSI off before the DMA memory is freed, so the device
//! can't write into pages that go to someone else.
//!
//! There is no IOMMU yet: a driver can still point its device at any
//! physical memory, so PCI tasks are trusted.

use crate::arch::{self, inl, outl};
use crate::platform::acpi;
use crate::{KCell, mm, task};
use hw::pci::*;
use abi::*;

pub const MAX_DEVICES: usize = 64;
/// MSI vectors: 64..80, delivered as IRQs 16..32.
pub const MSI_VECTOR_BASE: u64 = 64;
pub const MSI_SLOTS: usize = 16;
pub const MSI_IRQ_BASE: usize = 16;
/// Largest BAR a driver may map at once.
const MAX_MAP: u64 = 256 << 20;

#[derive(Clone, Copy)]
pub struct Device {
    pub bdf: u16,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub progif: u8,
    pub revision: u8,
    pub header: u8,
    pub bars: [Bar; 6],
    pub msi: u16,
    pub msix: u16,
    /// The task that claimed it, 0 if none.
    pub owner: usize,
    /// Its MSI slot (vector MSI_VECTOR_BASE + slot), if bound.
    pub msi_slot: Option<u8>,
    /// Where its MSI-X table and PBA are (entries 0: no usable MSI-X).
    pub msix_info: Msix,
    /// The kernel's mapping of its MSI-X table (0: none).
    pub msix_va: u64,
    /// The bound slot is MSI-X entry 0, not MSI.
    pub msix_on: bool,
}

const NO_DEVICE: Device = Device {
    bdf: 0,
    vendor: 0,
    device: 0,
    class: 0,
    subclass: 0,
    progif: 0,
    revision: 0,
    header: 0,
    bars: [Bar { base: 0, size: 0, kind: 0, is64: 0, prefetch: 0, _pad: [0; 5] }; 6],
    msi: 0,
    msix: 0,
    owner: 0,
    msi_slot: None,
    msix_info: Msix { entries: 0, table_bar: 0, table_offset: 0, pba_bar: 0, pba_offset: 0 },
    msix_va: 0,
    msix_on: false,
};

struct Pci {
    devices: [Device; MAX_DEVICES],
    count: usize,
    /// ECAM: the window's kernel address and its first and last bus.
    ecam: Option<(u64, u8, u8)>,
    /// Which MSI slots are in use.
    slots: u16,
}

static PCI: KCell<Pci> =
    KCell::new(Pci { devices: [NO_DEVICE; MAX_DEVICES], count: 0, ecam: None, slots: 0 });

fn p() -> &'static mut Pci {
    PCI.get()
}

pub fn devices() -> &'static mut [Device] {
    let p = p();
    &mut p.devices[..p.count]
}

// --- configuration space access ----------------------------------------------

/// The configuration space size of `bdf`'s function: 4 KiB through ECAM,
/// 256 bytes through the ports.
fn config_size(bdf: u16) -> u16 {
    match ecam_addr(bdf, 0) {
        Some(_) => 4096,
        None => 256,
    }
}

fn ecam_addr(bdf: u16, off: u16) -> Option<u64> {
    let (va, start, end) = p().ecam?;
    let bus = (bdf >> 8) as u8;
    if bus < start || bus > end {
        return None;
    }
    Some(va + (((bus - start) as u64) << 20) + (((bdf & 0xFF) as u64) << 12) + off as u64)
}

fn port_addr(bdf: u16, off: u16) -> u32 {
    0x8000_0000 | (bdf as u32) << 8 | (off as u32 & 0xFC)
}

/// Read `size` (1, 2 or 4) bytes at `off`, which must be aligned to `size`.
pub fn read(bdf: u16, off: u16, size: u8) -> u32 {
    if let Some(a) = ecam_addr(bdf, off) {
        unsafe {
            return match size {
                1 => core::ptr::read_volatile(a as *const u8) as u32,
                2 => core::ptr::read_volatile(a as *const u16) as u32,
                _ => core::ptr::read_volatile(a as *const u32),
            };
        }
    }
    if off >= 256 {
        return !0;
    }
    outl(0xCF8, port_addr(bdf, off));
    let v = inl(0xCFC) >> ((off & 3) * 8);
    match size {
        1 => v & 0xFF,
        2 => v & 0xFFFF,
        _ => v,
    }
}

/// Write `size` (1, 2 or 4) bytes at `off`, aligned. Never a wider
/// read-modify-write: that would clear the status register's
/// write-one-to-clear bits next to the command register.
pub fn write(bdf: u16, off: u16, size: u8, v: u32) {
    if let Some(a) = ecam_addr(bdf, off) {
        unsafe {
            match size {
                1 => core::ptr::write_volatile(a as *mut u8, v as u8),
                2 => core::ptr::write_volatile(a as *mut u16, v as u16),
                _ => core::ptr::write_volatile(a as *mut u32, v),
            }
        }
        return;
    }
    if off >= 256 {
        return;
    }
    outl(0xCF8, port_addr(bdf, off));
    let port = 0xCFC + (off & 3);
    match size {
        1 => arch::outb(port, v as u8),
        2 => arch::outw(port, v as u16),
        _ => outl(0xCFC, v),
    }
}

fn read16(bdf: u16, off: u16) -> u16 {
    read(bdf, off, 2) as u16
}
fn read8(bdf: u16, off: u16) -> u8 {
    read(bdf, off, 1) as u8
}

// --- enumeration --------------------------------------------------------------

pub fn init() {
    let p = p();
    let mcfg = acpi::get().and_then(|a| a.mcfg).and_then(|m| m.entries().iter().find(|e| e.segment == 0).copied());
    match mcfg {
        Some(m) if m.bus_end >= m.bus_start => {
            let buses = m.bus_end as u64 - m.bus_start as u64 + 1;
            let base = m.base + ((m.bus_start as u64) << 20);
            if mm::map_kernel_mmio(mm::ECAM_VIRT, base, buses.next_multiple_of(2) << 20) {
                p.ecam = Some((mm::ECAM_VIRT, m.bus_start, m.bus_end));
            } else {
                kprintln!("kiln: PCI: out of memory mapping the configuration space");
            }
        }
        _ => kprintln!("kiln: PCI: no MCFG, configuration space through ports 0xCF8/0xCFC"),
    }
    let (first, last) = match p.ecam {
        Some((_, s, e)) => (s, e),
        None => (0, 255),
    };
    let mut skipped = 0;
    for bus in first..=last {
        for dev in 0..32 {
            if read16(bdf(bus, dev, 0), VENDOR_ID) == VENDOR_NONE {
                continue;
            }
            let multi = read8(bdf(bus, dev, 0), HEADER_TYPE) & 0x80 != 0;
            for func in 0..if multi { 8 } else { 1 } {
                let b = bdf(bus, dev, func);
                if read16(b, VENDOR_ID) == VENDOR_NONE {
                    continue;
                }
                if p.count == MAX_DEVICES {
                    skipped += 1;
                    continue;
                }
                p.devices[p.count] = probe(b);
                log_device(&p.devices[p.count]);
                p.count += 1;
            }
        }
    }
    if skipped > 0 {
        kprintln!("kiln: PCI: {} more functions not listed (at most {})", skipped, MAX_DEVICES);
    }
    for (i, d) in devices().iter_mut().enumerate() {
        map_msix_table(i, d);
    }
    // A bridge whose bus has nothing on it: a slot that is empty, or a
    // device that is powered off (the firmware or ACPI may do that).
    for d in devices().iter().filter(|d| d.header == 1) {
        let (sec, sub) = bridge_buses(d.bdf);
        if sec != 0 && sub >= sec && !devices().iter().any(|e| (e.bdf >> 8) as u8 >= sec && (e.bdf >> 8) as u8 <= sub) {
            kprintln!(
                "kiln: PCI: nothing answers on buses {:02x}-{:02x}, behind bridge {:02x}:{:02x}.{}",
                sec,
                sub,
                d.bdf >> 8,
                (d.bdf >> 3) & 31,
                d.bdf & 7
            );
        }
    }
    kinfo!("kiln: PCI: {} functions", p.count);
}

fn probe(b: u16) -> Device {
    let class = read(b, REVISION, 4);
    let status = read16(b, STATUS);
    let header = read8(b, HEADER_TYPE) & 0x7F;
    let cap = |id| find_capability(|o| read8(b, o), status, id).unwrap_or(0);
    let mut d = Device {
        bdf: b,
        vendor: read16(b, VENDOR_ID),
        device: read16(b, VENDOR_ID + 2),
        class: (class >> 24) as u8,
        subclass: (class >> 16) as u8,
        progif: (class >> 8) as u8,
        revision: class as u8,
        header,
        msi: cap(CAP_MSI),
        msix: cap(CAP_MSIX),
        ..NO_DEVICE
    };
    if header == 0 {
        size_bars(&mut d);
    }
    d
}

/// Find device `i`'s MSI-X table and map it into the kernel half, where
/// only the kernel can write it.
fn map_msix_table(i: usize, d: &mut Device) {
    if d.msix == 0 || d.header != 0 {
        return;
    }
    let (b, c) = (d.bdf, d.msix);
    let m = Msix::decode(read16(b, c + 2), read(b, c + 4, 4), read(b, c + 8, 4));
    let bar = d.bars[m.table_bar as usize];
    if bar.kind != BAR_MEM || bar.base == 0 || m.table_offset as u64 + m.table_len() > bar.size {
        kprintln!("kiln: PCI {:02x}:{:02x}.{}: MSI-X table outside its BAR; not used", b >> 8, (b >> 3) & 31, b & 7);
        return;
    }
    let pa = bar.base + m.table_offset as u64;
    let big = 2u64 << 20;
    let va = mm::MSIX_VIRT + i as u64 * 2 * big;
    // A table is at most 32 KiB, so two 2 MiB pages always cover it.
    if !mm::map_kernel_mmio(va, pa & !(big - 1), 2 * big) {
        return;
    }
    d.msix_info = m;
    d.msix_va = va + (pa & (big - 1));
}

fn msix_entry(d: &Device, entry: u64, word: u64, v: u32) {
    unsafe { core::ptr::write_volatile((d.msix_va + entry * MSIX_ENTRY + word * 4) as *mut u32, v) };
}

/// Size the six BARs of a type 0 function: write all ones to each and read
/// back which address bits stick, with the device's decoding off meanwhile
/// (so the half-written BAR never claims an address), then put the values
/// back.
fn size_bars(d: &mut Device) {
    let b = d.bdf;
    let cmd = read16(b, COMMAND);
    write(b, COMMAND, 2, (cmd & !(CMD_IO | CMD_MEMORY)) as u32);
    let mut i = 0;
    while i < 6 {
        let off = BAR0 + i as u16 * 4;
        let lo = read(b, off, 4);
        write(b, off, 4, !0);
        let mlo = read(b, off, 4);
        write(b, off, 4, lo);
        let wide = lo & 1 == 0 && (lo >> 1) & 3 == 2 && i < 5;
        let (hi, mhi) = if wide {
            let hi = read(b, off + 4, 4);
            write(b, off + 4, 4, !0);
            let mhi = read(b, off + 4, 4);
            write(b, off + 4, 4, hi);
            (hi, mhi)
        } else {
            (0, 0)
        };
        let (bar, two) = decode_bar(lo, hi, mlo, mhi);
        d.bars[i] = bar;
        i += if two && wide { 2 } else { 1 };
    }
    write(b, COMMAND, 2, cmd as u32);
}

/// A bridge's secondary and subordinate bus numbers.
fn bridge_buses(b: u16) -> (u8, u8) {
    (read8(b, 0x19), read8(b, 0x1A))
}

fn log_device(d: &Device) {
    if d.header == 1 {
        let (sec, sub) = bridge_buses(d.bdf);
        kinfo!(
            "kiln: PCI {:02x}:{:02x}.{} {:04x}:{:04x} {} to buses {:02x}-{:02x}",
            d.bdf >> 8,
            (d.bdf >> 3) & 31,
            d.bdf & 7,
            d.vendor,
            d.device,
            Describe(d.vendor, d.class, d.subclass, d.progif),
            sec,
            sub
        );
        return;
    }
    let mut extra = [""; 2];
    if d.msi != 0 {
        extra[0] = ", MSI";
    }
    if d.msix != 0 {
        extra[1] = ", MSI-X";
    }
    kinfo!(
        "kiln: PCI {:02x}:{:02x}.{} {:04x}:{:04x} {}{}{}",
        d.bdf >> 8,
        (d.bdf >> 3) & 31,
        d.bdf & 7,
        d.vendor,
        d.device,
        Describe(d.vendor, d.class, d.subclass, d.progif),
        extra[0],
        extra[1]
    );
}

// --- what a driver may do -----------------------------------------------------

pub fn info(index: usize) -> Option<PciInfo> {
    let d = devices().get(index)?;
    Some(PciInfo {
        bdf: d.bdf,
        vendor: d.vendor,
        device: d.device,
        class: d.class,
        subclass: d.subclass,
        progif: d.progif,
        revision: d.revision,
        msi: d.msi as u8,
        msix: d.msix as u8,
        owner: d.owner as u32,
        bars: d.bars,
    })
}

/// The device `index`, if `tid` owns it.
fn owned(tid: usize, index: usize) -> Result<&'static mut Device, u64> {
    match devices().get_mut(index) {
        None => Err(E_INVAL),
        Some(d) if d.owner != tid => Err(E_PERM),
        Some(d) => Ok(d),
    }
}

pub fn claim(tid: usize, index: usize) -> u64 {
    let Some(d) = devices().get_mut(index) else { return E_INVAL };
    if d.owner != 0 && d.owner != tid {
        return E_PERM;
    }
    if d.owner != tid {
        d.owner = tid;
        kinfo!(
            "kiln: PCI {:02x}:{:02x}.{} claimed by '{}'",
            d.bdf >> 8,
            (d.bdf >> 3) & 31,
            d.bdf & 7,
            task::name(tid)
        );
    }
    0
}

fn check_access(d: &Device, off: u64, size: u64) -> Result<(u16, u8), u64> {
    if !matches!(size, 1 | 2 | 4) || off % size != 0 || off + size > config_size(d.bdf) as u64 {
        return Err(E_INVAL);
    }
    Ok((off as u16, size as u8))
}

pub fn config_read(tid: usize, index: usize, off: u64, size: u64) -> u64 {
    let d = match owned(tid, index) {
        Ok(d) => d,
        Err(e) => return e,
    };
    match check_access(d, off, size) {
        Ok((o, s)) => read(d.bdf, o, s) as u64,
        Err(e) => e,
    }
}

/// Is `[off, off+size)` a register the kernel keeps for itself?
fn reserved(d: &Device, off: u16, size: u8) -> bool {
    let end = off + size as u16;
    let overlaps = |lo: u16, len: u16| off < lo + len && lo < end;
    let bars = if d.header == 0 { 24 } else if d.header == 1 { 8 } else { 0 };
    overlaps(BAR0, bars)
        || (d.header == 0 && overlaps(ROM_TYPE0, 4))
        || (d.msi != 0 && overlaps(d.msi, MSI_CAP_LEN))
        || (d.msix != 0 && overlaps(d.msix, MSIX_CAP_LEN))
}

pub fn config_write(tid: usize, index: usize, off_size: u64, value: u64) -> u64 {
    let d = match owned(tid, index) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let (o, s) = match check_access(d, off_size & 0xFFFF, off_size >> 16) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if reserved(d, o, s) {
        return E_PERM;
    }
    write(d.bdf, o, s, value as u32);
    0
}

/// Does `[pa, pa + len)` overlap a memory BAR of a device some task other
/// than `tid` claimed? (Its registers are that driver's.)
pub fn bar_claimed_by_other(tid: usize, pa: u64, len: u64) -> bool {
    devices().iter().filter(|d| d.owner != 0 && d.owner != tid).any(|d| {
        d.bars.iter().any(|b| b.kind == BAR_MEM && b.size != 0 && pa < b.base + b.size && b.base < pa + len)
    })
}

/// The ACPI server's access to configuration space by address (segment 0):
/// reads anywhere; writes neither to a device another task claimed nor to
/// the registers the kernel keeps.
pub fn addr_config(tid: usize, bdf: u16, off: u16, size: u8, write: bool, value: u32) -> u64 {
    if !matches!(size, 1 | 2 | 4) || off % size as u16 != 0 || off as u32 + size as u32 > config_size(bdf) as u32 {
        return E_INVAL;
    }
    if !write {
        return read(bdf, off, size) as u64;
    }
    if let Some(d) = devices().iter().find(|d| d.bdf == bdf) {
        if (d.owner != 0 && d.owner != tid) || reserved(d, off, size) {
            return E_PERM;
        }
    }
    self::write(bdf, off, size, value);
    0
}

/// Map memory BAR `bar` of a claimed device into `tid`'s window, uncached.
pub fn map_bar(tid: usize, index: usize, bar: u64) -> u64 {
    let d = match owned(tid, index) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let Some(b) = d.bars.get(bar as usize).copied() else { return E_INVAL };
    if b.kind != BAR_MEM || b.base == 0 {
        return E_INVAL;
    }
    let t = &mut task::k().tasks[tid];
    let offset = b.base % mm::PAGE;
    let size = (offset + b.size).next_multiple_of(mm::PAGE);
    if size > MAX_MAP || t.mmio_used + size > mm::WINDOW_SIZE {
        return E_NOSPACE;
    }
    let va = mm::MMIO_VADDR + t.mmio_used;
    let base = b.base - offset;
    for i in 0..size / mm::PAGE {
        // The MSI-X table and PBA: read-only (the table is the kernel's).
        let in_bar = (i * mm::PAGE).saturating_sub(offset);
        let w = if d.msix_va != 0 && d.msix_info.on_page(bar as u8, in_bar) { 0 } else { mm::PTE_W };
        let flags = mm::PTE_U | w | mm::PTE_UC | mm::PTE_DEVICE | mm::nx();
        if !mm::map(t.pml4, va + i * mm::PAGE, base + i * mm::PAGE, flags) {
            return E_NOSPACE;
        }
    }
    t.mmio_used += size;
    va + offset
}

/// Deliver the claimed device's MSI (or, without MSI, MSI-X entry 0) to
/// endpoint `ep`; returns the IRQ number.
pub fn msi(tid: usize, index: usize, ep: u16) -> u64 {
    let d = match owned(tid, index) {
        Ok(d) => d,
        Err(e) => return e,
    };
    if d.msi == 0 && d.msix_va == 0 {
        return E_UNSUPPORTED;
    }
    let slot = match d.msi_slot {
        Some(s) => s,
        None => {
            let p = p();
            if p.slots == u16::MAX {
                return E_NOSPACE;
            }
            let s = p.slots.trailing_ones() as u8;
            p.slots |= 1 << s;
            d.msi_slot = Some(s);
            s
        }
    };
    let vector = MSI_VECTOR_BASE as u32 + slot as u32;
    // Message address: this CPU's local APIC; data: the vector, edge.
    let address = 0xFEE0_0000 | (arch::lapic_id() << 12);
    if d.msi == 0 {
        return msix_bind(d, slot, vector, address, ep);
    }
    let (b, c) = (d.bdf, d.msi);
    let ctrl = read16(b, c + 2);
    let wide = ctrl & (1 << 7) != 0;
    write(b, c + 4, 4, address);
    if wide {
        write(b, c + 8, 4, 0);
        write(b, c + 12, 2, vector);
    } else {
        write(b, c + 8, 2, vector);
    }
    if ctrl & (1 << 8) != 0 {
        write(b, c + if wide { 16 } else { 12 }, 4, 0); // unmask vector 0
    }
    if d.msix != 0 {
        let xc = read16(b, d.msix + 2);
        write(b, d.msix + 2, 2, (xc & !(1 << 15)) as u32); // MSI-X off
    }
    // One vector (multiple message enable = 0), enabled; legacy INTx off.
    write(b, c + 2, 2, ((ctrl & !(7 << 4)) | 1) as u32);
    let cmd = read16(b, COMMAND);
    write(b, COMMAND, 2, (cmd | CMD_INTX_DISABLE) as u32);
    let irq = MSI_IRQ_BASE + slot as usize;
    task::k().irq_ep[irq] = Some(ep);
    irq as u64
}

/// MSI-X: entry 0 to `vector`, every other entry masked; MSI-X on.
fn msix_bind(d: &mut Device, slot: u8, vector: u32, address: u32, ep: u16) -> u64 {
    let (b, c) = (d.bdf, d.msix);
    let ctrl = read16(b, c + 2);
    // Masked as a whole while the table changes.
    write(b, c + 2, 2, (ctrl | MSIX_ENABLE | MSIX_MASK_ALL) as u32);
    for e in 1..d.msix_info.entries as u64 {
        msix_entry(d, e, 3, 1);
    }
    msix_entry(d, 0, 3, 1);
    msix_entry(d, 0, 0, address);
    msix_entry(d, 0, 1, 0);
    msix_entry(d, 0, 2, vector);
    msix_entry(d, 0, 3, 0);
    write(b, c + 2, 2, ((ctrl | MSIX_ENABLE) & !MSIX_MASK_ALL) as u32);
    let cmd = read16(b, COMMAND);
    write(b, COMMAND, 2, (cmd | CMD_INTX_DISABLE) as u32);
    d.msix_on = true;
    if read16(b, c + 2) & MSIX_ENABLE == 0 {
        kprintln!("kiln: PCI {:02x}:{:02x}.{}: MSI-X wouldn't turn on", b >> 8, (b >> 3) & 31, b & 7);
    }
    let irq = MSI_IRQ_BASE + slot as usize;
    task::k().irq_ep[irq] = Some(ep);
    irq as u64
}

/// `tid` died: stop its devices from writing to memory or interrupting, and
/// give them up.
pub fn release(tid: usize) {
    for d in devices().iter_mut().filter(|d| d.owner == tid) {
        let b = d.bdf;
        let cmd = read16(b, COMMAND);
        write(b, COMMAND, 2, (cmd & !CMD_BUS_MASTER) as u32);
        if let Some(s) = d.msi_slot.take() {
            if d.msix_on {
                msix_entry(d, 0, 3, 1);
                let ctrl = read16(b, d.msix + 2);
                write(b, d.msix + 2, 2, (ctrl & !MSIX_ENABLE) as u32);
                d.msix_on = false;
            } else {
                let ctrl = read16(b, d.msi + 2);
                write(b, d.msi + 2, 2, (ctrl & !1) as u32);
            }
            p().slots &= !(1 << s);
            let irq = MSI_IRQ_BASE + s as usize;
            if let Some(ep) = task::k().irq_ep[irq].take() {
                crate::cap::endpoint(ep as usize).irq_pending &= !(1 << irq);
            }
        }
        d.owner = 0;
        // What the device now says, not what was meant.
        let on_off = |on: bool| if on { "on" } else { "off" };
        let master = read16(b, COMMAND) & CMD_BUS_MASTER != 0;
        let msi = (d.msi != 0 && read16(b, d.msi + 2) & 1 != 0)
            || (d.msix != 0 && read16(b, d.msix + 2) & MSIX_ENABLE != 0);
        kprintln!(
            "kiln: PCI {:02x}:{:02x}.{} released: its driver died (bus mastering {}, MSI {})",
            b >> 8,
            (b >> 3) & 31,
            b & 7,
            on_off(master),
            on_off(msi)
        );
    }
}

// --- the DMA pool -------------------------------------------------------------

/// Owner of each pool page (0: free).
static DMA_OWNER: KCell<[u8; mm::DMA_POOL_PAGES]> = KCell::new([0; mm::DMA_POOL_PAGES]);

/// `pages` contiguous, zeroed pool pages for `tid`, mapped into its DMA
/// window (write-back: x86 DMA is cache coherent).
pub fn dma_alloc(tid: usize, pages: u64) -> Result<DmaBuf, u64> {
    let pool = mm::dma_pool();
    if pool == 0 {
        return Err(E_UNSUPPORTED);
    }
    let n = pages as usize;
    if n == 0 || n > mm::DMA_POOL_PAGES {
        return Err(E_INVAL);
    }
    let t = &mut task::k().tasks[tid];
    if t.dma_used + pages * mm::PAGE > mm::WINDOW_SIZE {
        return Err(E_NOSPACE);
    }
    let owner = DMA_OWNER.get();
    let Some(first) = (0..=mm::DMA_POOL_PAGES - n).find(|&i| owner[i..i + n].iter().all(|&o| o == 0)) else {
        return Err(E_NOSPACE);
    };
    let pa = pool + first as u64 * mm::PAGE;
    let va = mm::DMA_VADDR + t.dma_used;
    for i in 0..n {
        let flags = mm::PTE_U | mm::PTE_W | mm::PTE_DEVICE | mm::nx();
        if !mm::map(t.pml4, va + i as u64 * mm::PAGE, pa + i as u64 * mm::PAGE, flags) {
            return Err(E_NOSPACE); // the pages stay free; the mapped ones are unreachable
        }
    }
    for o in &mut owner[first..first + n] {
        *o = tid as u8;
    }
    unsafe { core::ptr::write_bytes(mm::p2v::<u8>(pa), 0, n * mm::PAGE as usize) };
    t.dma_used += pages * mm::PAGE;
    Ok(DmaBuf { vaddr: va, paddr: pa, size: pages * mm::PAGE })
}

/// Free `tid`'s DMA pages. Call after `release`, once its devices can no
/// longer write to them.
pub fn dma_release(tid: usize) {
    for o in DMA_OWNER.get().iter_mut().filter(|o| **o as usize == tid) {
        *o = 0;
    }
}

/// Pool pages in use.
pub fn dma_used() -> usize {
    DMA_OWNER.get().iter().filter(|&&o| o != 0).count()
}
