// SPDX-License-Identifier: Apache-2.0
//! Python value rules on `serde_json::Value` that the adapters need: type names for error texts, int/float
//! arithmetic that keeps the type, `round(x, n)`, `str.format(**values)` for simple named fields and
//! `str.splitlines()`.

use mm_base::MmError;
use mm_base::{py, pyjson};
use serde_json::{Map, Number, Value};

/// Python's `type(v).__name__`.
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if pyjson::is_float(n) => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// A number that is not a bool (Python `isinstance(v, (int, float)) and not isinstance(v, bool)`), as f64
/// (Python `float(v)`; None for an int too large for a float, where Python raises OverflowError).
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => pyjson::number_to_f64(n).ok(),
        _ => None,
    }
}

/// A finite number that is not a bool.
pub fn finite(v: &Value) -> Option<f64> {
    num(v).filter(|x| x.is_finite())
}

/// A float value from the tool's own finite numbers (a clock time, an age). Precondition: x is finite; a
/// non-finite x gives Value::Null. A float computed from outside data uses [`float_checked`].
pub fn float(x: f64) -> Value {
    Number::from_f64(x).map_or(Value::Null, Value::Number)
}

/// A computed float as a value: E_JSON_NUMBER for NaN and the infinities, which Python would keep and a JSON value
/// cannot hold (PORT.md, JSON numbers; never null).
pub fn float_checked(x: f64) -> Result<Value, MmError> {
    pyjson::float_value(x)
}

fn is_int(n: &Number) -> bool {
    pyjson::is_int(n)
}

fn as_i128(n: &Number) -> Option<i128> {
    n.as_str().parse::<i128>().ok()
}

fn range_error(op: &str) -> MmError {
    MmError::new(
        "E_RANGE",
        format!("integer result of {op} is out of the 128-bit range"),
        "use smaller whole numbers",
    )
}

fn int_value(x: i128, op: &str) -> Result<Value, MmError> {
    pyjson::int_value_from_text(&x.to_string()).map_err(|_| range_error(op))
}

fn arith_error(op: &str, a: &Value, b: &Value) -> MmError {
    MmError::new(
        "E_INPUT",
        format!(
            "unsupported operand type(s) for {op}: '{}' and '{}'",
            type_name(a),
            type_name(b)
        ),
        "pass numbers",
    )
}

/// Python `a - b` for two numbers (a bool counts as an int, as in Python).
pub fn sub(a: &Value, b: &Value) -> Result<Value, MmError> {
    binary(a, b, "-", |x, y| x.checked_sub(y), |x, y| x - y)
}

/// Python `a * b` for two numbers.
pub fn mul(a: &Value, b: &Value) -> Result<Value, MmError> {
    binary(a, b, "*", |x, y| x.checked_mul(y), |x, y| x * y)
}

fn numeric(v: &Value) -> Option<Number> {
    match v {
        Value::Bool(b) => Some(Number::from(i64::from(*b))),
        Value::Number(n) => Some(n.clone()),
        _ => None,
    }
}

fn binary(
    a: &Value,
    b: &Value,
    op: &str,
    int_op: impl Fn(i128, i128) -> Option<i128>,
    float_op: impl Fn(f64, f64) -> f64,
) -> Result<Value, MmError> {
    let (Some(x), Some(y)) = (numeric(a), numeric(b)) else {
        return Err(arith_error(op, a, b));
    };
    if is_int(&x) && is_int(&y) {
        // Python's ints do not overflow: exact within i128, E_RANGE beyond (never a float)
        let (Some(i), Some(j)) = (as_i128(&x), as_i128(&y)) else {
            return Err(range_error(op));
        };
        let r = int_op(i, j).ok_or_else(|| range_error(op))?;
        return int_value(r, op);
    }
    // a mixed operation converts the int with float(), which raises OverflowError for a huge int
    let fx = pyjson::number_to_f64(&x)?;
    let fy = pyjson::number_to_f64(&y)?;
    float_checked(float_op(fx, fy))
}

/// Python `round(v, nd)`: an int stays the same int; a float rounds half to even (`mm_base::py::round`).
pub fn round_nd(v: &Value, nd: i32) -> Result<Value, MmError> {
    match v {
        Value::Bool(b) => Ok(Value::from(i64::from(*b))),
        Value::Number(n) if is_int(n) => Ok(v.clone()),
        Value::Number(n) => float_checked(py::round_checked(pyjson::number_to_f64(n)?, nd)?),
        _ => Err(MmError::new(
            "E_INPUT",
            format!("type {} doesn't define __round__ method", type_name(v)),
            "pass a number",
        )),
    }
}

/// Python `str(v)`.
pub fn str_of(v: &Value) -> String {
    py::str_of(v)
}

/// Python `v or ""` as text: "" for a false value, else `str(v)`.
pub fn or_empty(v: Option<&Value>) -> String {
    match v {
        Some(x) if py::truthy(x) => str_of(x),
        _ => String::new(),
    }
}

/// One part of a `str.format` template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    /// (field name, format spec, conversion) as `string.Formatter().parse` gives them.
    Field(String, String, Option<char>),
}

