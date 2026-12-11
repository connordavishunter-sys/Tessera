//! abi::clock: the TSC frequency from CPUID leaves 0x15 and 0x16.

use abi::clock::{TscSource, tsc_hz_from_cpuid};

#[test]
fn crystal_and_ratio() {
    // i9-13900H (Raptor Lake): 38.4 MHz crystal x 156/2 = 2995.2 MHz, what
    // Linux reports as "tsc: Detected 2995.200 MHz".
    assert_eq!(tsc_hz_from_cpuid(Some([2, 156, 38_400_000]), Some(3000)), Some((2_995_200_000, TscSource::Cpuid15)));
}

#[test]
fn ratio_without_crystal_uses_base_frequency() {
    // Skylake client: leaf 0x15 has the ratio, ECX = 0; base 2600 MHz.
    assert_eq!(tsc_hz_from_cpuid(Some([2, 216, 0]), Some(2600)), Some((2_600_000_000, TscSource::Cpuid16)));
    // Only the low 16 bits of leaf 0x16 EAX are the frequency.
    assert_eq!(tsc_hz_from_cpuid(Some([2, 216, 0]), Some(0xABCD_0A28)), Some((2_600_000_000, TscSource::Cpuid16)));
}

#[test]
fn no_frequency() {
    assert_eq!(tsc_hz_from_cpuid(None, None), None); // CPU too old for the leaves
    assert_eq!(tsc_hz_from_cpuid(Some([0, 0, 0]), Some(0)), None); // QEMU/KVM: zeroed
    assert_eq!(tsc_hz_from_cpuid(Some([2, 0, 24_000_000]), None), None); // no ratio
    assert_eq!(tsc_hz_from_cpuid(Some([2, 216, 0]), None), None); // no crystal, no leaf 0x16
    assert_eq!(tsc_hz_from_cpuid(Some([2, 216, 0]), Some(0)), None);
}
