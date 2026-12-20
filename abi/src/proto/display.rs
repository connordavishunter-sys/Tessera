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
//!
//! Windows change size the way Wayland's do: the server says what size it
//! wants (`CONFIGURE`: the client's window maximized, or its edge
//! dragged), and the client draws itself at that size in a new memory
//! object and hands it over (`ATTACH`); the server places it (keeping the
//! edges that didn't move). A `RESIZABLE` surface is resized by dragging
//! the band just outside its window, where the pointer shows arrows. A
//! client asks to be maximized, put back, or minimized (`SET_STATE`):
//! minimized, it is neither shown nor given input until it is activated
//! (`ACTIVATE`).
//!
//! The server also keeps the clipboard, for every client: text (UTF-8) put
//! there with `CLIP_SET` and read with `CLIP_GET`, so copy and paste work
//! between programs. It is `CLIP_MAX` bytes at most, passed in pieces (a
//! message carries `MSG_DATA`), and it is gone if the server is restarted.
//!
//! The shell (`R_SHOW`) makes its taskbar a panel (`SET_ROLE`): kept above
//! the windows, never given the keyboard, and the band it takes along the
//! screen's top or bottom edge left out of maximized windows (they are
//! sized again when it comes or goes). Panels are told when the windows
//! change (`WINDOWS`: one came or went, or its title, state or focus
//! changed), and ask what they are (`LIST`, `TITLE`); a client names its
//! window (`SET_TITLE`). The shell may minimize any window (`MINIMIZE`)
//! and show it again (`ACTIVATE`). Its desktop (the icons) is a `DESKTOP`,
//! below every window, and its start menu a `POPUP`, above the panels,
//! which hears (`DISMISS`) when a button goes down anywhere but on its
//! own client's surfaces.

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
/// `data`, if any: u32s, the flags (`ALPHA`, `RESIZABLE`), the margin in
/// pixels, and the window's least width and height (`RESIZABLE`'s; the
/// window is the surface less the margin).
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
/// `args[0]` a surface, `handles[0]` a memory object for it from now on
/// (as `CREATE`'s), `args[1]` width << 32 | height: the client's answer to
/// `CONFIGURE`, its window at the size asked. The server places it (its
/// window where the `CONFIGURE` meant it to be) and shows all of it; the
/// first memory object is let go. Reply `args[0]`, `args[1]`: where its
/// top left corner is now (as i32).
pub const ATTACH: u64 = 11;
/// `args[0]` a surface, `args[1]` the state it asks for: `NORMAL` (put
/// back from maximized), `MAXIMIZED` (its window as big as the screen
/// leaves room for) or `MINIMIZED` (hidden). Maximized and put back, it
/// gets a `CONFIGURE` with the size, and is placed when it `ATTACH`es.
pub const SET_STATE: u64 = 12;
/// `args[0]` a surface, any client's: shown if minimized, raised and given
/// the keyboard. Needs `R_SHOW` (the shell's, and glaze's).
pub const ACTIVATE: u64 = 13;
/// `args[0]` a surface of the caller's, `args[1]` its role: `WINDOW` (as
/// made), `PANEL`, `DESKTOP` or `POPUP`. All but windows are given no
/// keyboard, not moved by a drag, not resized or maximized, and not in
/// `LIST`; they stack desktops, then windows, then panels, then popups.
/// Along the screen's top or bottom edge, the band a panel covers is
/// left out of maximized windows; panels get `WINDOWS`. A popup gets
/// `DISMISS`. Needs `R_SHOW`.
pub const SET_ROLE: u64 = 14;
/// `args[0]` a surface of the caller's, `data` its title (UTF-8, up to
/// `TITLE_MAX` bytes; past that it is cut).
pub const SET_TITLE: u64 = 15;
/// The windows (role `WINDOW`), bottom to top: reply `args[0]` how many,
/// `data` for each 12 bytes: its id (u64), then `LIST_*` flags (u32).
/// Needs `R_SHOW`.
pub const LIST: u64 = 16;
/// `args[0]` any surface: its title in `data`. Needs `R_SHOW`.
pub const TITLE: u64 = 17;
/// `args[0]` any window: minimized (as its own `SET_STATE` would). Needs
/// `R_SHOW`.
pub const MINIMIZE: u64 = 18;
/// Put text on the clipboard, in pieces: `args[0]` where this piece goes
/// (0 starts a new clip, and drops one half sent), `args[1]` the whole
/// length; `data` the piece. The pieces come in order, and the clipboard
/// is replaced when the last one has arrived (a length of 0 empties it).
/// `E_FULL` past `CLIP_MAX`, `E_INVAL` for a piece out of order.
pub const CLIP_SET: u64 = 19;
/// Read the clipboard, in pieces: `args[0]` where to read from. Reply
/// `args[0]` its whole length, `args[1]` its generation (it changes when
/// the clipboard does: a reader that sees it change reads again), `data`
/// up to `MSG_DATA` bytes from there (`len` says how many).
pub const CLIP_GET: u64 = 20;
/// The most the clipboard holds, in bytes.
pub const CLIP_MAX: usize = 256 * 1024;

