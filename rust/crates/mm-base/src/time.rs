// SPDX-License-Identifier: Apache-2.0
//! Time as the Python reads and writes it: `time.time()` and `mmcore.now_local`.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::MmError;

/// `time.time()`: Unix seconds as a float, plus the test clock offset ([`test_offset_s`]).
pub fn now() -> f64 {
    let wall = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    };
    wall + test_offset_s()
}

/// The test-only clock hook: env `MM_TEST_TIME_OFFSET_S`, a finite float of seconds added to the wall clock (the
/// Python tests move `time.time()` forward the same way). Any other value, or no value: 0.
pub fn test_offset_s() -> f64 {
    static OFFSET: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::env::var("MM_TEST_TIME_OFFSET_S")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|x| x.is_finite())
            .unwrap_or(0.0)
    })
}

fn time_error(what: &str) -> MmError {
    MmError::new(
        "E_TIME",
        what,
        "give a Unix time in seconds within the supported range",
    )
}

/// `mmcore.now_local(t)` with Python's errors: `%Y-%m-%d %H:%M:%S` in local time (TZ), of t or now; the seconds
/// floored as `time.localtime` does. E_TIME `Invalid value NaN (not a number)` and `timestamp out of range for
/// platform time_t` where Python raises them; E_TIME for a time outside the years -9999..9999, which Python
/// formats but this port does not (a documented restriction, PORT.md). Never a substitute date.
pub fn now_local_checked(t: Option<f64>) -> Result<String, MmError> {
    let t = t.unwrap_or_else(now);
    if t.is_nan() {
        return Err(time_error("Invalid value NaN (not a number)"));
    }
    let secs = t.floor();
    // time_t is 64 bits: Python's own range check
    if !(-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&secs) {
        return Err(time_error("timestamp out of range for platform time_t"));
    }
    #[allow(clippy::cast_possible_truncation)]
    let ts = Timestamp::from_second(secs as i64)
        .map_err(|_| time_error("timestamp outside the years -9999..9999 that the port formats"))?;
    Ok(ts
        .to_zoned(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string())
}

/// `mmcore.now_local(t)`. Precondition: t is None or a finite time in the years -9999..9999 (every time the tool
/// takes from its own clock). For any other t it gives the text of [`now_local_checked`]'s error (an `E_TIME ...`
/// line), never a valid-looking date; a caller with a time from outside uses `now_local_checked`.
pub fn now_local(t: Option<f64>) -> String {
    match now_local_checked(t) {
        Ok(s) => s,
        Err(e) => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert!(now() > 1.7e9);
        let s = now_local(Some(1_700_000_000.9));
        assert_eq!(s.len(), 19);
        assert_eq!(
            now_local(Some(1_700_000_000.9)),
            now_local(Some(1_700_000_000.0))
        );
        assert_eq!(now_local_checked(None).unwrap().len(), 19);
    }

    #[test]
    fn bad_times_are_errors() {
        assert_eq!(
            now_local_checked(Some(f64::NAN)).unwrap_err().what,
            "Invalid value NaN (not a number)"
        );
        for t in [f64::INFINITY, f64::NEG_INFINITY, 1e300] {
            assert_eq!(
                now_local_checked(Some(t)).unwrap_err().what,
                "timestamp out of range for platform time_t"
            );
        }
        assert_eq!(
            now_local_checked(Some(253_402_300_800.0)).unwrap_err().code,
            "E_TIME"
        );
        let shown = now_local(Some(f64::NAN));
        assert!(
            shown.starts_with("E_TIME ") && !shown.contains("1970"),
            "{shown}"
        );
    }
}
