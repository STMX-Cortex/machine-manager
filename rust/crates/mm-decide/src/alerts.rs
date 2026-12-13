// SPDX-License-Identifier: Apache-2.0
//! Alert dedupe and repeat (mmdecide.repeat_s, alert_raise, alert_absent).

use crate::pyfmt::{PyNum, input_error, pnum_need, pnum_or, truthy};
use crate::{MmError, Settings};
use serde_json::{Map, Value};

/// `LEVELS[level]` (an unknown level is an error, as Python raises KeyError).
pub fn level_rank(level: &str) -> Result<i64, MmError> {
    mm_base::level_value(level).ok_or_else(|| input_error(format!("unknown alert level {level}")))
}

fn rank_of(v: Option<&Value>) -> Result<i64, MmError> {
    match v {
        Some(Value::String(s)) => level_rank(s),
        _ => Err(input_error("an alert level is missing or not a text")),
    }
}

/// `mmdecide.repeat_s`: seconds between repeats of an alert level (None: INFO and unknown levels never repeat).
pub fn repeat_s(level: &str, s: &Settings) -> Result<Option<f64>, MmError> {
    Ok(match level {
        "ACTION" => Some(s.num("repeat.action_minutes")? * 60.0),
        "ATTENTION" => Some(s.num("repeat.attention_hours")? * 3600.0),
        _ => None,
    })
}

/// One condition (`mmalerts._c`): key, name, level, text, value, band, worse ('up'|'down'), command, investigate.
/// `value`, `band`, `command` and `investigate` are kept as JSON (Null = None) because the entry stores them as given.
#[derive(Debug, Clone, PartialEq)]
pub struct Condition {
    pub key: String,
    pub name: String,
    pub level: String,
    pub text: String,
    pub value: Value,
    pub band: Value,
    /// "up" (the default) or "down"; any other text counts as "down", as in the Python.
    pub worse: String,
    pub command: Value,
    pub investigate: Value,
}

impl Condition {
    /// `mmalerts._c(key, name, level, text)` with the other fields at their defaults.
    pub fn new(key: &str, name: &str, level: &str, text: &str) -> Condition {
        Condition {
            key: key.into(),
            name: name.into(),
            level: level.into(),
            text: text.into(),
            value: Value::Null,
            band: Value::Null,
            worse: "up".into(),
            command: Value::Null,
            investigate: Value::Null,
        }
    }

    /// From a condition dict (key, name, level and text must be texts).
    pub fn from_value(v: &Value) -> Result<Condition, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("a condition is not an object"))?;
        let text = |k: &str| match d.get(k) {
            Some(Value::String(s)) => Ok(s.clone()),
            _ => Err(input_error(format!(
                "condition {k} is missing or not a text"
            ))),
        };
        let raw = |k: &str| d.get(k).cloned().unwrap_or(Value::Null);
        Ok(Condition {
            key: text("key")?,
            name: text("name")?,
            level: text("level")?,
            text: text("text")?,
            value: raw("value"),
            band: raw("band"),
            worse: match d.get("worse") {
                None => "up".into(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => String::new(),
            },
            command: raw("command"),
            investigate: raw("investigate"),
        })
    }

    /// The condition dict, in `_c`'s key order.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("key".into(), self.key.clone().into());
        m.insert("name".into(), self.name.clone().into());
        m.insert("level".into(), self.level.clone().into());
        m.insert("text".into(), self.text.clone().into());
        m.insert("value".into(), self.value.clone());
        m.insert("band".into(), self.band.clone());
        m.insert("worse".into(), self.worse.clone().into());
        m.insert("command".into(), self.command.clone());
        m.insert("investigate".into(), self.investigate.clone());
        Value::Object(m)
    }
}

/// The answer of `alert_raise`.
#[derive(Debug, Clone, PartialEq)]
pub struct Raised {
    pub push: bool,
    pub why: Option<String>,
    pub entry: Map<String, Value>,
    pub acked: bool,
}

impl Raised {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("push".into(), self.push.into());
        m.insert(
            "why".into(),
            self.why.clone().map_or(Value::Null, Value::from),
        );
        m.insert("entry".into(), Value::Object(self.entry.clone()));
        m.insert("acked".into(), self.acked.into());
        Value::Object(m)
    }
}

/// `mmdecide.alert_raise`: one active condition against its stored entry (None or empty when new).
pub fn alert_raise(
    entry: Option<&Map<String, Value>>,
    acked: bool,
    cond: &Condition,
    now: f64,
    s: &Settings,
) -> Result<Raised, MmError> {
    alert_raise_at(entry, acked, cond, PyNum::Float(now), s)
}

/// A setting as an exact Python number (`s[key]`).
pub(crate) fn s_pnum(s: &Settings, key: &str) -> Result<PyNum, MmError> {
    match s.get(key) {
        Some(v) => PyNum::arith(v)?,
        None => None,
    }
    .ok_or_else(|| {
        MmError::new(
            "E_SETTINGS",
            format!("setting {key} missing or not a number"),
            "mm settings show",
        )
    })
}

/// `repeat_s` with Python's exact numbers (`minutes * 60` of an int setting is an int).
fn repeat_exact(level: &str, s: &Settings) -> Result<Option<PyNum>, MmError> {
    Ok(match level {
        "ACTION" => Some(s_pnum(s, "repeat.action_minutes")?.times(PyNum::Int(60))?),
        "ATTENTION" => Some(s_pnum(s, "repeat.attention_hours")?.times(PyNum::Int(3600))?),
        _ => None,
    })
}

