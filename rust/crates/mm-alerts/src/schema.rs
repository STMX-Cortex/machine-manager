// SPDX-License-Identifier: Apache-2.0
//! A small JSON Schema checker (core/mmschema.py): the subset the schemas/ files use: type, required, properties,
//! additionalProperties (bool or schema), items, enum, const, minimum, maximum, minLength, pattern, minItems,
//! $ref (#/$defs/<name>), anyOf; and (Rust only) minProperties, maxProperties, propertyNames, and in strict mode
//! maxItems and maxLength. It returns one line per problem, with the JSON path, in Python's words.
//!
//! A schema that Python would fail on (a missing $defs name, an unknown type, a bad pattern) is an error.

use std::cmp::Ordering;
use std::path::Path;

use regex::Regex;
use serde_json::{Map, Value};

use crate::base::{self, MmError};
use crate::pyfmt::{self, repr};

fn schema_err(what: impl Into<String>) -> MmError {
    MmError::new("E_SCHEMA", what, "check the schema file")
}

/// mmschema.load(name): `<code>/schemas/<name>.schema.json`.
pub fn load(name: &str) -> Result<Value, MmError> {
    load_from(&base::code_dir().join("schemas"), name)
}

/// load() from a given schemas folder.
pub fn load_from(dir: &Path, name: &str) -> Result<Value, MmError> {
    let p = dir.join(format!("{name}.schema.json"));
    let text = std::fs::read_to_string(&p).map_err(|e| base::io_err(&p, &e))?;
    base::loads(&text).ok_or_else(|| schema_err(format!("{}: not JSON", p.display())))
}

/// Python equality of two JSON values (1 == 1.0 == True), numbers by exact value.
pub fn py_eq(a: &Value, b: &Value) -> bool {
    pyfmt::py_eq(a, b)
}

/// Python `a < b` (Less), `a > b` (Greater) for a value and a schema bound; a bound that is not a number is
/// Python's TypeError.
fn bound_cmp(v: &Value, bound: &Value, what: &str) -> Result<Ordering, MmError> {
    pyfmt::num_cmp(v, bound).ok_or_else(|| schema_err(format!("{what} is not a number")))
}

fn type_ok(v: &Value, t: &str) -> Result<bool, MmError> {
    Ok(match t {
        "integer" => mm_base::pyjson::value_is_int(v),
        "number" => matches!(v, Value::Number(_)),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        other => return Err(schema_err(format!("KeyError: {other}"))),
    })
}

/// The class body of a Python class escape (`\s`, `\d`, `\w`), with whether it is negated (`\S`, `\D`, `\W`).
fn class_escape(c: char) -> Option<(String, bool)> {
    match c {
        's' => Some((mm_base::py::space_class(), false)),
        'S' => Some((mm_base::py::space_class(), true)),
        'd' => Some((mm_base::py::decimal_class(), false)),
        'D' => Some((mm_base::py::decimal_class(), true)),
        'w' => Some((mm_base::py::word_class(), false)),
        'W' => Some((mm_base::py::word_class(), true)),
        _ => None,
    }
}

