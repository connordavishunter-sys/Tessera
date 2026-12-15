//! USB protocol, spoken by the xHCI driver.

use super::*;

/// Line `args[0]` of its report on the controllers and devices, in `data`;
/// E_INVAL past the last line.
pub const LIST: u64 = 1;
/// Write to a controller's MSI-X table, which the kernel maps read-only:
/// the driver dies of a page fault, and the kernel releases its devices and
/// restarts it. `E_UNSUPPORTED` if no controller uses MSI-X.
pub const POKE: u64 = 2;

pub const PROTOCOL: Protocol = Protocol {
    name: "usb",
    states: &["ready"],
    labels: &[("LIST", LIST), ("POKE", POKE)],
    rules: &[rule(0, LIST, OP_CALL | OP_REPLAY, 0, 0), rule(0, POKE, OP_CALL, 0, 0)],
};
