//! The input server: `input`.

use crate::*;
use proto::input::*;

/// `input`: the server's counts. `input watch <ms>`: subscribe for `ms`
/// and print every event (keys typed meanwhile still reach the console).
pub(crate) fn input(mut parts: core::str::SplitWhitespace) {
    let h = handle("input");
    match parts.next() {
        None => match proto::input::stats(h) {
            Ok([fed, subs, dropped, feeds]) => {
                println!("input: {} events fed in {} messages, {} subscribers, {} dropped", fed, feeds, subs, dropped)
            }
            Err(e) => println!("input: {}", e.name()),
        },
        Some("watch") => {
            let ms = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(5000);
            watch(h, ms);
        }
        _ => println!("usage: input [watch <ms>]"),
    }
}

fn watch(h: u64, ms: u64) {
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    if is_err(ep) {
        return println!("input watch: {}", err_name(ep));
    }
    let to = handle_mint(ep, R_SEND | R_GRANT, 0);
    if let Err(e) = proto::input::subscribe(h, to) {
        handle_close(to);
        handle_close(ep);
        return println!("input watch: subscribe: {}", e.name());
    }
    handle_close(to); // the server has its own copy
    println!("input: watching for {} ms", ms);
    let end = now_ns() + ms * 1_000_000;
    let (mut total, mut dropped, mut wakes) = (0u64, 0u64, 0u64);
    let mut m = Message::new(0);
    let mut evs = [Event::default(); EVENTS_PER_MSG];
    loop {
        let now = now_ns();
        if now >= end {
            break;
        }
        let r = recv_timeout(ep, &mut m, ((end - now) / 1_000_000).max(1));
        if r == E_TIMEOUT {
            break;
        }
        if m.badge != IRQ_BADGE | NOTIFY_IRQ {
            continue;
        }
        wakes += 1;
        loop {
            match proto::input::read(h, &mut evs) {
                Ok((n, d, left)) => {
                    dropped += d;
                    total += n as u64;
                    for e in &evs[..n] {
                        show(e);
                    }
                    if left == 0 {
                        break;
                    }
                }
                Err(e) => {
                    println!("input watch: read: {}", e.name());
                    break;
                }
            }
        }
    }
    let _ = proto::input::unsubscribe(h);
    handle_close(ep);
    println!("input: {} events in {} wakeups, {} dropped", total, wakes, dropped);
}

fn show(e: &Event) {
    let updown = |v: i32| if v != 0 { "down" } else { "up" };
    match e.kind {
        KEY => println!("input: key {:#04x} {}", e.code, updown(e.value)),
        MOTION => println!("input: motion {:+} {:+}", e.x, e.y),
        ABSOLUTE => println!("input: absolute {} {}", e.x, e.y),
        BUTTON => println!("input: button {} {}", e.code, updown(e.value)),
        WHEEL => println!("input: wheel {:+}", e.value),
        k => println!("input: event kind {} code {} value {}", k, e.code, e.value),
    }
}
