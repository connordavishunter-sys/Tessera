//! ACPI protocol, spoken by the ACPI server (uACPI).

use super::*;

/// Line `args[0]` of its report (power states, devices, battery, AC, lid)
/// in `data`; E_INVAL past the last line.
pub const LIST: u64 = 1;
/// Power off (S5) through the firmware: \_PTS, then the sleep type from
/// \_S5 into PM1 control. Needs the POWER right. Replies only if it fails.
pub const POWEROFF: u64 = 2;
/// Check what the kernel refuses the ACPI server (interrupt controllers,
/// PCI configuration as memory, the kernel's and console's ports, a claimed
/// device's registers, other IRQs, an oversized heap); the report in `data`.
pub const CHECK: u64 = 3;
pub const R_POWER: u64 = 1 << 8;

pub const PROTOCOL: Protocol = Protocol {
    name: "acpi",
    states: &["ready"],
    labels: &[("LIST", LIST), ("POWEROFF", POWEROFF), ("CHECK", CHECK)],
    rules: &[
        rule(0, LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, POWEROFF, OP_CALL, R_POWER, 0),
        rule(0, CHECK, OP_CALL, 0, 0),
    ],
};
