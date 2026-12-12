//! abi::acpi on static tables copied from a real machine (tests/acpi/: a
//! Lenovo laptop with an i9-13900H; the values below are what Linux logs for
//! it), plus damaged and hand-built tables.

use abi::acpi::*;

fn table(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/acpi/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Recompute a table's checksum after changing it.
fn fix_checksum(t: &mut [u8]) {
    t[9] = 0;
    let sum = t.iter().fold(0u8, |a, &x| a.wrapping_add(x));
    t[9] = 0u8.wrapping_sub(sum);
}

#[test]
fn lenovo_madt() {
    let m = parse_madt(&table("lenovo-APIC.bin")).unwrap();
    assert_eq!(m.lapic_addr, 0xFEE0_0000);
    assert!(m.pcat_compat);
    assert_eq!(m.cpus, 20); // 6 P-cores with HT + 8 E-cores
    // "IOAPIC[0]: apic_id 2, version 32, address 0xfec00000, GSI 0-119"
    assert_eq!(m.ioapics(), &[IoApic { id: 2, addr: 0xFEC0_0000, gsi_base: 0 }]);
    // "INT_SRC_OVR (bus 0 bus_irq 0 global_irq 2 dfl dfl)"
    // "INT_SRC_OVR (bus 0 bus_irq 9 global_irq 9 high level)"
    assert_eq!(m.overrides().len(), 2);
    assert_eq!(m.isa_route(0), IsaRoute { gsi: 2, polarity: Polarity::High, trigger: Trigger::Edge });
    assert_eq!(m.isa_route(9), IsaRoute { gsi: 9, polarity: Polarity::High, trigger: Trigger::Level });
    // The SCI is on IRQ 9: its override says level, active high.
    assert_eq!(m.sci_route(9), IsaRoute { gsi: 9, polarity: Polarity::High, trigger: Trigger::Level });
    // No override: identity, active high, edge.
    assert_eq!(m.isa_route(1), IsaRoute { gsi: 1, polarity: Polarity::High, trigger: Trigger::Edge });
    assert_eq!(m.isa_route(4), IsaRoute { gsi: 4, polarity: Polarity::High, trigger: Trigger::Edge });
}

#[test]
fn lenovo_fadt() {
    let f = parse_fadt(&table("lenovo-FACP.bin")).unwrap();
    assert_eq!(&f.oem, b"LENOVO");
    assert_eq!(f.sci_irq, 9);
    // "ACPI: PM-Timer IO Port: 0x1808", 24 bits (TMR_VAL_EXT clear).
    assert_eq!(f.pm_timer, Some((0x1808, false)));
    // Reset by asking the firmware: write 0xFB to the SMI command port 0xB2.
    let (g, v) = f.reset.unwrap();
    assert_eq!((g.space, g.address, v), (GAS_IO, 0xB2, 0xFB));
    assert!(f.pm1a_cnt.is_some());
    assert!(f.has_8042());
    assert!(!f.hw_reduced());
}

#[test]
fn lenovo_mcfg_and_hpet() {
    let m = parse_mcfg(&table("lenovo-MCFG.bin")).unwrap();
    assert_eq!(m.entries(), &[Ecam { base: 0xC000_0000, segment: 0, bus_start: 0, bus_end: 0xFF }]);
    // "ACPI: HPET id: 0x8086a201 base: 0xfed00000"
    assert_eq!(parse_hpet(&table("lenovo-HPET.bin")).unwrap(), Some(0xFED0_0000));
}

#[test]
fn damaged_tables_are_refused() {
    let good = table("lenovo-APIC.bin");
    // Wrong signature, for each parser.
    assert_eq!(parse_fadt(&good).unwrap_err(), Error::BadSignature);
    assert_eq!(parse_mcfg(&good).unwrap_err(), Error::BadSignature);
    // One flipped bit breaks the checksum.
    let mut t = good.clone();
    t[50] ^= 1;
    assert_eq!(parse_madt(&t).unwrap_err(), Error::BadChecksum);
    // Cut short: every possible length, never a panic or an out-of-bounds read.
    for n in 0..good.len() {
        assert!(parse_madt(&good[..n]).is_err(), "accepted a MADT cut to {n} bytes");
    }
    // An entry whose length runs past the table's end.
    let mut t = good.clone();
    let last = {
        let mut off = 44;
        let mut last = 44;
        while off < t.len() {
            last = off;
            off += t[off + 1] as usize;
        }
        last
    };
    t[last + 1] = 200;
    fix_checksum(&mut t);
    assert_eq!(parse_madt(&t).unwrap_err(), Error::Truncated);
    // An entry of length 0 would loop forever.
    let mut t = good.clone();
    t[45] = 0;
    fix_checksum(&mut t);
    assert_eq!(parse_madt(&t).unwrap_err(), Error::Truncated);
    // A header claiming more than MAX_TABLE_LEN.
    let mut t = good;
    t[4..8].copy_from_slice(&(MAX_TABLE_LEN as u32 + 1).to_le_bytes());
    assert_eq!(table_len(&t).unwrap_err(), Error::TooLong);
}

#[test]
fn every_truncation_of_every_table_is_safe() {
    for name in ["lenovo-APIC.bin", "lenovo-FACP.bin", "lenovo-MCFG.bin", "lenovo-HPET.bin"] {
        let t = table(name);
        for n in 0..t.len() {
            let _ = (parse_madt(&t[..n]), parse_fadt(&t[..n]), parse_mcfg(&t[..n]), parse_hpet(&t[..n]));
        }
    }
}

#[test]
fn override_flags() {
    let mut t = table("lenovo-APIC.bin");
    // Find the IRQ 9 override and make it active low, edge.
    let mut off = 44;
    while !(t[off] == 2 && t[off + 3] == 9) {
        off += t[off + 1] as usize;
    }
    t[off + 8..off + 10].copy_from_slice(&0b0111u16.to_le_bytes());
    fix_checksum(&mut t);
    let m = parse_madt(&t).unwrap();
    assert_eq!(m.isa_route(9), IsaRoute { gsi: 9, polarity: Polarity::Low, trigger: Trigger::Edge });
    assert_eq!(m.sci_route(9), IsaRoute { gsi: 9, polarity: Polarity::Low, trigger: Trigger::Edge });
}

#[test]
fn sci_defaults_to_level_low() {
    let mut t = table("lenovo-APIC.bin");
    let mut off = 44;
    while !(t[off] == 2 && t[off + 3] == 9) {
        off += t[off + 1] as usize;
    }
    // "Conforms to the bus": an ISA IRQ is edge/high, but the SCI is level/low.
    t[off + 8..off + 10].copy_from_slice(&0u16.to_le_bytes());
    fix_checksum(&mut t);
    let m = parse_madt(&t).unwrap();
    assert_eq!(m.isa_route(9), IsaRoute { gsi: 9, polarity: Polarity::High, trigger: Trigger::Edge });
    assert_eq!(m.sci_route(9), IsaRoute { gsi: 9, polarity: Polarity::Low, trigger: Trigger::Level });
    // No override for the IRQ at all: the same, on GSI = IRQ.
    assert_eq!(m.sci_route(10), IsaRoute { gsi: 10, polarity: Polarity::Low, trigger: Trigger::Level });
}

#[test]
fn fadt_without_reset_support() {
    let mut t = table("lenovo-FACP.bin");
    let flags = u32::from_le_bytes(t[112..116].try_into().unwrap()) & !(1 << 10);
    t[112..116].copy_from_slice(&flags.to_le_bytes());
    fix_checksum(&mut t);
    assert_eq!(parse_fadt(&t).unwrap().reset, None);
}

#[test]
fn rsdp() {
    // An ACPI 2.0 RSDP pointing at an XSDT, built by hand.
    let mut r = [0u8; 36];
    r[..8].copy_from_slice(b"RSD PTR ");
    r[9..15].copy_from_slice(b"LENOVO");
    r[15] = 2;
    r[16..20].copy_from_slice(&0x1234u32.to_le_bytes());
    r[20..24].copy_from_slice(&36u32.to_le_bytes());
    r[24..32].copy_from_slice(&0x48AB_C188u64.to_le_bytes());
    let s20 = r[..20].iter().fold(0u8, |a, &x| a.wrapping_add(x));
    r[8] = 0u8.wrapping_sub(s20);
    let s36 = r.iter().fold(0u8, |a, &x| a.wrapping_add(x));
    r[32] = 0u8.wrapping_sub(s36);
    assert_eq!(parse_rsdp(&r).unwrap(), Rsdp { revision: 2, oem: *b"LENOVO", root: 0x48AB_C188, xsdt: true });
    // The extended checksum is checked too.
    let mut bad = r;
    bad[33] = 1;
    assert_eq!(parse_rsdp(&bad).unwrap_err(), Error::BadChecksum);
    // Revision 0 (ACPI 1.0): the RSDT, from the first 20 bytes only.
    let mut v1 = r;
    v1[15] = 0;
    v1[8] = 0;
    let s = v1[..20].iter().fold(0u8, |a, &x| a.wrapping_add(x));
    v1[8] = 0u8.wrapping_sub(s);
    assert_eq!(parse_rsdp(&v1[..20]).unwrap(), Rsdp { revision: 0, oem: *b"LENOVO", root: 0x1234, xsdt: false });
}

#[test]
fn root_table_entries() {
    let mut x = vec![0u8; 36 + 16];
    x[36..44].copy_from_slice(&0x48AB_9000u64.to_le_bytes());
    x[44..52].copy_from_slice(&0x48AB_7000u64.to_le_bytes());
    assert_eq!(root_entries(&x, true).collect::<Vec<_>>(), [0x48AB_9000, 0x48AB_7000]);
    assert_eq!(root_entries(&x, false).count(), 4);
}
