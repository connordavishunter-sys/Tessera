//! Parsers for the static ACPI tables the kernel needs: the RSDP and XSDT
//! (to find the others), the MADT (interrupt controllers and ISA IRQ
//! routing), the FADT (PM timer, reset register, PM1 control, SCI), the MCFG
//! (PCI configuration space) and the HPET table.
//!
//! These are plain data with fixed layouts; nothing here runs AML. Every
//! parser takes the table's bytes, checks its signature, length and
//! checksum, and reads only inside the bytes it was given, so the host can
//! test it on tables copied from real machines (tools/kx/tests/acpi/).

/// A table's 36-byte header.
pub const HEADER_LEN: usize = 36;
/// Larger tables than this are refused (the biggest static tables are a few
/// KiB; a DSDT can be about 1 MiB, but the kernel never parses one).
pub const MAX_TABLE_LEN: usize = 1 << 20;

fn u8_at(b: &[u8], off: usize) -> Option<u8> {
    b.get(off).copied()
}
fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

/// The bytes sum to 0 (mod 256), as every ACPI structure's must.
pub fn checksum_ok(b: &[u8]) -> bool {
    b.iter().fold(0u8, |a, &x| a.wrapping_add(x)) == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Shorter than its header or than its fields, or than it says it is.
    Truncated,
    BadSignature,
    BadChecksum,
    /// Longer than `MAX_TABLE_LEN`.
    TooLong,
}

/// The table's length from its header (to know how much to read), after
/// checking that `header` (at least 36 bytes) is a sane header.
pub fn table_len(header: &[u8]) -> Result<usize, Error> {
    let len = u32_at(header, 4).ok_or(Error::Truncated)? as usize;
    if len < HEADER_LEN {
        return Err(Error::Truncated);
    }
    if len > MAX_TABLE_LEN {
        return Err(Error::TooLong);
    }
    Ok(len)
}

/// Check a whole table: its signature, that `b` holds all `length` bytes of
/// it, and its checksum. Returns the table cut to its length.
pub fn check_table<'a>(b: &'a [u8], sig: &[u8; 4]) -> Result<&'a [u8], Error> {
    if b.len() < HEADER_LEN {
        return Err(Error::Truncated);
    }
    if &b[..4] != sig {
        return Err(Error::BadSignature);
    }
    let len = table_len(b)?;
    let t = b.get(..len).ok_or(Error::Truncated)?;
    if !checksum_ok(t) {
        return Err(Error::BadChecksum);
    }
    Ok(t)
}

/// The OEM ID of a table (6 bytes, space padded), e.g. "LENOVO" or "BOCHS ".
pub fn oem_id(t: &[u8]) -> [u8; 6] {
    let mut id = [b' '; 6];
    if let Some(s) = t.get(10..16) {
        id.copy_from_slice(s);
    }
    id
}

// ---------------------------------------------------------------------------
// RSDP and XSDT / RSDT
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rsdp {
    pub revision: u8,
    pub oem: [u8; 6],
    /// Physical address of the XSDT (ACPI 2.0+), else of the RSDT.
    pub root: u64,
    /// True if `root` is an XSDT (64-bit entries), false for an RSDT.
    pub xsdt: bool,
}

/// Parse the RSDP: "RSD PTR ", the ACPI 1.0 checksum over 20 bytes and,
/// from revision 2 on, the extended checksum over `length` bytes.
pub fn parse_rsdp(b: &[u8]) -> Result<Rsdp, Error> {
    if b.len() < 20 {
        return Err(Error::Truncated);
    }
    if &b[..8] != b"RSD PTR " {
        return Err(Error::BadSignature);
    }
    if !checksum_ok(&b[..20]) {
        return Err(Error::BadChecksum);
    }
    let revision = b[15];
    let mut oem = [0; 6];
    oem.copy_from_slice(&b[9..15]);
    if revision >= 2 {
        let len = u32_at(b, 20).ok_or(Error::Truncated)? as usize;
        let full = b.get(..len.max(36)).ok_or(Error::Truncated)?;
        if !checksum_ok(full) {
            return Err(Error::BadChecksum);
        }
        let xsdt = u64_at(b, 24).ok_or(Error::Truncated)?;
        if xsdt != 0 {
            return Ok(Rsdp { revision, oem, root: xsdt, xsdt: true });
        }
    }
    Ok(Rsdp { revision, oem, root: u32_at(b, 16).ok_or(Error::Truncated)? as u64, xsdt: false })
}

/// The physical addresses of the tables an XSDT (8-byte entries) or RSDT
/// (4-byte entries) lists, after `check_table`.
pub fn root_entries(t: &[u8], xsdt: bool) -> impl Iterator<Item = u64> + '_ {
    let size = if xsdt { 8 } else { 4 };
    t.get(HEADER_LEN..).unwrap_or(&[]).chunks_exact(size).map(move |e| {
        if xsdt { u64::from_le_bytes(e.try_into().unwrap()) } else { u32::from_le_bytes(e.try_into().unwrap()) as u64 }
    })
}

// ---------------------------------------------------------------------------
// MADT ("APIC")
// ---------------------------------------------------------------------------

