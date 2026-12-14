//! abi::time: seconds since 1970 to dates (BC and AD) and back, and the
//! CMOS clock's registers. Expected values from Python's datetime, shifted
//! by whole 400-year cycles (146097 days, a whole number of weeks) where
//! the year is past its range.

use abi::time::*;

fn show(t: i64) -> String {
    Date(t).to_string()
}

#[test]
fn known_dates() {
    assert_eq!(show(0), "Thursday 1 January 1970 AD, 00:00:00 UTC");
    assert_eq!(show(-1), "Wednesday 31 December 1969 AD, 23:59:59 UTC");
    assert_eq!(show(951_782_400), "Tuesday 29 February 2000 AD, 00:00:00 UTC");
    assert_eq!(show(1_797_166_245), "Sunday 13 December 2026 AD, 12:50:45 UTC");
    assert_eq!(show(-62_135_596_800), "Monday 1 January 1 AD, 00:00:00 UTC");
    assert_eq!(show(-62_135_596_801), "Sunday 31 December 1 BC, 23:59:59 UTC");
    // 1 BC (astronomical 0) is a leap year.
    assert_eq!(show(-62_167_219_200 + 59 * 86_400), "Tuesday 29 February 1 BC, 00:00:00 UTC");
    assert_eq!(show(-77_914_137_600), "Tuesday 1 January 500 BC, 00:00:00 UTC");
    assert_eq!(show(-63_517_780_800), "Friday 15 March 44 BC, 12:00:00 UTC");
    assert_eq!(show(-15_797_999_997), "Wednesday 19 May 1469 AD, 18:40:03 UTC");
}

#[test]
fn the_ends_of_i64() {
    assert_eq!(show(i64::MAX), "Sunday 4 December 292277026596 AD, 15:30:07 UTC");
    assert_eq!(show(i64::MIN), "Sunday 27 January 292277022658 BC, 08:29:52 UTC");
    assert_eq!(parse("292277026596-12-04 15:30:07"), Ok(i64::MAX));
    assert_eq!(parse("292277026596-12-04 15:30:08"), Err(ParseError::Range));
    assert_eq!(parse("292277022658-01-27 08:29:52 BC"), Ok(i64::MIN));
    assert_eq!(parse("292277022658-01-27 08:29:51 BC"), Err(ParseError::Range));
    assert_eq!(parse("9999999999999999999"), Err(ParseError::Range));
    assert_eq!(parse("9999999999999999999 BC"), Err(ParseError::Range));
}

