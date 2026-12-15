//! Calendar arithmetic for the time service: seconds since 1970-01-01
//! 00:00:00 UTC (any `i64`, so from about 292 billion BC to 292 billion AD)
//! to a date and back, and the CMOS clock's registers to seconds. Plain
//! arithmetic, so the host can test it.
//!
//! The calendar is the proleptic Gregorian one: today's leap year rules
//! carried back past 1582, as ISO 8601 does. Years are counted the way
//! people write them: 1 BC is followed by 1 AD, with no year 0 between
//! (astronomical year 0 is 1 BC, -1 is 2 BC, and so on). Leap seconds are
//! left out, as in Unix time.
#![no_std]

use core::fmt;

pub const SECS_PER_DAY: i64 = 86_400;

pub const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
pub const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];

/// Days since 1970-01-01 of the astronomical year `y` (0 = 1 BC), month
/// `m` (1-12), day `d` (1-31). After Howard Hinnant's `days_from_civil`.
/// i128, so no year that fits in an i64 can overflow it.
pub fn days_from_civil(y: i128, m: u32, d: u32) -> i128 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // 0..=399
    let mp = (m as i128 + 9) % 12; // March is 0
    let doy = (153 * mp + 2) / 5 + d as i128 - 1; // 0..=365
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // 0..=146096
    era * 146_097 + doe - 719_468
}

/// The astronomical year, month (1-12) and day (1-31) of `z` days since
/// 1970-01-01: `days_from_civil` backwards.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z as i128 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // 0..=146096
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // 0..=399
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // 0..=365
    let mp = (5 * doy + 2) / 153; // 0..=11, March is 0
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + (m <= 2) as i128;
    (y as i64, m, d)
}

pub fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

pub fn month_days(y: i64, m: u32) -> u32 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// A moment, broken down. `year` is astronomical (0 = 1 BC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 = Sunday.
    pub weekday: u32,
}

impl Civil {
    pub fn from_secs(t: i64) -> Civil {
        let days = t.div_euclid(SECS_PER_DAY);
        let s = t.rem_euclid(SECS_PER_DAY) as u32;
        let (year, month, day) = civil_from_days(days);
        Civil {
            year,
            month,
            day,
            hour: s / 3600,
            minute: s / 60 % 60,
            second: s % 60,
            weekday: (days + 4).rem_euclid(7) as u32, // 1970-01-01 was a Thursday
        }
    }

    /// The year as written, and whether it is BC.
    pub fn era_year(&self) -> (u64, bool) {
        if self.year >= 1 { (self.year as u64, false) } else { ((1 - self.year as i128) as u64, true) }
    }
}

/// Shows seconds since 1970 as "Thursday 1 January 1970 AD, 00:00:00 UTC".
pub struct Date(pub i64);

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let c = Civil::from_secs(self.0);
        let (y, bc) = c.era_year();
        write!(
            f,
            "{} {} {} {} {}, {:02}:{:02}:{:02} UTC",
            WEEKDAYS[c.weekday as usize],
            c.day,
            MONTHS[c.month as usize - 1],
            y,
            if bc { "BC" } else { "AD" },
            c.hour,
            c.minute,
            c.second
        )
    }
}

/// Why a date didn't parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Not `YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD] [UTC]`.
    Syntax,
    /// There was no year 0: 1 BC is followed by 1 AD.
    YearZero,
    Month,
    Day,
    Time,
    /// Before about 292 billion BC or after about 292 billion AD: not an
    /// i64 of seconds.
    Range,
}

impl ParseError {
    pub fn why(self) -> &'static str {
        match self {
            ParseError::Syntax => "expected YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD] [UTC]",
            ParseError::YearZero => "there was no year 0 (1 BC is followed by 1 AD)",
            ParseError::Month => "no such month",
            ParseError::Day => "no such day in that month",
            ParseError::Time => "no such time of day",
            ParseError::Range => "too far from 1970 for 64 bits of seconds",
        }
    }
}

fn number(s: &str) -> Result<u64, ParseError> {
    if s.is_empty() || s.len() > 19 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseError::Syntax);
    }
    s.parse().map_err(|_| ParseError::Syntax)
}

