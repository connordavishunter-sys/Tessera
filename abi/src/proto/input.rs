//! Input protocol, spoken by the input server: keyboards and pointers in
//! (drivers FEED events), subscribers out (a display server, glaze's
//! `input watch`).
//!
//! A subscriber passes a send-only client handle to an endpoint of its own;
//! the server notifies it there (`notify`, bit `NOTIFY_BIT`) whenever new
//! events are waiting, never blocking on it, and the subscriber fetches
//! them with READ. Each subscriber has its own queue; when it falls
//! behind, the oldest events are dropped and counted.

use super::*;

/// May feed events (`FEED`): the drivers' right.
pub const R_FEED: u64 = 1 << 8;

/// `data`: up to `EVENTS_PER_MSG` events (`Event::put`), from a driver.
/// Needs `R_FEED`.
pub const FEED: u64 = 1;
/// `handles[0]`: a client handle (`R_SEND`) to the subscriber's endpoint,
/// where it is notified. One subscription per badge (the handle this
/// comes through); a second replaces the first. `E_FULL` when the server
/// has no room for another subscriber.
pub const SUBSCRIBE: u64 = 2;
/// The events waiting for this badge's subscription, oldest first: up to
/// `EVENTS_PER_MSG` in `data`. Reply `args[0]`: how many; `args[1]`: how
/// many were dropped since the last READ; `args[2]`: how many are still
/// waiting. `E_INVAL` without a subscription.
pub const READ: u64 = 3;
pub const UNSUBSCRIBE: u64 = 4;
/// Counts: `args[0]` events fed, `args[1]` subscribers, `args[2]` events
/// dropped, `args[3]` FEED messages.
pub const STATS: u64 = 5;

/// The notification bit a subscriber is woken with.
pub const NOTIFY_BIT: u64 = 1;

// Event kinds.
/// A key went down (`value` 1) or up (0); `code` is its HID usage (page 7:
/// `0x04` is A, modifiers are `0xE0..0xE7`).
pub const KEY: u16 = 1;
/// The pointer moved by (`x`, `y`) (a mouse).
pub const MOTION: u16 = 2;
/// The pointer is at (`x`, `y`), each from 0 to `ABS_MAX` across the
/// screen (a tablet).
pub const ABSOLUTE: u16 = 3;
/// Button `code` (1 left, 2 right, 3 middle, then on) went down (`value`
/// 1) or up (0).
pub const BUTTON: u16 = 4;
/// The wheel turned by `value` notches (positive: away from the user).
pub const WHEEL: u16 = 5;

/// The range of `ABSOLUTE` positions.
pub const ABS_MAX: i32 = 32767;
pub const EVENT_SIZE: usize = 16;
pub const EVENTS_PER_MSG: usize = crate::MSG_DATA / EVENT_SIZE;

/// One input event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
    pub x: i32,
    pub y: i32,
}

impl Event {
    pub const fn key(code: u16, down: bool) -> Event {
        Event { kind: KEY, code, value: down as i32, x: 0, y: 0 }
    }
    pub fn put(&self, out: &mut [u8]) {
        out[0..2].copy_from_slice(&self.kind.to_le_bytes());
        out[2..4].copy_from_slice(&self.code.to_le_bytes());
        out[4..8].copy_from_slice(&self.value.to_le_bytes());
        out[8..12].copy_from_slice(&self.x.to_le_bytes());
        out[12..16].copy_from_slice(&self.y.to_le_bytes());
    }
    pub fn get(b: &[u8]) -> Event {
        let i = |o: usize| i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        Event {
            kind: u16::from_le_bytes([b[0], b[1]]),
            code: u16::from_le_bytes([b[2], b[3]]),
            value: i(4),
            x: i(8),
            y: i(12),
        }
    }
}

pub const PROTOCOL: Protocol = Protocol {
    name: "input",
    states: &["ready"],
    labels: &[("FEED", FEED), ("SUBSCRIBE", SUBSCRIBE), ("READ", READ), ("UNSUBSCRIBE", UNSUBSCRIBE), ("STATS", STATS)],
    rules: &[
        rule(0, FEED, OP_CALL, R_FEED, 0),
        rule(0, SUBSCRIBE, OP_CALL, 0, 0),
        rule(0, READ, OP_CALL, 0, 0),
        rule(0, UNSUBSCRIBE, OP_CALL, 0, 0),
        rule(0, STATS, OP_CALL | OP_REPLAY, 0, 0),
    ],
};
