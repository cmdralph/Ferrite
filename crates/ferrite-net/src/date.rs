//! Date parsing and formatting for cookies and HTTP caching.
//!
//! Parsing uses the RFC 6265bis §5.1.1 cookie-date algorithm, which is a
//! deliberately lenient superset of the three HTTP-date formats of RFC 9110
//! §5.6.7 (IMF-fixdate, obsolete RFC 850 and asctime), so it serves both
//! `Expires` cookie attributes and `Date`/`Expires`/`Last-Modified` headers.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Days since 1970-01-01 of the proleptic Gregorian date `year-month-day`
/// (Howard Hinnant's `days_from_civil`).
pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_from_march = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_from_march + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date `(year, month, day)` of a day count since 1970-01-01
/// (Howard Hinnant's `civil_from_days`).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Converts seconds relative to the Unix epoch into a `SystemTime`.
pub(crate) fn system_time_from_unix(seconds: i64) -> Option<SystemTime> {
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

/// Seconds relative to the Unix epoch (negative before 1970).
pub(crate) fn unix_from_system_time(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_secs())
            .map(|s| -s)
            .unwrap_or(i64::MIN),
    }
}

/// RFC 6265bis §5.1.1 `delimiter`.
fn is_delimiter(byte: u8) -> bool {
    matches!(byte, 0x09 | 0x20..=0x2F | 0x3B..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E)
}

/// Leading 1–`max` ASCII digits of `token` and the byte length they occupy.
fn leading_digits(token: &[u8], max: usize) -> Option<(u32, usize)> {
    let count = token.iter().take_while(|b| b.is_ascii_digit()).count();
    if count == 0 || count > max {
        return None;
    }
    let mut value = 0u32;
    for &digit in token.get(..count)? {
        value = value * 10 + u32::from(digit - b'0');
    }
    Some((value, count))
}

/// `time = hms-time [ non-digit *OCTET ]`, `hms-time = time-field ":"
/// time-field ":" time-field`, `time-field = 1*2DIGIT`.
fn parse_time(token: &[u8]) -> Option<(u32, u32, u32)> {
    let (hour, n1) = leading_digits(token, 2)?;
    let rest = token.get(n1..)?;
    let rest = rest.strip_prefix(b":")?;
    let (minute, n2) = leading_digits(rest, 2)?;
    let rest = rest.get(n2..)?;
    let rest = rest.strip_prefix(b":")?;
    let (second, n3) = leading_digits(rest, 2)?;
    let rest = rest.get(n3..)?;
    // The remainder must be empty or start with a non-digit.
    if rest.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some((hour, minute, second))
}

/// `day-of-month = 1*2DIGIT [ non-digit *OCTET ]`.
fn parse_day_of_month(token: &[u8]) -> Option<u32> {
    let (day, n) = leading_digits(token, 2)?;
    if token.get(n).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(day)
}

/// `month = ( "jan" / ... / "dec" ) *OCTET`.
fn parse_month(token: &[u8]) -> Option<u32> {
    const MONTHS: [&[u8; 3]; 12] = [
        b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov",
        b"dec",
    ];
    let prefix = token.get(..3)?;
    MONTHS
        .iter()
        .position(|m| prefix.eq_ignore_ascii_case(m.as_slice()))
        .and_then(|i| u32::try_from(i + 1).ok())
}

/// `year = 2*4DIGIT [ non-digit *OCTET ]`.
fn parse_year(token: &[u8]) -> Option<u32> {
    let (year, n) = leading_digits(token, 4)?;
    if n < 2 || token.get(n).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    Some(year)
}

/// Parses a cookie-date per RFC 6265bis §5.1.1. Returns `None` when the
/// algorithm fails.
pub fn parse_cookie_date(input: &str) -> Option<SystemTime> {
    let bytes = input.as_bytes();
    let mut time: Option<(u32, u32, u32)> = None;
    let mut day_of_month: Option<u32> = None;
    let mut month: Option<u32> = None;
    let mut year: Option<u32> = None;

    // Step 1: split into date-tokens; step 2: process each in order.
    for token in bytes.split(|&b| is_delimiter(b)).filter(|t| !t.is_empty()) {
        if time.is_none()
            && let Some(t) = parse_time(token)
        {
            time = Some(t);
            continue;
        }
        if day_of_month.is_none()
            && let Some(d) = parse_day_of_month(token)
        {
            day_of_month = Some(d);
            continue;
        }
        if month.is_none()
            && let Some(m) = parse_month(token)
        {
            month = Some(m);
            continue;
        }
        if year.is_none()
            && let Some(y) = parse_year(token)
        {
            year = Some(y);
        }
    }

    let (hour, minute, second) = time?;
    let day = day_of_month?;
    let month = month?;
    let mut year = i64::from(year?);
    // Steps 3-4: two-digit years.
    if (70..=99).contains(&year) {
        year += 1900;
    } else if (0..=69).contains(&year) {
        year += 2000;
    }
    // Step 5.
    if !(1..=31).contains(&day) || year < 1601 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Step 6: the date must exist.
    if day > days_in_month(year, month) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + i64::from(hour * 3600 + minute * 60 + second);
    system_time_from_unix(seconds)
}

