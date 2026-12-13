// SPDX-License-Identifier: Apache-2.0
//! The command line's own helpers, as bin/mm has them: `err`, `kv`, `emit`, `opt`, `flag`, `settings`, and the
//! printing of lines (Python `print`).

use std::io::Write as _;
use std::path::PathBuf;

use mm_base::settings::SettingsFile;
use mm_base::{MmError, Settings, py, pyjson, text};
use serde_json::{Map, Value};

/// `print(line)`: one line on standard output. A write error (a closed pipe) is ignored.
pub fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
}

/// `print(text, end="")`.
pub fn say_raw(t: &str) {
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "{t}");
    let _ = out.flush();
}

/// `err(code, what, fix, rc=2)`: one `E_CODE what; fix: how` line; the exit code.
pub fn err(code: &str, what: &str, fix: &str) -> i32 {
    say(&format!("{code} {what}; fix: {fix}"));
    2
}

/// `mmcore.MMError("E_USAGE", what, fix)`.
pub fn usage(what: impl Into<String>, fix: &str) -> MmError {
    MmError::new("E_USAGE", what, fix)
}

/// A JSON number is a Python float (not an int).
pub fn is_float(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.is_f64())
}

/// One value as `kv` writes it, before the quoting. exact: a float as repr without a trailing `.0`; else a float
/// with one decimal at most (`"%.1f"`, then the zeros and the dot dropped).
pub fn kv_text(v: &Value, exact: bool) -> String {
    match v {
        Value::Null => "none".to_string(),
        Value::Bool(b) => if *b { "yes" } else { "no" }.to_string(),
        Value::Number(n) if n.is_f64() => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            if exact {
                let r = py::float_repr(x);
                match r.strip_suffix(".0") {
                    Some(s) => s.to_string(),
                    None => r,
                }
            } else {
                py::fmt_f(x, 1)
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_string()
            }
        }
        other => py::str_of(other),
    }
}

/// A word as kv shows it: as it is when every character is one of BARE's, else JSON-quoted.
pub fn bare_or_quoted(s: &str) -> String {
    if text::is_bare(s) {
        s.to_string()
    } else {
        pyjson::quote(s)
    }
}

/// `kv(d, exact)`: `key=value` words; a value is JSON-quoted when it is empty or holds a character outside BARE.
pub fn kv_pairs<'a>(d: impl IntoIterator<Item = (&'a str, &'a Value)>, exact: bool) -> String {
    d.into_iter()
        .map(|(k, v)| format!("{k}={}", bare_or_quoted(&kv_text(v, exact))))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `kv(d)` of a list of pairs.
pub fn kv(d: &[(&str, Value)]) -> String {
    kv_pairs(d.iter().map(|(k, v)| (*k, v)), false)
}

/// `kv(d)` of a JSON object (its key order).
pub fn kv_map(d: &Map<String, Value>, exact: bool) -> String {
    kv_pairs(d.iter().map(|(k, v)| (k.as_str(), v)), exact)
}

/// `emit(as_json, obj, lines)`: one JSON object (sort_keys) with --json, else the lines.
pub fn emit(as_json: bool, obj: &Value, lines: &[String]) {
    if as_json {
        say(&pyjson::dumps_sorted(obj));
    } else {
        for line in lines {
            say(line);
        }
    }
}

/// `json.dumps(s)` of a text.
pub fn jq(s: &str) -> String {
    pyjson::quote(s)
}

/// A Python int of any size from `int(s)`: its exact decimal text (R5 B11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyInt(String);

impl PyInt {
    /// Python `int(s)` in base 10: white space around it, a sign, Unicode decimal digits, single `_` between
    /// digits. None where Python raises ValueError.
    pub fn parse(s: &str) -> Option<PyInt> {
        let t = py::strip(s, None);
        let (neg, body) = match t.chars().next() {
            Some('-') => (true, t.get(1..)?),
            Some('+') => (false, t.get(1..)?),
            _ => (false, t),
        };
        if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
            return None;
        }
        let mut digits = String::new();
        for c in body.chars().filter(|c| *c != '_') {
            let d = py::decimal_value(c)?;
            digits.push(char::from_digit(d, 10)?);
        }
        let digits = digits.trim_start_matches('0');
        Some(PyInt(match (digits.is_empty(), neg) {
            (true, _) => "0".to_string(),
            (false, true) => format!("-{digits}"),
            (false, false) => digits.to_string(),
        }))
    }

    /// The exact decimal text (`str(n)`).
    pub fn text(&self) -> &str {
        &self.0
    }

    /// The value when it fits i64.
    pub fn as_i64(&self) -> Option<i64> {
        self.0.parse().ok()
    }

    /// The value, or i64::MIN / i64::MAX beyond the range (for range checks whose text does not show the value).
    pub fn saturating(&self) -> i64 {
        self.as_i64().unwrap_or(if self.0.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        })
    }

    /// The exact JSON integer.
    pub fn value(&self) -> Result<Value, MmError> {
        mm_base::pyjson::int_value_from_text(&self.0)
    }
}

