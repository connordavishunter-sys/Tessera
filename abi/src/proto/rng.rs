//! Rng protocol, spoken by the driver for a virtio entropy device
//! (`-device virtio-rng-pci`), the first of kiln's virtio drivers.

use super::*;

/// `args[0]` (1 to `MSG_DATA`) random bytes, from the device. The reply:
/// label 0, the bytes in `data` (`len` may be less than asked: the device
/// gives what it has); `E_INVAL` for a bad count, `E_FULL` while every
/// queue entry is in use, `E_UNSUPPORTED` without the device.
pub const READ: u64 = 1;
/// Run the self-test: fill the whole queue at once, several times over,
/// and check what comes back. The reply: label 0, or the error, with a
/// report in `data`.
pub const TEST: u64 = 2;
/// Fault, to show the device reset and set up again by the restarted
/// driver.
pub const CRASH: u64 = 3;

pub const PROTOCOL: Protocol = Protocol {
    name: "rng",
    states: &["ready"],
    labels: &[("READ", READ), ("TEST", TEST), ("CRASH", CRASH)],
    rules: &[
        rule(0, READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, TEST, OP_CALL, 0, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
    ],
};
