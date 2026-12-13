// SPDX-License-Identifier: Apache-2.0
//! Strict bounded JSON input, shared by the exporter, the monitoring server and the fleet readers.
//!
//! The Python readers decode with `object_pairs_hook=unique` (a repeated key is an error) and a `parse_constant`
//! that raises (no `NaN`, `Infinity`, `-Infinity`), then bound the nesting depth. The decoder is
//! `mm_base::pyjson::loads_strict` (C0); this module adds the bounded file read, the byte-encoding detection of
//! `json.loads(bytes)`, the depth bound and the exact number reading.

use std::fmt;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;

use mm_base::pyjson;
use mm_storage::num::Num;
use rustix::fs::{CWD, FileType, Mode, OFlags};
use serde_json::Value;

/// Why a strict decode failed (the Python error class does not reach any output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError(pub String);

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JsonError {}

/// A JSON number as Python reads it: an int (exact, from the number's text, within i128) or a float; None for
/// anything else (bools included). An int beyond i128 is None here, never a rounded float: [`big_int`] holds it
/// exactly, and [`float_of`] gives Python's `float(value)` of any int.
pub fn number(value: &Value) -> Option<Num> {
    let Value::Number(n) = value else { return None };
    if pyjson::is_int(n)
        && let Ok(i) = pyjson::number_text(n).parse::<i128>()
    {
        return Some(Num::Int(i));
    }
    if pyjson::is_int(n) {
        return None; // beyond i128: big_int
    }
    pyjson::number_to_f64(n).ok().map(Num::Float)
}

/// An int beyond i128 that Python's `number()` still accepts (`math.isfinite` raises OverflowError, read as
/// "not a number", only beyond the float range): its exact decimal text (a leading '-' when negative) and its
/// nearest float (`float(int)`, correctly rounded; Python's mixed arithmetic such as `now - t` uses it).
#[derive(Debug, Clone, PartialEq)]
pub struct BigInt {
    /// The exact decimal text, normalized (no leading zeros, no '+').
    pub text: String,
    /// `float(int)`: always finite.
    pub float: f64,
}

/// The [`BigInt`] of an int beyond i128 within the float range; None for anything else (an int within i128 is
/// [`number`]'s; an int beyond the float range is not a Python `number()`).
pub fn big_int(value: &Value) -> Option<BigInt> {
    let Value::Number(n) = value else { return None };
    if !pyjson::is_int(n) {
        return None;
    }
    let text = pyjson::number_text(n);
    if text.parse::<i128>().is_ok() {
        return None;
    }
    let float = text.parse::<f64>().ok().filter(|f| f.is_finite())?;
    Some(BigInt { text, float })
}

/// Python `float(value)` of a `number(value)`: a finite float, or an int of any size within the float range
/// (correctly rounded); None for anything else.
pub fn float_of(value: &Value) -> Option<f64> {
    match number(value) {
        #[allow(clippy::cast_precision_loss)] // Python float(int): round to nearest, ties to even
        Some(Num::Int(i)) => Some(i as f64),
        Some(Num::Float(f)) => f.is_finite().then_some(f),
        None => big_int(value).map(|b| b.float),
    }
}

/// The JSON value of a number, keeping an int exact (never through f64); None for a nonfinite float.
pub fn number_value(n: Num) -> Value {
    match n {
        Num::Int(i) => pyjson::int_value_from_text(&i.to_string()).unwrap_or(Value::Null),
        Num::Float(f) => pyjson::float_value(f).unwrap_or(Value::Null),
    }
}

/// `json.loads(text, object_pairs_hook=unique, parse_constant=raise)` (`mm_base::pyjson::loads_strict`): a repeated
/// key (E_JSON_DUPLICATE), `NaN`/`Infinity` (E_JSON_CONSTANT), a float beyond the float range (E_JSON_NUMBER) and a
/// lone surrogate escape (E_JSON_UNICODE, a port restriction) are errors. The callers map every code to their own
/// Python text (they all end in one generic refusal).
pub fn loads_strict(text: &str) -> Result<Value, JsonError> {
    pyjson::loads_strict(text).map_err(|e| JsonError(e.code))
}

/// The text of `json.loads(raw_bytes)`: Python detects UTF-8 (a leading BOM is dropped), UTF-16 and UTF-32 from the
/// first bytes (`json.detect_encoding`).
pub fn bytes_text(raw: &[u8]) -> Option<String> {
    let b = |i: usize| raw.get(i).copied();
    if raw.starts_with(&[0xef, 0xbb, 0xbf]) {
        return String::from_utf8(raw.get(3..)?.to_vec()).ok();
    }
    if raw.starts_with(&[0xff, 0xfe, 0, 0]) || raw.starts_with(&[0, 0, 0xfe, 0xff]) {
        let le = b(0) == Some(0xff);
        return utf32(raw.get(4..)?, le);
    }
    if raw.starts_with(&[0xff, 0xfe]) || raw.starts_with(&[0xfe, 0xff]) {
        let le = b(0) == Some(0xff);
        return utf16(raw.get(2..)?, le);
    }
    if raw.len() >= 4 {
        match (b(0), b(1), b(2), b(3)) {
            (Some(0), Some(0), _, _) => return utf32(raw, false),
            (Some(0), _, _, _) => return utf16(raw, false),
            (_, Some(0), Some(0), Some(0)) => return utf32(raw, true),
            (_, Some(0), _, _) => return utf16(raw, true),
            _ => {}
        }
    } else if raw.len() == 2 {
        match (b(0), b(1)) {
            (Some(0), _) => return utf16(raw, false),
            (_, Some(0)) => return utf16(raw, true),
            _ => {}
        }
    }
    String::from_utf8(raw.to_vec()).ok()
}

