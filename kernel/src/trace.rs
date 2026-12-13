//! IPC tracing: a ring of the last `TRACE_RING` events on traced endpoints.
//!
//! The IPC paths call `on(ep)` (one load and test) and build an event only
//! for an endpoint that is traced; `log` stamps it with a sequence number and
//! the time. Readers keep a cursor (the next sequence number they want) and
//! see only the events of the endpoint they hold an `R_TRACE` handle for.

use crate::KCell;
use crate::{arch, cap};
use abi::{TRACE_BATCH, TRACE_RING, TraceEvent, TraceRead};

struct Ring {
    events: [TraceEvent; TRACE_RING],
    /// Sequence number of the newest event (0: none yet). Event `s` is in
    /// slot `s % TRACE_RING` while `s > last - TRACE_RING`.
    last: u64,
}

static RING: KCell<Ring> = KCell::new(Ring { events: [TraceEvent::EMPTY; TRACE_RING], last: 0 });

/// Is endpoint `ep` traced?
#[inline]
pub fn on(ep: u16) -> bool {
    cap::endpoint(ep as usize).traced
}

/// Record `ev` (its `seq` and `time_ns` are filled in here).
pub fn log(mut ev: TraceEvent) {
    let r = RING.get();
    r.last += 1;
    ev.seq = r.last;
    ev.time_ns = arch::now_ns();
    r.events[r.last as usize % TRACE_RING] = ev;
}

/// The next events of endpoint `ep` from sequence number `cursor` on. A
/// cursor past the newest event (`u64::MAX`) returns none, with `next` set to
/// the next event to come: a reader starts from there to skip the past.
pub fn read(ep: u16, cursor: u64) -> TraceRead {
    let r = RING.get();
    let oldest = r.last.saturating_sub(TRACE_RING as u64) + 1;
    let mut out = TraceRead::new();
    let start = cursor.max(1);
    if start < oldest {
        out.lost = oldest - start;
    }
    let mut s = start.max(oldest).min(r.last + 1);
    while s <= r.last && (out.count as usize) < TRACE_BATCH {
        let ev = r.events[s as usize % TRACE_RING];
        if ev.ep == ep {
            out.events[out.count as usize] = ev;
            out.count += 1;
        }
        s += 1;
    }
    out.next = s;
    out
}

/// Endpoint slot `ep` is being reused: its earlier endpoint's events are no
/// one's now.
pub fn forget(ep: u16) {
    for ev in RING.get().events.iter_mut().filter(|e| e.ep == ep) {
        ev.ep = u16::MAX;
    }
}
