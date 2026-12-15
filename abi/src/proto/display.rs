//! Display protocol, spoken by the display server, the compositor: it
//! takes the screen from the console (`ON`), draws on it, and gives it
//! back (`OFF`, F12, or its own restart).
//!
//! Clients show surfaces: a memory object of pixels (0x00RRGGBB, `width`
//! to a row) the client draws into, which the server maps and composes,
//! with the other surfaces and the pointer, on its frame tick. A client
//! says what it changed (`DAMAGE`); once the frame showing that is on
//! screen, the server notifies the client's endpoint (`FRAME_BIT`), so a
//! client drawing on each notification draws no faster than the screen
//! changes. A surface whose client has died is taken away: the server
//! finds out when a notification fails, and checks once a second.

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
/// `data`: six u64s, frames drawn, input events taken, frame ticks, ticks
/// that came while nothing had changed, surfaces, and frames composed
/// with a client's damage.
pub const INFO: u64 = 3;
/// Die (a fault), to show the restarted server giving the screen back.
/// Needs `R_SHOW`.
pub const CRASH: u64 = 4;
/// A surface: `handles[0]` the memory object (at least `args[0]` *
/// `args[1]` * 4 bytes), `handles[1]` a client handle (`R_SEND`) to the
/// client's endpoint, for `FRAME_BIT`; `args[0]`, `args[1]` its width and
/// height, `args[2]`, `args[3]` where its top left corner goes on the
/// screen (as i32: it may be partly off screen). On top of the others.
/// Reply `args[0]`: its id. `E_FULL` with `MAX_SURFACES` already.
pub const CREATE: u64 = 5;
/// `args[0]` a surface, `args[1]` x << 32 | y and `args[2]` width << 32 |
/// height of what changed in it (width 0: all of it). Shown on the next
/// frame tick, then the client is notified. Only the badge that created
/// a surface may touch it (`E_PERM`).
pub const DAMAGE: u64 = 6;
/// `args[0]` a surface: taken away.
pub const DESTROY: u64 = 7;
/// `args[0]` a surface, `args[1]` and `args[2]` its new top left corner.
pub const MOVE: u64 = 8;

/// The notification a client gets when its damage is on screen.
pub const FRAME_BIT: u64 = 1;
/// Surfaces the server shows at once.
pub const MAX_SURFACES: usize = 8;

pub const PROTOCOL: Protocol = Protocol {
    name: "display",
    states: &["ready"],
    labels: &[
        ("ON", ON),
        ("OFF", OFF),
        ("INFO", INFO),
        ("CRASH", CRASH),
        ("CREATE", CREATE),
        ("DAMAGE", DAMAGE),
        ("DESTROY", DESTROY),
        ("MOVE", MOVE),
    ],
    rules: &[
        rule(0, ON, OP_CALL, R_SHOW, 0),
        rule(0, OFF, OP_CALL | OP_REPLAY, R_SHOW, 0),
        rule(0, INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CRASH, OP_CALL, R_SHOW, 0),
        rule(0, CREATE, OP_CALL, 0, 0),
        rule(0, DAMAGE, OP_CALL, 0, 0),
        rule(0, DESTROY, OP_CALL, 0, 0),
        rule(0, MOVE, OP_CALL, 0, 0),
    ],
};