/// Parses an HTTP-date (RFC 9110 §5.6.7). All three formats are accepted
/// through the lenient cookie-date algorithm.
pub fn parse_http_date(input: &str) -> Option<SystemTime> {
    parse_cookie_date(input)
}

/// Formats `time` as an IMF-fixdate (RFC 9110 §5.6.7), e.g.
/// `Sun, 06 Nov 1994 08:49:37 GMT`. Times outside years 0–9999 are clamped.
pub fn format_http_date(time: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    // Clamp to 0000-01-01 .. 9999-12-31 23:59:59.
    let seconds = unix_from_system_time(time).clamp(-62_167_219_200, 253_402_300_799);
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let weekday = DAYS
        .get(usize::try_from(days.rem_euclid(7)).unwrap_or(0))
        .copied()
        .unwrap_or("Thu");
    let month_name = MONTHS
        .get(usize::try_from(month.saturating_sub(1)).unwrap_or(0))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{weekday}, {day:02} {month_name} {year:04} {:02}:{:02}:{:02} GMT",
        second_of_day / 3600,
        (second_of_day % 3600) / 60,
        second_of_day % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(s: &str) -> Option<i64> {
        parse_cookie_date(s).map(unix_from_system_time)
    }

    #[test]
    fn http_date_formats() {
        // RFC 9110 §5.6.7 examples.
        assert_eq!(unix("Sun, 06 Nov 1994 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(unix("Sunday, 06-Nov-94 08:49:37 GMT"), Some(784_111_777));
        assert_eq!(unix("Sun Nov  6 08:49:37 1994"), Some(784_111_777));
    }

    #[test]
    fn lenient_cookie_dates() {
        assert_eq!(unix("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(unix("1 jan 70 0:0:0"), Some(0));
        assert_eq!(unix("Wed, 09 Jun 2021 10:18:14 GMT"), Some(1_623_233_894));
        assert_eq!(unix("09 Jun 2021 10:18:14"), Some(1_623_233_894));
        // Two-digit years.
        assert_eq!(unix("01 Jan 69 00:00:00"), unix("01 Jan 2069 00:00:00"));
        assert_eq!(unix("01 Jan 70 00:00:00"), unix("01 Jan 1970 00:00:00"));
        // Case-insensitive month with suffix.
        assert_eq!(unix("01 JANUARY 2000 00:00:00"), Some(946_684_800));
    }

    #[test]
    fn invalid_cookie_dates() {
        assert_eq!(unix(""), None);
        assert_eq!(unix("0"), None);
        assert_eq!(unix("Mon, 32 Jan 2000 00:00:00 GMT"), None);
        assert_eq!(unix("Mon, 30 Feb 2000 00:00:00 GMT"), None);
        assert_eq!(unix("Mon, 01 Jan 1600 00:00:00 GMT"), None);
        assert_eq!(unix("Mon, 01 Jan 2000 24:00:00 GMT"), None);
        assert_eq!(unix("Mon, 01 Jan 2000 00:60:00 GMT"), None);
        assert_eq!(unix("Mon, 01 Jan 2000"), None);
        assert_eq!(unix("01 Jan 12345 00:00:00"), None);
        assert_eq!(unix("\u{0}\u{1}\u{ff}"), None);
    }

    #[test]
    fn leap_day() {
        assert!(unix("29 Feb 2000 00:00:00").is_some());
        assert!(unix("29 Feb 1900 00:00:00").is_none());
        assert!(unix("29 Feb 2024 12:00:00").is_some());
    }

    #[test]
    fn pre_epoch_dates() {
        assert_eq!(unix("01 Jan 1601 00:00:00"), Some(-11_644_473_600));
    }

    #[test]
    fn formatting_round_trips() {
        let t = UNIX_EPOCH + Duration::from_secs(784_111_777);
        assert_eq!(format_http_date(t), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(parse_http_date(&format_http_date(t)), Some(t));
        assert_eq!(
            format_http_date(UNIX_EPOCH),
            "Thu, 01 Jan 1970 00:00:00 GMT"
        );
    }

    #[test]
    fn civil_round_trip() {
        for days in [-1_000_000i64, -719_468, -1, 0, 1, 11_016, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }
}
