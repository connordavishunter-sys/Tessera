//! The time service: `time`.

use crate::*;

/// The time service: NOW, FORMAT, PARSE, SET (glaze's handle has the SET
/// right) or CRASH.
pub(crate) fn time<'a>(parts: impl Iterator<Item = &'a str>) {
    // The words, joined by single spaces.
    let mut text = [0u8; MSG_DATA];
    let mut len = 0;
    for w in parts {
        for b in (if len > 0 { " " } else { "" }).bytes().chain(w.bytes()) {
            if len == MSG_DATA {
                return println!("time: too long");
            }
            text[len] = b;
            len += 1;
        }
    }
    let text = core::str::from_utf8(&text[..len]).unwrap_or("");
    let h = handle("time");
    if text == "crash" {
        match proto::time::crash(h) {
            Ok(()) => println!("time: it didn't crash"),
            Err(e) => println!("time: {}", e),
        }
        return;
    }
    let (set, when) = match text.strip_prefix("set") {
        Some(w) if w.is_empty() || w.starts_with(' ') => (true, w.trim_start()),
        _ => (false, text),
    };
    let secs = if when.is_empty() {
        None
    } else if let Ok(n) = when.parse::<i64>() {
        Some(n)
    } else {
        match proto::time::parse(h, when) {
            Ok(t) => Some(t),
            Err(e) => return println!("time: {}", e),
        }
    };
    let r = match (set, secs) {
        (true, None) => {
            return println!("usage: time set <seconds since 1970 | YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD]>");
        }
        (true, Some(t)) => proto::time::set(h, t).map(|(now, date)| println!("time: set to {} ({})", date, now.secs)),
        (false, Some(t)) => proto::time::format(h, t).map(|date| println!("{}: {}", t, date)),
        (false, None) => proto::time::now(h).map(|(now, date)| {
            let from = match now.source {
                proto::time::Source::Rtc => "from the CMOS clock",
                proto::time::Source::Set => "as set",
                proto::time::Source::None => "no clock: counted from 1970 at boot",
            };
            println!("{} ({}, {})", date, now.secs, from)
        }),
    };
    if let Err(e) = r {
        println!("time: {}", e);
    }
}
