//! One wait for several sources: `events`.

use crate::*;

/// The endpoint `events new` made (owner slot, client slot).
struct Events(core::cell::UnsafeCell<(u64, u64)>);
unsafe impl Sync for Events {}
static EVENTS: Events = Events(core::cell::UnsafeCell::new((0, 0)));

/// `events new`: an endpoint of my own (ping protocol) and a client handle
/// to it that may only send (and be passed), to pass to a task that notifies (`run +<h>
/// hello notify <h> ...`).
/// `events wait <ms> [period_ms]`: receive on it for `ms`, with its timer
/// ticking every `period_ms`, and count what came: timer messages and
/// ticks, notifications and their bits, and anything else (calls, sends).
/// `events late <ms> <period_ms>`: arm the timer, sleep `ms` without
/// receiving, then take what is waiting: the ticks, counted in one message.
/// `events free`: close both handles.
pub(crate) fn events(mut parts: core::str::SplitWhitespace) {
    let ev = unsafe { &mut *EVENTS.0.get() };
    let num = |s: Option<&str>| s.and_then(|s| s.parse::<u64>().ok());
    match parts.next() {
        Some("new") => {
            if ev.0 != 0 {
                return println!("events: already have one (events free first)");
            }
            let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
            if is_err(ep) {
                return println!("events new: {}", err_name(ep));
            }
            let c = handle_mint(ep, R_SEND | R_GRANT, 7);
            if is_err(c) {
                handle_close(ep);
                return println!("events new: mint: {}", err_name(c));
            }
            *ev = (ep, c);
            println!("events: endpoint in slot {}, a send-only client handle in slot {}", ep, c);
        }
        Some(how @ ("wait" | "late")) => {
            if ev.0 == 0 {
                return println!("events: none (events new first)");
            }
            let Some(ms) = num(parts.next()) else { return println!("usage: events {} <ms> [period_ms]", how) };
            if let Some(p) = num(parts.next()) {
                let r = timer(ev.0, p * 1000, p * 1000);
                if r != 0 {
                    return println!("events: timer: {}", err_name(r));
                }
            }
            let t0 = now_ns();
            let mut end = t0 + ms * 1_000_000;
            if how == "late" {
                sleep(ms);
                end = u64::MAX; // then only what is already there (below: no blocking)
            }
            let (mut timers, mut ticks, mut notes, mut bits, mut other) = (0, 0, 0, 0u64, 0);
            let mut m = Message::new(0);
            loop {
                let now = now_ns();
                if now >= end {
                    break;
                }
                let wait = if how == "late" { 0 } else { ((end - now) / 1_000_000).max(1) };
                let r = recv_timeout(ev.0, &mut m, wait);
                if r == E_TIMEOUT {
                    break;
                }
                if is_err(r) {
                    println!("events: recv: {}", err_name(r));
                    break;
                }
                match m.badge {
                    b if b == IRQ_BADGE | TIMER_IRQ => {
                        timers += 1;
                        ticks += m.args[0];
                    }
                    b if b == IRQ_BADGE | NOTIFY_IRQ => {
                        notes += 1;
                        bits |= m.args[0];
                    }
                    _ => {
                        other += 1;
                        if r != 0 {
                            handle_close(r); // a call: no answer
                        }
                    }
                }
            }
            timer_off(ev.0);
            println!(
                "events: in {} ms: {} timer messages ({} ticks), {} notifications (bits {:#x}), {} others",
                ms_since(t0), timers, ticks, notes, bits, other
            );
        }
        Some("free") => {
            if ev.0 != 0 {
                handle_close(ev.1);
                handle_close(ev.0);
                *ev = (0, 0);
            }
            println!("events: freed");
        }
        _ => println!("usage: events new | wait <ms> [period_ms] | late <ms> <period_ms> | free"),
    }
}
