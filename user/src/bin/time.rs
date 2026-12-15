//! The time service, spoken over `proto::time::PROTOCOL`: keeps the time of day and
//! shows dates.
//!
//! The kernel reads the CMOS clock once at boot (`SysInfo::rtc_secs`) and
//! this service counts on from there with the kernel's uptime, to the
//! nanosecond. SET (which needs `proto::time::R_SET`) makes it any i64 of seconds
//! since 1970, 292 billion BC to 292 billion AD; the clock runs on from
//! there and wraps from the last second to the first. FORMAT shows any
//! such second as a date (`abi::time::Date`), PARSE reads one.
//!
//! What SET said lives only in this task: when it is restarted, it starts
//! again from the CMOS clock.
#![no_std]
#![no_main]

use abi::time::{Date, parse};
use core::fmt::Write;
use ulib::*;
use ulib::proto::time::{Now, Source};

ulib::entry!(main);

const NS: u64 = 1_000_000_000;

/// The clock: `secs` seconds since 1970 and `ns` into that second at
/// uptime `at`.
struct Clock {
    secs: i64,
    ns: u64,
    at: u64,
    from: Source,
}

impl Clock {
    fn boot() -> Clock {
        let mut si = SysInfo::default();
        sysinfo(&mut si);
        if si.rtc_ns == 0 {
            // No clock: it was 1970 when we booted.
            Clock { secs: 0, ns: 0, at: 0, from: Source::None }
        } else {
            Clock { secs: si.rtc_secs, ns: 0, at: si.rtc_ns, from: Source::Rtc }
        }
    }

    fn now(&self) -> (i64, u64) {
        let t = now_ns().saturating_sub(self.at) + self.ns;
        (self.secs.wrapping_add((t / NS) as i64), t % NS)
    }

    fn set(&mut self, secs: i64) {
        *self = Clock { secs, ns: 0, at: now_ns(), from: Source::Set };
    }
}

/// Writes into a message's data.
struct Data<'a>(&'a mut Message);

impl Write for Data<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let m = &mut *self.0;
        let at = m.len as usize;
        let n = s.len().min(MSG_DATA - at);
        m.data[at..at + n].copy_from_slice(&s.as_bytes()[..n]);
        m.len += n as u64;
        Ok(())
    }
}

fn show(m: &mut Message, secs: i64) {
    m.len = 0;
    let _ = write!(Data(m), "{}", Date(secs));
}

fn now(clock: &Clock, m: &mut Message) {
    let (secs, nanos) = clock.now();
    m.label = 0;
    Now { secs, nanos, source: clock.from }.put(m);
    show(m, secs);
}

fn main() {
    let mut clock = Clock::boot();
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) || r == 0 {
            continue;
        }
        for h in m.handles.iter().filter(|&&h| h != 0) {
            handle_close(*h as u64); // nothing here takes handles
        }
        m.handles = [0, 0];
        match m.label {
            proto::time::NOW => now(&clock, &mut m),
            proto::time::SET => {
                clock.set(m.args[0] as i64);
                now(&clock, &mut m);
            }
            proto::time::FORMAT => {
                let secs = m.args[0] as i64;
                m.label = 0;
                show(&mut m, secs);
            }
            proto::time::PARSE => {
                let text = core::str::from_utf8(m.bytes()).unwrap_or("\u{0}");
                match parse(text) {
                    Ok(secs) => {
                        m.label = 0;
                        m.args[0] = secs as u64;
                        m.len = 0;
                    }
                    Err(e) => {
                        m.label = E_INVAL;
                        m.set_bytes(e.why().as_bytes());
                    }
                }
            }
            proto::time::CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
            },
            _ => {
                m.label = E_INVAL; // the kernel lets nothing else through
                m.len = 0;
            }
        }
        reply(r, &m);
    }
}
