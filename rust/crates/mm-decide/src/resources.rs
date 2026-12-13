// SPDX-License-Identifier: Apache-2.0
//! Resources (`mm resources`): mmdecide.queue_idle, status_fresh, cap_records, machine_resource, resource_row and
//! their constants. The records are free-form JSON from other writers (schemas/resource.schema.json), read None-safe.

use crate::pyfmt::{PyNum, cut, fmt_f, number};
use crate::{MmError, Settings, py};
use mm_base::pyjson;
use serde_json::{Map, Value};

/// `mmdecide.STATES`.
pub const STATES: [&str; 5] = ["GREEN", "STEADY", "AMBER", "RED", "UNKNOWN"];
/// Records read per resources.json and per `mm resources`.
pub const RECORDS_MAX: usize = 1000;
/// Raw `values` entries read per record.
pub const VALUES_MAX: usize = 64;
/// Keys a `values` entry never takes.
pub const FIXED: [&str; 20] = [
    "resource",
    "id",
    "parent",
    "location",
    "time",
    "read_time",
    "stale_after_s",
    "state",
    "why",
    "capacity",
    "load",
    "values",
    "unit",
    "total",
    "left",
    "reserve",
    "running",
    "queued",
    "age_s",
    "fresh",
];

fn word_like(v: &str, max_rest: usize, dash: bool) -> bool {
    let mut chars = v.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest: Vec<char> = chars.collect();
    first.is_ascii_lowercase()
        && rest.len() <= max_rest
        && rest.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || (dash && *c == '-')
        })
}

/// `WORD.fullmatch(v)`: `[a-z][a-z0-9_-]{0,31}` (resource, location and unit words).
pub fn is_word(v: &str) -> bool {
    word_like(v, 31, true)
}

/// `VALUE_KEY.fullmatch(v)`: `[a-z][a-z0-9_]{0,39}` (a `values` key).
pub fn is_value_key(v: &str) -> bool {
    word_like(v, 39, false)
}

/// `_num`: a finite number (not a bool), as given (an int stays an int), else None.
fn num(v: Option<&Value>) -> Option<Value> {
    match v {
        Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => {
            Some(Value::Number(n.clone()))
        }
        _ => None,
    }
}

fn opt(v: Option<Value>) -> Value {
    v.unwrap_or(Value::Null)
}

/// `_int`: `int(round(v))` of a `_num` (half to even), else None. An int stays the same exact int at any size; a
/// float becomes the exact int of its rounded value (R2b B6: no f64 fallback, no i64 limit).
fn int(v: Option<&Value>) -> Result<Option<Value>, MmError> {
    let Some(v) = num(v) else {
        return Ok(None);
    };
    match &v {
        Value::Number(n) if pyjson::is_int(n) => Ok(Some(v)),
        Value::Number(n) => int_f(pyjson::number_to_f64(n)?),
        _ => Ok(None),
    }
}

/// `_int` of a computed float: None when it is not finite (`_num`), else the exact int of `round(x)`.
fn int_f(x: f64) -> Result<Option<Value>, MmError> {
    if !x.is_finite() {
        return Ok(None);
    }
    // fmt_f(.., 0) is the exact decimal text of the rounded float, half to even (as Python's round)
    pyjson::int_value_from_text(&py::fmt_f(x.round_ties_even(), 0)).map(Some)
}

/// `_r1`: `round(float(v), 1)` of a `_num`, else None.
fn r1(v: Option<&Value>) -> Result<Option<Value>, MmError> {
    let Some(Value::Number(n)) = num(v) else {
        return Ok(None);
    };
    let x = pyjson::number_to_f64(&n)?;
    pyjson::float_value(py::round_checked(x, 1)?).map(Some)
}

/// `_text`: a non-empty text cut to `limit` code points, else None.
fn text(v: Option<&Value>, limit: usize) -> Option<Value> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(Value::from(cut(s, limit))),
        _ => None,
    }
}

fn word(v: Option<&Value>) -> Option<Value> {
    match v {
        Some(Value::String(s)) if is_word(s) => Some(Value::from(s.clone())),
        _ => None,
    }
}

