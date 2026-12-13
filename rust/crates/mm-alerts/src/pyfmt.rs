// SPDX-License-Identifier: Apache-2.0
//! Python value rules that the alert texts need, over JSON values: truthiness, shape checks (a Python exception
//! on a wrong reading type becomes an `MmError` with code `E_ALERT_INPUT`), and exact number comparison and
//! arithmetic (an integer is never rounded through f64). The Python text rules themselves (`%` formats, `str`,
//! `repr`, `int()`, `float()`) are mm-base's (`mm_base::py`); this file only adapts them.

use std::cmp::Ordering;

use mm_base::pyjson;
use serde_json::{Map, Number, Value};

use crate::base::MmError;

/// A Python TypeError, KeyError, ValueError or IndexError on an input value.
pub fn input_err(what: impl Into<String>) -> MmError {
    MmError::new(
        "E_ALERT_INPUT",
        what,
        "the reading has the wrong shape; report it",
    )
}

/// Python `bool(v)`.
pub fn truthy(v: &Value) -> bool {
    mm_base::py::truthy(v)
}

/// Python `x or default` for an optional value: the value when it is truthy.
pub fn or(v: Option<&Value>) -> Option<&Value> {
    v.filter(|x| truthy(x))
}

/// `d.get(k)`: a missing key and a JSON null are both Python's None.
pub fn get<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    m.get(k).filter(|v| !v.is_null())
}

/// The float of a value that Python uses in float arithmetic or a `%f` format (int, float, bool). An int too
/// large for a float is Python's OverflowError.
pub fn num(v: &Value) -> Result<f64, MmError> {
    match v {
        Value::Number(n) => pyjson::number_to_f64(n).map_err(|e| input_err(e.what)),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        other => Err(input_err(format!("{} is not a number", type_name(other)))),
    }
}

/// `num` of an optional value (None is a TypeError in arithmetic).
pub fn num_opt(v: Option<&Value>) -> Result<f64, MmError> {
    v.map_or_else(|| Err(input_err("None is not a number")), num)
}

/// Python's type name of a JSON value.
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if pyjson::is_int(n) => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// The elements of a value that Python iterates with `for x in v` where each x must be a dict, a pair or a text:
/// a list gives its elements; an empty dict or text gives none; anything else is the TypeError (or the error that
/// a key or a character would give).
pub fn items(v: Option<&Value>) -> Result<&[Value], MmError> {
    match v {
        None => Ok(&[]),
        Some(Value::Array(a)) => Ok(a.as_slice()),
        Some(Value::Object(m)) if m.is_empty() => Ok(&[]),
        Some(Value::String(s)) if s.is_empty() => Ok(&[]),
        Some(other) => Err(input_err(format!(
            "cannot iterate a {} here",
            type_name(other)
        ))),
    }
}

/// `x or []` then `for e in ...`.
pub fn items_or(v: Option<&Value>) -> Result<&[Value], MmError> {
    items(or(v))
}

/// A value that must be a dict (`v.get(...)` on it).
pub fn dict(v: &Value) -> Result<&Map<String, Value>, MmError> {
    match v {
        Value::Object(m) => Ok(m),
        other => Err(input_err(format!(
            "'{}' object has no attribute 'get'",
            type_name(other)
        ))),
    }
}

/// `d[k]`: a KeyError when the key is missing (a JSON null is Python's None, which it returns).
pub fn index<'a>(m: &'a Map<String, Value>, k: &str) -> Result<&'a Value, MmError> {
    m.get(k).ok_or_else(|| input_err(format!("KeyError: {k}")))
}

/// `seq[i]` of a list (a text's character is never what the alert rules index).
pub fn at(v: &Value, i: usize) -> Result<&Value, MmError> {
    match v {
        Value::Array(a) => a
            .get(i)
            .ok_or_else(|| input_err("IndexError: list index out of range")),
        other => Err(input_err(format!(
            "'{}' object is not subscriptable here",
            type_name(other)
        ))),
    }
}

/// Unpack a pair (`a, b = v`): a list of exactly two.
pub fn pair(v: &Value) -> Result<(&Value, &Value), MmError> {
    match v {
        Value::Array(a) if a.len() == 2 => match (a.first(), a.get(1)) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(input_err("not a pair")),
        },
        other => Err(input_err(format!(
            "cannot unpack a {} as two values",
            type_name(other)
        ))),
    }
}

