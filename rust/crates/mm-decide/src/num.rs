// SPDX-License-Identifier: Apache-2.0
//! A Python number as the decisions use it: an exact int or a float, with Python's arithmetic and comparisons.
//!
//! Python ints are exact at any size; an int op int stays an exact int, an int op float converts the int to the
//! nearest float first, and an int compares with a float by their exact values. A JSON int (serde_json
//! arbitrary_precision) keeps its exact text, so nothing here goes through f64 unless Python itself would.
//!
//! STOPGAP (COMMON.md 12:27, item 6): the int is an `i128`; an int outside it is `E_RANGE` (never a rounded or
//! clamped value). Exact ints of any size belong in mm-base; this type moves there when mm-base has one.

use crate::MmError;
use mm_base::pyjson;
use serde_json::{Number, Value};
use std::cmp::Ordering;

/// An int (exact) or a float.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PyNum {
    Int(i128),
    Float(f64),
}

fn range_error(what: impl Into<String>) -> MmError {
    MmError::new(
        "E_RANGE",
        what,
        "use a whole number inside the 128-bit range",
    )
}

impl From<f64> for PyNum {
    fn from(f: f64) -> PyNum {
        PyNum::Float(f)
    }
}

impl From<i64> for PyNum {
    fn from(i: i64) -> PyNum {
        PyNum::Int(i128::from(i))
    }
}

impl PyNum {
    /// A JSON number (int kind by its text, any size up to the i128 stopgap; a float as its f64).
    pub fn from_number(n: &Number) -> Result<PyNum, MmError> {
        if pyjson::is_int(n) {
            let t = n.as_str();
            t.parse::<i128>().map(PyNum::Int).map_err(|_| {
                range_error(format!("{t} is outside the exact int range of this port"))
            })
        } else {
            pyjson::number_to_f64(n).map(PyNum::Float)
        }
    }

    /// `isinstance(v, (int, float)) and not isinstance(v, bool)`: Some for a JSON number, None for anything else.
    pub fn of(v: &Value) -> Result<Option<PyNum>, MmError> {
        match v {
            Value::Number(n) => PyNum::from_number(n).map(Some),
            _ => Ok(None),
        }
    }

    /// A value Python's arithmetic accepts: a number or a bool (True is 1).
    pub fn arith(v: &Value) -> Result<Option<PyNum>, MmError> {
        match v {
            Value::Bool(b) => Ok(Some(PyNum::Int(i128::from(*b)))),
            _ => PyNum::of(v),
        }
    }

    /// Python `float(x)`.
    pub fn to_f64(self) -> f64 {
        match self {
            // an i128 is far inside the float range; `as` rounds to the nearest float, ties to even, as Python
            PyNum::Int(i) => i as f64,
            PyNum::Float(f) => f,
        }
    }

    pub fn is_int(self) -> bool {
        matches!(self, PyNum::Int(_))
    }

    /// The JSON value, kind kept. A float that JSON cannot hold (inf, nan) is E_JSON_NUMBER, never null.
    pub fn to_value(self) -> Result<Value, MmError> {
        match self {
            PyNum::Int(i) => pyjson::int_value_from_text(&i.to_string()),
            PyNum::Float(f) => pyjson::float_value(f),
        }
    }

    /// Python `bool(x)`.
    pub fn truthy(self) -> bool {
        match self {
            PyNum::Int(i) => i != 0,
            PyNum::Float(f) => f != 0.0,
        }
    }

    fn int_op(
        self,
        o: PyNum,
        exact: fn(i128, i128) -> Option<i128>,
        float: fn(f64, f64) -> f64,
        what: &str,
    ) -> Result<PyNum, MmError> {
        match (self, o) {
            (PyNum::Int(a), PyNum::Int(b)) => exact(a, b).map(PyNum::Int).ok_or_else(|| {
                range_error(format!(
                    "{a} {what} {b} is outside the exact int range of this port"
                ))
            }),
            _ => Ok(PyNum::Float(float(self.to_f64(), o.to_f64()))),
        }
    }

    /// `self + o` (Python).
    pub fn plus(self, o: PyNum) -> Result<PyNum, MmError> {
        self.int_op(o, i128::checked_add, |a, b| a + b, "+")
    }

    /// `self - o`.
    pub fn minus(self, o: PyNum) -> Result<PyNum, MmError> {
        self.int_op(o, i128::checked_sub, |a, b| a - b, "-")
    }

    /// `self * o`.
    pub fn times(self, o: PyNum) -> Result<PyNum, MmError> {
        self.int_op(o, i128::checked_mul, |a, b| a * b, "*")
    }

    /// Python's comparison: exact between an int and a float; None when a nan takes part (every comparison false).
    pub fn py_cmp(self, o: PyNum) -> Option<Ordering> {
        match (self, o) {
            (PyNum::Int(a), PyNum::Int(b)) => Some(a.cmp(&b)),
            (PyNum::Float(a), PyNum::Float(b)) => a.partial_cmp(&b),
            (PyNum::Int(a), PyNum::Float(b)) => int_float_cmp(a, b),
            (PyNum::Float(a), PyNum::Int(b)) => int_float_cmp(b, a).map(Ordering::reverse),
        }
    }