fn dict(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

fn age(now: f64, t: Option<&Value>) -> Option<f64> {
    num(t).and_then(|v| number(&v)).map(|t| now - t)
}

/// `mmdecide.queue_idle`: the IDLE_ROOM condition for one tick (slots, fewer held, nothing waiting, GREEN). A count
/// that is not an int counts as not idle.
pub fn queue_idle(slots: &Value, busy: &Value, waiting: &Value, state: &str) -> bool {
    let n = |v: &Value| match v {
        Value::Number(n) => n.as_i64(),
        _ => None,
    };
    match (n(slots), n(busy), n(waiting)) {
        (Some(sl), Some(b), Some(w)) => sl != 0 && b < sl && w == 0 && state == "GREEN",
        _ => false,
    }
}

/// `mmdecide.ready_free(would, busy)`: free slots for IDLE_WITH_WORK, `max(0, would - busy)`, from the numbers
/// `mm status` prints (slots_would, busy). 0 when either is not an int (a bool is not). An int beyond i64 is
/// E_RANGE (PORT.md exception 5; Python keeps a big int).
pub fn ready_free(would: Option<&Value>, busy: Option<&Value>) -> Result<i64, MmError> {
    let n = |v: Option<&Value>| -> Result<Option<i64>, MmError> {
        match v {
            Some(Value::Number(x)) if mm_base::pyjson::is_int(x) => {
                mm_base::pyjson::number_to_i64(x).map(Some)
            }
            _ => Ok(None),
        }
    };
    match (n(would)?, n(busy)?) {
        (Some(w), Some(b)) => w.checked_sub(b).map(|d| d.max(0)).ok_or_else(|| {
            MmError::new(
                "E_RANGE",
                "would - busy is outside the 64-bit range",
                "check the slot counts",
            )
        }),
        _ => Ok(0),
    }
}

/// `mmdecide.ready_since(since, free, ready, now)`: the IDLE_WITH_WORK timer for one tick: None when no slot is
/// free or no ready unit waits; else the start kept (since), or now when it starts on this tick.
pub fn ready_since(since: Option<f64>, free: i64, ready: i64, now: f64) -> Option<f64> {
    if free <= 0 || ready <= 0 {
        return None;
    }
    Some(since.unwrap_or(now))
}

/// `mmdecide.status_fresh`: a record by its `time`, younger than other.status_fresh_s (a future time is fresh).
pub fn status_fresh(rec: &Value, now: f64, s: &Settings) -> Result<bool, MmError> {
    let d = dict(Some(rec));
    match age(now, d.get("time")) {
        None => Ok(false),
        Some(a) => Ok(a < s.num("other.status_fresh_s")?),
    }
}

/// `mmdecide.cap_records`: at most RECORDS_MAX resource records (the dict entries of `recs`; not a list: none); over
/// the cap, the first RECORDS_MAX - 1 and one UNKNOWN record that counts the ones left out (time: `t`).
pub fn cap_records(recs: &Value, t: &Value) -> Vec<Value> {
    let Value::Array(recs) = recs else {
        return Vec::new();
    };
    if recs.len() <= RECORDS_MAX {
        return recs.iter().filter(|r| r.is_object()).cloned().collect();
    }
    let keep = RECORDS_MAX.saturating_sub(1);
    let mut out: Vec<Value> = recs
        .iter()
        .take(keep)
        .filter(|r| r.is_object())
        .cloned()
        .collect();
    let mut m = Map::new();
    m.insert("resource".into(), "file".into());
    m.insert("id".into(), "resources.json".into());
    m.insert("location".into(), Value::Null);
    m.insert("time".into(), opt(num(Some(t))));
    m.insert("read_time".into(), Value::Null);
    m.insert("stale_after_s".into(), Value::Null);
    m.insert("state".into(), "UNKNOWN".into());
    m.insert(
        "why".into(),
        format!("{} records left out", recs.len().saturating_sub(keep)).into(),
    );
    out.push(Value::Object(m));
    out
}

/// Rebuild `user_yield` from the 6 known keys with strict type/range checks (R2-5 S4; `last_active_epoch` contract 5.3).
/// Returns `None` (drop the object) when missing, not an object, or `state` is not one of the 6 known words.
fn sanitize_user_yield(v: Option<&Value>) -> Option<Value> {
    let m = v?.as_object()?;
    let state = m.get("state").and_then(Value::as_str)?;
    crate::user_yield::YieldState::parse(state)?;
    let cap = match m.get("cap") {
        Some(v) if pyjson::value_is_int(v) => v
            .as_i64()
            .filter(|n| (1..=16).contains(n))
            .map_or(Value::Null, Value::from),
        _ => Value::Null,
    };
    let reasons: Vec<Value> = match m.get("reasons") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .take(8)
            .map(|s| Value::from(cut(s, 200)))
            .collect(),
        _ => Vec::new(),
    };
    let drain_eta_s = match m.get("drain_eta_s") {
        Some(v) if pyjson::value_is_int(v) => v
            .as_i64()
            .filter(|n| *n >= 0)
            .map_or(Value::Null, Value::from),
        _ => Value::Null,
    };
    let since = opt(num(m.get("since")));
    let mut out = Map::new();
    out.insert("state".into(), Value::String(state.to_string()));
    out.insert("cap".into(), cap);
    out.insert("reasons".into(), Value::Array(reasons));
    out.insert("drain_eta_s".into(), drain_eta_s);
    out.insert("since".into(), since);
    // contract 5.3: integer Unix seconds >= 0, else null
    let last_active = match m.get(crate::user_yield::LAST_ACTIVE_KEY) {
        Some(v) if pyjson::value_is_int(v) => v
            .as_i64()
            .filter(|n| *n >= 0)
            .map_or(Value::Null, Value::from),
        _ => Value::Null,
    };
    out.insert(crate::user_yield::LAST_ACTIVE_KEY.into(), last_active);
    Some(Value::Object(out))
}