/// Unpack a triple (`a, b, c = v`).
pub fn triple(v: &Value) -> Result<(&Value, &Value, &Value), MmError> {
    match v {
        Value::Array(a) if a.len() == 3 => match (a.first(), a.get(1), a.get(2)) {
            (Some(x), Some(y), Some(z)) => Ok((x, y, z)),
            _ => Err(input_err("not a triple")),
        },
        other => Err(input_err(format!(
            "cannot unpack a {} as three values",
            type_name(other)
        ))),
    }
}

/// A value that must be a text (`str + v`, `v[:n]` that later goes into a text).
pub fn text(v: &Value) -> Result<&str, MmError> {
    match v {
        Value::String(s) => Ok(s),
        other => Err(input_err(format!("{} is not a text", type_name(other)))),
    }
}

/// `(v or "")[:n]` for a text value (None and "" give "").
pub fn text_or_empty(v: Option<&Value>) -> Result<&str, MmError> {
    match or(v) {
        None => Ok(""),
        Some(x) => text(x),
    }
}

/// Python `s[:n]` (code points).
pub fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Python `s[a:b]` for 0 <= a <= b (code points).
pub fn mid(s: &str, a: usize, b: usize) -> String {
    s.chars().skip(a).take(b.saturating_sub(a)).collect()
}

/// Python `"%.Nf" % x`.
pub fn f(x: f64, prec: usize) -> String {
    mm_base::py::fmt_f(x, prec)
}

/// Python `"%g" % x`.
pub fn g(x: f64) -> String {
    mm_base::py::fmt_g(x)
}

/// Python `"%d" % v`: an int exactly as is (any size), a float truncated, a bool as 1 or 0.
pub fn d(v: &Value) -> Result<String, MmError> {
    match v {
        Value::Bool(b) => Ok(if *b { "1" } else { "0" }.into()),
        Value::Number(n) if pyjson::is_int(n) => Ok(pyjson::number_text(n)),
        Value::Number(n) => {
            let x = pyjson::number_to_f64(n).map_err(|e| input_err(e.what))?;
            mm_base::py::fmt_d(x).ok_or_else(|| input_err("cannot convert float to integer"))
        }
        other => Err(input_err(format!(
            "%d format: a real number is required, not {}",
            type_name(other)
        ))),
    }
}

/// Python `str(int(v))`: a number as `%d`, a text read as Python's `int()` reads it (white space, `_`, Unicode
/// digits), exact at any size.
pub fn int_text(v: &Value) -> Result<String, MmError> {
    match v {
        Value::String(s) => match mm_base::py::int_parse(s, 10) {
            Some(Value::Number(n)) => Ok(pyjson::number_text(&n)),
            _ => Err(input_err(format!(
                "invalid literal for int() with base 10: {}",
                repr_str(s)
            ))),
        },
        other => d(other),
    }
}

/// Python `str(v)` (also `"%s" % v`).
pub fn s(v: &Value) -> String {
    mm_base::py::str_of(v)
}

/// `str(v)` of an optional value (None is "None").
pub fn s_opt(v: Option<&Value>) -> String {
    v.map_or_else(|| "None".to_string(), s)
}

/// Python `repr(v)` (`%r`).
pub fn repr(v: &Value) -> String {
    mm_base::py::repr(v)
}

/// Python `repr(text)`.
pub fn repr_str(x: &str) -> String {
    mm_base::py::repr_str(x)
}

/// Python `repr(float(x))`.
pub fn float_text(x: f64) -> String {
    mm_base::py::float_repr(x)
}

// ------------------------------------------------------------------------------------------------ exact numbers

/// A number as Python holds it: an exact int (its normalized decimal text) or a float.
#[derive(Debug, Clone, PartialEq)]
enum PyNum {
    Int(String),
    Float(f64),
}

fn py_num(v: &Value) -> Option<PyNum> {
    match v {
        Value::Bool(b) => Some(PyNum::Int(if *b { "1" } else { "0" }.into())),
        Value::Number(n) if pyjson::is_int(n) => Some(PyNum::Int(pyjson::number_text(n))),
        Value::Number(n) => pyjson::number_to_f64(n).ok().map(PyNum::Float),
        _ => None,
    }
}

