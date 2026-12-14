//! PCI configuration space: decoding shared by the kernel and the host tests.
//!
//! Everything here works on values already read from a device, so it can be
//! tested on the host with made-up and copied configuration spaces.

pub const VENDOR_NONE: u16 = 0xFFFF;

// Header offsets.
pub const VENDOR_ID: u16 = 0x00;
pub const COMMAND: u16 = 0x04;
pub const STATUS: u16 = 0x06;
pub const REVISION: u16 = 0x08;
pub const HEADER_TYPE: u16 = 0x0E;
pub const BAR0: u16 = 0x10;
pub const ROM_TYPE0: u16 = 0x30;
pub const CAP_PTR: u16 = 0x34;
pub const INTERRUPT_LINE: u16 = 0x3C;

pub const CMD_IO: u16 = 1 << 0;
pub const CMD_MEMORY: u16 = 1 << 1;
pub const CMD_BUS_MASTER: u16 = 1 << 2;
pub const CMD_INTX_DISABLE: u16 = 1 << 10;
pub const STATUS_CAP_LIST: u16 = 1 << 4;

pub const CAP_MSI: u8 = 0x05;
pub const CAP_MSIX: u8 = 0x11;
/// Bytes of the MSI capability a driver may not write: the whole of it at
/// its largest (64-bit address, per-vector masking).
pub const MSI_CAP_LEN: u16 = 24;
pub const MSIX_CAP_LEN: u16 = 12;

pub const BAR_NONE: u8 = 0;
pub const BAR_IO: u8 = 1;
pub const BAR_MEM: u8 = 2;

/// One base address register, decoded.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Bar {
    pub base: u64,
    pub size: u64,
    /// `BAR_NONE`, `BAR_IO` or `BAR_MEM`.
    pub kind: u8,
    /// A 64-bit memory BAR (it also uses the next slot).
    pub is64: u8,
    pub prefetch: u8,
    pub _pad: [u8; 5],
}

/// Where a device's MSI-X table and pending-bit array (PBA) are: each in
/// one of its memory BARs, at an offset. From the capability's message
/// control (offset 2), table (4) and PBA (8) registers.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Msix {
    /// Table entries (1 to 2048), 16 bytes each.
    pub entries: u16,
    pub table_bar: u8,
    pub table_offset: u32,
    pub pba_bar: u8,
    pub pba_offset: u32,
}

/// MSI-X message control: function mask and enable.
pub const MSIX_MASK_ALL: u16 = 1 << 14;
pub const MSIX_ENABLE: u16 = 1 << 15;
/// Bytes per MSI-X table entry: address low, high, data, vector control
/// (bit 0: masked).
pub const MSIX_ENTRY: u64 = 16;

impl Msix {
    pub fn decode(control: u16, table: u32, pba: u32) -> Msix {
        Msix {
            entries: (control & 0x7FF) + 1,
            table_bar: (table & 7) as u8,
            table_offset: table & !7,
            pba_bar: (pba & 7) as u8,
            pba_offset: pba & !7,
        }
    }

    pub fn table_len(&self) -> u64 {
        self.entries as u64 * MSIX_ENTRY
    }

    /// One bit per entry, in 64-bit words.
    pub fn pba_len(&self) -> u64 {
        (self.entries as u64).div_ceil(64) * 8
    }

    /// Does the page at `offset` (page aligned) into BAR `bar` hold any of
    /// the table or the PBA? Drivers get those pages read-only: writing
    /// the table would aim the device's interrupts anywhere.
    pub fn on_page(&self, bar: u8, offset: u64) -> bool {
        let hit = |b: u8, off: u32, len: u64| b == bar && (off as u64) < offset + 4096 && offset < off as u64 + len;
        hit(self.table_bar, self.table_offset, self.table_len()) || hit(self.pba_bar, self.pba_offset, self.pba_len())
    }
}

/// Decode a BAR from its value (`lo`, and `hi`, the next BAR's value) and
/// what reads back after writing all ones to both (`mlo`, `mhi`). Returns
/// the BAR and whether it took the next slot too (a 64-bit one).
pub fn decode_bar(lo: u32, hi: u32, mlo: u32, mhi: u32) -> (Bar, bool) {
    let none = Bar::default();
    if lo & 1 == 1 {
        // I/O space: 32 bits of address, often only 16 decoded.
        let mask = mlo & !0x3;
        if mask == 0 {
            return (none, false);
        }
        let mut size = (!mask).wrapping_add(1) as u64;
        if mlo >> 16 == 0 {
            size &= 0xFFFF;
        }
        if size == 0 {
            return (none, false);
        }
        return (Bar { base: (lo & !0x3) as u64, size, kind: BAR_IO, ..none }, false);
    }
    let prefetch = ((lo >> 3) & 1) as u8;
    match (lo >> 1) & 3 {
        // 32-bit (0) or below-1-MiB (1, legacy) memory.
        0 | 1 => {
            let mask = mlo & !0xF;
            if mask == 0 {
                return (none, false);
            }
            let size = (!mask).wrapping_add(1) as u64;
            (Bar { base: (lo & !0xF) as u64, size, kind: BAR_MEM, prefetch, ..none }, false)
        }
        2 => {
            let mask = ((mhi as u64) << 32) | (mlo & !0xF) as u64;
            if mask == 0 {
                return (none, true);
            }
            let size = (!mask).wrapping_add(1);
            let base = ((hi as u64) << 32) | (lo & !0xF) as u64;
            (Bar { base, size, kind: BAR_MEM, is64: 1, prefetch, ..none }, true)
        }
        _ => (none, false), // reserved type
    }
}