/// `mmdecide.machine_resource`: the machine's resource record from status.json (`st`, or None) at read time; `mid`:
/// the profile's machine id. idle and idle_min are None unless the status is fresh.
pub fn machine_resource(
    st: &Value,
    mid: &Value,
    now: f64,
    s: &Settings,
) -> Result<Map<String, Value>, MmError> {
    let d = dict(Some(st));
    let facts = dict(d.get("facts"));
    let r = dict(d.get("readings"));
    let fresh = status_fresh(&Value::Object(d.clone()), now, s)?;
    let ram = num(facts.get("ram_mb")).and_then(|v| number(&v));
    let free = num(r.get("free_pct")).and_then(|v| number(&v));
    let idle = num(d.get("idle_minutes"));
    let slots = int(d.get("slots"))?;
    let busy = int(d.get("busy"))?;
    let why = if d.is_empty() {
        Value::from("no status.json")
    } else if d.get("state").and_then(Value::as_str) != Some("GREEN") {
        let reasons: Vec<&str> = match d.get("reasons") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let w = cut(&reasons.join("; "), 200);
        if w.is_empty() {
            Value::Null
        } else {
            Value::from(w)
        }
    } else {
        Value::Null
    };
    let ram_avail = match (free, ram) {
        (Some(f), Some(rm)) => int_f(f / 100.0 * rm)?,
        _ => None,
    };
    let values: [(&str, Value); 11] = [
        ("cores", opt(int(facts.get("cores"))?)),
        ("p_cores", opt(int(facts.get("p_cores"))?)),
        ("e_cores", opt(int(facts.get("e_cores"))?)),
        ("cpu_model", opt(text(facts.get("cpu_model"), 120))),
        ("ram_mb", opt(int(facts.get("ram_mb"))?)),
        ("ram_avail_mb", opt(ram_avail)),
        ("disk_gb_total", opt(r1(facts.get("disk_gb_total"))?)),
        ("disk_free_gb", opt(r1(d.get("disk_gb"))?)),
        ("cpu_pct", opt(r1(r.get("cpu_pct"))?)),
        (
            "idle",
            if fresh {
                Value::Bool(idle.is_some())
            } else {
                Value::Null
            },
        ),
        (
            "idle_min",
            if fresh {
                opt(int(idle.as_ref())?)
            } else {
                Value::Null
            },
        ),
    ];
    // Python: slots - busy of two ints, exact (R2b B6)
    let left = match (&slots, &busy) {
        (Some(a), Some(b)) => match (PyNum::of(a)?, PyNum::of(b)?) {
            (Some(a), Some(b)) => a.minus(b)?.to_value()?,
            _ => Value::Null,
        },
        _ => Value::Null,
    };
    let mut cap = Map::new();
    cap.insert("unit".into(), "slots".into());
    cap.insert("total".into(), opt(slots));
    cap.insert("left".into(), left);
    cap.insert("reserve".into(), Value::Null);
    let mut load = Map::new();
    load.insert("running".into(), opt(int(d.get("calls"))?));
    load.insert("queued".into(), opt(int(d.get("waiting"))?));
    let id = text(d.get("machine_id"), 120).or_else(|| text(Some(mid), 120));
    let time = d.get("time").cloned().unwrap_or(Value::Null);
    let mut out = Map::new();
    out.insert("resource".into(), "machine".into());
    out.insert("id".into(), opt(id));
    out.insert("location".into(), "local".into());
    out.insert("time".into(), time.clone());
    out.insert("read_time".into(), time);
    out.insert("stale_after_s".into(), Value::Null);
    out.insert(
        "state".into(),
        d.get("state").cloned().unwrap_or(Value::Null),
    );
    out.insert("why".into(), why);
    out.insert("capacity".into(), Value::Object(cap));
    out.insert("load".into(), Value::Object(load));
    let vals = values
        .into_iter()
        .map(|(k, v)| {
            let mut e = Map::new();
            e.insert("key".into(), k.into());
            e.insert("value".into(), v);
            Value::Object(e)
        })
        .collect();
    out.insert("values".into(), Value::Array(vals));
    if let Some(uy) = sanitize_user_yield(d.get("user_yield")) {
        out.insert("user_yield".into(), uy);
    }
    Ok(out)
}