    pub fn lt(self, o: PyNum) -> bool {
        self.py_cmp(o) == Some(Ordering::Less)
    }
    pub fn le(self, o: PyNum) -> bool {
        matches!(self.py_cmp(o), Some(Ordering::Less | Ordering::Equal))
    }
    pub fn gt(self, o: PyNum) -> bool {
        self.py_cmp(o) == Some(Ordering::Greater)
    }
    pub fn ge(self, o: PyNum) -> bool {
        matches!(self.py_cmp(o), Some(Ordering::Greater | Ordering::Equal))
    }
    /// Python `==` between two numbers.
    pub fn same(self, o: PyNum) -> bool {
        self.py_cmp(o) == Some(Ordering::Equal)
    }

    /// `"%d" % x`: an int exactly; a float toward zero (inf and nan raise in Python: an error here).
    pub fn fmt_d(self) -> Result<String, MmError> {
        match self {
            PyNum::Int(i) => Ok(i.to_string()),
            PyNum::Float(f) => crate::pyfmt::fmt_d(f),
        }
    }

    /// `"%g" % x` (an int goes through `float()`, as in Python).
    pub fn fmt_g(self) -> String {
        mm_base::py::fmt_g(self.to_f64())
    }

    /// `"%.<p>f" % x`.
    pub fn fmt_f(self, p: usize) -> String {
        mm_base::py::fmt_f(self.to_f64(), p)
    }
}

/// An int against a float, exactly (Python's `int < float` does not round the int).
fn int_float_cmp(a: i128, b: f64) -> Option<Ordering> {
    if b.is_nan() {
        return None;
    }
    if b.is_infinite() {
        return Some(if b > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let fl = b.floor();
    // 2^127 as f64 is exact; a floor outside the i128 range decides by its sign
    if fl >= 1.7014118346046923e38 {
        return Some(Ordering::Less);
    }
    if fl < -1.7014118346046923e38 {
        return Some(Ordering::Greater);
    }
    let fi = fl as i128;
    Some(match a.cmp(&fi) {
        Ordering::Equal if fl == b => Ordering::Equal,
        Ordering::Equal => Ordering::Less, // a == floor(b) < b
        o => o,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn n(v: Value) -> PyNum {
        PyNum::of(&v).unwrap().unwrap()
    }

    #[test]
    fn ints_stay_exact() {
        let a = n(json!(9007199254740993_i64));
        let b = n(json!(9007199254740992_i64));
        assert!(a.gt(b));
        assert_eq!(a.minus(b).unwrap(), PyNum::Int(1));
        assert_eq!(
            n(json!(9223372036854775807_i64))
                .plus(PyNum::Int(1))
                .unwrap()
                .to_value()
                .unwrap()
                .to_string(),
            "9223372036854775808"
        );
        let big: Value = serde_json::from_str("100000000000000000000").unwrap();
        assert_eq!(
            n(big.clone()).to_value().unwrap().to_string(),
            "100000000000000000000"
        );
        let too_big: Value =
            serde_json::from_str("1000000000000000000000000000000000000000").unwrap();
        assert_eq!(PyNum::of(&too_big).unwrap_err().code, "E_RANGE");
    }

    #[test]
    fn int_and_float_compare_exactly() {
        // Python: 9007199254740993 > 9007199254740992.0 is True; float(9007199254740993) == 9007199254740992.0
        assert!(PyNum::Int(9007199254740993).gt(PyNum::Float(9007199254740992.0)));
        assert!(PyNum::Float(9007199254740992.0).lt(PyNum::Int(9007199254740993)));
        assert!(PyNum::Int(2).same(PyNum::Float(2.0)));
        assert!(PyNum::Int(2).lt(PyNum::Float(2.5)));
        assert!(PyNum::Int(3).gt(PyNum::Float(2.5)));
        assert!(PyNum::Int(-3).lt(PyNum::Float(-2.5)));
        assert!(
            !PyNum::Int(1).lt(PyNum::Float(f64::NAN)) && !PyNum::Int(1).ge(PyNum::Float(f64::NAN))
        );
        assert!(PyNum::Int(i128::MAX).lt(PyNum::Float(1e300)));
    }

    #[test]
    fn mixed_arithmetic_is_float_and_kinds_are_kept() {
        assert_eq!(
            PyNum::Int(2).plus(PyNum::Float(0.5)).unwrap(),
            PyNum::Float(2.5)
        );
        assert_eq!(PyNum::Int(123).to_value().unwrap().to_string(), "123");
        assert_eq!(PyNum::Float(123.0).to_value().unwrap().to_string(), "123.0");
        assert_eq!(
            PyNum::Float(1e308)
                .plus(PyNum::Float(1e308))
                .unwrap()
                .to_value()
                .unwrap_err()
                .code,
            "E_JSON_NUMBER"
        );
        assert_eq!(
            PyNum::Int(i128::MAX).plus(PyNum::Int(1)).unwrap_err().code,
            "E_RANGE"
        );
        assert_eq!(PyNum::Int(-12).fmt_d().unwrap(), "-12");
    }
}
