//! Display protocol, spoken by the display server (the compositor to be):
//! it takes the screen from the console (`ON`), draws on it, and gives it
//! back (`OFF`, F12, or its own restart).

use super::*;

/// May turn the display on and off, and crash it (glaze's right).
pub const R_SHOW: u64 = 1 << 8;

/// Take the screen from the console and draw: the background and the
/// pointer, which follows the input server's events. Needs `R_SHOW`.
/// `E_INVAL` on a machine without a framebuffer.
pub const ON: u64 = 1;
/// Give the screen back to the console, which redraws its text. Needs
/// `R_SHOW`.
pub const OFF: u64 = 2;
/// The state: `args[0]` 1 if on, `args[1]` width and `args[2]` height in
/// pixels (0 without a framebuffer), `args[3]` the pointer (x << 32 | y);
/// `data`: four u64s, frames drawn, input events taken, frame ticks, and
/// ticks that came while nothing had changed.
pub const INFO: u64 = 3;
/// Die (a fault), to show the restarted server giving the screen back.
/// Needs `R_SHOW`.
pub const CRASH: u64 = 4;

pub const PROTOCOL: Protocol = Protocol {
    name: "display",
    states: &["ready"],
    labels: &[("ON", ON), ("OFF", OFF), ("INFO", INFO), ("CRASH", CRASH)],
    rules: &[
        rule(0, ON, OP_CALL, R_SHOW, 0),
        rule(0, OFF, OP_CALL | OP_REPLAY, R_SHOW, 0),
        rule(0, INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CRASH, OP_CALL, R_SHOW, 0),
    ],
};
