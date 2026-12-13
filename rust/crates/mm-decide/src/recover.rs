// SPDX-License-Identifier: Apache-2.0
//! Self-recovery decisions (mmdecide.sample_problems, self_check, crash_loop, resume_targets, reboot_check).

use crate::pyfmt::{
    PyNum, arith, fmt_d, fmt_f, fmt_g, get_num, input_error, number, opt_num, pnum_need, py_repr,
    py_str, truthy,
};
use crate::slots::py_int_text;
use crate::{MmError, Settings};
use serde_json::{Map, Number, Value};

/// `mmdecide.SAMPLE_KEYS`.
pub const SAMPLE_KEYS: [&str; 7] = [
    "free_pct",
    "swap_total_mb",
    "swap_used_mb",
    "comp_mb",
    "pressure",
    "load1",
    "load5",
];

/// `mmdecide.sample_problems`: readings that are missing or impossible in one memory sample (empty = fine).
pub fn sample_problems(sample: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    // Python num(): None for a missing value, False (here Err) for a value that is not a number.
    let num = |k: &str, out: &mut Vec<String>| -> Option<Result<f64, ()>> {
        let v = sample.get(k)?;
        if v.is_null() {
            return None;
        }
        match number(v) {
            Some(x) => Some(Ok(x)),
            None => {
                out.push(format!("{k} {} is not a number", py_repr(v)));
                Some(Err(()))
            }
        }
    };
    let linux = sample.get("linux").is_some_and(truthy);
    let psi = sample.get("psi_supported").is_none_or(truthy);
    let keys: Vec<&str> = if linux {
        SAMPLE_KEYS
            .iter()
            .copied()
            .filter(|k| *k != "comp_mb" && (*k != "pressure" || psi))
            .collect()
    } else {
        SAMPLE_KEYS.to_vec()
    };
    let mut vals: Vec<(&str, f64)> = Vec::new();
    for k in keys {
        match num(k, &mut out) {
            None => out.push(format!("{k} missing")),
            Some(Ok(v)) => vals.push((k, v)),
            Some(Err(())) => {}
        }
    }
    let val = |k: &str| vals.iter().find(|(name, _)| *name == k).map(|(_, v)| *v);
    for k in ["swap_total_mb", "swap_used_mb", "comp_mb", "load1", "load5"] {
        if let Some(v) = val(k)
            && v < 0.0
        {
            out.push(format!("{k} {} is negative", fmt_g(v)));
        }
    }
    if let Some(f) = val("free_pct")
        && !(0.0..=100.0).contains(&f)
    {
        out.push(format!("free_pct {} outside 0..100", fmt_g(f)));
    }
    if let (Some(u), Some(t)) = (val("swap_used_mb"), val("swap_total_mb"))
        && u > t * 1.01 + 1.0
    {
        out.push(format!(
            "swap used {} MB above its total {} MB",
            fmt_g(u),
            fmt_g(t)
        ));
    }
    if let Some(p) = val("pressure")
        && !(p == 1.0 || p == 2.0 || p == 4.0)
    {
        out.push(format!("pressure level {} is not 1, 2 or 4", fmt_g(p)));
    }
    // `seg not in (None, False)`: 0 equals False, so a 0 is skipped (it is inside the range anyway)
    if let Some(Ok(seg)) = num("seg_pct", &mut out)
        && seg != 0.0
        && !(0.0..=100.5).contains(&seg)
    {
        out.push(format!("seg_pct {} outside 0..100", fmt_g(seg)));
    }
    out
}

/// The supervisor's own consecutive counts (kept by the caller).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelfState {
    pub slow: i64,
    pub bad: i64,
}

impl SelfState {
    pub fn from_value(v: &Value) -> Result<SelfState, MmError> {
        let Some(d) = v.as_object() else {
            return Ok(SelfState::default()); // `state or {}`
        };
        // typed i64 counters: an int outside i64 is E_RANGE, a float E_TYPE (PORT.md exception 5; never clamped)
        let n = |k: &str| match d.get(k) {
            None => Ok(0),
            Some(Value::Bool(b)) => Ok(i64::from(*b)),
            Some(Value::Number(n)) => mm_base::pyjson::number_to_i64(n),
            Some(_) => Err(input_error(format!("self-check state {k} is not a number"))),
        };
        Ok(SelfState {
            slow: n("slow")?,
            bad: n("bad")?,
        })
    }
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("slow".into(), self.slow.into());
        m.insert("bad".into(), self.bad.into());
        Value::Object(m)
    }
}