/// Every day from 3000 BC to 3000 AD against a calendar counted one day at
/// a time, so the arithmetic is checked against something that isn't it.
#[test]
fn day_by_day() {
    let (mut y, mut m, mut d) = (-2999i64, 1u32, 1u32);
    let mut days = days_from_civil(y as i128, m, d) as i64;
    let mut weekday = (days + 4).rem_euclid(7);
    let first = days;
    let mut leaps = 0;
    while y <= 3000 {
        assert_eq!(civil_from_days(days), (y, m, d), "day {}", days);
        assert_eq!(days_from_civil(y as i128, m, d), days as i128);
        let c = Civil::from_secs(days * SECS_PER_DAY + 43_200);
        assert_eq!((c.year, c.month, c.day, c.hour, c.weekday as i64), (y, m, d, 12, weekday));
        if m == 2 && d == 29 {
            leaps += 1;
        }
        let len = match m {
            2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        d += 1;
        if d > len {
            (d, m) = (1, m + 1);
            if m > 12 {
                (m, y) = (1, y + 1);
            }
        }
        days += 1;
        weekday = (weekday + 1) % 7;
    }
    // 6000 years of 365 days, a leap day in every fourth year but the
    // century years not divisible by 400.
    assert_eq!(days - first, 6000 * 365 + leaps);
    assert_eq!(leaps, 1500 - 60 + 15);
}

#[test]
fn parsing() {
    assert_eq!(parse("1970"), Ok(0));
    assert_eq!(parse("1970-01-01 00:00:00 AD UTC"), Ok(0));
    assert_eq!(parse("2000-2-29"), Ok(951_782_400));
    assert_eq!(parse("500 BC"), Ok(-77_914_137_600));
    assert_eq!(parse("500 bc"), Ok(-77_914_137_600));
    assert_eq!(parse("44-03-15 BC 12:00"), Ok(-63_517_780_800));
    assert_eq!(parse("44-3-15 12:00 bc"), Ok(-63_517_780_800));
    assert_eq!(parse("1 AD"), Ok(-62_135_596_800));
    assert_eq!(parse("1-12-31 23:59:59 BC"), Ok(-62_135_596_801));
    assert_eq!(parse("1-02-29 BC"), Ok(-62_167_219_200 + 59 * 86_400));
    assert_eq!(parse("0"), Err(ParseError::YearZero));
    assert_eq!(parse("0 BC"), Err(ParseError::YearZero));
    assert_eq!(parse("2001-02-29"), Err(ParseError::Day));
    assert_eq!(parse("1900-02-29"), Err(ParseError::Day));
    assert_eq!(parse("2000-04-31"), Err(ParseError::Day));
    assert_eq!(parse("2000-04-00"), Err(ParseError::Day));
    assert_eq!(parse("2000-13"), Err(ParseError::Month));
    assert_eq!(parse("2000-0"), Err(ParseError::Month));
    assert_eq!(parse("2000 24:00"), Err(ParseError::Time));
    assert_eq!(parse("2000 23:60"), Err(ParseError::Time));
    assert_eq!(parse("2000 23:59:60"), Err(ParseError::Time));
    for bad in ["", "  ", "-500", "+500", "500 BC BC", "500 BC AD", "2000-01-01-01", "2000 1:2:3:4", "2000 12", "2000 :30",
        "2000 12:", "2000-", "2000--1", "year 2000", "2000 BCE", "2000 12:00 13:00", "１９７０"]
    {
        assert_eq!(parse(bad), Err(ParseError::Syntax), "{:?}", bad);
    }
}

/// What `Date` shows parses back to the same second (with the weekday and
/// month name turned back into numbers), across the whole range.
#[test]
fn round_trips() {
    let mut t: i64 = i64::MIN;
    let mut n = 0;
    loop {
        let c = Civil::from_secs(t);
        let (y, bc) = c.era_year();
        let s = format!(
            "{}-{}-{} {}:{}:{} {}",
            y,
            c.month,
            c.day,
            c.hour,
            c.minute,
            c.second,
            if bc { "BC" } else { "AD" }
        );
        assert_eq!(parse(&s), Ok(t), "{}", s);
        n += 1;
        match t.checked_add(0x0123_4567_89AB_CDEF / 3 + n) {
            Some(next) => t = next,
            None => break,
        }
    }
    assert!(n > 20);
    for t in -100_000..100_000 {
        let t = t * 7919;
        let c = Civil::from_secs(t);
        let (y, bc) = c.era_year();
        let s = format!("{}-{}-{} {}:{}:{} {}", y, c.month, c.day, c.hour, c.minute, c.second, if bc { "bc" } else { "" });
        assert_eq!(parse(&s), Ok(t), "{}", s);
    }
}

const BCD_24H: u8 = RTC_24H;

#[test]
fn rtc_registers() {
    // 2026-12-13 12:50:45 in BCD, 24-hour, century 0x20.
    assert_eq!(rtc_secs([0x45, 0x50, 0x12, 0x13, 0x12, 0x26, 0x20], BCD_24H), Some(1_797_166_245));
    // The same in binary.
    assert_eq!(rtc_secs([45, 50, 12, 13, 12, 26, 20], RTC_24H | RTC_BINARY), Some(1_797_166_245));
    // 12-hour: 12 AM is 0, 12 PM is 12, 1 PM is 13.
    assert_eq!(rtc_secs([0x45, 0x50, 0x92, 0x13, 0x12, 0x26, 0x20], 0), Some(1_797_166_245));
    assert_eq!(rtc_secs([0x45, 0x50, 0x12, 0x13, 0x12, 0x26, 0x20], 0), Some(1_797_166_245 - 12 * 3600));
    assert_eq!(rtc_secs([0x45, 0x50, 0x81, 0x13, 0x12, 0x26, 0x20], 0), Some(1_797_166_245 + 3600));
    assert_eq!(rtc_secs([0x45, 0x50, 0x00, 0x13, 0x12, 0x26, 0x20], 0), None);
    // No century register: 70-99 are 1900s, the rest 2000s.
    assert_eq!(rtc_secs([0, 0, 0, 1, 1, 0x70, 0xFF], BCD_24H), Some(0));
    assert_eq!(rtc_secs([0, 0, 0, 1, 1, 0x00, 0x00], BCD_24H), Some(946_684_800));
    // The century register wins: 2100 isn't a leap year, 2000 was.
    assert_eq!(rtc_secs([0x59, 0x59, 0x23, 0x31, 0x12, 0x99, 0x20], BCD_24H), Some(4_102_444_799));
    assert_eq!(rtc_secs([0, 0, 0, 0x29, 0x02, 0x00, 0x21], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0, 0, 0x29, 0x02, 0x00, 0x20], BCD_24H), Some(951_782_400));
    assert_eq!(rtc_secs([0, 0, 0, 1, 1, 0x00, 0x19], BCD_24H), Some(-2_208_988_800));
    // No clock at all reads 0xFF; nonsense isn't a date.
    assert_eq!(rtc_secs([0xFF; 7], BCD_24H), None);
    assert_eq!(rtc_secs([0xFF; 7], 0xFF), None);
    assert_eq!(rtc_secs([0x1A, 0, 0, 1, 1, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0x60, 0, 0, 1, 1, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0x60, 0, 1, 1, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0, 0x24, 1, 1, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0, 0, 0, 1, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0, 0, 0x31, 0x04, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0, 0, 1, 0x13, 0x26, 0x20], BCD_24H), None);
    assert_eq!(rtc_secs([0, 0, 0, 1, 0, 0x26, 0x20], BCD_24H), None);
}