/// Seconds since 1970 of `YEAR[-MONTH[-DAY]] [HH:MM[:SS]] [BC|AD] [UTC]`,
/// the parts after the date in any order. The year is as written (1 or
/// more, AD unless BC follows); month and day default to 1, the time to
/// midnight. Case doesn't matter.
pub fn parse(s: &str) -> Result<i64, ParseError> {
    let mut words = s.split_ascii_whitespace();
    let date = words.next().ok_or(ParseError::Syntax)?;
    let mut parts = date.split('-');
    let year = number(parts.next().unwrap_or(""))?;
    let month = parts.next().map_or(Ok(1), number)?;
    let day = parts.next().map_or(Ok(1), number)?;
    if parts.next().is_some() {
        return Err(ParseError::Syntax);
    }
    let (mut time, mut era, mut utc) = (None, None, false);
    for w in words {
        if w.contains(':') && time.is_none() {
            let mut t = w.split(':');
            let h = number(t.next().unwrap_or(""))?;
            let m = number(t.next().ok_or(ParseError::Syntax)?)?;
            let s = t.next().map_or(Ok(0), number)?;
            if t.next().is_some() {
                return Err(ParseError::Syntax);
            }
            time = Some((h, m, s));
        } else if (w.eq_ignore_ascii_case("BC") || w.eq_ignore_ascii_case("AD")) && era.is_none() {
            era = Some(w.eq_ignore_ascii_case("BC"));
        } else if w.eq_ignore_ascii_case("UTC") && !utc {
            utc = true;
        } else {
            return Err(ParseError::Syntax);
        }
    }
    if year == 0 {
        return Err(ParseError::YearZero);
    }
    let year = if era == Some(true) { 1 - year as i128 } else { year as i128 };
    if !(1..=12).contains(&month) {
        return Err(ParseError::Month);
    }
    let month = month as u32;
    // Leap years repeat every 400 years: check the day in a year with the
    // same rule, which fits in an i64 whatever the year is.
    let same = year.rem_euclid(400) as i64;
    if day < 1 || day > month_days(same, month) as u64 {
        return Err(ParseError::Day);
    }
    let (h, m, sec) = time.unwrap_or((0, 0, 0));
    if h > 23 || m > 59 || sec > 59 {
        return Err(ParseError::Time);
    }
    let t = days_from_civil(year, month, day as u32) * SECS_PER_DAY as i128 + (h * 3600 + m * 60 + sec) as i128;
    i64::try_from(t).map_err(|_| ParseError::Range)
}

// The CMOS real-time clock (MC146818), at ports 0x70 (index) and 0x71.
pub const RTC_SECONDS: u8 = 0x00;
pub const RTC_MINUTES: u8 = 0x02;
pub const RTC_HOURS: u8 = 0x04;
pub const RTC_DAY: u8 = 0x07;
pub const RTC_MONTH: u8 = 0x08;
pub const RTC_YEAR: u8 = 0x09;
/// Status A: bit 7 is set while the clock updates its registers.
pub const RTC_STATUS_A: u8 = 0x0A;
pub const RTC_UPDATING: u8 = 0x80;
/// Status B: bit 1 = 24-hour (else 12-hour, with bit 7 of the hour for
/// PM), bit 2 = binary (else BCD).
pub const RTC_STATUS_B: u8 = 0x0B;
pub const RTC_24H: u8 = 0x02;
pub const RTC_BINARY: u8 = 0x04;
/// The century, where the ACPI FADT says (QEMU and most PCs: 0x32).
pub const RTC_CENTURY: u8 = 0x32;

/// The registers `rtc_secs` reads, in this order (with the century last).
pub const RTC_REGS: [u8; 7] = [RTC_SECONDS, RTC_MINUTES, RTC_HOURS, RTC_DAY, RTC_MONTH, RTC_YEAR, RTC_CENTURY];

/// Seconds since 1970 from the RTC's registers (`RTC_REGS` order) and its
/// status B; None if they don't make a date (no clock reads as 0xFF). The
/// clock keeps UTC here, as QEMU's does by default. Without a sensible
/// century register, years 70-99 are 1900s and the rest 2000s.
pub fn rtc_secs(regs: [u8; 7], status_b: u8) -> Option<i64> {
    let bcd = status_b & RTC_BINARY == 0;
    let num = |v: u8| -> Option<u32> {
        if !bcd {
            return Some(v as u32);
        }
        let (hi, lo) = (v >> 4, v & 0xF);
        if hi > 9 || lo > 9 { None } else { Some(hi as u32 * 10 + lo as u32) }
    };
    let [s, m, h, d, mo, y, c] = regs;
    let (sec, min, day, month, yy) = (num(s)?, num(m)?, num(d)?, num(mo)?, num(y)?);
    let pm = status_b & RTC_24H == 0 && h & 0x80 != 0;
    let mut hour = num(h & if status_b & RTC_24H == 0 { 0x7F } else { 0xFF })?;
    if status_b & RTC_24H == 0 {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    }
    let century = match num(c) {
        Some(c @ 19..=99) => c,
        _ if yy >= 70 => 19,
        _ => 20,
    };
    let year = (century * 100 + yy) as i64;
    if yy > 99 || !(1..=12).contains(&month) || day < 1 || day > month_days(year, month) {
        return None;
    }
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    Some(days_from_civil(year as i128, month, day) as i64 * SECS_PER_DAY + (hour * 3600 + min * 60 + sec) as i64)
}
