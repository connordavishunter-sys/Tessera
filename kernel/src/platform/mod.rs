//! The kernel's platform code: what it needs of the PC it runs on, apart
//! from the core (tasks, handles, memory, IPC and the system calls). The
//! serial port and its log, the framebuffer console for the kernel's own
//! messages, the ACPI tables the kernel reads (the MADT, FADT and MCFG),
//! PCI devices handed to driver tasks, and the firmware calls (physical
//! memory, ports) the trusted drivers use.

#[macro_use]
pub mod serial;
pub mod acpi;
pub mod fbcon;
pub mod firmware;
pub mod pci;