/// `string.Formatter().parse(template)`; Err: Python's ValueError (a single `{` or `}`).
pub fn format_parse(t: &str) -> Result<Vec<Piece>, String> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut it = t.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '{' if it.peek() == Some(&'{') => {
                it.next();
                text.push('{');
            }
            '}' if it.peek() == Some(&'}') => {
                it.next();
                text.push('}');
            }
            '}' => return Err("Single '}' encountered in format string".to_string()),
            '{' => {
                let mut body = String::new();
                let mut depth = 1usize;
                loop {
                    let Some(d) = it.next() else {
                        return Err("expected '}' before end of string".to_string());
                    };
                    if d == '{' {
                        depth = depth.saturating_add(1);
                    } else if d == '}' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            break;
                        }
                    }
                    body.push(d);
                }
                if !text.is_empty() {
                    out.push(Piece::Text(std::mem::take(&mut text)));
                }
                // field[!conv][:spec]
                let (head, spec) = match body.find(':') {
                    Some(at) => (
                        body.get(..at).unwrap_or(""),
                        body.get(at.saturating_add(1)..).unwrap_or(""),
                    ),
                    None => (body.as_str(), ""),
                };
                let (name, conv) = match head.find('!') {
                    Some(at) => {
                        let conv = head.get(at.saturating_add(1)..).unwrap_or("");
                        let mut cs = conv.chars();
                        let c = cs.next();
                        if c.is_none() || cs.next().is_some() {
                            return Err("expected ':' after conversion specifier".to_string());
                        }
                        (head.get(..at).unwrap_or(""), c)
                    }
                    None => (head, None),
                };
                out.push(Piece::Field(name.to_string(), spec.to_string(), conv));
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    Ok(out)
}

/// Why `template.format(**values)` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    /// KeyError: the missing name.
    Missing(String),
    /// Anything else Python raises (ValueError, IndexError, AttributeError) or this port does not do.
    Other(String),
}

/// `template.format(**values)` for plain named fields (`{name}`); a spec, a conversion, an attribute or an index
/// is not supported (Other).
pub fn format_named(t: &str, values: &Map<String, Value>) -> Result<String, FormatError> {
    let mut out = String::new();
    for p in format_parse(t).map_err(FormatError::Other)? {
        match p {
            Piece::Text(s) => out.push_str(&s),
            Piece::Field(name, spec, conv) => {
                if !spec.is_empty() || conv.is_some() || name.contains(['.', '[']) {
                    return Err(FormatError::Other(format!("unsupported field {{{name}}}")));
                }
                if name.is_empty() || name.chars().all(|c| c.is_ascii_digit()) {
                    return Err(FormatError::Other(
                        "Replacement index 0 out of range for positional args tuple".to_string(),
                    ));
                }
                match values.get(&name) {
                    Some(v) => out.push_str(&str_of(v)),
                    None => return Err(FormatError::Missing(name)),
                }
            }
        }
    }
    Ok(out)
}

/// Python `str.splitlines()`.
pub fn splitlines(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => {
                out.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn arithmetic_keeps_types() {
        assert_eq!(sub(&json!(5), &json!(2)).unwrap(), json!(3));
        assert_eq!(sub(&json!(5), &json!(2.5)).unwrap(), json!(2.5));
        assert_eq!(mul(&json!(5), &json!(60)).unwrap(), json!(300));
        assert_eq!(mul(&json!(1.5), &json!(60)).unwrap(), json!(90.0));
        assert_eq!(round_nd(&json!(7), 1).unwrap(), json!(7));
        assert_eq!(round_nd(&json!(2.25), 1).unwrap(), json!(2.2));
        assert!(sub(&json!("a"), &json!(1)).is_err());
        // exact ints beyond 64 bits; E_RANGE beyond 128 bits, never a float
        let big: Value = serde_json::from_str("18446744073709551616").unwrap();
        assert_eq!(
            pyjson::dumps_default(&mul(&big, &json!(3)).unwrap()),
            "55340232221128654848"
        );
        assert_eq!(type_name(&mul(&big, &json!(3)).unwrap()), "int");
        let huge: Value = serde_json::from_str(&"9".repeat(40)).unwrap();
        assert_eq!(mul(&huge, &json!(1)).unwrap_err().code, "E_RANGE");
        assert_eq!(
            mul(&json!(1e308), &json!(10)).unwrap_err().code,
            "E_JSON_NUMBER"
        );
    }

    #[test]
    fn formats() {
        let mut m = Map::new();
        m.insert("sha".into(), json!("abc"));
        assert_eq!(
            format_named("git {sha} {{x}}", &m),
            Ok("git abc {x}".into())
        );
        assert_eq!(
            format_named("{nope}", &m),
            Err(FormatError::Missing("nope".into()))
        );
        assert!(matches!(
            format_named("{sha!r}", &m),
            Err(FormatError::Other(_))
        ));
        assert!(format_parse("a } b").is_err());
        assert_eq!(
            format_parse("x{a:>3}").unwrap(),
            vec![
                Piece::Text("x".into()),
                Piece::Field("a".into(), ">3".into(), None)
            ]
        );
    }

    #[test]
    fn splitlines_as_python() {
        assert_eq!(splitlines("a\r\nb\rc\x0bd\n"), vec!["a", "b", "c", "d"]);
        assert_eq!(splitlines(""), Vec::<String>::new());
        assert_eq!(splitlines("a\n\nb"), vec!["a", "", "b"]);
    }
}