/// `SET_ROLE`'s roles.
pub const WINDOW: u64 = 0;
pub const PANEL: u64 = 1;
pub const DESKTOP: u64 = 2;
pub const POPUP: u64 = 3;
/// A title's most bytes.
pub const TITLE_MAX: usize = 64;
/// `LIST`'s flags: the window is minimized, maximized, has the keyboard.
pub const LIST_MINIMIZED: u32 = 1;
pub const LIST_MAXIMIZED: u32 = 2;
pub const LIST_FOCUSED: u32 = 4;
/// `LIST`'s bytes for each window.
pub const LIST_ENTRY: usize = 12;

/// `CREATE`'s flag: the pixels are 0xAARRGGBB, premultiplied by their
/// alpha, and blended over what is below.
pub const ALPHA: u32 = 1;
/// `CREATE`'s flag: the window is resized by dragging its edges.
pub const RESIZABLE: u32 = 2;
/// The band outside a resizable window's edges that resizes it, in pixels
/// (the margin must be at least this).
pub const RESIZE_BAND: i64 = 8;

/// The states of `SET_STATE` and `CONFIGURE`.
pub const NORMAL: u64 = 0;
pub const MAXIMIZED: u64 = 1;
pub const MINIMIZED: u64 = 2;

/// The edges a resize moves (`CONFIGURE`'s `code`).
pub const LEFT: u16 = 1;
pub const RIGHT: u16 = 2;
pub const TOP: u16 = 4;
pub const BOTTOM: u16 = 8;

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
/// Draw the window `x` by `y` (the window's size, the margin not counted)
/// and `ATTACH` it: `value` the state it is in (`NORMAL`, `MAXIMIZED`),
/// `code` the edges being dragged (0: none). Only the latest is kept
/// while a client hasn't read them.
pub const CONFIGURE: u16 = 20;
/// To panels: the windows changed (one came or went, or its title, state
/// or focus changed): `LIST` them again. Only the latest is kept while a
/// client hasn't read them.
pub const WINDOWS: u16 = 21;
/// To a popup: a button went down on another client's surface, or on no
/// surface (a menu closes).
pub const DISMISS: u16 = 22;
/// Events queued for each surface: past that, the oldest are dropped.
pub const QUEUE: usize = 32;
/// Surfaces the server shows at once.
pub const MAX_SURFACES: usize = 16;
const _: () = assert!(MAX_SURFACES * LIST_ENTRY <= crate::MSG_DATA && TITLE_MAX <= crate::MSG_DATA);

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
        ("ATTACH", ATTACH),
        ("SET_STATE", SET_STATE),
        ("ACTIVATE", ACTIVATE),
        ("SET_ROLE", SET_ROLE),
        ("SET_TITLE", SET_TITLE),
        ("LIST", LIST),
        ("TITLE", TITLE),
        ("MINIMIZE", MINIMIZE),
        ("CLIP_SET", CLIP_SET),
        ("CLIP_GET", CLIP_GET),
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
        rule(0, ATTACH, OP_CALL, 0, 0),
        rule(0, SET_STATE, OP_CALL, 0, 0),
        rule(0, ACTIVATE, OP_CALL, R_SHOW, 0),
        rule(0, SET_ROLE, OP_CALL, R_SHOW, 0),
        rule(0, SET_TITLE, OP_CALL, 0, 0),
        rule(0, LIST, OP_CALL | OP_REPLAY, R_SHOW, 0),
        rule(0, TITLE, OP_CALL | OP_REPLAY, R_SHOW, 0),
        rule(0, MINIMIZE, OP_CALL, R_SHOW, 0),
        rule(0, CLIP_SET, OP_CALL, 0, 0),
        rule(0, CLIP_GET, OP_CALL | OP_REPLAY, 0, 0),
    ],
};