/// The arguments of one verb, with `opt` and `flag` as bin/mm has them.
#[derive(Debug, Clone, Default)]
pub struct Args(pub Vec<String>);

impl Args {
    /// `opt(args, name)`: the value after the first `name` (both removed), or None.
    pub fn opt(&mut self, name: &str) -> Result<Option<String>, MmError> {
        let Some(i) = self.0.iter().position(|a| a == name) else {
            return Ok(None);
        };
        if i.saturating_add(1) >= self.0.len() {
            return Err(usage(format!("{name} needs a value"), "mm help"));
        }
        let v: Vec<String> = self.0.drain(i..i.saturating_add(2)).collect();
        Ok(v.into_iter().nth(1))
    }

    /// `opt(args, name, default)`.
    pub fn opt_or(&mut self, name: &str, default: &str) -> Result<String, MmError> {
        Ok(self.opt(name)?.unwrap_or_else(|| default.to_string()))
    }

    /// `opt(args, name, default, int)`: the syntax checked apart from the range (R5 B11). A valid integer beyond
    /// i64 saturates, so it fails the verb's own range check with Python's text; use [`Args::opt_int_exact`]
    /// where the value itself is kept or shown.
    pub fn opt_int(&mut self, name: &str, default: i64) -> Result<i64, MmError> {
        Ok(self
            .opt_int_exact(name)?
            .map_or(default, |n| n.saturating()))
    }

    /// `opt(args, name, None, int)` as the exact Python int.
    pub fn opt_int_exact(&mut self, name: &str) -> Result<Option<PyInt>, MmError> {
        match self.opt(name)? {
            None => Ok(None),
            Some(v) => PyInt::parse(&v)
                .map(Some)
                .ok_or_else(|| not_valid(name, &v)),
        }
    }

    /// `opt(args, name, None, int)`.
    pub fn opt_int_none(&mut self, name: &str) -> Result<Option<i64>, MmError> {
        match self.opt(name)? {
            None => Ok(None),
            Some(v) => py::parse_int(&v)
                .map(Some)
                .ok_or_else(|| not_valid(name, &v)),
        }
    }

    /// `opt(args, name, default, float)` (None: no default).
    pub fn opt_float(&mut self, name: &str, default: Option<f64>) -> Result<Option<f64>, MmError> {
        match self.opt(name)? {
            None => Ok(default),
            Some(v) => py::parse_float(&v)
                .map(Some)
                .ok_or_else(|| not_valid(name, &v)),
        }
    }