fn need_arith(v: &Value, what: &str) -> Result<PyNum, MmError> {
    PyNum::arith(v)?.ok_or_else(|| input_error(format!("{what} is not a number")))
}

/// `alert_raise` with `now` as an exact Python number: an int `now` is stored as an int (first, last, pushed_at),
/// as the Python stores it. Values, bands and counts are exact (R2b B2, B6).
pub fn alert_raise_at(
    entry: Option<&Map<String, Value>>,
    acked: bool,
    cond: &Condition,
    now: PyNum,
    s: &Settings,
) -> Result<Raised, MmError> {
    let level = cond.level.as_str();
    let mut acked = acked;
    let now_v = now.to_value()?;
    let (mut push, mut why): (bool, Option<&str>) = (false, None);
    let mut cur = match entry {
        Some(e) if !e.is_empty() => {
            let mut cur = e.clone();
            let lv = level_rank(level)?;
            let cur_level = cur
                .get("level")
                .ok_or_else(|| input_error("entry has no level"))?;
            let pushed_rank = rank_of(Some(cur.get("pushed_level").unwrap_or(cur_level)))?;
            if lv > pushed_rank && lv > rank_of(Some(cur_level))? {
                (push, why) = (true, Some("level rose"));
            } else if truthy(&cond.band)
                && !cond.value.is_null()
                && !cur.get("pushed_value").is_none_or(Value::is_null)
            {
                let value = need_arith(&cond.value, "condition value")?;
                let pushed = pnum_need(&cur, "pushed_value")?;
                let band = need_arith(&cond.band, "condition band")?;
                let delta = if cond.worse == "up" {
                    value.minus(pushed)?
                } else {
                    pushed.minus(value)?
                };
                if delta.ge(band) {
                    (push, why) = (true, Some("worse by a band"));
                }
            }
            if !push
                && let Some(rep) = repeat_exact(level, s)?
                && now
                    .minus(pnum_or(&cur, "pushed_at", PyNum::Int(0))?)?
                    .ge(rep)
            {
                (push, why) = (true, Some("repeat"));
            }
            cur.shift_remove("absent_since");
            cur
        }
        _ => {
            let mut cur = Map::new();
            cur.insert("key".into(), cond.key.clone().into());
            cur.insert("name".into(), cond.name.clone().into());
            cur.insert("level".into(), level.into());
            cur.insert("first".into(), now_v.clone());
            cur.insert("count".into(), 0.into());
            (push, why) = (true, Some("new"));
            cur
        }
    };
    if push && why == Some("repeat") && acked {
        push = false;
    }
    if push && matches!(why, Some("worse by a band") | Some("level rose")) {
        acked = false;
    }
    if push && level_rank(level)? == 1 && why != Some("new") {
        push = false;
    }
    cur.insert("level".into(), level.into());
    cur.insert("last".into(), now_v.clone());
    cur.insert("text".into(), cond.text.clone().into());
    cur.insert("value".into(), cond.value.clone());
    cur.insert("command".into(), cond.command.clone());
    cur.insert("investigate".into(), cond.investigate.clone());
    cur.insert("name".into(), cond.name.clone().into());
    let count = pnum_or(&cur, "count", PyNum::Int(0))
        .map_err(|_| input_error("entry count is not a number"))?
        .plus(PyNum::Int(1))?;
    cur.insert("count".into(), count.to_value()?);
    if push {
        cur.insert("pushed_at".into(), now_v);
        cur.insert("pushed_value".into(), cond.value.clone());
        cur.insert("pushed_level".into(), level.into());
    }
    Ok(Raised {
        push,
        why: if push { why.map(String::from) } else { None },
        entry: cur,
        acked,
    })
}

/// The answer of `alert_absent`.
#[derive(Debug, Clone, PartialEq)]
pub struct Absent {
    pub clear: bool,
    pub push_cleared: bool,
    pub entry: Map<String, Value>,
}

impl Absent {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("clear".into(), self.clear.into());
        m.insert("push_cleared".into(), self.push_cleared.into());
        m.insert("entry".into(), Value::Object(self.entry.clone()));
        Value::Object(m)
    }
}

/// `mmdecide.alert_absent`: a stored entry whose condition was not raised this round. It clears only after
/// repeat.clear_after_minutes absent.
pub fn alert_absent(entry: &Map<String, Value>, now: f64, s: &Settings) -> Result<Absent, MmError> {
    alert_absent_at(entry, PyNum::Float(now), s)
}

/// `alert_absent` with `now` as an exact Python number (an int `now` is stored as an int).
pub fn alert_absent_at(
    entry: &Map<String, Value>,
    now: PyNum,
    s: &Settings,
) -> Result<Absent, MmError> {
    let mut cur = entry.clone();
    if !cur.contains_key("absent_since") {
        cur.insert("absent_since".into(), now.to_value()?);
    }
    let since = pnum_need(&cur, "absent_since")?;
    let limit = s_pnum(s, "repeat.clear_after_minutes")?.times(PyNum::Int(60))?;
    if now.minus(since)?.lt(limit) {
        return Ok(Absent {
            clear: false,
            push_cleared: false,
            entry: cur,
        });
    }
    let push_cleared = rank_of(cur.get("level"))? >= 2;
    Ok(Absent {
        clear: true,
        push_cleared,
        entry: cur,
    })
}
