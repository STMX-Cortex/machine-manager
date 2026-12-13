// SPDX-License-Identifier: Apache-2.0
//! The vector functions of this crate (tests/vector_functions.py): input JSON in, the Python result as JSON out.

use crate::ci_github::{self, BillingFailure};
use crate::deliver_claude;
use crate::queue_fifo;
use mm_base::{MmError, Settings, pyjson};
use serde_json::{Map, Value, json};

/// The functions `vector` answers.
pub const VECTOR_FUNCTIONS: [&str; 6] = [
    "read_usage",
    "usage_resources",
    "pool_resources",
    "parse_billing",
    "parse_load_line",
    "parse_history_line",
];

fn input_error(what: impl Into<String>) -> MmError {
    MmError::new("E_INPUT", what, "pass the vector's input shape")
}

fn key<'a>(i: &'a Map<String, Value>, k: &str) -> Result<&'a Value, MmError> {
    i.get(k)
        .ok_or_else(|| input_error(format!("input {k} is missing")))
}

fn text<'a>(i: &'a Map<String, Value>, k: &str) -> Result<&'a str, MmError> {
    key(i, k)?
        .as_str()
        .ok_or_else(|| input_error(format!("input {k} is not a text")))
}

fn number(i: &Map<String, Value>, k: &str) -> Result<f64, MmError> {
    key(i, k)?
        .as_f64()
        .ok_or_else(|| input_error(format!("input {k} is not a number")))
}

/// `_drop(d, key)`: the dict without that key (None stays None).
fn drop_key(v: Option<Value>, k: &str) -> Value {
    match v {
        Some(Value::Object(mut m)) => {
            m.shift_remove(k);
            Value::Object(m)
        }
        Some(other) => other,
        None => Value::Null,
    }
}

/// This crate's vector functions; None: not this crate's function.
pub fn vector(function: &str, input: &Value, s: &Settings) -> Option<Result<Value, MmError>> {
    if !VECTOR_FUNCTIONS.contains(&function) {
        return None;
    }
    let Some(i) = input.as_object() else {
        return Some(Err(input_error("the input is not an object")));
    };
    Some(run(function, i, s))
}

fn run(function: &str, i: &Map<String, Value>, s: &Settings) -> Result<Value, MmError> {
    Ok(match function {
        "parse_billing" => {
            match ci_github::parse_billing(text(i, "text")?, text(i, "month")?, "actions linux") {
                Ok((m, g, n)) => {
                    json!({"minutes": m.normalize().fmt_f(), "gross": g.normalize().fmt_f(),
                                    "net": n.normalize().fmt_f()})
                }
                Err(BillingFailure::Billing(_)) => json!({"error": true}),
                Err(BillingFailure::Overflow) => {
                    return Err(MmError::new(
                        "E_BILLING",
                        "decimal.Overflow",
                        "Python raises here too",
                    ));
                }
            }
        }
        "read_usage" => {
            let body = match i.get("text") {
                Some(Value::String(t)) => t.clone(),
                Some(_) => return Err(input_error("input text is not a text")),
                None => pyjson::dumps_default(key(i, "state")?),
            };
            match deliver_claude::read_usage_text(&body, number(i, "now")?, s) {
                None => Value::Null,
                Some(u) => json!({"claude_5h": u.claude_5h, "claude_week": u.claude_week,
                                  "codex_week": u.codex_week, "proj": u.proj}),
            }
        }
        "usage_resources" => Value::Array(deliver_claude::usage_resources(
            key(i, "usage")?,
            key(i, "resets")?,
            number(i, "now")?,
            s,
        )?),
        "pool_resources" => {
            let gh = match key(i, "gh")? {
                Value::Null => None,
                Value::Object(m) => Some(m),
                _ => return Err(input_error("input gh is not an object")),
            };
            Value::Array(ci_github::pool_resources(
                gh,
                s,
                number(i, "now")?,
                text(i, "pool_id")?,
            )?)
        }
        "parse_load_line" => {
            let line = match key(i, "line")? {
                Value::Null => None,
                Value::String(l) => Some(l.as_str()),
                _ => return Err(input_error("input line is not a text")),
            };
            let year = key(i, "year")?
                .as_i64()
                .ok_or_else(|| input_error("input year is not an int"))?;
            drop_key(
                queue_fifo::parse_load_line(line, year).map(|x| x.to_value()),
                "t",
            )
        }
        "parse_history_line" => drop_key(
            queue_fifo::parse_history_line(text(i, "line")?).map(|x| x.to_value()),
            "end",
        ),
        _ => return Err(input_error(format!("unknown function {function}"))),
    })
}
