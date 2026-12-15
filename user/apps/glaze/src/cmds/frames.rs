//! A frame tick and how well it keeps time: `frames`.

use crate::*;

/// `frames <n> [hz] [late_ms]`: an endpoint of my own whose timer ticks `hz` times a
/// second (60 by default), received for `n` ticks. Each tick message says
/// when its last tick was due and when the next one is; a tick must be due
/// exactly a period after the one before (else it is off schedule), and
/// the time from when it was due to when glaze got it is its wake latency.
/// Ticks counted together in one message were missed frames; `late_ms`
/// sleeps that long before the first receive, to miss some.
pub(crate) fn frames(mut parts: core::str::SplitWhitespace) {
    let num = |s: Option<&str>| s.and_then(|s| s.parse::<u64>().ok());
    let (Some(n @ 1..=100_000), hz, late) =
        (num(parts.next()), num(parts.next()).unwrap_or(60), num(parts.next()).unwrap_or(0))
    else {
        return println!("usage: frames <n> [hz] [late_ms]");
    };
    if !(1..=1000).contains(&hz) {
        return println!("frames: hz is 1 to 1000");
    }
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    if is_err(ep) {
        return println!("frames: {}", err_name(ep));
    }
    let period_us = (1_000_000 + hz / 2) / hz;
    let period = period_us * 1000;
    let r = timer(ep, period_us, period_us);
    if is_err(r) {
        handle_close(ep);
        return println!("frames: timer: {}", err_name(r));
    }
    if late > 0 {
        sleep(late); // (sleep(0) would yield, to the busy tasks a test runs beside)
    }
    let (mut got, mut msgs, mut missed, mut off, mut bad_next) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut first, mut last) = (0u64, 0u64);
    let (mut lat_min, mut lat_max, mut lat_sum) = (u64::MAX, 0u64, 0u64);
    let mut m = Message::new(0);
    while got < n {
        let r = recv_timeout(ep, &mut m, 1000);
        let now = now_ns();
        if r == E_TIMEOUT {
            println!("frames: no tick for a second");
            break;
        }
        if is_err(r) || m.badge != IRQ_BADGE | TIMER_IRQ {
            continue;
        }
        let (ticks, at, next) = (m.args[0], m.args[1], m.args[2]);
        if got == 0 {
            first = at - (ticks - 1) * period;
        }
        got += ticks;
        msgs += 1;
        missed += ticks - 1;
        if at != first + (got - 1) * period {
            off += 1;
        }
        if next != at + period {
            bad_next += 1;
        }
        last = at;
        let lat = now.saturating_sub(at);
        lat_min = lat_min.min(lat);
        lat_max = lat_max.max(lat);
        lat_sum += lat;
    }
    timer_off(ep);
    handle_close(ep);
    if msgs == 0 {
        return;
    }
    println!(
        "frames: {} ticks at {} Hz (every {} us) in {} ms, {} messages: {} missed, {} off schedule, {} with a wrong next",
        got,
        hz,
        period_us,
        (last - first) / 1_000_000,
        msgs,
        missed,
        off,
        bad_next
    );
    println!("frames: wake latency min/avg/max {}/{}/{} us", lat_min / 1000, lat_sum / msgs / 1000, lat_max / 1000);
}
