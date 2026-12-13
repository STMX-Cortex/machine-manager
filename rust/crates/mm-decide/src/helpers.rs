// SPDX-License-Identifier: Apache-2.0
//! Small helpers (mmdecide.disk_rate, reason_kind, count_state) and the memory drill (drill_stop).

use crate::pyfmt::{
    PyNum, arith, fmt_d, fmt_f, fmt_g, fnum, get_num, input_error, need_num, opt_num, pnum_or,
    truthy,
};
use crate::{MmError, Settings};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

/// `mmdecide.disk_rate`: GB per hour of falling free space, from the newest reading at least 30 min old (positive =
/// falling). hist: `(time, free_gb)` pairs, oldest first.
pub fn disk_rate(hist: &[(f64, f64)], _now: f64) -> Option<f64> {
    let newest = hist.last()?;
    let o = hist.iter().rfind(|x| newest.0 - x.0 >= 1800.0)?;
    Some((o.1 - newest.1) / ((newest.0 - o.0) / 3600.0))
}

fn number_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    // Python r"[+-]?\d+(\.\d+)?" (\d is Unicode-aware in both)
    RE.get_or_init(|| Regex::new(r"[+-]?\d+(?:\.\d+)?").ok())
        .as_ref()
}

/// `mmdecide.reason_kind`: a reason with its numbers replaced by N, so counts group by rule.
pub fn reason_kind(reason: &str) -> String {
    match number_re() {
        Some(re) => re.replace_all(reason, "N").into_owned(),
        None => reason.to_string(),
    }
}

/// One tick for `count_state`: now, state, reasons, alt_state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CountInput {
    pub now: f64,
    pub state: String,
    pub reasons: Vec<String>,
    pub alt_state: String,
}

/// `m[key] = m.get(key, 0) + 1`, exactly (an int of any size in the i128 stopgap stays an int; R2b B6).
fn bump(m: &mut Map<String, Value>, key: &str) -> Result<(), MmError> {
    let n = pnum_or(m, key, PyNum::Int(0))
        .map_err(|_| input_error(format!("count {key} is not a number")))?
        .plus(PyNum::Int(1))?;
    m.insert(key.into(), n.to_value()?);
    Ok(())
}

fn sub_map<'a>(
    c: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, MmError> {
    c.entry(key).or_insert_with(|| Value::Object(Map::new()));
    c.get_mut(key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| input_error(format!("counts {key} is not an object")))
}

/// `mmdecide.count_state`: ticks per state, per RED and AMBER rule, RED episodes, and the state the interval system
/// CPU value would give. Returns the new counts (the input is not changed).
pub fn count_state(
    counts: Option<&Map<String, Value>>,
    inp: &CountInput,
) -> Result<Map<String, Value>, MmError> {
    let mut c = counts.cloned().unwrap_or_default();
    let now = fnum(inp.now)?;
    let state = inp.state.as_str();
    c.entry("since").or_insert_with(|| now.clone());
    bump(sub_map(&mut c, "ticks")?, state)?;
    if state == "RED" || state == "AMBER" {
        let key = if state == "RED" {
            "red_rules"
        } else {
            "amber_rules"
        };
        let rules = sub_map(&mut c, key)?;
        for r in &inp.reasons {
            bump(rules, &reason_kind(r))?;
        }
    }
    if state == "RED" && c.get("last_state").and_then(Value::as_str) != Some("RED") {
        bump(&mut c, "red_episodes")?;
    }
    c.insert("last_state".into(), state.into());
    bump(sub_map(&mut c, "alt_ticks")?, &inp.alt_state)?;
    c.insert("updated".into(), now);
    Ok(c)
}

/// The input of `drill_stop` (see the Python docstring).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DrillInput {
    pub interrupted: bool,
    pub state: Option<String>,
    pub elapsed_s: f64,
    pub time_limit_s: f64,
    pub free_pct: Option<f64>,
    pub swap_used_mb: Option<f64>,
    pub swap_start_mb: Option<f64>,
    pub step_mb: Option<f64>,
    pub total_mb: Option<f64>,
    pub held_mb: f64,
    pub free_start_pct: Option<f64>,
    /// `[held_mb, free_pct]` pairs, oldest first.
    pub recent: Vec<(f64, Option<f64>)>,
}

