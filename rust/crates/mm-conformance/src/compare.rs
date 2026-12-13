// SPDX-License-Identifier: Apache-2.0
//! The Python runner's comparison: `norm(got) != expected` (tests/run_vectors.py), where `norm` is a JSON round
//! trip (tuples become lists) and `!=` is Python's.
//!
//! A `serde_json::Value` is already what a JSON round trip gives, so only Python's `==` is left to match:
//! numbers compare by value and exactly (`1 == 1.0`, `True == 1`, `False == 0.0`, and an int against a float without
//! rounding the int), dicts by their key sets and values (key order does not count), lists in order, strings by
//! code points, `None` only with `None`.
//!
//! [`strict_diffs`] lists where two values Python finds equal differ in type (an int where Python gives a float, a
//! bool for a number): warnings for the port, not failures.

use serde_json::{Number, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    Int(i128),
    Float(f64),
}

fn num(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Int(i128::from(*b))),
        Value::Number(n) => Some(number(n)),
        _ => None,
    }
}

fn number(n: &Number) -> Num {
    if let Some(i) = n.as_i64() {
        Num::Int(i128::from(i))
    } else if let Some(u) = n.as_u64() {
        Num::Int(i128::from(u))
    } else {
        Num::Float(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// Python's exact int-float comparison: equal only when the float is a whole number equal to the int.
fn int_float_eq(i: i128, f: f64) -> bool {
    // |f| < 2^126: the cast is exact for a whole float in this range; any int here (from i64/u64) is inside it.
    f.is_finite() && f.fract() == 0.0 && f.abs() < 8.5e37 && (f as i128) == i
}

fn num_eq(a: Num, b: Num) -> bool {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x == y,
        (Num::Float(x), Num::Float(y)) => x == y,
        (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => int_float_eq(i, f),
    }
}

/// Python `a == b` for two JSON values.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => num_eq(x, y),
            _ => false,
        },
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::Null => "null",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Where `expected` and `got` (equal under [`py_eq`]) differ in type: `$.a.b[0]: expected float 1.0, got int 1`.
pub fn strict_diffs(expected: &Value, got: &Value) -> Vec<String> {
    let mut out = Vec::new();
    walk_strict(expected, got, "$".to_string(), &mut out);
    out
}

fn walk_strict(e: &Value, g: &Value, path: String, out: &mut Vec<String>) {
    match (e, g) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in x {
                if let Some(w) = y.get(k) {
                    walk_strict(v, w, format!("{path}.{k}"), out);
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                walk_strict(v, w, format!("{path}[{i}]"), out);
            }
        }
        _ => {
            if kind(e) != kind(g) && py_eq(e, g) {
                out.push(format!(
                    "{path}: expected {} {e}, got {} {g}",
                    kind(e),
                    kind(g)
                ));
            }
        }
    }
}

/// A value's JSON text cut to `max` characters, as the Python runner prints `json.dumps(x)[:300]`.
pub fn cut_json(v: &Value, max: usize) -> String {
    let text = v.to_string();
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn numbers_by_value_as_python() {
        assert!(py_eq(&parse("1"), &parse("1.0")));
        assert!(py_eq(&parse("-0.0"), &parse("0")));
        assert!(py_eq(&json!(true), &json!(1)));
        assert!(py_eq(&json!(false), &parse("0.0")));
        assert!(py_eq(&json!(true), &json!(true)));
        assert!(!py_eq(&json!(true), &json!(2)));
        assert!(!py_eq(&parse("0.30000000000000004"), &parse("0.3")));
        assert!(!py_eq(&json!(1), &json!("1")));
        assert!(!py_eq(&Value::Null, &json!(0)));
        assert!(!py_eq(&Value::Null, &json!(false)));
    }

    #[test]
    fn big_ints_against_floats_exactly() {
        // Python: 2**53 + 1 == float(2**53) is False; 2**63 - 1 == 2.0**63 is False; 2**64 - 1 == 2.0**64 is False.
        assert!(!py_eq(
            &json!(9_007_199_254_740_993_i64),
            &parse("9007199254740992.0")
        ));
        assert!(py_eq(
            &json!(9_007_199_254_740_992_i64),
            &parse("9007199254740992.0")
        ));
        assert!(!py_eq(&json!(i64::MAX), &parse("9223372036854775808.0")));
        assert!(!py_eq(&json!(u64::MAX), &parse("18446744073709551616.0")));
        assert!(py_eq(&json!(u64::MAX), &json!(u64::MAX)));
        assert!(!py_eq(&json!(1), &parse("1e300")));
        assert!(!py_eq(&json!(0), &parse("0.5")));
    }

    #[test]
    fn containers_as_python() {
        assert!(py_eq(
            &json!({"a": 1, "b": [1, 2.5]}),
            &parse(r#"{"b": [1.0, 2.5], "a": 1.0}"#)
        ));
        assert!(!py_eq(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
        assert!(!py_eq(&json!({"a": 1}), &json!({"b": 1})));
        assert!(!py_eq(&json!([1, 2]), &json!([2, 1])));
        assert!(!py_eq(&json!([1]), &json!([1, 1])));
        assert!(!py_eq(&json!([]), &json!({})));
        assert!(py_eq(&json!("é"), &json!("\u{e9}")));
        assert!(
            !py_eq(&json!("e\u{301}"), &json!("\u{e9}")),
            "no Unicode normalisation"
        );
    }

    #[test]
    fn strict_differences_are_listed() {
        let e = parse(r#"{"a": 1.0, "b": [1, true], "c": "x", "d": {"e": 0}}"#);
        let g = parse(r#"{"a": 1, "b": [1, 1], "c": "x", "d": {"e": false}}"#);
        assert!(py_eq(&e, &g));
        assert_eq!(
            strict_diffs(&e, &g),
            [
                "$.a: expected float 1.0, got int 1",
                "$.b[1]: expected bool true, got int 1",
                "$.d.e: expected int 0, got bool false",
            ]
        );
        assert!(strict_diffs(&e, &e).is_empty());
    }

    #[test]
    fn cut_counts_characters() {
        assert_eq!(cut_json(&json!("ééé"), 3), "\"éé");
        assert_eq!(cut_json(&json!([1, 2]), 300), "[1,2]");
    }
}
