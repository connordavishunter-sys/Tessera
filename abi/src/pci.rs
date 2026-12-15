//! What the PCI system calls carry: `pci_info`'s description of a device
//! and `dma_alloc`'s buffer. The decoding of configuration space is the
//! `hw` crate's.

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
