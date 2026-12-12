//! The TSC frequency from CPUID, as plain arithmetic so the host can test it
//! (QEMU zeroes these leaves, so a VM never takes this path).

/// Where the TSC's frequency came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TscSource {
    /// CPUID leaf 0x15: crystal frequency x TSC/crystal ratio.
    Cpuid15,
    /// Leaf 0x15's ratio with leaf 0x16's base frequency, for the Intel
    /// CPUs that report a ratio but leave the crystal's frequency out.
    Cpuid16,
    /// Measured against PIT channel 2.
    Pit,
    /// Measured against the ACPI PM timer (3.579545 MHz, from the FADT).
    PmTimer,
}

/// The TSC frequency in Hz from CPUID leaf 0x15 (`eax` = ratio denominator,
/// `ebx` = numerator, `ecx` = crystal Hz) and leaf 0x16's `eax` (base MHz),
/// either of which is None if the CPU doesn't have the leaf. Follows Linux's
/// `native_calibrate_tsc`: with the crystal given, TSC = crystal x ebx / eax;
/// without it the crystal is base x eax / ebx, so TSC = base.
pub fn tsc_hz_from_cpuid(leaf15: Option<[u32; 3]>, leaf16_eax: Option<u32>) -> Option<(u64, TscSource)> {
    let [den, num, crystal] = leaf15?.map(|v| v as u64);
    if den == 0 || num == 0 {
        return None;
    }
    if crystal != 0 {
        return Some((crystal * num / den, TscSource::Cpuid15));
    }
    let base_mhz = leaf16_eax? as u64 & 0xFFFF;
    if base_mhz == 0 {
        return None;
    }
    Some((base_mhz * 1_000_000, TscSource::Cpuid16))
}