fn counter_range(k: &str) -> MmError {
    MmError::new(
        "E_RANGE",
        format!("self-check {k} + 1 is outside the 64-bit range"),
        "reset the self-check state",
    )
}

/// The input of `self_check`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SelfInput {
    pub now: f64,
    /// None: not read this tick.
    pub rss_mb: Option<f64>,
    pub tick_s: f64,
    /// Failed ticks in a row.
    pub tick_errors: f64,
    pub reading_problems: Vec<String>,
    /// Only `Some(false)` counts as not writable (Python `is False`).
    pub data_writable: Option<bool>,
    pub data_free_mb: Option<f64>,
    pub slot_changes: Vec<f64>,
    /// In safe mode now.
    pub safe: bool,
    /// The last `mm on` / `mm restart --clear-safe` (epoch s), or None: only the slot changes after it count.
    pub cleared_at: Option<f64>,
}

impl SelfInput {
    pub fn from_map(d: &Map<String, Value>) -> Result<SelfInput, MmError> {
        let list = |k: &str| match d.get(k) {
            Some(Value::Array(a)) => Ok(a.as_slice()),
            None => Ok(&[][..]),
            Some(_) => Err(input_error(format!("{k} is not a list"))),
        };
        Ok(SelfInput {
            now: get_num(d, "now", 0.0)?,
            rss_mb: opt_num(d, "rss_mb")?,
            tick_s: get_num(d, "tick_s", 0.0)?,
            tick_errors: get_num(d, "tick_errors", 0.0)?,
            reading_problems: list("reading_problems")?.iter().map(py_str).collect(),
            data_writable: match d.get("data_writable") {
                Some(Value::Bool(b)) => Some(*b),
                _ => None,
            },
            data_free_mb: opt_num(d, "data_free_mb")?,
            slot_changes: list("slot_changes")?
                .iter()
                .map(|t| {
                    arith(t).ok_or_else(|| {
                        input_error("slot_changes holds a value that is not a number")
                    })
                })
                .collect::<Result<_, _>>()?,
            safe: d.get("safe").is_some_and(truthy),
            // isinstance(cleared, (int, float)) and not a bool; anything else is no clear
            cleared_at: match d.get("cleared_at") {
                // an int too large for a float compares by its sign (Python compares exactly)
                Some(Value::Number(n)) => Some(mm_base::pyjson::number_to_f64(n).unwrap_or(
                    if n.as_str().starts_with('-') {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    },
                )),
                _ => None,
            },
        })
    }
}

/// The answer of `self_check`: action ok, restart, safe or alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfCheck {
    pub state: SelfState,
    pub action: String,
    pub reasons: Vec<String>,
}

impl SelfCheck {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("state".into(), self.state.to_value());
        m.insert("action".into(), self.action.clone().into());
        m.insert("reasons".into(), Value::from(self.reasons.clone()));
        Value::Object(m)
    }
}