/// Find capability `id` in a device's capability list, reading bytes of its
/// configuration space with `read8`. The list is followed for at most 48
/// entries (what fits in the 192 bytes after the header), so a list that
/// loops, or points into the header, ends the search.
pub fn find_capability(read8: impl Fn(u16) -> u8, status: u16, id: u8) -> Option<u16> {
    if status & STATUS_CAP_LIST == 0 {
        return None;
    }
    let mut at = (read8(CAP_PTR) & 0xFC) as u16;
    for _ in 0..48 {
        if at < 0x40 {
            return None;
        }
        if read8(at) == id {
            return Some(at);
        }
        at = (read8(at + 1) & 0xFC) as u16;
    }
    None
}

/// What a device is, from its class code.
pub fn class_name(class: u8, subclass: u8, progif: u8) -> &'static str {
    match (class, subclass, progif) {
        (0x01, 0x01, _) => "IDE controller",
        (0x01, 0x06, 0x01) => "SATA controller (AHCI)",
        (0x01, 0x06, _) => "SATA controller",
        (0x01, 0x08, 0x02) => "NVMe controller",
        (0x01, _, _) => "storage controller",
        (0x02, 0x00, _) => "Ethernet controller",
        (0x02, 0x80, _) => "network controller",
        (0x02, _, _) => "network controller",
        (0x03, 0x00, _) => "VGA display controller",
        (0x03, 0x02, _) => "3D display controller",
        (0x03, _, _) => "display controller",
        (0x04, 0x01, _) | (0x04, 0x03, _) => "audio device",
        (0x04, _, _) => "multimedia device",
        (0x05, _, _) => "memory controller",
        (0x06, 0x00, _) => "host bridge",
        (0x06, 0x01, _) => "ISA bridge",
        (0x06, 0x04, _) => "PCI bridge",
        (0x06, _, _) => "bridge",
        (0x07, _, _) => "communication controller",
        (0x08, _, _) => "system peripheral",
        (0x09, _, _) => "input device controller",
        (0x0C, 0x03, 0x00) => "USB UHCI controller",
        (0x0C, 0x03, 0x10) => "USB OHCI controller",
        (0x0C, 0x03, 0x20) => "USB EHCI controller",
        (0x0C, 0x03, 0x30) => "USB xHCI controller",
        (0x0C, 0x03, 0x40) => "USB4 controller",
        (0x0C, 0x03, _) => "USB controller",
        (0x0C, 0x05, _) => "SMBus controller",
        (0x0C, 0x80, _) => "serial bus controller",
        (0x0C, _, _) => "serial bus controller",
        (0x0D, _, _) => "wireless controller",
        (0x10, _, _) => "encryption controller",
        (0x11, _, _) => "signal processing controller",
        (0x12, _, _) => "processing accelerator",
        (0x13, _, _) => "non-essential instrumentation",
        (0x00, _, _) => "unclassified device",
        // "Unassigned class" in lspci: the vendor didn't pick one (the
        // development laptop's Realtek card reader).
        (0xFF, _, _) => "vendor-specific device",
        _ => "device",
    }
}

/// The vendor's name, for the vendors likely to turn up in a PC or in QEMU.
pub fn vendor_name(vendor: u16) -> Option<&'static str> {
    Some(match vendor {
        0x8086 | 0x8087 => "Intel",
        0x10DE => "NVIDIA",
        0x1002 | 0x1022 => "AMD",
        0x144D => "Samsung",
        0x10EC => "Realtek",
        0x14E4 => "Broadcom",
        0x168C | 0x17CB => "Qualcomm",
        0x1B21 => "ASMedia",
        0x15B7 => "SanDisk",
        0x1C5C => "SK hynix",
        0x1E0F => "KIOXIA",
        0x2646 => "Kingston",
        0x1987 => "Phison",
        0x126F => "Silicon Motion",
        0x1B36 | 0x1AF4 => "Red Hat",
        0x1234 => "QEMU",
        0x15AD => "VMware",
        0x80EE => "VirtualBox",
        _ => return None,
    })
}

/// "Vendor what-it-is", or just what it is for a vendor not known here.
pub struct Describe(pub u16, pub u8, pub u8, pub u8);

impl core::fmt::Display for Describe {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let Describe(vendor, class, subclass, progif) = *self;
        if let Some(v) = vendor_name(vendor) {
            write!(f, "{} ", v)?;
        }
        f.write_str(class_name(class, subclass, progif))
    }
}

/// `bus:device.function`, packed as in a configuration address.
pub const fn bdf(bus: u8, dev: u8, func: u8) -> u16 {
    (bus as u16) << 8 | (dev as u16) << 3 | func as u16
}

/// A packed `bdf` shown as `bus:device.function` (`00:04.0`).
pub struct ShowBdf(pub u16);

impl core::fmt::Display for ShowBdf {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.0 >> 8, (self.0 >> 3) & 31, self.0 & 7)
    }
}

/// What `pci_info` tells anyone about a device.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct PciInfo {
    /// `bdf()`: bus in bits 8-15, device 3-7, function 0-2.
    pub bdf: u16,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub progif: u8,
    pub revision: u8,
    /// Offsets of the MSI and MSI-X capabilities (0: none).
    pub msi: u8,
    pub msix: u8,
    /// The task that claimed it, 0 if none.
    pub owner: u32,
    pub bars: [Bar; 6],
}

/// A DMA buffer from `dma_alloc`: physically contiguous, below 4 GiB.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct DmaBuf {
    pub vaddr: u64,
    pub paddr: u64,
    pub size: u64,
}
