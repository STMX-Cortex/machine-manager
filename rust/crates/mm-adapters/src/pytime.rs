// SPDX-License-Identifier: Apache-2.0
//! The Python time functions the adapters use: `time.gmtime`, `time.mktime` (local, tm_isdst -1, fields
//! normalized as C mktime does), `time.strptime(t, "%Y-%m-%dT%H:%M:%S")`, `calendar.timegm`,
//! `calendar.monthrange` and `datetime.fromisoformat(t).timestamp()`.

// Calendar arithmetic on bounded fields: years within +-9000 (mktime checks), times within 1e15 s (gmtime
// checks), four-digit ISO fields; no product here comes near the i64 range.
#![allow(clippy::arithmetic_side_effects)]

use jiff::Timestamp;
use jiff::tz::TimeZone;
use mm_base::py;

/// Days since 1970-01-01 of a proleptic Gregorian date (month 1..12).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month, day) of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `time.gmtime(t)` as (year, month, day, hour, minute, second); None for a time Python cannot convert.
pub fn gmtime(t: f64) -> Option<(i64, i64, i64, i64, i64, i64)> {
    if !t.is_finite() || t.abs() > 1e15 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let secs = t.floor() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    Some((y, m, d, rem / 3600, rem % 3600 / 60, rem % 60))
}

/// `time.strftime("%Y-%m", time.gmtime(t))`.
pub fn gm_year_month(t: f64) -> Option<String> {
    let (y, m, ..) = gmtime(t)?;
    Some(format!("{y:04}-{m:02}"))
}

pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// `calendar.monthrange(y, m)[1]`.
pub fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `calendar.timegm` of (y, m, d, H, M, S) (fields in range).
pub fn timegm(y: i64, m: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 {
    days_from_civil(y, m, d) * 86_400 + h * 3600 + mi * 60 + s
}

/// `time.mktime((y, mon, d, h, mi, s, 0, 0, -1))`: local time, out-of-range fields normalized; None where Python
/// raises (OverflowError, ValueError).
pub fn mktime(y: i64, mon: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<f64> {
    let months = y.checked_mul(12)?.checked_add(mon.checked_sub(1)?)?;
    let (ny, nm) = (months.div_euclid(12), months.rem_euclid(12) + 1);
    if !(-9000..=9000).contains(&ny) {
        return None;
    }
    let naive = days_from_civil(ny, nm, 1)
        .checked_add(d.checked_sub(1)?)?
        .checked_mul(86_400)?
        .checked_add(h.checked_mul(3600)?)?
        .checked_add(mi.checked_mul(60)?)?
        .checked_add(s)?;
    let civil = Timestamp::from_second(naive)
        .ok()?
        .to_zoned(TimeZone::UTC)
        .datetime();
    let z = civil.to_zoned(TimeZone::system()).ok()?;
    #[allow(clippy::cast_precision_loss)]
    Some(z.timestamp().as_second() as f64)
}

/// One character class of an `_strptime` field pattern.
#[derive(Clone, Copy)]
enum Class {
    /// one of these ASCII characters
    A(&'static str),
    /// `\d`: a Unicode decimal digit
    D,
    /// a space (part of `%d`'s ` [1-9]`; it adds no digit)
    Sp,
}

use Class::{A, D, Sp};

/// `_strptime`'s field patterns, alternatives in order.
const YEAR: &[&[Class]] = &[&[D, D, D, D]];
const MONTH: &[&[Class]] = &[
    &[A("1"), A("012")],
    &[A("0"), A("123456789")],
    &[A("123456789")],
];
const DAY: &[&[Class]] = &[
    &[A("3"), A("01")],
    &[A("12"), D],
    &[A("0"), A("123456789")],
    &[A("123456789")],
    &[Sp, A("123456789")],
];
const HOUR: &[&[Class]] = &[&[A("2"), A("0123")], &[A("01"), D], &[D]];
const MINUTE: &[&[Class]] = &[&[A("012345"), D], &[D]];
const SECOND: &[&[Class]] = &[&[A("6"), A("01")], &[A("012345"), D], &[D]];

/// The first alternative that matches at chars[*i..]: its value (Python int() of its digits).
fn field(chars: &[char], i: &mut usize, alts: &[&[Class]]) -> Option<i64> {
    'alt: for alt in alts {
        let mut digits = String::new();
        for (k, class) in alt.iter().enumerate() {
            let Some(&c) = i.checked_add(k).and_then(|at| chars.get(at)) else {
                continue 'alt;
            };
            let ok = match class {
                A(set) => set.contains(c),
                D => py::is_decimal(c),
                Sp => c == ' ',
            };
            if !ok {
                continue 'alt;
            }
            if !matches!(class, Sp) {
                digits.push(c);
            }
        }
        *i = i.checked_add(alt.len())?;
        return py::parse_int(&digits);
    }
    None
}

fn literal(chars: &[char], i: &mut usize, want: &[char]) -> Option<()> {
    let c = chars.get(*i)?;
    want.contains(c).then(|| *i = i.saturating_add(1))
}

/// `time.strptime(text, "%Y-%m-%dT%H:%M:%S")` -> (y, m, d, H, M, S); None where Python raises ValueError.
/// The fields follow `_strptime`'s patterns (one-digit forms, Unicode digits where it uses `\d`, a space before a
/// one-digit day, `T` in either case); the whole text must match; the date must exist; seconds may be 60 or 61.
pub fn strptime_iso(text: &str) -> Option<(i64, i64, i64, i64, i64, i64)> {
    let c: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    let y = field(&c, &mut i, YEAR)?;
    literal(&c, &mut i, &['-'])?;
    let m = field(&c, &mut i, MONTH)?;
    literal(&c, &mut i, &['-'])?;
    let d = field(&c, &mut i, DAY)?;
    literal(&c, &mut i, &['T', 't'])?;
    let h = field(&c, &mut i, HOUR)?;
    literal(&c, &mut i, &[':'])?;
    let mi = field(&c, &mut i, MINUTE)?;
    literal(&c, &mut i, &[':'])?;
    let s = field(&c, &mut i, SECOND)?;
    if i != c.len() || y < 1 || d > days_in_month(y, m) {
        return None;
    }
    Some((y, m, d, h, mi, s))
}

/// `calendar.timegm(time.strptime(ts[:19], "%Y-%m-%dT%H:%M:%S"))` (Python's `_utc_epoch`).
pub fn utc_epoch(ts: &str) -> Option<i64> {
    let (y, m, d, h, mi, s) = strptime_iso(py::slice(ts, None, Some(19)))?;
    Some(timegm(y, m, d, h, mi, s))
}

/// `datetime.fromisoformat(text).timestamp()`; Err is the ValueError text.
pub fn fromisoformat(text: &str) -> Result<f64, String> {
    let invalid = || format!("Invalid isoformat string: {}", py::repr_str(text));
    let c: Vec<char> = text.chars().collect();
    if c.len() < 7 {
        return Err(invalid());
    }
    let mut i = iso_separator(&c).ok_or_else(invalid)?;
    let (y, m, d) = match iso_date(c.get(..i.min(c.len())).unwrap_or(&[])) {
        Some(IsoDate::Ymd(y, m, d)) => (y, m, d),
        Some(IsoDate::Week(y, w, wd)) => iso_week_date(y, w, wd).ok_or_else(invalid)?,
        None => return Err(invalid()),
    };
    if !(1..=9999).contains(&y) {
        return Err(format!("year must be in 1..9999, not {y}"));
    }
    if !(1..=12).contains(&m) {
        return Err(format!("month must be in 1..12, not {m}"));
    }
    if d < 1 || d > days_in_month(y, m) {
        return Err(format!(
            "day {d} must be in range 1..{} for month {m} in year {y}",
            days_in_month(y, m)
        ));
    }
    let (mut hh, mut mm, mut ss, mut us) = (0i64, 0i64, 0i64, 0i64);
    let mut offset: Option<(i64, i64)> = None;
    if i < c.len() {
        i += 1; // any one separator
        let rest: String = c.get(i..).unwrap_or(&[]).iter().collect();
        let (time_part, tz_part) = match rest.find(['+', '-', 'Z']) {
            Some(at) => (rest.get(..at).unwrap_or(""), rest.get(at..).unwrap_or("")),
            None => (rest.as_str(), ""),
        };
        let (h, mi, s, u) = parse_time(time_part).ok_or_else(invalid)?;
        (hh, mm, ss, us) = (h, mi, s, u);
        if !tz_part.is_empty() {
            offset = Some(parse_offset(tz_part).ok_or_else(invalid)?);
        }
    }
    let mut days = days_from_civil(y, m, d);
    if hh == 24 {
        if mm != 0 || ss != 0 || us != 0 {
            return Err("minute, second, and microsecond must be 0 when hour is 24".to_string());
        }
        hh = 0;
        days += 1;
    }
    if hh > 23 || mm > 59 || ss > 59 {
        return Err(invalid());
    }
    let wall = days * 86_400 + hh * 3600 + mm * 60 + ss;
    #[allow(clippy::cast_precision_loss)]
    let frac = us as f64 / 1e6;
    #[allow(clippy::cast_precision_loss)]
    match offset {
        // Python keeps the offset's signed microseconds; an aware timestamp is timedelta.total_seconds(): the whole
        // microseconds divided by 10**6, correctly rounded (here through the exact decimal text)
        Some((off, off_us)) => {
            let total = i128::from(wall - off) * 1_000_000 + i128::from(us - off_us);
            let sign = if total < 0 { "-" } else { "" };
            let a = total.unsigned_abs();
            format!("{sign}{}.{:06}", a / 1_000_000, a % 1_000_000)
                .parse::<f64>()
                .map_err(|_| invalid())
        }
        None => {
            let (y2, m2, d2) = civil_from_days(days);
            let t = mktime(y2, m2, d2, hh, mm, ss).ok_or_else(invalid)?;
            Ok(t + frac)
        }
    }
}

/// `_find_isoformat_datetime_separator(dtstr)` (CPython 3.14, len >= 7): where the date ends; None where it raises.
fn iso_separator(c: &[char]) -> Option<usize> {
    let n = c.len();
    if n == 7 {
        return Some(7);
    }
    let at = |k: usize| c.get(k).copied();
    let digit = |k: usize| at(k).is_some_and(|x| x.is_ascii_digit());
    if at(4) == Some('-') {
        if at(5) != Some('W') {
            return Some(10); // YYYY-MM-DD
        }
        if n > 8 && at(8) == Some('-') {
            if n == 9 {
                return None;
            }
            if n > 10 && digit(10) {
                return Some(8); // YYYY-Www-##: the separator is the hyphen at 8
            }
            return Some(10); // YYYY-Www-D
        }
        return Some(8); // YYYY-Www
    }
    if at(4) == Some('W') {
        // YYYYWww (7) or YYYYWwwd (8)
        let mut idx = 7;
        while idx < n && digit(idx) {
            idx += 1;
        }
        if idx < 9 {
            return Some(idx);
        }
        return Some(if idx % 2 == 0 { 7 } else { 8 });
    }
    Some(8) // YYYYMMDD
}

/// A parsed date part: a calendar date, or an ISO week date (year, week, weekday).
enum IsoDate {
    Ymd(i64, i64, i64),
    Week(i64, i64, i64),
}

/// `parse_isoformat_date` (CPython 3.14's C code) on the date part; None for an invalid string.
fn iso_date(d: &[char]) -> Option<IsoDate> {
    let mut p = 0usize;
    let digits = |p: &mut usize, n: usize| -> Option<i64> {
        let s = d.get(*p..p.checked_add(n)?)?;
        if !s.iter().all(char::is_ascii_digit) {
            return None;
        }
        *p += n;
        s.iter().collect::<String>().parse().ok()
    };
    let year = digits(&mut p, 4)?;
    let sep = d.get(p) == Some(&'-');
    if sep {
        p += 1;
    }
    if d.get(p) == Some(&'W') {
        p += 1;
        let week = digits(&mut p, 2)?;
        let mut wd = 1;
        if p < d.len() {
            if sep {
                if d.get(p) != Some(&'-') {
                    return None;
                }
                p += 1;
            }
            wd = digits(&mut p, 1)?;
        }
        return Some(IsoDate::Week(year, week, wd));
    }
    let month = digits(&mut p, 2)?;
    if sep {
        if d.get(p) != Some(&'-') {
            return None;
        }
        p += 1;
    }
    let day = digits(&mut p, 2)?;
    Some(IsoDate::Ymd(year, month, day))
}

/// `iso_to_ymd` (CPython): the calendar date of an ISO week date; None where it fails (an invalid string). The
/// result can be in year 10000 (the caller's range check).
fn iso_week_date(y: i64, w: i64, wd: i64) -> Option<(i64, i64, i64)> {
    if !(1..=9999).contains(&y) {
        return None;
    }
    let jan1 = days_from_civil(y, 1, 1);
    // Monday = 0 (1970-01-01 was a Thursday)
    let jan1_wd = (jan1 + 3).rem_euclid(7);
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    if !(1..53).contains(&w) {
        // a 53rd week where 1 January is a Thursday, or a Wednesday in a leap year
        let long = jan1_wd == 3 || (jan1_wd == 2 && leap);
        if !(w == 53 && long) {
            return None;
        }
    }
    if !(1..8).contains(&wd) {
        return None;
    }
    let mut monday = jan1 - jan1_wd;
    if jan1_wd > 3 {
        monday += 7;
    }
    Some(civil_from_days(monday + (w - 1) * 7 + wd - 1))
}

fn parse_time(t: &str) -> Option<(i64, i64, i64, i64)> {
    let (main, frac) = match t.find(['.', ',']) {
        Some(at) => (t.get(..at)?, Some(t.get(at + 1..)?)),
        None => (t, None),
    };
    let digits: String = main.chars().filter(|c| *c != ':').collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) || !matches!(digits.len(), 2 | 4 | 6) {
        return None;
    }
    let extended = main.contains(':');
    if extended {
        let parts: Vec<&str> = main.split(':').collect();
        if parts.iter().any(|p| p.len() != 2) {
            return None;
        }
    }
    let field = |a: usize| digits.get(a..a + 2).and_then(|x| x.parse::<i64>().ok());
    let h = field(0)?;
    let mi = if digits.len() >= 4 { field(2)? } else { 0 };
    let s = if digits.len() >= 6 { field(4)? } else { 0 };
    let us = match frac {
        None => 0,
        Some(f) => {
            if digits.len() != 6 || f.is_empty() || !f.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let six: String = f.chars().chain(std::iter::repeat('0')).take(6).collect();
            six.parse().ok()?
        }
    };
    Some((h, mi, s, us))
}

/// A UTC offset as (whole seconds, microseconds), both with the offset's sign.
fn parse_offset(t: &str) -> Option<(i64, i64)> {
    if t == "Z" {
        return Some((0, 0));
    }
    let sign = match t.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let (h, mi, s, us) = parse_time(t.get(1..)?)?;
    if h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some((sign * (h * 3600 + mi * 60 + s), sign * us))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_as_python() {
        // values from python3 datetime.fromisoformat(...).timestamp()
        assert_eq!(
            fromisoformat("2026-10-01T00:00:00+00:00"),
            Ok(1_790_812_800.0)
        );
        assert_eq!(fromisoformat("20261001T000000+00:00"), Ok(1_790_812_800.0));
        assert_eq!(fromisoformat("2026-10-01T00+00:00"), Ok(1_790_812_800.0));
        assert_eq!(
            fromisoformat("2026-10-01X00:00:00+00:00"),
            Ok(1_790_812_800.0)
        );
        assert_eq!(
            fromisoformat("2026-10-01T24:00:00+00:00"),
            Ok(1_790_899_200.0)
        );
        assert_eq!(
            fromisoformat("2026-10-01T00:00:00+0530"),
            Ok(1_790_793_000.0)
        );
        assert_eq!(
            fromisoformat("2026-10-01T00:00:00.5+00:00"),
            Ok(1_790_812_800.5)
        );
        assert_eq!(
            fromisoformat("2026-10-01T00:00:00-01:30:15"),
            Ok(1_790_818_215.0)
        );
        assert_eq!(fromisoformat("2026-10-01T00:00:00+00"), Ok(1_790_812_800.0));
        assert_eq!(
            fromisoformat("None"),
            Err("Invalid isoformat string: 'None'".into())
        );
        assert_eq!(
            fromisoformat("2026-02-30T00:00:00+00:00"),
            Err("day 30 must be in range 1..28 for month 2 in year 2026".into())
        );
        assert!(fromisoformat("2026-10-01T00:00:00 ").is_err());
        // Python 3.14's range texts
        assert_eq!(
            fromisoformat("0000-01-01"),
            Err("year must be in 1..9999, not 0".into())
        );
        assert_eq!(
            fromisoformat("2026-13-01"),
            Err("month must be in 1..12, not 13".into())
        );
    }

    #[test]
    fn iso_week_dates_as_python() {
        // R3b CHANGE verdict: Python 3.11+ accepts ISO week dates (values from Python 3.14)
        let ok = [
            ("2026-W45-5T10:00:00+00:00", 1_793_959_200.0),
            ("2026W455T10:00:00+00:00", 1_793_959_200.0),
            ("2026-W45T10:00:00+00:00", 1_793_613_600.0),
            ("2026-W53-1T00:00:00+00:00", 1_798_416_000.0),
            ("2004-W53-6T00:00:00+00:00", 1_104_537_600.0),
        ];
        for (t, want) in ok {
            assert_eq!(fromisoformat(t), Ok(want), "{t}");
        }
        // naive week dates are the local calendar dates
        for (w, c) in [
            ("2026-W45-5", "2026-11-06"),
            ("2026W455", "2026-11-06"),
            ("2026-W45", "2026-11-02"),
            ("2026W45", "2026-11-02"),
            ("2020-W53-7", "2021-01-03"),
            ("2026-W45-5 10", "2026-11-06T10"),
            ("2026W455T10", "2026-11-06T10"),
            ("2026-W45-5-10", "2026-11-06T10"),
        ] {
            assert_eq!(fromisoformat(w), fromisoformat(c), "{w}");
            assert!(fromisoformat(w).is_ok(), "{w}");
        }
        for t in [
            "2026-W00-1",
            "2026-W45-0",
            "2026-W45-8",
            "2026-W455",
            "2026W45-5",
            "2026-10",
            "0000-W01-1",
            "2026-W4",
            "2026-W45-",
            "2026-W45-5x",
            "2026-W45-5T",
            "2027-W53-1",
        ] {
            assert_eq!(
                fromisoformat(t),
                Err(format!("Invalid isoformat string: '{t}'")),
                "{t}"
            );
        }
        assert_eq!(
            fromisoformat("9999-W52-6"),
            Err("year must be in 1..9999, not 10000".into())
        );
    }

    #[test]
    fn fractional_offsets_are_kept() {
        // R3b CHANGE verdict: the signed fractional offset (values from Python 3.14)
        assert_eq!(
            fromisoformat("2026-11-01T00:00:00+00:00:01.500000"),
            Ok(1_793_491_198.5)
        );
        assert_eq!(
            fromisoformat("2026-11-01T00:00:00-00:00:01.5"),
            Ok(1_793_491_201.5)
        );
        assert_eq!(
            fromisoformat("2026-11-01T00:00:00+000001.25"),
            Ok(1_793_491_198.75)
        );
    }

    #[test]
    fn strptime_fields() {
        assert_eq!(
            strptime_iso("2026-10-01T02:03:04"),
            Some((2026, 10, 1, 2, 3, 4))
        );
        assert_eq!(strptime_iso("2026-1-5T1:2:3"), Some((2026, 1, 5, 1, 2, 3)));
        assert_eq!(
            strptime_iso("2026-10- 1t00:00:00"),
            Some((2026, 10, 1, 0, 0, 0))
        );
        assert_eq!(strptime_iso("2026-02-30T00:00:00"), None);
        assert_eq!(strptime_iso("2026-10-01T00:00:00x"), None);
        assert_eq!(
            strptime_iso("2026-10-01T23:59:60"),
            Some((2026, 10, 1, 23, 59, 60))
        );
        assert_eq!(utc_epoch("2026-10-01T00:00:00.123Z"), Some(1_790_812_800));
        assert_eq!(gm_year_month(1_790_812_800.0).as_deref(), Some("2026-10"));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }
}
