//! Device and firmware layouts, and the decoding kiln does on them: PCI
//! configuration space, NVMe, virtio, the ACPI tables the kernel reads and
//! the TSC frequency from CPUID. They work on values already read, so the
//! host tests them on made-up and copied ones.
#![no_std]

pub mod acpi;
pub mod clock;
pub mod nvme;
pub mod pci;
pub mod virtio;