/// A Python `re` pattern (a str pattern, no flags) for the `regex` crate:
/// - `\s`, `\d`, `\w` and their negations are Python's Unicode classes (the regex crate's differ: Python's `\s`
///   holds U+001C..U+001F), outside and inside a bracket class;
/// - `$` outside a class also matches before a final newline, so it becomes `(?:\n?\z)`; `\Z` becomes `\z`;
/// - inside a class, `[`, `&` and `~` are literal in Python (the regex crate reads them as a nested class or a
///   set operation), and a `]` right after `[` or `[^` is literal in both.
fn translate(p: &str) -> String {
    let mut out = String::with_capacity(p.len().saturating_add(8));
    let mut in_class = false;
    let mut class_start = false; // just after `[` or `[^`
    let mut prev_dash = false; // the last class character was an unescaped `-`
    let mut it = p.chars().peekable();
    while let Some(c) = it.next() {
        let was_start = class_start;
        class_start = false;
        let dash = c == '-';
        match c {
            '\\' => {
                let n = it.next();
                match n.and_then(class_escape) {
                    // a nested class: the regex crate takes it as a union inside a class
                    Some((body, neg)) => {
                        out.push_str(&format!("[{}{body}]", if neg { "^" } else { "" }));
                    }
                    None if n == Some('Z') && !in_class => out.push_str("\\z"),
                    None => {
                        out.push('\\');
                        if let Some(n) = n {
                            out.push(n);
                        }
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push(c);
                if it.peek() == Some(&'^') {
                    it.next();
                    out.push('^');
                }
                class_start = true;
            }
            ']' if in_class && was_start => out.push_str("\\]"),
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            '[' | '&' | '~' if in_class => {
                out.push('\\');
                out.push(c);
            }
            '-' if in_class && prev_dash => out.push_str("\\-"),
            '$' if !in_class => out.push_str("(?:\\n?\\z)"),
            _ => out.push(c),
        }
        prev_dash = in_class && dash && !prev_dash;
    }
    out
}

/// Python `re.search(pattern, v)`.
fn search(pattern: &str, v: &str) -> Result<bool, MmError> {
    let rx = Regex::new(&translate(pattern))
        .map_err(|e| schema_err(format!("pattern {pattern}: {e}")))?;
    Ok(rx.is_match(v))
}

/// mmschema.validate(v, schema): the problems, one line each (empty: valid).
///
/// Rust-only keywords (no schema file used them before the `[capacity]` object): `minProperties`,
/// `maxProperties` and `propertyNames` are checked here too. `maxItems` and `maxLength` are checked only by
/// [`validate_strict`] (the profile and storage schemas carry them, and Python's checker did not check them).
pub fn validate(v: &Value, schema: &Value) -> Result<Vec<String>, MmError> {
    check(v, schema, schema, "$", false)
}

/// [`validate`] that also checks `maxItems` and `maxLength` (the strict `capacity` object of status.json).
pub fn validate_strict(v: &Value, schema: &Value) -> Result<Vec<String>, MmError> {
    check(v, schema, schema, "$", true)
}

fn obj(schema: &Value) -> Result<&Map<String, Value>, MmError> {
    schema
        .as_object()
        .ok_or_else(|| schema_err("a schema is not an object"))
}

fn check(
    v: &Value,
    schema: &Value,
    root: &Value,
    at: &str,
    strict: bool,
) -> Result<Vec<String>, MmError> {
    let sm = obj(schema)?;
    let mut out = Vec::new();
    if let Some(r) = sm.get("$ref") {
        let r = r.as_str().ok_or_else(|| schema_err("$ref is not a text"))?;
        let name = r.rsplit('/').next().unwrap_or(r);
        let def = obj(root)?
            .get("$defs")
            .and_then(|d| d.get(name))
            .ok_or_else(|| schema_err(format!("KeyError: {name}")))?;
        return check(v, def, root, at, strict);
    }
    if let Some(any) = sm.get("anyOf") {
        let subs = any
            .as_array()
            .ok_or_else(|| schema_err("anyOf is not a list"))?;
        let mut ok = false;
        for sub in subs {
            if check(v, sub, root, at, strict)?.is_empty() {
                ok = true;
                break;
            }
        }
        if !ok {
            return Ok(vec![format!("{at}: matches none of anyOf")]);
        }
    }
    if let Some(t) = sm.get("type").filter(|t| !t.is_null()) {
        let ts: Vec<&str> = match t {
            Value::Array(a) => a
                .iter()
                .map(|x| x.as_str().ok_or_else(|| schema_err("type is not a text")))
                .collect::<Result<_, _>>()?,
            Value::String(x) => vec![x.as_str()],
            _ => return Err(schema_err("type is not a text")),
        };
        let mut any_ok = false;
        for x in &ts {
            if type_ok(v, x)? {
                any_ok = true;
                break;
            }
        }
        if !any_ok {
            let shown = match v {
                Value::Object(_) | Value::Array(_) => pyfmt::repr_str(pyfmt::type_name(v)),
                other => repr(other),
            };
            return Ok(vec![format!("{at}: {shown} is not {}", ts.join("|"))]);
        }
    }
    if let Some(e) = sm.get("enum") {
        let hit = match e {
            Value::Array(a) => a.iter().any(|x| py_eq(v, x)),
            Value::Object(m) => v.as_str().is_some_and(|k| m.contains_key(k)),
            Value::String(s) => match v {
                Value::String(k) => s.contains(k.as_str()),
                _ => return Err(schema_err("'in <string>' requires string as left operand")),
            },
            _ => return Err(schema_err("enum is not a list")),
        };
        if !hit {
            out.push(format!("{at}: {} not in {}", repr(v), pyfmt::s(e)));
        }
    }
    if let Some(c) = sm.get("const")
        && !py_eq(v, c)
    {
        out.push(format!("{at}: {} is not {}", repr(v), repr(c)));
    }
    if let Value::Number(_) = v {
        if let Some(lo) = sm.get("minimum")
            && bound_cmp(v, lo, "minimum")? == Ordering::Less
        {
            out.push(format!("{at}: {} < {}", repr(v), repr(lo)));
        }
        if let Some(hi) = sm.get("maximum")
            && bound_cmp(v, hi, "maximum")? == Ordering::Greater
        {
            out.push(format!("{at}: {} > {}", repr(v), repr(hi)));
        }
    }
    if let Value::String(sv) = v {
        if let Some(ml) = sm.get("minLength") {
            let n = Value::from(sv.chars().count());
            if bound_cmp(&n, ml, "minLength")? == Ordering::Less {
                out.push(format!("{at}: shorter than {}", pyfmt::d(ml)?));
            }
        }
        if strict && let Some(ml) = sm.get("maxLength") {
            let n = Value::from(sv.chars().count());
            if bound_cmp(&n, ml, "maxLength")? == Ordering::Greater {
                out.push(format!("{at}: longer than {}", pyfmt::d(ml)?));
            }
        }
        if let Some(p) = sm.get("pattern") {
            let p = p
                .as_str()
                .ok_or_else(|| schema_err("pattern is not a text"))?;
            if !search(p, sv)? {
                out.push(format!(
                    "{at}: {} does not match {p}",
                    pyfmt::repr_str(&pyfmt::head(sv, 60))
                ));
            }
        }
    }
    if let Value::Array(items) = v {
        if let Some(mi) = sm.get("minItems") {
            let n = Value::from(items.len());
            if bound_cmp(&n, mi, "minItems")? == Ordering::Less {
                out.push(format!("{at}: fewer than {} items", pyfmt::d(mi)?));
            }
        }
        if strict && let Some(mi) = sm.get("maxItems") {
            let n = Value::from(items.len());
            if bound_cmp(&n, mi, "maxItems")? == Ordering::Greater {
                out.push(format!("{at}: more than {} items", pyfmt::d(mi)?));
            }
        }
        if let Some(is) = sm.get("items") {
            for (i, x) in items.iter().enumerate() {
                out.extend(check(x, is, root, &format!("{at}[{i}]"), strict)?);
            }
        }
    }
    if let Value::Object(m) = v {
        if let Some(req) = sm.get("required") {
            let req = req
                .as_array()
                .ok_or_else(|| schema_err("required is not a list"))?;
            for k in req {
                let k = k
                    .as_str()
                    .ok_or_else(|| schema_err("a required key is not a text"))?;
                if !m.contains_key(k) {
                    out.push(format!("{at}: {k} is missing"));
                }
            }
        }
        if let Some(mp) = sm.get("minProperties") {
            let n = Value::from(m.len());
            if bound_cmp(&n, mp, "minProperties")? == Ordering::Less {
                out.push(format!("{at}: fewer than {} keys", pyfmt::d(mp)?));
            }
        }
        if let Some(mp) = sm.get("maxProperties") {
            let n = Value::from(m.len());
            if bound_cmp(&n, mp, "maxProperties")? == Ordering::Greater {
                out.push(format!("{at}: more than {} keys", pyfmt::d(mp)?));
            }
        }
        if let Some(pn) = sm.get("propertyNames") {
            for k in m.keys() {
                out.extend(check(
                    &Value::String(k.clone()),
                    pn,
                    root,
                    &format!("{at}.{k}"),
                    strict,
                )?);
            }
        }
        let empty = Map::new();
        let props = match sm.get("properties") {
            None => &empty,
            Some(p) => obj(p)?,
        };
        let extra = sm.get("additionalProperties");
        for (k, x) in m {
            if let Some(ps) = props.get(k) {
                out.extend(check(x, ps, root, &format!("{at}.{k}"), strict)?);
            } else if extra == Some(&Value::Bool(false)) {
                out.push(format!("{at}: unknown key {k}"));
            } else if let Some(es @ Value::Object(_)) = extra {
                out.extend(check(x, es, root, &format!("{at}.{k}"), strict)?);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dollar_matches_before_final_newline() {
        assert!(search("^[A-Z]+$", "ABC\n").unwrap_or(false));
        assert!(!search("^[A-Z]+$", "ABC\n\n").unwrap_or(true));
        assert!(search("^[$]$", "$").unwrap_or(false));
    }

    #[test]
    fn messages_match_python() {
        // from python3: mmschema.validate(...)
        let schema = json!({"type": "object", "required": ["a"], "properties": {"b": {"type": "integer",
            "minimum": 1}, "c": {"enum": ["x", "y"]}, "d": {"type": "string", "pattern": "^a$"}},
            "additionalProperties": false});
        let got =
            validate(&json!({"b": 0, "c": "z", "d": "b", "e": 1}), &schema).unwrap_or_default();
        assert_eq!(
            got,
            vec![
                "$: a is missing",
                "$.b: 0 < 1",
                "$.c: 'z' not in ['x', 'y']",
                "$.d: 'b' does not match ^a$",
                "$: unknown key e"
            ]
        );
        let got = validate(&json!([1]), &json!({"type": "string"})).unwrap_or_default();
        assert_eq!(got, vec!["$: 'list' is not string"]);
        let got = validate(&json!(true), &json!({"type": ["integer", "null"]})).unwrap_or_default();
        assert_eq!(got, vec!["$: True is not integer|null"]);
    }
}