/// `mmdecide.self_check`: the supervisor's check of itself, once per tick.
pub fn self_check(state: &SelfState, inp: &SelfInput, s: &Settings) -> Result<SelfCheck, MmError> {
    let max_tick = s.num("self.max_tick_s")?;
    let slow = if inp.tick_s > max_tick {
        state
            .slow
            .checked_add(1)
            .ok_or_else(|| counter_range("slow"))?
    } else {
        0
    };
    let bad = if inp.reading_problems.is_empty() {
        0
    } else {
        state
            .bad
            .checked_add(1)
            .ok_or_else(|| counter_range("bad"))?
    };
    let mut restart: Vec<String> = Vec::new();
    let mut safe: Vec<String> = Vec::new();
    if let Some(rss) = inp.rss_mb {
        let limit = s.num("self.max_rss_mb")?;
        if rss > limit {
            restart.push(format!(
                "own memory {} MB above {} MB",
                fmt_f(rss, 0),
                fmt_g(limit)
            ));
        }
    }
    if slow as f64 >= s.num("self.slow_ticks")? {
        restart.push(format!(
            "{slow} ticks in a row took over {} s",
            fmt_g(max_tick)
        ));
    }
    let bad_ticks = s.num("self.bad_reading_ticks")?;
    if inp.tick_errors >= bad_ticks {
        restart.push(format!("{} ticks in a row failed", fmt_d(inp.tick_errors)?));
    }
    if bad as f64 >= bad_ticks {
        let first = inp.reading_problems.first().cloned().unwrap_or_default();
        safe.push(format!("readings wrong {bad} ticks in a row: {first}"));
    }
    if inp.data_writable == Some(false) {
        safe.push("the data folder is not writable".into());
    }
    if let Some(free) = inp.data_free_mb {
        let limit = s.num("self.min_free_mb")?;
        if free < limit {
            safe.push(format!(
                "the data folder's disk has {} MB free, below {} MB",
                fmt_f(free, 0),
                fmt_g(limit)
            ));
        }
    }
    // no clear, or one later than now (the clock went back): every change of the hour counts
    let cleared = inp.cleared_at.filter(|c| *c <= inp.now);
    let changes = inp
        .slot_changes
        .iter()
        .filter(|t| inp.now - **t < 3600.0 && cleared.is_none_or(|c| **t > c))
        .count();
    let max_changes = s.num("self.max_slot_changes_per_hour")?;
    if changes as f64 > max_changes {
        safe.push(format!(
            "the slot count changed {changes} times in the last hour (limit {})",
            fmt_d(max_changes)?
        ));
    }
    let any_safe = !safe.is_empty();
    let any_restart = !restart.is_empty();
    let mut reasons = safe;
    reasons.extend(restart);
    let action = if inp.safe {
        if reasons.is_empty() { "ok" } else { "alert" }
    } else if any_safe {
        "safe"
    } else if any_restart {
        "restart"
    } else {
        "ok"
    };
    Ok(SelfCheck {
        state: SelfState { slow, bad },
        action: action.into(),
        reasons,
    })
}

/// The answer of `crash_loop`.
#[derive(Debug, Clone, PartialEq)]
pub struct CrashLoop {
    /// The starts kept, sorted; each number as given (an int stays an int).
    pub starts: Vec<Number>,
    pub safe: bool,
}

impl CrashLoop {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert(
            "starts".into(),
            Value::Array(self.starts.iter().cloned().map(Value::Number).collect()),
        );
        m.insert("safe".into(), self.safe.into());
        Value::Object(m)
    }
}

/// `mmdecide.crash_loop`: unclean starts inside self.crash_loop_minutes; safe at self.crash_loop_starts or more.
pub fn crash_loop(starts: &[Number], now: f64, s: &Settings) -> Result<CrashLoop, MmError> {
    let window = s.num("self.crash_loop_minutes")? * 60.0;
    let mut kept: Vec<(f64, Number)> = starts
        .iter()
        .filter_map(|n| n.as_f64().map(|t| (t, n.clone())))
        .filter(|(t, _)| {
            let age = now - t;
            0.0 <= age && age < window
        })
        .collect();
    kept.sort_by(|a, b| a.0.total_cmp(&b.0));
    let safe = kept.len() as f64 >= s.num("self.crash_loop_starts")?;
    Ok(CrashLoop {
        starts: kept.into_iter().map(|(_, n)| n).collect(),
        safe,
    })
}

/// Python `==` between JSON values (1 == 1.0 == True; dicts by keys and values).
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
        // numbers (and bools) by their exact Python values: 9007199254740993 != 9007199254740992 (R2b B2)
        _ => match (PyNum::arith(a), PyNum::arith(b)) {
            (Ok(Some(x)), Ok(Some(y))) => x.same(y),
            // an int beyond the exact stopgap range: equal only with the same int text
            (Err(_), _) | (_, Err(_)) => match (a, b) {
                (Value::Number(x), Value::Number(y)) => {
                    mm_base::pyjson::is_int(x)
                        && mm_base::pyjson::is_int(y)
                        && mm_base::pyjson::number_text(x) == mm_base::pyjson::number_text(y)
                }
                _ => false,
            },
            _ => false,
        },
    }
}