fn utf16(raw: &[u8], le: bool) -> Option<String> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| {
            if le {
                u16::from_le_bytes(*c)
            } else {
                u16::from_be_bytes(*c)
            }
        })
        .collect();
    String::from_utf16(&units).ok()
}

fn utf32(raw: &[u8], le: bool) -> Option<String> {
    if !raw.len().is_multiple_of(4) {
        return None;
    }
    raw.as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            char::from_u32(if le {
                u32::from_le_bytes(*c)
            } else {
                u32::from_be_bytes(*c)
            })
        })
        .collect()
}

/// True when no list or dict lies `max` or more levels deep (the outer value is level 0).
pub fn depth_ok(value: &Value, max: usize) -> bool {
    let mut stack = vec![(value, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        match node {
            Value::Array(a) => {
                if depth >= max {
                    return false;
                }
                stack.extend(a.iter().map(|x| (x, depth.saturating_add(1))));
            }
            Value::Object(m) => {
                if depth >= max {
                    return false;
                }
                stack.extend(m.values().map(|x| (x, depth.saturating_add(1))));
            }
            _ => {}
        }
    }
    true
}

/// `os.open(path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW[, dir_fd])`, a regular file only, then `read(limit + 1)`.
/// `Ok(None)`: not a regular file. The caller compares the length with its limit.
pub fn read_regular(
    path: &Path,
    limit: usize,
    dir: Option<&OwnedFd>,
) -> std::io::Result<Option<Vec<u8>>> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match dir {
        Some(d) => rustix::fs::openat(d.as_fd(), path, flags, Mode::empty())?,
        None => rustix::fs::openat(CWD, path, flags, Mode::empty())?,
    };
    let st = rustix::fs::fstat(&fd)?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Ok(None);
    }
    let mut out = Vec::new();
    let mut file = std::fs::File::from(fd);
    file.by_ref()
        .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut out)?;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_refuses_duplicates_and_constants() {
        assert!(loads_strict(r#"{"a": 1, "a": 2}"#).is_err());
        assert!(loads_strict(r#"{"a": {"b": 1, "b": 1}}"#).is_err());
        assert!(loads_strict("NaN").is_err());
        assert!(loads_strict("[Infinity]").is_err());
        assert!(loads_strict("[-Infinity]").is_err());
        assert!(loads_strict("1e400").is_err());
        assert!(loads_strict("\u{feff}{}").is_err());
        let code = |t: &str| loads_strict(t).err().map(|e| e.0);
        assert_eq!(
            code(r#"{"a": 1, "a": 2}"#).as_deref(),
            Some("E_JSON_DUPLICATE")
        );
        assert_eq!(code("[NaN]").as_deref(), Some("E_JSON_CONSTANT"));
        assert_eq!(code("[1e400]").as_deref(), Some("E_JSON_NUMBER"));
        assert_eq!(code(r#"["\ud800"]"#).as_deref(), Some("E_JSON_UNICODE"));
        assert_eq!(
            loads_strict(r#" {"a": [1, 2.0, "x", null, true]} "#).ok(),
            Some(serde_json::json!({"a": [1, 2.0, "x", null, true]}))
        );
        let v = loads_strict(r#"{"z": 1, "a": 2}"#).ok();
        let keys: Vec<String> = v
            .and_then(|v| v.as_object().map(|m| m.keys().cloned().collect()))
            .unwrap_or_default();
        assert_eq!(keys, vec!["z", "a"]);
    }

    #[test]
    fn detect_encoding() {
        assert_eq!(bytes_text(b"\xef\xbb\xbf{}").as_deref(), Some("{}"));
        assert_eq!(bytes_text(b"{\x00}\x00").as_deref(), Some("{}"));
        assert_eq!(bytes_text(b"\x00{\x00}").as_deref(), Some("{}"));
        assert_eq!(bytes_text(b"1").as_deref(), Some("1"));
        assert_eq!(bytes_text(b"\xff"), None);
    }

    #[test]
    fn numbers_stay_exact() {
        let v = loads_strict("[18446744073709551615000, 1, 1.0, -3]").unwrap_or_default();
        let nums: Vec<Option<Num>> = v
            .as_array()
            .map(|a| a.iter().map(number).collect())
            .unwrap_or_default();
        assert_eq!(
            nums,
            vec![
                Some(Num::Int(18_446_744_073_709_551_615_000)),
                Some(Num::Int(1)),
                Some(Num::Float(1.0)),
                Some(Num::Int(-3))
            ]
        );
        assert_eq!(number(&Value::Bool(true)), None);
        assert_eq!(number_value(Num::Int(7)).to_string(), "7");
        assert_eq!(
            number_value(Num::Int(18_446_744_073_709_551_615_000)).to_string(),
            "18446744073709551615000"
        );
    }

    #[test]
    fn depth() {
        let v = serde_json::json!([[[1]]]);
        assert!(depth_ok(&v, 3));
        assert!(!depth_ok(&v, 2));
        assert!(depth_ok(&serde_json::json!(1), 0));
    }
}