    /// `flag(args, name)`: true when name was there (the first one removed).
    pub fn flag(&mut self, name: &str) -> bool {
        match self.0.iter().position(|a| a == name) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn first(&self) -> Option<&str> {
        self.0.first().map(String::as_str)
    }

    pub fn get(&self, i: usize) -> Option<&str> {
        self.0.get(i).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// `" ".join(mmcore.quoted(a) for a in args)`.
    pub fn quoted_words(&self) -> String {
        self.0
            .iter()
            .map(|a| text::quoted(a))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn not_valid(name: &str, v: &str) -> MmError {
    usage(
        format!("{name} {} is not valid", py::repr_str(v)),
        "mm help",
    )
}

/// Python `float(v)` of a JSON value: a number, a bool, or a str that `float` takes; None where Python raises.
pub fn value_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => py::parse_float(s),
        _ => None,
    }
}

/// `settings(save)`: the settings in force; E_SETTINGS when there are none.
pub fn settings(save: bool) -> Result<Settings, MmError> {
    settings_with(None, save)
}

/// `mmcore.Settings(real_slots=...)` then load(save).
pub fn settings_with(real_slots: Option<PathBuf>, save: bool) -> Result<Settings, MmError> {
    let mut st = SettingsFile::new(None, real_slots)?;
    match st.load(save) {
        Some(s) => Ok(s.clone()),
        None => Err(MmError::new(
            "E_SETTINGS",
            format!(
                "settings invalid: {}",
                st.problem.as_deref().unwrap_or("None")
            ),
            "mm check",
        )),
    }
}

/// `peek_settings()`: the settings without writing a file; the defaults when they cannot be read.
pub fn peek_settings() -> Settings {
    if let Ok(mut st) = SettingsFile::new(None, None)
        && let Some(s) = st.peek()
    {
        return s.clone();
    }
    Settings::from_flat(mm_base::settings::resolve(&mm_base::settings::defaults()))
        .unwrap_or_else(|_| Settings::defaults())
}

/// `mmcore.read_json(path, default)` with the data folder's parts; None for no file or a bad one.
pub fn read_data_json(parts: &[&str]) -> Result<Option<Value>, MmError> {
    Ok(mm_base::fs::read_json(&mm_base::paths::path(parts)?))
}

/// `read_json` of a status or control file in the data folder (R5 B7): Ok(None) where Python gives its default (no
/// file, a bad one); the port's rejections (E_JSON_NUMBER, E_JSON_UNICODE) are errors, never "missing".
pub fn read_data_json_checked(parts: &[&str]) -> Result<Option<Value>, MmError> {
    mm_base::fs::read_json_checked(&mm_base::paths::path(parts)?)
}

/// Python `round(x)` of a float as an exact int (any size; R5 B9): E_VALUE where Python raises (NaN, infinity).
pub fn round_int_value(x: f64) -> Result<Value, MmError> {
    if !x.is_finite() {
        let what = if x.is_nan() { "NaN" } else { "infinity" };
        return Err(MmError::new(
            "E_VALUE",
            format!("cannot convert float {what} to integer"),
            "correct the time in the file",
        ));
    }
    // "%.0f" rounds half to even on the exact binary value, as round() does; round(-0.4) is 0, not -0
    let t = py::fmt_f(x, 0);
    let t = if t.trim_start_matches('-').bytes().all(|b| b == b'0') {
        "0".to_string()
    } else {
        t
    };
    mm_base::pyjson::int_value_from_text(&t)
}

/// `(read_json(...) or {})` of an object: an empty map for a missing, bad or false value.
pub fn obj_or_empty(v: Option<Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// `(d.get(k) or {})` of an object value.
pub fn sub_obj(d: &Map<String, Value>, k: &str) -> Map<String, Value> {
    match d.get(k) {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    }
}

/// The path as Python prints it.
pub fn path_text(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kv_values() {
        assert_eq!(
            kv(&[
                ("a", json!(null)),
                ("b", json!(true)),
                ("c", json!(45)),
                ("d", json!(499.4)),
                ("e", json!(10.0)),
                ("f", json!("")),
                ("g", json!("a b")),
                ("h", json!(0.04)),
            ]),
            "a=none b=yes c=45 d=499.4 e=10 f=\"\" g=\"a b\" h=0"
        );
        assert_eq!(kv_text(&json!(0.04), true), "0.04");
        assert_eq!(kv_text(&json!(3.0), true), "3");
        assert_eq!(kv_text(&json!(1e16), true), "1e+16");
        assert_eq!(kv_text(&json!([1, "x"]), false), "[1, 'x']");
    }

    #[test]
    fn floats() {
        assert_eq!(py::parse_float(" 1.5 "), Some(1.5));
        assert_eq!(py::parse_float("1_0"), Some(10.0));
        assert_eq!(py::parse_float("1__0"), None);
        assert_eq!(py::parse_float("-inf"), Some(f64::NEG_INFINITY));
        assert!(py::parse_float("nan").is_some_and(f64::is_nan));
        assert_eq!(py::parse_float("x"), None);
        assert_eq!(py::parse_float(""), None);
        assert_eq!(py::parse_float("5."), Some(5.0));
        assert_eq!(py::parse_float(".5"), Some(0.5));
        assert_eq!(py::parse_float("1e3"), Some(1000.0));
    }

    #[test]
    fn opts() {
        let mut a = Args(vec![
            "--kind".into(),
            "x".into(),
            "--wide".into(),
            "--shards".into(),
        ]);
        assert_eq!(a.opt("--kind").ok().flatten().as_deref(), Some("x"));
        assert!(a.flag("--wide"));
        assert!(a.opt("--shards").is_err());
        let mut b = Args(vec!["--shards".into(), "x".into()]);
        let e = b.opt_int("--shards", 1).err().map(|e| e.to_string());
        assert_eq!(
            e.as_deref(),
            Some("E_USAGE --shards 'x' is not valid; fix: mm help")
        );
    }
}