/// `mmdecide.resume_targets`: the pids to continue (each paused pid whose start time now is the one recorded at the
/// pause). paused, current: {pid text: start time text or None}.
pub fn resume_targets(
    paused: &Map<String, Value>,
    current: &Map<String, Value>,
) -> Result<Vec<i64>, MmError> {
    let mut out: Vec<i64> = Vec::new();
    for (p, st) in paused {
        if truthy(st) && current.get(p).is_some_and(|c| py_eq(c, st)) {
            out.push(
                py_int_text(p)
                    .ok_or_else(|| input_error(format!("invalid literal for int(): {p}")))?,
            );
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// The answer of `reboot_check`.
#[derive(Debug, Clone, PartialEq)]
pub struct Reboot {
    pub level: String,
    pub text: String,
    /// `now - boot_time`, a JSON number of Python's kind (an int when both are ints).
    pub uptime_s: Value,
    /// `now - last_tick`, or null when the last tick is unknown.
    pub down_s: Value,
    pub new_panics: Vec<String>,
}

impl Reboot {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("level".into(), self.level.clone().into());
        m.insert("text".into(), self.text.clone().into());
        m.insert("uptime_s".into(), self.uptime_s.clone());
        m.insert("down_s".into(), self.down_s.clone());
        m.insert("new_panics".into(), Value::from(self.new_panics.clone()));
        Value::Object(m)
    }
}

fn texts(v: Option<&Value>) -> Result<Vec<Value>, MmError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) if !truthy(v) => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a.clone()),
        Some(_) => Err(input_error("a list was expected")),
    }
}

/// `mmdecide.reboot_check`: a reboot seen at the supervisor's start. prev: the record the last run kept (boot_time,
/// last_tick, last_state, last_slots, panics) or None; cur: boot_time, now, panics (file names), missing_jobs.
pub fn reboot_check(
    prev: Option<&Map<String, Value>>,
    cur: &Map<String, Value>,
) -> Result<Option<Reboot>, MmError> {
    let Some(prev) = prev.filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let boot = |d: &Map<String, Value>| match d.get("boot_time") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => pnum_need(d, "boot_time").map(Some),
    };
    let (Some(pb), Some(cb)) = (boot(prev)?, boot(cur)?) else {
        return Ok(None);
    };
    let diff = cb.minus(pb)?;
    let lim = PyNum::Int(2);
    if diff.lt(lim) && PyNum::Int(-2).lt(diff) {
        return Ok(None); // abs(diff) < 2
    }
    let now = pnum_need(cur, "now")?;
    let up = now.minus(cb)?;
    let down = match prev.get("last_tick") {
        Some(v) if truthy(v) => Some(now.minus(pnum_need(prev, "last_tick")?)?),
        _ => None,
    };
    let old = texts(prev.get("panics"))?;
    let cur_panics = cur.get("panics").filter(|v| !v.is_null());
    let mut new: Vec<String> = texts(cur_panics)?
        .iter()
        .filter(|p| !old.iter().any(|o| py_eq(o, p)))
        .map(py_str)
        .collect();
    new.sort();
    let miss: Vec<String> = texts(cur.get("missing_jobs"))?.iter().map(py_str).collect();
    let mut parts = vec![format!(
        "Mac rebooted: up {} min",
        fmt_f(up.to_f64() / 60.0, 0)
    )];
    parts.push(format!(
        "tool down {}",
        down.map_or_else(
            || "unknown".to_string(),
            |d| format!("{} min", fmt_f(d.to_f64() / 60.0, 0))
        )
    ));
    let last_state = match prev.get("last_state") {
        Some(v) if truthy(v) => py_str(v),
        _ => "?".into(),
    };
    let last_slots = match prev.get("last_slots") {
        None | Some(Value::Null) => "?".into(),
        Some(v) => py_str(v),
    };
    parts.push(format!("before: {last_state} slots {last_slots}"));
    if cur_panics.is_none() {
        parts.push("panic reports unreadable".into());
    } else {
        parts.push(format!(
            "{} new panic report{}",
            new.len(),
            if new.len() == 1 { "" } else { "s" }
        ));
    }
    if !miss.is_empty() {
        parts.push(format!("not running: {}", miss.join(", ")));
    }
    let level = if !new.is_empty() || !miss.is_empty() {
        "ACTION"
    } else {
        "ATTENTION"
    };
    Ok(Some(Reboot {
        level: level.into(),
        text: parts.join("; "),
        uptime_s: up.to_value()?,
        down_s: match down {
            Some(d) => d.to_value()?,
            None => Value::Null,
        },
        new_panics: new,
    }))
}
