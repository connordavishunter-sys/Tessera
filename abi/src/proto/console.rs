//! Console protocol.

use super::*;

/// Console protocol right: reboot and power off.
pub const R_POWER: u64 = 1 << 8;
/// May type into the console (`INPUT`): the USB keyboard driver's right.
pub const R_INPUT: u64 = 1 << 9;
/// May take the screen and give it back (`SCREEN`): the display server's.
pub const R_SCREEN: u64 = 1 << 10;

// Console server protocol (message labels).
pub const WRITE: u64 = 1;
pub const READ: u64 = 2;
pub const CLEAR: u64 = 3;
pub const REBOOT: u64 = 4;
pub const POWEROFF: u64 = 5;
/// Key presses from a keyboard driver (the USB one): the bytes in `data`
/// are taken as typed. Needs `R_INPUT`.
pub const INPUT: u64 = 6;
/// `args[0]` 1: stop drawing on the screen, which someone else (the
/// display server) now draws on; the text goes on being kept, and to
/// serial, and `INPUT` is dropped (the keys are the display server's).
/// 0: take it back, redrawing everything. 2: change nothing (a restarted
/// display server asking whether it had the screen). Reply `args[0]`: 1 if
/// the screen was someone else's before this call. Needs `R_SCREEN`.
pub const SCREEN: u64 = 7;

/// One state: the protocol enforces the label set and the POWER right.
pub const PROTOCOL: Protocol = Protocol {
    name: "console",
    states: &["ready"],
    labels: &[
        ("WRITE", WRITE),
        ("READ", READ),
        ("CLEAR", CLEAR),
        ("REBOOT", REBOOT),
        ("POWEROFF", POWEROFF),
        ("INPUT", INPUT),
        ("SCREEN", SCREEN),
    ],
    rules: &[
        rule(0, WRITE, OP_CALL, 0, 0),
        rule(0, READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CLEAR, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, REBOOT, OP_CALL, R_POWER, 0),
        rule(0, POWEROFF, OP_CALL, R_POWER, 0),
        rule(0, INPUT, OP_CALL, R_INPUT, 0),
        rule(0, SCREEN, OP_CALL | OP_REPLAY, R_SCREEN, 0),
    ],
};
