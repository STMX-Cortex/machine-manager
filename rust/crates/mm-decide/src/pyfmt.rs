// SPDX-License-Identifier: Apache-2.0
//! Python `%` formatting and value rules that the decisions need: `%g`, `%.Nf`, `%d`, `%s` (`str`), `%r` (`repr`),
//! truthiness and the `isinstance(v, (int, float)) and not isinstance(v, bool)` test.

use crate::MmError;
pub use crate::num::PyNum;
use serde_json::{Map, Value};

// The Python helpers live in mm-base (COMMON.md); these names keep the call sites short.
pub use mm_base::py::{fmt_f, fmt_g, repr as py_repr, str_of as py_str, truthy};

pub(crate) fn input_error(what: impl Into<String>) -> MmError {
    MmError::new("E_INPUT", what, "pass the input the function documents")
}

/// A JSON number that is not a bool (`isinstance(v, (int, float)) and not isinstance(v, bool)`), as f64.
pub fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// A number for arithmetic, as Python allows it: an int, a float, or a bool (True is 1).
pub(crate) fn arith(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => number(v),
    }
}

/// `d[k]` used as a number: an error when missing or not a number.
pub(crate) fn need_num(d: &Map<String, Value>, k: &str) -> Result<f64, MmError> {
    d.get(k)
        .and_then(arith)
        .ok_or_else(|| input_error(format!("{k} is missing or not a number")))
}

/// `d.get(k, default)` used as a number: missing -> default; present but not a number -> an error (Python raises).
pub(crate) fn get_num(d: &Map<String, Value>, k: &str, default: f64) -> Result<f64, MmError> {
    match d.get(k) {
        None => Ok(default),
        Some(v) => arith(v).ok_or_else(|| input_error(format!("{k} is not a number"))),
    }
}

/// `d.get(k)` that may be None: missing or null -> None; a number -> Some; another type -> an error.
pub(crate) fn opt_num(d: &Map<String, Value>, k: &str) -> Result<Option<f64>, MmError> {
    match d.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => arith(v)
            .map(Some)
            .ok_or_else(|| input_error(format!("{k} is not a number"))),
    }
}

/// A computed float as a JSON number: inf and nan (which JSON cannot hold) are E_JSON_NUMBER, never null (R2b B9).
pub(crate) fn fnum(x: f64) -> Result<Value, MmError> {
    mm_base::pyjson::float_value(x)
}

/// `d.get(k)` as an exact Python number for arithmetic (a bool is 0 or 1): None when missing, null or not a number.
pub(crate) fn pnum(d: &Map<String, Value>, k: &str) -> Result<Option<PyNum>, MmError> {
    match d.get(k) {
        None => Ok(None),
        Some(v) => PyNum::arith(v),
    }
}

/// `d.get(k, default)` as an exact number: missing -> default; present but not a number -> an error (Python raises).
pub(crate) fn pnum_or(d: &Map<String, Value>, k: &str, default: PyNum) -> Result<PyNum, MmError> {
    match d.get(k) {
        None => Ok(default),
        Some(v) => PyNum::arith(v)?.ok_or_else(|| input_error(format!("{k} is not a number"))),
    }
}

/// `d[k]` as an exact number: an error when missing or not a number.
pub(crate) fn pnum_need(d: &Map<String, Value>, k: &str) -> Result<PyNum, MmError> {
    pnum(d, k)?.ok_or_else(|| input_error(format!("{k} is missing or not a number")))
}

/// `%d` of a number (Python takes `int()` of a float: toward zero), by `mm_base::py::fmt_d`. inf and nan raise in
/// Python: an error here.
pub fn fmt_d(x: f64) -> Result<String, MmError> {
    mm_base::py::fmt_d(x)
        .ok_or_else(|| input_error(format!("cannot format {} as an integer", fmt_g(x))))
}

/// `%d` of a JSON value: an int exactly at any size (`-0` is `0`), a bool as 0 or 1, a float toward zero.
pub(crate) fn fmt_d_value(v: &Value) -> Result<String, MmError> {
    match v {
        Value::Number(n) if mm_base::pyjson::is_int(n) => Ok(mm_base::pyjson::number_text(n)),
        Value::Number(n) => fmt_d(mm_base::pyjson::number_to_f64(n)?),
        Value::Bool(b) => Ok(if *b { "1".into() } else { "0".into() }),
        _ => Err(input_error("%d needs a number")),
    }
}

/// `s[:n]` in code points.
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d_like_python() {
        assert_eq!(fmt_d(2.7).unwrap(), "2");
        assert_eq!(fmt_d(-2.7).unwrap(), "-2");
        assert_eq!(fmt_d(-0.5).unwrap(), "0");
        assert_eq!(fmt_d(1e20).unwrap(), "100000000000000000000");
        assert!(fmt_d(f64::NAN).is_err());
        assert!(fmt_d(f64::INFINITY).is_err());
        let big: Value = serde_json::from_str("123456789012345678901234567890").unwrap();
        assert_eq!(fmt_d_value(&big).unwrap(), "123456789012345678901234567890");
        let neg0: Value = serde_json::from_str("-0").unwrap();
        assert_eq!(fmt_d_value(&neg0).unwrap(), "0");
        assert_eq!(fmt_d_value(&Value::Bool(true)).unwrap(), "1");
    }
}
