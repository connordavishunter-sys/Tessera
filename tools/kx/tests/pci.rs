//! abi::pci: BAR decoding, the capability walk and MSI-X, on the
//! configuration space of the development laptop's xHCI controller
//! (tests/pci/: Intel 8086:51ed at 00:14.0, as Linux left it) and NVMe
//! drive (Samsung 144d:a80a; only the first 256 bytes, so no serial number
//! from the extended capabilities), and on made-up devices.

use abi::pci::*;

fn config(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/pci/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn u16_at(c: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([c[o], c[o + 1]])
}

fn u32_at(c: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(c[o..o + 4].try_into().unwrap())
}

#[test]
fn lenovo_xhci() {
    let c = config("lenovo-xhci.bin");
    assert_eq!((u16_at(&c, 0), u16_at(&c, 2)), (0x8086, 0x51ED));
    assert_eq!(class_name(c[0x0B], c[0x0A], c[0x09]), "USB xHCI controller");
    let status = u16_at(&c, STATUS as usize);
    let read8 = |o: u16| c[o as usize];
    // Power management at 0x70, then MSI at 0x80; no MSI-X.
    assert_eq!(find_capability(read8, status, 0x01), Some(0x70));
    assert_eq!(find_capability(read8, status, CAP_MSI), Some(0x80));
    assert_eq!(find_capability(read8, status, CAP_MSIX), None);
    // BAR 0: 64-bit memory (64 KiB: what the BAR's low bits say when
    // written with ones; the value comes from the dump).
    let (bar, two) = decode_bar(u32_at(&c, 0x10), u32_at(&c, 0x14), 0xFFFF_0004, 0xFFFF_FFFF);
    assert!(two);
    assert_eq!(bar.kind, BAR_MEM);
    assert_eq!(bar.is64, 1);
    assert_eq!(bar.base, (u32_at(&c, 0x14) as u64) << 32 | (u32_at(&c, 0x10) & !0xF) as u64);
    assert_eq!(bar.size, 64 * 1024);
}

#[test]
fn bars() {
    // 32-bit memory, 1 MiB, prefetchable.
    let (b, two) = decode_bar(0xFEA0_0008, 0, 0xFFF0_0008, 0);
    assert_eq!((b.kind, b.base, b.size, b.prefetch, b.is64, two), (BAR_MEM, 0xFEA0_0000, 1 << 20, 1, 0, false));
    // 64-bit memory above 4 GiB (QEMU's xHCI), 16 KiB.
    let (b, two) = decode_bar(0x0000_0004, 0x3000, 0xFFFF_C004, 0xFFFF_FFFF);
    assert_eq!((b.kind, b.base, b.size, b.is64, two), (BAR_MEM, 0x3000_0000_0000, 16 * 1024, 1, true));
    // 64-bit with more than 4 GiB of size: the high half has size bits too.
    let (b, _) = decode_bar(0x0000_000C, 0x40, 0x0000_000C, 0xFFFF_FFF0);
    assert_eq!(b.size, 64 << 30);
    // I/O, 32 ports, decoding only 16 address bits.
    let (b, _) = decode_bar(0xC001, 0, 0x0000_FFE1, 0);
    assert_eq!((b.kind, b.base, b.size), (BAR_IO, 0xC000, 32));
    // Unimplemented BARs read back zero.
    assert_eq!(decode_bar(0, 0, 0, 0).0.kind, BAR_NONE);
    let (b, two) = decode_bar(0x4, 0, 0x4, 0);
    assert_eq!((b.kind, two), (BAR_NONE, true), "an empty 64-bit BAR still takes two slots");
    // The reserved memory type.
    assert_eq!(decode_bar(0x6, 0, 0xFFFF_FFF6, 0).0.kind, BAR_NONE);
}

/// A configuration space with the given capabilities: (offset, id, next).
fn caps(list: &[(u8, u8, u8)], first: u8) -> Vec<u8> {
    let mut c = vec![0u8; 256];
    c[CAP_PTR as usize] = first;
    for &(at, id, next) in list {
        c[at as usize] = id;
        c[at as usize + 1] = next;
    }
    c
}

#[test]
fn broken_capability_lists() {
    let find = |c: &[u8], status: u16, id: u8| find_capability(|o| c[o as usize], status, id);
    let c = caps(&[(0x40, 0x01, 0x50), (0x50, CAP_MSI, 0x00)], 0x40);
    assert_eq!(find(&c, STATUS_CAP_LIST, CAP_MSI), Some(0x50));
    // Without the status bit there is no list, whatever 0x34 says.
    assert_eq!(find(&c, 0, CAP_MSI), None);
    // A loop: 0x40 -> 0x50 -> 0x40 ...; the walk ends.
    let c = caps(&[(0x40, 0x01, 0x50), (0x50, 0x09, 0x40)], 0x40);
    assert_eq!(find(&c, STATUS_CAP_LIST, CAP_MSI), None);
    // A pointer into the header ends it too.
    let c = caps(&[(0x40, 0x01, 0x10)], 0x40);
    assert_eq!(find(&c, STATUS_CAP_LIST, CAP_MSI), None);
    // The low two bits of a pointer are reserved and ignored.
    let c = caps(&[(0x40, 0x01, 0x53), (0x50, CAP_MSIX, 0)], 0x43);
    assert_eq!(find(&c, STATUS_CAP_LIST, CAP_MSIX), Some(0x50));
    // Every byte as the first pointer, on a list of all-ones (a device that
    // went away reads 0xFF): never panics, never loops.
    let c = vec![0xFFu8; 256];
    for p in 0..=255u8 {
        let mut c = c.clone();
        c[CAP_PTR as usize] = p;
        let _ = find(&c, STATUS_CAP_LIST, CAP_MSI);
    }
}

#[test]
fn names() {
    // The development laptop's GPU and card reader, as the kernel logs them.
    assert_eq!(Describe(0x10DE, 0x03, 0x00, 0x00).to_string(), "NVIDIA VGA display controller");
    assert_eq!(Describe(0x10EC, 0xFF, 0x00, 0x00).to_string(), "Realtek vendor-specific device");
    assert_eq!(Describe(0x8086, 0x0C, 0x03, 0x30).to_string(), "Intel USB xHCI controller");
    assert_eq!(Describe(0xABCD, 0x01, 0x08, 0x02).to_string(), "NVMe controller");
}

#[test]
fn bdf_packing() {
    assert_eq!(bdf(0, 0x14, 0), 0x00A0);
    assert_eq!(bdf(0x07, 0, 0), 0x0700);
    assert_eq!(bdf(0xFF, 31, 7), 0xFFFF);
}

#[test]
fn samsung_nvme_msix() {
    let c = config("samsung-nvme.bin");
    assert_eq!(c.len(), 256);
    assert_eq!((u16_at(&c, 0), u16_at(&c, 2)), (0x144D, 0xA80A));
    let status = u16_at(&c, STATUS as usize);
    let x = find_capability(|o: u16| c[o as usize], status, CAP_MSIX).expect("MSI-X") as usize;
    assert_eq!(x, 0xB0);
    // What Linux's lspci says: Count=130, table BAR 0 at 0x3000, PBA BAR 0 at 0x2000.
    let m = Msix::decode(u16_at(&c, x + 2), u32_at(&c, x + 4), u32_at(&c, x + 8));
    assert_eq!(m, Msix { entries: 130, table_bar: 0, table_offset: 0x3000, pba_bar: 0, pba_offset: 0x2000 });
    assert_eq!(m.table_len(), 2080);
    assert_eq!(m.pba_len(), 24);
    // Of its 16 KiB BAR 0: registers, doorbells, PBA, table.
    let pages: Vec<bool> = (0..4).map(|p| m.on_page(0, p * 4096)).collect();
    assert_eq!(pages, [false, false, true, true]);
    assert!(!m.on_page(1, 0x3000), "another BAR");
}

#[test]
fn msix_edges() {
    // One entry; the table ends exactly at a page boundary, the PBA in
    // another BAR.
    let m = Msix::decode(0, 0x0FF0 | 2, 0x10 | 4);
    assert_eq!((m.entries, m.table_bar, m.table_offset, m.pba_bar, m.pba_offset), (1, 2, 0xFF0, 4, 0x10));
    assert!(m.on_page(2, 0) && !m.on_page(2, 0x1000));
    assert!(m.on_page(4, 0) && !m.on_page(2, 0x2000));
    // 2048 entries: 32 KiB of table spans eight pages; the enable and mask
    // bits don't count as size.
    let m = Msix::decode(0x7FF | MSIX_ENABLE | MSIX_MASK_ALL, 0x8000, 0x1_0000);
    assert_eq!((m.entries, m.table_len(), m.pba_len()), (2048, 32 * 1024, 256));
    assert!((8..16).all(|p| m.on_page(0, p * 4096)) && m.on_page(0, 0x1_0000) && !m.on_page(0, 0x1_1000));
}