impl DrillInput {
    pub fn from_map(d: &Map<String, Value>) -> Result<DrillInput, MmError> {
        let recent = match d.get("recent") {
            Some(Value::Array(a)) => a
                .iter()
                .map(|p| match p.as_array().map(Vec::as_slice) {
                    Some([h, f]) => Ok((
                        arith(h).ok_or_else(|| input_error("recent held_mb is not a number"))?,
                        if f.is_null() {
                            None
                        } else {
                            Some(arith(f).ok_or_else(|| input_error("recent free"))?)
                        },
                    )),
                    _ => Err(input_error("recent holds [held_mb, free_pct] pairs")),
                })
                .collect::<Result<_, _>>()?,
            _ => Vec::new(),
        };
        Ok(DrillInput {
            interrupted: d.get("interrupted").is_some_and(truthy),
            state: d.get("state").and_then(Value::as_str).map(String::from),
            elapsed_s: get_num(d, "elapsed_s", 0.0)?,
            time_limit_s: need_num(d, "time_limit_s")?,
            free_pct: opt_num(d, "free_pct")?,
            swap_used_mb: opt_num(d, "swap_used_mb")?,
            swap_start_mb: opt_num(d, "swap_start_mb")?,
            step_mb: opt_num(d, "step_mb")?,
            total_mb: opt_num(d, "total_mb")?,
            held_mb: get_num(d, "held_mb", 0.0)?,
            free_start_pct: opt_num(d, "free_start_pct")?,
            recent,
        })
    }
}

/// `mmdecide.drill_stop`: whether the memory drill must stop before (or after) its next step; None = go on.
pub fn drill_stop(inp: &DrillInput, s: &Settings) -> Result<Option<String>, MmError> {
    if inp.interrupted {
        return Ok(Some("interrupted".into()));
    }
    if let Some(st) = inp.state.as_deref()
        && (st == "AMBER" || st == "RED")
    {
        return Ok(Some(format!("supervisor {st}")));
    }
    if inp.elapsed_s >= inp.time_limit_s {
        return Ok(Some(format!("time limit {}s", fmt_g(inp.time_limit_s))));
    }
    let floor = s.num("slots.red_free_pct")? + 10.0;
    let Some(free) = inp.free_pct else {
        return Ok(Some("free unreadable".into()));
    };
    if free <= floor {
        return Ok(Some(format!(
            "floor: free {}% <= {}%",
            fmt_f(free, 0),
            fmt_g(floor)
        )));
    }
    let total = inp.total_mb.filter(|t| *t != 0.0);
    if let Some(t) = total {
        let step = inp
            .step_mb
            .ok_or_else(|| input_error("step_mb is missing"))?;
        if free - step * 100.0 / t <= floor {
            return Ok(Some(format!(
                "floor next: free {}% - one step would reach {}%",
                fmt_f(free, 0),
                fmt_g(floor)
            )));
        }
    }
    let (Some(f0), Some(total)) = (inp.free_start_pct, total) else {
        return Ok(Some(
            "cap unknown: free at the start or the machine's memory unreadable".into(),
        ));
    };
    let held = inp.held_mb;
    let room = ((f0 - floor) * total / 100.0).max(0.0);
    if held > room {
        return Ok(Some(format!(
            "cap: held {} MB > {} MB of room above the floor at the start",
            fmt_d(held)?,
            fmt_f(room, 0)
        )));
    }
    let rec = &inp.recent;
    if rec.len() >= 4
        && let (Some((h0, fa)), Some((h1, fb))) = (rec.get(rec.len().saturating_sub(4)), rec.last())
    {
        let need = (0.25 * (h1 - h0) * 100.0 / total).max(1.0);
        if h1 > h0
            && let (Some(fa), Some(fb)) = (fa, fb)
            && fa - fb < need
        {
            return Ok(Some(format!(
                "memory not used (compressed?): held +{} MB over 3 steps, free fell {} points (< {})",
                fmt_d(h1 - h0)?,
                fmt_f(fa - fb, 1),
                fmt_f(need, 1)
            )));
        }
    }
    if let (Some(sw0), Some(sw)) = (inp.swap_start_mb, inp.swap_used_mb) {
        let limit = s.num("slots.amber_swap_growth_mb_30m")?;
        if sw - sw0 > limit {
            return Ok(Some(format!(
                "swap +{} MB > {} MB",
                fmt_f(sw - sw0, 0),
                fmt_g(limit)
            )));
        }
    }
    Ok(None)
}