/// (negative, digits without leading zeros) of a decimal integer text.
fn int_parts(t: &str) -> (bool, &str) {
    let (neg, digits) = match t.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits = digits.trim_start_matches('0');
    (neg && !digits.is_empty(), digits)
}

fn cmp_magnitude(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Two decimal integer texts compared by value.
fn cmp_int_text(a: &str, b: &str) -> Ordering {
    let (an, ad) = int_parts(a);
    let (bn, bd) = int_parts(b);
    match (an, bn) {
        (false, true) => Ordering::Greater,
        (true, false) => Ordering::Less,
        (false, false) => cmp_magnitude(ad, bd),
        (true, true) => cmp_magnitude(bd, ad),
    }
}

/// An int compared with a finite float, exactly (Python compares int and float by their exact values).
fn cmp_int_float(i: &str, x: f64) -> Option<Ordering> {
    if x.is_nan() {
        return None;
    }
    if x.is_infinite() {
        return Some(if x > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        });
    }
    let whole = x.trunc();
    // an integral f64 prints as its exact decimal value
    let wt = mm_base::py::fmt_f(whole, 0);
    match cmp_int_text(i, &wt) {
        Ordering::Equal => {
            let frac = x - whole;
            Some(if frac > 0.0 {
                Ordering::Less
            } else if frac < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            })
        }
        o => Some(o),
    }
}

/// Python `a < b` / `a == b` / `a > b` for two numbers (int, float or bool), exactly; None when either is not a
/// number (or is a nan).
pub fn num_cmp(a: &Value, b: &Value) -> Option<Ordering> {
    match (py_num(a)?, py_num(b)?) {
        (PyNum::Int(x), PyNum::Int(y)) => Some(cmp_int_text(&x, &y)),
        (PyNum::Float(x), PyNum::Float(y)) => x.partial_cmp(&y),
        (PyNum::Int(x), PyNum::Float(y)) => cmp_int_float(&x, y),
        (PyNum::Float(x), PyNum::Int(y)) => cmp_int_float(&y, x).map(Ordering::reverse),
    }
}

/// Python `a == b` for JSON values: numbers and bools by exact value (1 == 1.0 == True), texts, lists and dicts
/// element by element.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_) | Value::Bool(_), Value::Number(_) | Value::Bool(_)) => {
            num_cmp(a, b) == Some(Ordering::Equal)
        }
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => false,
    }
}

/// `abs(t) + 1` of a magnitude's digits (no sign, no leading zeros; "" is zero).
fn digits_add1(d: &str) -> String {
    let mut out: Vec<u8> = d.bytes().collect();
    let mut carry = true;
    for c in out.iter_mut().rev() {
        if *c == b'9' {
            *c = b'0';
        } else {
            *c = c.saturating_add(1);
            carry = false;
            break;
        }
    }
    if carry {
        out.insert(0, b'1');
    }
    String::from_utf8(out).unwrap_or_default()
}

/// `abs(t) - 1` of a magnitude's digits that is at least 1.
fn digits_sub1(d: &str) -> String {
    let mut out: Vec<u8> = d.bytes().collect();
    for c in out.iter_mut().rev() {
        if *c == b'0' {
            *c = b'9';
        } else {
            *c = c.saturating_sub(1);
            break;
        }
    }
    let s = String::from_utf8(out).unwrap_or_default();
    let t = s.trim_start_matches('0');
    if t.is_empty() {
        "0".into()
    } else {
        t.to_string()
    }
}

/// Python `n + 1` for a JSON int of any size (the result is an exact int).
pub fn int_add1(n: &Number) -> Result<Value, MmError> {
    let t = pyjson::number_text(n);
    let (neg, digits) = int_parts(&t);
    let out = if neg {
        let m = digits_sub1(digits);
        if m == "0" { m } else { format!("-{m}") }
    } else {
        digits_add1(digits)
    };
    pyjson::int_value_from_text(&out)
}

