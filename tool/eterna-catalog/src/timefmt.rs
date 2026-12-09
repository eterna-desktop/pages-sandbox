//! The only timestamp shape in the formats: RFC 3339, UTC, `Z`, whole seconds
//! (`2026-12-07T12:00:00Z`). Parsing is strict so that two implementations cannot disagree.

use crate::error::{Error, Result};

pub const DAY: i64 = 86_400;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

/// Parse `YYYY-MM-DDTHH:MM:SSZ` into Unix seconds.
pub fn parse(field: &str, s: &str) -> Result<i64> {
    let bad = |why: &str| Error::field(field, format!("{why}: `{s}`"));
    let b = s.as_bytes();
    if b.len() != 20 {
        return Err(bad("expected RFC 3339 UTC like 2026-12-07T12:00:00Z"));
    }
    for (i, c) in b.iter().enumerate() {
        let ok = match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        };
        if !ok {
            return Err(bad("expected RFC 3339 UTC like 2026-12-07T12:00:00Z"));
        }
    }
    let num = |a: usize, z: usize| s[a..z].parse::<i64>().unwrap();
    let (y, mo, d, h, mi, se) = (num(0, 4), num(5, 7), num(8, 10), num(11, 13), num(14, 16), num(17, 19));
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || se > 59 {
        return Err(bad("not a real calendar time"));
    }
    Ok(days_from_civil(y, mo, d) * DAY + h * 3600 + mi * 60 + se)
}

/// Format Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format(unix: i64) -> String {
    let days = unix.div_euclid(DAY);
    let rem = unix.rem_euclid(DAY);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for s in ["1970-01-01T00:00:00Z", "2026-12-07T12:00:00Z", "2028-02-29T23:59:59Z"] {
            assert_eq!(format(parse("t", s).unwrap()), s);
        }
        assert_eq!(parse("t", "2026-12-07T12:00:00Z").unwrap(), 1_796_644_800);
    }

    #[test]
    fn rejects_loose_shapes() {
        for s in [
            "2026-12-07 12:00:00Z",
            "2026-12-07T12:00:00+00:00",
            "2026-12-07T12:00:00.5Z",
            "2026-02-30T00:00:00Z",
            "2026-12-07T24:00:00Z",
            "2026-12-07t12:00:00z",
        ] {
            assert!(parse("t", s).is_err(), "{s}");
        }
    }
}
