//! Edu protocol, spoken by the driver for QEMU's `edu` teaching device (a
//! PCI device with MSI and a DMA engine), which shows a user-space driver
//! claiming a device, mapping its registers and doing DMA.

use super::*;

/// Run the self-test. The reply: label 0, or the error, with a report in
/// `data`; `E_UNSUPPORTED` without the device.
pub const TEST: u64 = 1;
/// Fault, to show that a dead driver's device is shut off and released,
/// and claimed again by the restarted driver.
pub const CRASH: u64 = 2;
pub const PROTOCOL: Protocol = Protocol {
    name: "edu",
    states: &["ready"],
    labels: &[("TEST", TEST), ("CRASH", CRASH)],
    rules: &[rule(0, TEST, OP_CALL, 0, 0), rule(0, CRASH, OP_CALL, 0, 0)],
};