/// A key that stands for a Python dict key or set member: numbers and bools by exact value (1, 1.0 and True are
/// one key), texts by text. A list or dict is unhashable (Python's TypeError).
pub fn hash_key(v: &Value) -> Result<String, MmError> {
    match v {
        Value::Null => Ok("none".into()),
        Value::Bool(_) | Value::Number(_) => match py_num(v) {
            Some(PyNum::Int(t)) => Ok(format!("n{t}")),
            Some(PyNum::Float(x)) if x.is_finite() && x.fract() == 0.0 => {
                let t = mm_base::py::fmt_f(x, 0);
                Ok(format!("n{}", if t == "-0" { "0" } else { t.as_str() }))
            }
            Some(PyNum::Float(x)) => Ok(format!("x{}", x.to_bits())),
            None => Err(input_err("a number out of range")),
        },
        Value::String(t) => Ok(format!("s{t}")),
        other => Err(input_err(format!(
            "unhashable type: '{}'",
            type_name(other)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn n(t: &str) -> Value {
        mm_base::pyjson::loads(t).unwrap_or(Value::Null)
    }

    #[test]
    fn d_and_s() {
        assert_eq!(d(&json!(3.7)).ok(), Some("3".into()));
        assert_eq!(d(&json!(-3.7)).ok(), Some("-3".into()));
        assert_eq!(d(&json!(true)).ok(), Some("1".into()));
        assert_eq!(
            d(&n("123456789012345678901234567890")).ok(),
            Some("123456789012345678901234567890".into())
        );
        assert!(d(&json!("x")).is_err());
        assert_eq!(s(&json!(98)), "98");
        assert_eq!(s(&json!(98.0)), "98.0");
        assert_eq!(s_opt(None), "None");
    }

    #[test]
    fn int_text_reads_like_python_int() {
        // R2b B12: int("1_700") == 1700; int(" 12 ") == 12; int("١٢") == 12 (Arabic-Indic digits)
        assert_eq!(int_text(&json!("1_700")).ok(), Some("1700".into()));
        assert_eq!(int_text(&json!(" 12 ")).ok(), Some("12".into()));
        assert_eq!(int_text(&json!("\u{661}\u{662}")).ok(), Some("12".into()));
        assert!(int_text(&json!("1__7")).is_err());
        assert!(int_text(&json!("12.5")).is_err());
    }

    #[test]
    fn exact_comparisons() {
        let big = n("9007199254740993");
        assert_eq!(
            num_cmp(&big, &n("9007199254740992.0")),
            Some(Ordering::Greater)
        );
        assert_eq!(
            num_cmp(&n("9223372036854775808"), &n("9223372036854775807")),
            Some(Ordering::Greater)
        );
        assert_eq!(num_cmp(&n("-5"), &n("-4.5")), Some(Ordering::Less));
        assert_eq!(num_cmp(&n("2"), &n("2.0")), Some(Ordering::Equal));
        assert_eq!(num_cmp(&json!(true), &n("1.0")), Some(Ordering::Equal));
        assert_eq!(num_cmp(&n("-0"), &n("0.0")), Some(Ordering::Equal));
        assert!(!py_eq(&big, &n("9007199254740992.0")));
        assert!(py_eq(&json!([1, {"a": true}]), &json!([1.0, {"a": 1}])));
    }

    #[test]
    fn exact_increment() {
        let up = |t: &str| match n(t) {
            Value::Number(x) => int_add1(&x).ok().map(|v| s(&v)),
            _ => None,
        };
        assert_eq!(
            up("9223372036854775807"),
            Some("9223372036854775808".into())
        );
        assert_eq!(
            up("18446744073709551615999"),
            Some("18446744073709551616000".into())
        );
        assert_eq!(up("-1"), Some("0".into()));
        assert_eq!(up("-10"), Some("-9".into()));
        assert_eq!(up("0"), Some("1".into()));
        assert_eq!(up("99"), Some("100".into()));
    }

    #[test]
    fn hash_keys_follow_python_equality() {
        assert_eq!(hash_key(&json!(1)).ok(), hash_key(&json!(true)).ok());
        assert_eq!(hash_key(&json!(1)).ok(), hash_key(&n("1.0")).ok());
        assert_ne!(
            hash_key(&n("9007199254740993")).ok(),
            hash_key(&n("9007199254740992")).ok()
        );
        assert_ne!(hash_key(&json!("1")).ok(), hash_key(&json!(1)).ok());
        assert!(hash_key(&json!([1])).is_err());
    }
}
