//! Dates without external libraries: days since 1970-01-01 and Belgrade time (CET/CEST).

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds added to the real clock. Zero in normal use; set once at start-up from `FAKE_NOW`
/// so that the 48-hour rule can be tested and shown without waiting for April 2027.
/// (Not called `offset`: that name is Belgrade's distance from UTC.)
static SHIFT: AtomicI64 = AtomicI64::new(0);

pub fn set_shift(seconds: i64) {
    SHIFT.store(seconds, Ordering::Relaxed);
}

pub fn shift() -> i64 {
    SHIFT.load(Ordering::Relaxed)
}

/// The current time in seconds since 1970-01-01 UTC, moved by the test shift if one is set.
pub fn now() -> i64 {
    let real = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    real + shift()
}

/// `YYYY-MM-DDTHH:MM` in Belgrade local time -> Unix seconds, or `None` if it is not a real moment.
pub fn parse_local(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    // Every other byte must be a digit; `parse` alone would also accept a leading `+`.
    let digits = |from: usize, to: usize| -> Option<u32> {
        let part = &s[from..to];
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (y, m, d) = (digits(0, 4)? as i32, digits(5, 7)?, digits(8, 10)?);
    let (h, min) = (digits(11, 13)?, digits(14, 16)?);
    if !is_valid(y, m, d) || h >= 24 || min >= 60 {
        return None;
    }
    Some(local_to_unix(y, m, d, h, min))
}

pub fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => 0,
    }
}

pub fn is_valid(y: i32, m: u32, d: u32) -> bool {
    (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}

/// Days since 1970-01-01 for a calendar date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// The reverse: days since 1970-01-01 -> (year, month, day).
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y as i32, m, d)
}

/// The last Sunday of a month, in days since 1970. 1970-01-01 was a Thursday.
fn last_sunday(y: i32, m: u32) -> i64 {
    let last = days_from_civil(y, m, days_in_month(y, m));
    last - (last + 4).rem_euclid(7)
}

/// Belgrade's offset from UTC in seconds: +2h in summer (from the last Sunday of March
/// to the last Sunday of October, switching at 01:00 UTC), otherwise +1h.
pub fn offset(unix: i64) -> i64 {
    let (y, _, _) = civil_from_days(unix.div_euclid(86400));
    let summer_start = last_sunday(y, 3) * 86400 + 3600;
    let summer_end = last_sunday(y, 10) * 86400 + 3600;
    if unix >= summer_start && unix < summer_end { 7200 } else { 3600 }
}

/// Belgrade local time -> Unix seconds.
pub fn local_to_unix(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
    let naive = days_from_civil(y, m, d) * 86400 + (h * 3600 + min * 60) as i64;
    naive - offset(naive - 3600)
}

/// Unix seconds -> Belgrade (year, month, day, hour, minute).
pub fn local(unix: i64) -> (i32, u32, u32, u32, u32) {
    let t = unix + offset(unix);
    let (y, m, d) = civil_from_days(t.div_euclid(86400));
    let s = t.rem_euclid(86400);
    (y, m, d, (s / 3600) as u32, ((s % 3600) / 60) as u32)
}

/// The Serbian way of writing a date and time, used on the receipt: `17.04.2027. 09:00`
pub fn format(unix: i64) -> String {
    let (y, m, d, h, min) = local(unix);
    format!("{:02}.{:02}.{}. {:02}:{:02}", d, m, y, h, min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        for z in [-1000, 0, 19000, 20925] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
    }

    #[test]
    fn summer_and_winter_time() {
        // 2027-04-17 09:00 in Belgrade (summer, +2h) is 07:00 UTC.
        let t = local_to_unix(2027, 4, 17, 9, 0);
        assert_eq!(format(t), "17.04.2027. 09:00");
        assert_eq!(t.rem_euclid(86400), 7 * 3600);
        // 2026-12-22 12:00 (winter, +1h) is 11:00 UTC.
        assert_eq!(local_to_unix(2026, 12, 22, 12, 0).rem_euclid(86400), 11 * 3600);
    }

    // No test here calls `set_shift`: tests run in parallel and share the clock.
    // The shift itself is proven end to end (test/e2e.py, "clock").
    #[test]
    fn parses_local_time() {
        assert_eq!(parse_local("2027-04-15T09:00"), Some(local_to_unix(2027, 4, 15, 9, 0)));
        assert_eq!(parse_local("2027-04-15T9:00"), None); // wrong length
        assert_eq!(parse_local("2027-04-15T09:00:00"), None); // wrong length
        assert_eq!(parse_local("2027-13-15T09:00"), None); // month 13
        assert_eq!(parse_local("2027-04-15T24:00"), None); // hour 24
        assert_eq!(parse_local("2027-04-15 09:00"), None); // wrong separator
    }
}