pub const MAX_IOAPICS: usize = 8;
pub const MAX_OVERRIDES: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoApic {
    pub id: u8,
    pub addr: u32,
    /// The first global system interrupt (GSI) this I/O APIC serves.
    pub gsi_base: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarity {
    High,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Edge,
    Level,
}

/// How an ISA IRQ reaches the I/O APIC: the GSI it is wired to, with its
/// polarity and trigger mode. ISA IRQs without an override are identity
/// mapped, active high, edge triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsaRoute {
    pub gsi: u32,
    pub polarity: Polarity,
    pub trigger: Trigger,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Override {
    pub irq: u8,
    pub gsi: u32,
    /// MPS INTI flags: polarity in bits 0-1, trigger mode in bits 2-3.
    pub flags: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Madt {
    /// The local APIC's physical address (a type 5 entry overrides the
    /// 32-bit field).
    pub lapic_addr: u64,
    /// The system also has dual 8259 PICs (which must be masked when the
    /// I/O APIC is used).
    pub pcat_compat: bool,
    pub ioapics: [IoApic; MAX_IOAPICS],
    pub n_ioapics: usize,
    pub overrides: [Override; MAX_OVERRIDES],
    pub n_overrides: usize,
    /// Enabled processors (local APIC entries with the enabled or
    /// online-capable flag).
    pub cpus: u32,
}

impl Madt {
    pub fn ioapics(&self) -> &[IoApic] {
        &self.ioapics[..self.n_ioapics]
    }

    pub fn overrides(&self) -> &[Override] {
        &self.overrides[..self.n_overrides]
    }

    /// Where the SCI (ISA IRQ `irq`, from the FADT) is wired. Unlike other
    /// ISA IRQs its default ("conforms to the bus", or no override at all)
    /// is level triggered, active low (ACPI 5.2.12.5).
    pub fn sci_route(&self, irq: u8) -> IsaRoute {
        let o = self.overrides().iter().find(|o| o.irq == irq);
        let flags = o.map_or(0, |o| o.flags);
        let polarity = if flags & 3 == 1 { Polarity::High } else { Polarity::Low };
        let trigger = if (flags >> 2) & 3 == 1 { Trigger::Edge } else { Trigger::Level };
        IsaRoute { gsi: o.map_or(irq as u32, |o| o.gsi), polarity, trigger }
    }

    /// Where ISA IRQ `irq` (0..16) is wired.
    pub fn isa_route(&self, irq: u8) -> IsaRoute {
        let Some(o) = self.overrides().iter().find(|o| o.irq == irq) else {
            return IsaRoute { gsi: irq as u32, polarity: Polarity::High, trigger: Trigger::Edge };
        };
        // 00 = "conforms to the bus" (ISA: active high, edge), 01 = high or
        // edge, 11 = low or level; 10 is reserved and treated as the default.
        let polarity = if o.flags & 3 == 3 { Polarity::Low } else { Polarity::High };
        let trigger = if (o.flags >> 2) & 3 == 3 { Trigger::Level } else { Trigger::Edge };
        IsaRoute { gsi: o.gsi, polarity, trigger }
    }
}

pub fn parse_madt(b: &[u8]) -> Result<Madt, Error> {
    let t = check_table(b, b"APIC")?;
    let mut m = Madt {
        lapic_addr: u32_at(t, 36).ok_or(Error::Truncated)? as u64,
        pcat_compat: u32_at(t, 40).ok_or(Error::Truncated)? & 1 != 0,
        ioapics: [IoApic::default(); MAX_IOAPICS],
        n_ioapics: 0,
        overrides: [Override::default(); MAX_OVERRIDES],
        n_overrides: 0,
        cpus: 0,
    };
    let mut off = 44;
    while off + 2 <= t.len() {
        let (kind, len) = (t[off], t[off + 1] as usize);
        if len < 2 || off + len > t.len() {
            return Err(Error::Truncated);
        }
        let e = &t[off..off + len];
        match kind {
            0 if len >= 8 => {
                if u32_at(e, 4).unwrap() & 3 != 0 {
                    m.cpus += 1;
                }
            }
            1 if len >= 12 && m.n_ioapics < MAX_IOAPICS => {
                m.ioapics[m.n_ioapics] = IoApic { id: e[2], addr: u32_at(e, 4).unwrap(), gsi_base: u32_at(e, 8).unwrap() };
                m.n_ioapics += 1;
            }
            2 if len >= 10 && m.n_overrides < MAX_OVERRIDES => {
                // Bus 0 is ISA, the only bus with overrides.
                if e[2] == 0 {
                    m.overrides[m.n_overrides] =
                        Override { irq: e[3], gsi: u32_at(e, 4).unwrap(), flags: u16_at(e, 8).unwrap() };
                    m.n_overrides += 1;
                }
            }
            5 if len >= 12 => m.lapic_addr = u64_at(e, 4).unwrap(),
            9 if len >= 16 => {
                if u32_at(e, 8).unwrap() & 3 != 0 {
                    m.cpus += 1; // x2APIC entry
                }
            }
            _ => {}
        }
        off += len;
    }
    Ok(m)
}

// ---------------------------------------------------------------------------
// FADT ("FACP")
// ---------------------------------------------------------------------------

/// A Generic Address Structure: a register in some address space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gas {
    /// 0 = system memory, 1 = system I/O, 2 = PCI configuration space.
    pub space: u8,
    pub bit_width: u8,
    pub bit_offset: u8,
    pub access_size: u8,
    pub address: u64,
}

pub const GAS_MEMORY: u8 = 0;
pub const GAS_IO: u8 = 1;
pub const GAS_PCI_CONFIG: u8 = 2;

fn gas_at(b: &[u8], off: usize) -> Option<Gas> {
    let g = Gas {
        space: u8_at(b, off)?,
        bit_width: u8_at(b, off + 1)?,
        bit_offset: u8_at(b, off + 2)?,
        access_size: u8_at(b, off + 3)?,
        address: u64_at(b, off + 4)?,
    };
    (g.address != 0).then_some(g)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fadt {
    pub oem: [u8; 6],
    /// The ISA IRQ (on PC systems) the SCI is wired to.
    pub sci_irq: u16,
    /// The PM timer's I/O port, and whether it counts 32 bits (else 24).
    pub pm_timer: Option<(u16, bool)>,
    /// The reset register and the value to write to it, if the FADT says
    /// it is supported (flags bit 10).
    pub reset: Option<(Gas, u8)>,
    /// PM1a control block's I/O port (SLP_TYP and SLP_EN live there).
    pub pm1a_cnt: Option<u16>,
    pub pm1b_cnt: Option<u16>,
    /// IA-PC boot architecture flags: bit 0 legacy devices, bit 1 an 8042
    /// keyboard controller, bit 2 VGA not present, ...
    pub boot_arch: u16,
    /// FADT flags: bit 8 TMR_VAL_EXT, bit 10 RESET_REG_SUP, bit 20
    /// HW_REDUCED_ACPI, ...
    pub flags: u32,
}

impl Fadt {
    pub fn has_8042(&self) -> bool {
        self.boot_arch & 2 != 0
    }
    pub fn hw_reduced(&self) -> bool {
        self.flags & (1 << 20) != 0
    }
}

pub fn parse_fadt(b: &[u8]) -> Result<Fadt, Error> {
    let t = check_table(b, b"FACP")?;
    // ACPI 1.0's FADT is 116 bytes; the fields after that are optional.
    if t.len() < 116 {
        return Err(Error::Truncated);
    }
    let flags = u32_at(t, 112).unwrap();
    // Prefer the 64-bit "X_" block (ACPI 2.0+) when it is an I/O port.
    let io_block = |legacy: usize, x: usize| -> Option<u16> {
        if let Some(g) = gas_at(t, x).filter(|g| g.space == GAS_IO && g.address <= 0xFFFF) {
            return Some(g.address as u16);
        }
        let p = u32_at(t, legacy).unwrap();
        (p != 0 && p <= 0xFFFF).then_some(p as u16)
    };
    let pm_timer = io_block(76, 208).map(|p| (p, flags & (1 << 8) != 0));
    let reset = if flags & (1 << 10) != 0 {
        gas_at(t, 116).and_then(|g| Some((g, u8_at(t, 128)?)))
    } else {
        None
    };
    Ok(Fadt {
        oem: oem_id(t),
        sci_irq: u16_at(t, 46).unwrap(),
        pm_timer,
        reset,
        pm1a_cnt: io_block(64, 172),
        pm1b_cnt: io_block(68, 184),
        boot_arch: u16_at(t, 109).unwrap(),
        flags,
    })
}

// ---------------------------------------------------------------------------
// MCFG and HPET
// ---------------------------------------------------------------------------

pub const MAX_ECAM: usize = 4;

/// One PCI segment's memory-mapped configuration space (ECAM).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ecam {
    pub base: u64,
    pub segment: u16,
    pub bus_start: u8,
    pub bus_end: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mcfg {
    pub ecam: [Ecam; MAX_ECAM],
    pub n: usize,
}

impl Mcfg {
    pub fn entries(&self) -> &[Ecam] {
        &self.ecam[..self.n]
    }
}

pub fn parse_mcfg(b: &[u8]) -> Result<Mcfg, Error> {
    let t = check_table(b, b"MCFG")?;
    let mut m = Mcfg { ecam: [Ecam::default(); MAX_ECAM], n: 0 };
    for e in t.get(44..).unwrap_or(&[]).chunks_exact(16) {
        if m.n == MAX_ECAM {
            break;
        }
        m.ecam[m.n] = Ecam { base: u64_at(e, 0).unwrap(), segment: u16_at(e, 8).unwrap(), bus_start: e[10], bus_end: e[11] };
        m.n += 1;
    }
    Ok(m)
}

/// The HPET's register block (physical address), if it is in memory space.
pub fn parse_hpet(b: &[u8]) -> Result<Option<u64>, Error> {
    let t = check_table(b, b"HPET")?;
    let g = gas_at(t, 40).ok_or(Error::Truncated);
    Ok(g.ok().filter(|g| g.space == GAS_MEMORY).map(|g| g.address))
}
