//! `pci`: the PCI devices the kernel found and who claimed each; `pci claim`.

use crate::*;

pub(crate) fn pci<'a>(mut parts: impl Iterator<Item = &'a str>) {
    use abi::pci::*;
    if parts.next() == Some("claim") {
        let n = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        println!("pci claim {}: {}", n, err_name(pci_claim(n)));
        return;
    }
    let mut info = PciInfo::default();
    let mut i = 0;
    while pci_info(i, &mut info) == 0 {
        let b = info.bdf;
        print!(
            "{:2} {:02x}:{:02x}.{} {:04x}:{:04x} {}",
            i,
            b >> 8,
            (b >> 3) & 31,
            b & 7,
            info.vendor,
            info.device,
            Describe(info.vendor, info.class, info.subclass, info.progif)
        );
        for (n, bar) in info.bars.iter().enumerate().filter(|(_, b)| b.kind == BAR_MEM) {
            let (size, unit) = if bar.size >= 1 << 20 { (bar.size >> 20, "M") } else { (bar.size.div_ceil(1024), "K") };
            print!("  bar{} {:#x} {}{}", n, bar.base, size, unit);
        }
        if info.msix != 0 {
            print!("  MSI-X");
        }
        if info.msi != 0 {
            print!("  MSI");
        }
        if info.owner != 0 {
            print!("  [{}]", name_str(&task_name(info.owner as u8)));
        }
        println!();
        i += 1;
    }
    println!("{} devices", i);
}
