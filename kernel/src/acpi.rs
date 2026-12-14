//! The static ACPI tables the kernel uses, found from the RSDP the loader
//! passes: the MADT (I/O APICs and ISA IRQ routing), the FADT (PM timer,
//! reset register, PM1 control), the MCFG (PCI configuration space, for
//! later) and the HPET table (logged only). The parsing is `abi::acpi`'s;
//! this module only reads the tables from physical memory and keeps what
//! they say. Nothing here runs AML: that is for a user-space server.

use crate::KCell;
use abi::acpi::{self, Fadt, Madt, Mcfg};
use abi::PHYS_MAP_SIZE;
use crate::arch::PHYS_OFFSET;

pub struct Acpi {
    pub oem: [u8; 6],
    pub madt: Option<Madt>,
    pub fadt: Option<Fadt>,
    pub mcfg: Option<Mcfg>,
    pub hpet: Option<u64>,
}

static ACPI: KCell<Option<Acpi>> = KCell::new(None);

/// What the tables say, if the firmware has them.
pub fn get() -> Option<&'static Acpi> {
    ACPI.get().as_ref()
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn madt() -> Option<&'static Madt> {
    get()?.madt.as_ref()
}

pub fn fadt() -> Option<&'static Fadt> {
    get()?.fadt.as_ref()
}

/// Running under QEMU? Its ACPI tables carry the OEM ID "BOCHS ". Used to
/// keep QEMU-only devices (the test exit port, its S5 sleep type) away from
/// real hardware.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn is_qemu() -> bool {
    get().is_some_and(|a| &a.oem == b"BOCHS ")
}

/// `len` bytes of physical memory at `pa`, through the direct map. Tables
/// are in RAM below 4 GiB on every machine seen so far; one outside it is
/// skipped (with a log line) rather than mapped.
fn phys(pa: u64, len: usize) -> Option<&'static [u8]> {
    if pa == 0 || pa.checked_add(len as u64)? > PHYS_MAP_SIZE {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts((PHYS_OFFSET + pa) as *const u8, len) })
}

/// The whole table at `pa`, sized from its header.
fn table_at(pa: u64) -> Option<&'static [u8]> {
    let len = acpi::table_len(phys(pa, acpi::HEADER_LEN)?).ok()?;
    phys(pa, len)
}

fn name(sig: &[u8]) -> &str {
    core::str::from_utf8(sig).unwrap_or("????")
}

static RSDP: KCell<u64> = KCell::new(0);

/// Physical address of the RSDP, for the ACPI server (0: none).
pub fn rsdp() -> u64 {
    *RSDP.get()
}

pub fn init(rsdp_pa: u64) {
    *RSDP.get() = rsdp_pa;
    if rsdp_pa == 0 {
        kprintln!("kiln: ACPI: no tables (the loader found no RSDP); using legacy defaults");
        return;
    }
    let Some(rsdp) = phys(rsdp_pa, 36).and_then(|b| acpi::parse_rsdp(b).ok()) else {
        kprintln!("kiln: ACPI: the RSDP at {:#x} is damaged; using legacy defaults", rsdp_pa);
        return;
    };
    let (sig, root_name) = if rsdp.xsdt { (b"XSDT", "XSDT") } else { (b"RSDT", "RSDT") };
    let Some(root) = table_at(rsdp.root).and_then(|t| acpi::check_table(t, sig).ok()) else {
        kprintln!("kiln: ACPI: the {} at {:#x} is damaged; using legacy defaults", root_name, rsdp.root);
        return;
    };
    let mut a = Acpi { oem: rsdp.oem, madt: None, fadt: None, mcfg: None, hpet: None };
    let mut count = 0;
    for pa in acpi::root_entries(root, rsdp.xsdt).filter(|&pa| pa != 0) {
        count += 1;
        let Some(t) = table_at(pa) else {
            kprintln!("kiln: ACPI: skipping a table at {:#x} (outside the first 4 GiB, or unreadable)", pa);
            continue;
        };
        let sig = &t[..4];
        let result = match sig {
            b"APIC" => acpi::parse_madt(t).map(|m| a.madt = Some(m)),
            b"FACP" => acpi::parse_fadt(t).map(|f| a.fadt = Some(f)),
            b"MCFG" => acpi::parse_mcfg(t).map(|m| a.mcfg = Some(m)),
            b"HPET" => acpi::parse_hpet(t).map(|h| a.hpet = h),
            _ => Ok(()),
        };
        if let Err(e) = result {
            kprintln!("kiln: ACPI: ignoring the {} table at {:#x}: {:?}", name(sig), pa, e);
        }
    }
    kinfo!(
        "kiln: ACPI {} ({}), {} with {} tables",
        if rsdp.revision >= 2 { "2.0+" } else { "1.0" },
        name(&a.oem).trim_end(),
        root_name,
        count
    );
    log(&a);
    *ACPI.get() = Some(a);
}

fn log(a: &Acpi) {
    use abi::acpi::{Polarity, Trigger};
    match &a.madt {
        Some(m) => {
            kinfo_print!("kiln: ACPI MADT: {} CPUs", m.cpus);
            for io in m.ioapics() {
                kinfo_print!(", I/O APIC {} at {:#x} (GSI {}+)", io.id, io.addr, io.gsi_base);
            }
            for o in m.overrides() {
                let r = m.isa_route(o.irq);
                let pol = if r.polarity == Polarity::Low { "low" } else { "high" };
                let trig = if r.trigger == Trigger::Level { "level" } else { "edge" };
                kinfo_print!(", IRQ {} -> GSI {} ({} {})", o.irq, r.gsi, trig, pol);
            }
            kinfo!();
        }
        None => kprintln!("kiln: ACPI: no MADT; interrupts go through the 8259 PIC"),
    }
    match &a.fadt {
        Some(f) => {
            kinfo_print!("kiln: ACPI FADT: SCI IRQ {}", f.sci_irq);
            if let Some((port, wide)) = f.pm_timer {
                kinfo_print!(", PM timer at port {:#x} ({}-bit)", port, if wide { 32 } else { 24 });
            }
            match f.reset {
                Some((g, v)) => kinfo_print!(", reset: {:#x} to {} {:#x}", v, space(g.space), g.address),
                None => kinfo_print!(", no reset register"),
            }
            kinfo!(", {}", if f.has_8042() { "8042 present" } else { "no 8042" });
        }
        None => kprintln!("kiln: ACPI: no FADT"),
    }
    if let Some(m) = &a.mcfg {
        for e in m.entries() {
            kinfo_print!("kiln: ACPI MCFG: PCI segment {} configuration space at {:#x}, buses {}-{}", e.segment, e.base, e.bus_start, e.bus_end);
            kinfo!();
        }
    }
    if let Some(h) = a.hpet {
        kinfo!("kiln: ACPI HPET at {:#x}", h);
    }
}

pub fn space(s: u8) -> &'static str {
    match s {
        acpi::GAS_MEMORY => "memory",
        acpi::GAS_IO => "I/O port",
        acpi::GAS_PCI_CONFIG => "PCI config",
        _ => "an unknown address space at",
    }
}