/// `_fresh`: (fresh, why) for a record: its own `time`, then its writer's read rule (`stale_after_s`).
fn fresh_of(
    d: &Map<String, Value>,
    now: f64,
    s: &Settings,
) -> Result<(bool, Option<String>), MmError> {
    let t = num(d.get("time")).and_then(|v| number(&v));
    let limit = d.get("stale_after_s").filter(|v| !v.is_null());
    let read = num(d.get("read_time")).and_then(|v| number(&v));
    let Some(t) = t else {
        return Ok((false, Some("no record time".into())));
    };
    if !status_fresh(&Value::Object(d.clone()), now, s)? {
        return Ok((false, Some(format!("record {} s old", fmt_f(now - t, 0)))));
    }
    if let Some(limit) = limit {
        let Some(lim) = num(Some(limit))
            .and_then(|v| number(&v))
            .filter(|l| *l >= 0.0)
        else {
            return Ok((false, Some("bad stale_after_s".into())));
        };
        let Some(read) = read else {
            return Ok((false, Some("no read".into())));
        };
        if now - read > lim {
            return Ok((false, Some(format!("read {} s old", fmt_f(now - read, 0)))));
        }
    }
    Ok((true, None))
}

/// `_value`: a `values` entry's value: None, a bool, a finite number, a text (cut to 120), else None.
fn value_of(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Bool(b)) => Value::Bool(*b),
        Some(Value::Number(_)) => opt(num(v)),
        Some(Value::String(_)) => opt(text(v, 120)),
        Some(_) => Value::Null,
    }
}

/// `mmdecide.resource_row`: one `mm resources` row (ordered keys) from one resource record. Keys: resource id
/// [parent] location state [unit total left reserve] [running queued] <values, in order> age_s fresh [why].
pub fn resource_row(rec: &Value, now: f64, s: &Settings) -> Result<Map<String, Value>, MmError> {
    let d = dict(Some(rec));
    let (fresh, fresh_why) = fresh_of(&d, now, s)?;
    let mut state = d.get("state").cloned().unwrap_or(Value::Null);
    let mut state_why: Option<&str> = None;
    if !state.is_null() && !state.as_str().is_some_and(|x| STATES.contains(&x)) {
        state = "UNKNOWN".into();
        state_why = Some("state word not known");
    }
    let mut row = Map::new();
    row.insert("resource".into(), opt(word(d.get("resource"))));
    row.insert("id".into(), opt(text(d.get("id"), 120)));
    if d.contains_key("parent") {
        row.insert("parent".into(), opt(text(d.get("parent"), 120)));
    }
    row.insert("location".into(), opt(word(d.get("location"))));
    row.insert("state".into(), if fresh { state } else { "UNKNOWN".into() });
    if let Some(Value::Object(cap)) = d.get("capacity") {
        row.insert("unit".into(), opt(word(cap.get("unit"))));
        row.insert("total".into(), opt(num(cap.get("total"))));
        row.insert("left".into(), opt(num(cap.get("left"))));
        row.insert("reserve".into(), opt(num(cap.get("reserve"))));
    }
    if let Some(Value::Object(load)) = d.get("load") {
        row.insert("running".into(), opt(int(load.get("running"))?));
        row.insert("queued".into(), opt(int(load.get("queued"))?));
    }
    if let Some(Value::Array(values)) = d.get("values") {
        for e in values.iter().take(VALUES_MAX) {
            let Some(Value::String(k)) = e.as_object().and_then(|e| e.get("key")) else {
                continue;
            };
            if is_value_key(k) && !FIXED.contains(&k.as_str()) && !row.contains_key(k) {
                row.insert(k.clone(), value_of(e.get("value")));
            }
        }
    }
    let read = num(d.get("read_time")).and_then(|v| number(&v));
    row.insert(
        "age_s".into(),
        match read {
            Some(r) => opt(int_f(now - r)?),
            None => Value::Null,
        },
    );
    row.insert("fresh".into(), Value::Bool(fresh));
    let writer_why = d.get("why").and_then(Value::as_str);
    let parts: Vec<&str> = [fresh_why.as_deref(), state_why, writer_why]
        .into_iter()
        .flatten()
        .filter(|x| !x.is_empty())
        .collect();
    let why = cut(&parts.join("; "), 200);
    if !why.is_empty() {
        row.insert("why".into(), why.into());
    }
    if d.get("resource").and_then(Value::as_str) == Some("machine")
        && let Some(uy) = sanitize_user_yield(d.get("user_yield"))
    {
        row.insert("user_yield".into(), uy);
    }
    Ok(row)
}
