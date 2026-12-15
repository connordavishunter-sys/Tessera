//! Display protocol, spoken by the display server, the compositor: it
//! takes the screen from the console (`ON`), draws on it, and gives it
//! back (`OFF`, F12, or its own restart).
//!
//! Clients show surfaces: a memory object of pixels (0x00RRGGBB, `width`
//! to a row) the client draws into, which the server maps and composes,
//! with the other surfaces and the pointer, on its frame tick. A surface
//! may be transparent (`ALPHA`: 0xAARRGGBB, premultiplied, blended over
//! what is below) and have a margin: a band around the window, inside
//! the surface, for its shadow, which the pointer goes through (the
//! window is the surface less the margin on every side). A client
//! says what it changed (`DAMAGE`); once the frame showing that is on
//! screen, the server notifies the client's endpoint (`FRAME_BIT`), so a
//! client drawing on each notification draws no faster than the screen
//! changes. A surface whose client has died is taken away: the server
//! finds out when a notification fails, and checks once a second.
//!
//! Input goes to surfaces: the pointer's to the one under it (or, while a
//! button is held, to the one it was pressed on), keys to the focused one.
//! Each surface has a queue of events (`input::Event`, with positions in
//! the surface's own pixels); the server notifies the client's endpoint
//! (`INPUT_BIT`) when it has new ones, and the client fetches them with
//! `READ`. Pressing a button on a surface raises it to the top and focuses
//! it, as does creating it. A surface moves with the pointer while the
//! button stays down if its client asks (`GRAB`, on a press: a title bar),
//! or if the press came with Alt held (any surface; the client hears
//! nothing of that press). While the display server has the screen, the
//! keyboard types into the focused surface rather than the console.
//!
//! The server may be restarted (it crashed): its endpoint lives on, one
//! epoch on (`HandleInfo::epoch`), but the new instance knows nothing of
//! the old one's surfaces. Clients keep their surfaces (the memory is
//! theirs) and show them again: a surface's id carries the epoch of the
//! instance that made it, so the new one answers a call naming an old id
//! with `E_NOENT`; a client also checks the epoch now and then (a client
//! waiting for input makes no calls), and when it changed, creates its
//! surface again, where it last was (`PLACED` says where a drag left it).
//! A restarted server that finds the console still hidden (it had the
//! screen) takes it straight back.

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
/// that came while nothing had changed, surfaces, frames composed with a
/// client's damage, and the focused surface (0: none).
pub const INFO: u64 = 3;
/// Die (a fault), to show the restarted server giving the screen back.
/// Needs `R_SHOW`.
pub const CRASH: u64 = 4;
/// A surface: `handles[0]` the memory object (at least `args[0]` *
/// `args[1]` * 4 bytes), `handles[1]` a client handle (`R_SEND`) to the
/// client's endpoint, for `FRAME_BIT`; `args[0]`, `args[1]` its width and
/// height, `args[2]`, `args[3]` where its top left corner goes on the
/// screen (as i32: it may be partly off screen). On top of the others.
/// `data`, if any: a u32 of flags (`ALPHA`) and a u32 margin, in pixels.
/// Reply `args[0]`: its id (the server's epoch << 32, then a count).
/// `E_FULL` with `MAX_SURFACES` already.
pub const CREATE: u64 = 5;
/// `args[0]` a surface, `args[1]` x << 32 | y and `args[2]` width << 32 |
/// height of what changed in it (width 0: all of it). Shown on the next
/// frame tick, then the client is notified. Only the badge that created
/// a surface may touch it (`E_PERM`); `E_NOENT` for a surface this server
/// instance doesn't have (one from before a restart: create it again).
pub const DAMAGE: u64 = 6;
/// `args[0]` a surface: taken away.
pub const DESTROY: u64 = 7;
/// `args[0]` a surface, `args[1]` and `args[2]` its new top left corner.
pub const MOVE: u64 = 8;
/// `args[0]` a surface: its events waiting, oldest first, up to
/// `EVENTS_PER_MSG` in `data`. Reply `args[0]`: how many; `args[1]`: how
/// many were dropped (its queue was full) since the last `READ`;
/// `args[2]`: how many are still waiting.
pub const READ: u64 = 9;
/// `args[0]` a surface: move it with the pointer until the button that is
/// down on it (left) comes up; the client hears nothing more of the
/// pointer meanwhile. `E_INVAL` unless the left button is down on it.
pub const GRAB: u64 = 10;

/// `CREATE`'s flag: the pixels are 0xAARRGGBB, premultiplied by their
/// alpha, and blended over what is below.
pub const ALPHA: u32 = 1;

/// The notification a client gets when its damage is on screen.
pub const FRAME_BIT: u64 = 1;
/// The notification a client gets when a surface of its has new events.
pub const INPUT_BIT: u64 = 2;

// The events a surface gets (`input::Event`), besides `input::KEY` (to the
// focused surface), `input::BUTTON` and `input::WHEEL` (with the pointer's
// position, `x` and `y`, in the surface).
/// The pointer is at (`x`, `y`) in the surface. Only the latest of these
/// is kept while a client hasn't read them.
pub const POINTER: u16 = 16;
/// The pointer left the surface.
pub const LEAVE: u16 = 17;
/// The surface got the keyboard (`value` 1) or lost it (0).
pub const FOCUS: u16 = 18;
/// A drag left the surface's top left corner at (`x`, `y`) on the screen.
pub const PLACED: u16 = 19;
/// Events queued for each surface: past that, the oldest are dropped.
pub const QUEUE: usize = 32;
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
        ("READ", READ),
        ("GRAB", GRAB),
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
        rule(0, READ, OP_CALL, 0, 0),
        rule(0, GRAB, OP_CALL, 0, 0),
    ],
};
