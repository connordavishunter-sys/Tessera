//! Time protocol, spoken by the time service: the time of day, counted on
//! from what the CMOS clock said at boot (`SysInfo::rtc_secs`), and dates
//! for any i64 of seconds since 1970, BC and AD (`time::Date`).

use super::*;

/// The time now. The reply: `args[0]` seconds since 1970 (an i64),
/// `args[1]` nanoseconds into that second, `args[2]` where the time came
/// from (`FROM_*`, `Now`), and the date in `data`.
pub const NOW: u64 = 1;
/// Make it `args[0]` seconds since 1970 (any i64). Needs `R_SET`. The
/// reply is NOW's. The clock runs on from there; past the last second an
/// i64 holds it wraps around to the first, 292 billion BC.
pub const SET: u64 = 2;
/// The date of `args[0]` seconds since 1970, in `data`.
pub const FORMAT: u64 = 3;
/// Seconds since 1970 of the date in `data` (`time::parse`), in
/// `args[0]`; `E_INVAL` with why in `data` if it isn't one.
pub const PARSE: u64 = 4;
/// Fault. The restarted service has lost what SET said, and starts again
/// from the CMOS clock.
pub const CRASH: u64 = 5;
pub const R_SET: u64 = 1 << 8;
/// The CMOS clock at boot, counted on by the TSC.
pub const FROM_RTC: u64 = 0;
/// A SET.
pub const FROM_SET: u64 = 1;
/// No clock at boot: counted from 1970.
pub const FROM_NONE: u64 = 2;

pub const PROTOCOL: Protocol = Protocol {
    name: "time",
    states: &["ready"],
    labels: &[
        ("NOW", NOW),
        ("SET", SET),
        ("FORMAT", FORMAT),
        ("PARSE", PARSE),
        ("CRASH", CRASH),
    ],
    rules: &[
        rule(0, NOW, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, SET, OP_CALL | OP_REPLAY, R_SET, 0),
        rule(0, FORMAT, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, PARSE, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
    ],
};

/// Where the time came from (`FROM_*`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Rtc,
    Set,
    None,
}

/// NOW's and SET's reply (the date is its text).
#[derive(Clone, Copy, Debug)]
pub struct Now {
    /// Since 1970.
    pub secs: i64,
    /// Into that second.
    pub nanos: u64,
    pub source: Source,
}

impl Now {
    pub fn put(&self, m: &mut crate::Message) {
        let from = match self.source {
            Source::Rtc => FROM_RTC,
            Source::Set => FROM_SET,
            Source::None => FROM_NONE,
        };
        m.args = [self.secs as u64, self.nanos, from, 0];
    }
    pub fn get(m: &crate::Message) -> Now {
        let source = match m.args[2] {
            FROM_RTC => Source::Rtc,
            FROM_SET => Source::Set,
            _ => Source::None,
        };
        Now { secs: m.args[0] as i64, nanos: m.args[1], source }
    }
}
