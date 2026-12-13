// SPDX-License-Identifier: Apache-2.0
//! mm-base: the shared base of the machine-manager Rust port (PORT.md, work group C0).
//!
//! It ports `core/mmtext.py` (module [`text`]) and the base parts of `core/mmcore.py`: errors, levels, paths, the
//! profile, files and locks, settings and time. [`py`] and [`pyjson`] give Python's number, string and JSON
//! behaviour, so that every output and file is the same as the Python reference writes it.
#![forbid(unsafe_code)]

use std::fmt;

use serde_json::Value;

pub mod fs;
pub mod hygiene;
pub mod paths;
pub mod profile;
pub mod py;
pub mod pyjson;
pub mod settings;
mod settings_schema;
pub mod text;
pub mod time;
mod unicode;

pub use settings::Settings;

/// The schema version every record carries (`mmcore.SCHEMA_VERSION`).
pub const SCHEMA_VERSION: i64 = 1;
/// The service label prefix when the profile names none (`mmcore.DEFAULT_LABEL_PREFIX`).
pub const DEFAULT_LABEL_PREFIX: &str = "com.example.machine-manager";

/// An error with a stable code, one line: `<code> <what failed>; fix: <the fix>` (Python `MMError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MmError {
    pub code: String,
    pub what: String,
    pub fix: String,
}

impl MmError {
    pub fn new(
        code: impl Into<String>,
        what: impl Into<String>,
        fix: impl Into<String>,
    ) -> MmError {
        MmError {
            code: code.into(),
            what: what.into(),
            fix: fix.into(),
        }
    }
}

impl fmt::Display for MmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}; fix: {}", self.code, self.what, self.fix)
    }
}

impl std::error::Error for MmError {}

/// The alert levels and their order (`mmdecide.LEVELS`): INFO 1, ATTENTION 2, ACTION 3.
pub const LEVELS: [(&str, i64); 3] = [("INFO", 1), ("ATTENTION", 2), ("ACTION", 3)];

/// `LEVELS[name]`: None for a name that is not a level (Python's KeyError).
pub fn level_value(name: &str) -> Option<i64> {
    LEVELS.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// `LEVELS.get(name, 0)`.
pub fn level_or_zero(name: &str) -> i64 {
    level_value(name).unwrap_or(0)
}

/// `LEVELS.get(level, 0) >= LEVELS.get(min, 0)`.
pub fn level_at_least(level: &str, min: &str) -> bool {
    level_or_zero(level) >= level_or_zero(min)
}

/// The order of two levels by `LEVELS.get(_, 0)`.
pub fn cmp_levels(a: &str, b: &str) -> std::cmp::Ordering {
    level_or_zero(a).cmp(&level_or_zero(b))
}

/// The vector functions of this crate (PORT.md, Tests): `mask` and `parse_delete_line`. None for any other name.
pub fn vector(function: &str, input: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
    match function {
        "mask" => Some(match input.get("text") {
            Some(Value::String(t)) => Ok(Value::String(text::mask(t))),
            Some(other) => Ok(other.clone()), // mmtext.mask returns a value that is not a str as it is
            None => Err(missing_input("mask", "text")),
        }),
        "parse_delete_line" => Some(match input.get("line") {
            Some(Value::String(line)) => {
                fs::parse_delete_line(line).map(|r| r.map_or(Value::Null, |d| d.to_value()))
            }
            Some(_) => Err(MmError::new(
                "E_VECTOR",
                "parse_delete_line: line is not a string",
                "give the line as a string",
            )),
            None => Err(missing_input("parse_delete_line", "line")),
        }),
        _ => None,
    }
}

fn missing_input(function: &str, key: &str) -> MmError {
    MmError::new(
        "E_VECTOR",
        format!("{function}: the input has no {key}"),
        "give the input as tests/vector_functions.py does",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_line() {
        let e = MmError::new("E_X", "it broke", "do this");
        assert_eq!(e.to_string(), "E_X it broke; fix: do this");
    }

    #[test]
    fn levels() {
        assert_eq!(level_value("ACTION"), Some(3));
        assert_eq!(level_value("x"), None);
        assert_eq!(level_or_zero("x"), 0);
        assert!(level_at_least("ACTION", "ATTENTION"));
        assert!(!level_at_least("INFO", "ATTENTION"));
        assert_eq!(cmp_levels("INFO", "ACTION"), std::cmp::Ordering::Less);
    }
}
