// SPDX-License-Identifier: Apache-2.0
//! The slot controller (mmdecide.slot_decide).

use crate::alerts::s_pnum;
use crate::pyfmt::{
    PyNum, fmt_d, fmt_f, fmt_g, input_error, need_num, pnum, pnum_need, pnum_or, py_str, truthy,
};
use crate::{FAR_PAST, MmError, Settings};
use serde_json::{Map, Value};

/// One input of `slot_decide` (the Python `inp` dict).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlotInput {
    pub now: f64,
    pub mac_state: String,
    pub reasons: Vec<String>,
    pub slots: i64,
    pub busy: f64,
    pub waiting: f64,
    pub wx_waiting: bool,
    /// override.json as read (`{slots, until, reason}`, or None); free-form, read as the Python reads it.
    pub override_: Option<Value>,
    /// 'timing-failure', 'guard-kill', 'trim'.
    pub events: Vec<String>,
    /// The current free memory % (`inp["free_pct"]`): None when unknown (missing, null, not a number, a bool, or
    /// an int too large for a float: Python's `stamp_ok(free, inf)` is false for each).
    pub free_pct: Option<f64>,
    /// Optional `[user_yield]` slot cap (lowest cap; wins over pin, ceiling, and floor). None keeps existing behavior.
    pub yield_cap: Option<i64>,
    /// Optional `[user_yield]` reason text (`user_yield <STATE>: <reasons>`).
    pub yield_why: Option<String>,
}

/// `inp["free_pct"]` as `raise_hold` reads it: a finite number that is not a bool, else None (unknown).
pub fn free_pct_of(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => mm_base::pyjson::number_to_f64(n)
            .ok()
            .filter(|f| f.is_finite()),
        _ => None,
    }
}

impl SlotInput {
    /// From the `inp` dict: now, mac_state, slots, busy and waiting are required; reasons, wx_waiting, override and
    /// events are optional.
    pub fn from_value(v: &Value) -> Result<SlotInput, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("inp is not an object"))?;
        let texts = |k: &str| -> Vec<String> {
            match d.get(k) {
                Some(Value::Array(a)) => a.iter().map(py_str).collect(),
                _ => Vec::new(),
            }
        };
        Ok(SlotInput {
            now: need_num(d, "now")?,
            mac_state: match d.get("mac_state") {
                Some(Value::String(s)) => s.clone(),
                _ => return Err(input_error("mac_state is missing or not a text")),
            },
            reasons: texts("reasons"),
            slots: py_int(
                d.get("slots")
                    .ok_or_else(|| input_error("slots is missing"))?,
            )?,
            busy: need_num(d, "busy")?,
            waiting: need_num(d, "waiting")?,
            wx_waiting: d.get("wx_waiting").is_some_and(truthy),
            override_: d.get("override").cloned().filter(|o| !o.is_null()),
            events: texts("events"),
            free_pct: free_pct_of(d.get("free_pct")),
            yield_cap: d.get("yield_cap").and_then(Value::as_i64),
            yield_why: d
                .get("yield_why")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// The answer of `slot_decide`. `state` is the controller's own dict (kept by the caller, written as it is).
#[derive(Debug, Clone, PartialEq)]
pub struct SlotDecision {
    pub slots: Option<i64>,
    pub why: Option<String>,
    pub state: Map<String, Value>,
}

/// The whole answer of `mmdecide.slot_decide`: `{"slots", "why", "held", "problem", "state"}`.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotOutcome {
    /// slots, why and the new state.
    pub decision: SlotDecision,
    /// The text of a GREEN raise that `raise_hold` refused, or None (then `slots` is None).
    pub held: Option<String>,
    /// `slot controller state invalid: <keys>` on the tick `slot_state_clean` repaired the state, and/or
    /// `slot pin invalid: <reason>` ([`slot_pin`]: no pin is used), joined by "; ", or None.
    pub problem: Option<String>,
}

impl SlotOutcome {
    /// Python's dict, in its key order.
    pub fn to_value(&self) -> Value {
        let d = &self.decision;
        let mut m = Map::new();
        m.insert("slots".into(), d.slots.map_or(Value::Null, Value::from));
        m.insert("why".into(), d.why.clone().map_or(Value::Null, Value::from));
        m.insert(
            "held".into(),
            self.held.clone().map_or(Value::Null, Value::from),
        );
        m.insert(
            "problem".into(),
            self.problem.clone().map_or(Value::Null, Value::from),
        );
        m.insert("state".into(), Value::Object(d.state.clone()));
        Value::Object(m)
    }
}

impl SlotDecision {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("slots".into(), self.slots.map_or(Value::Null, Value::from));
        m.insert(
            "why".into(),
            self.why.clone().map_or(Value::Null, Value::from),
        );
        m.insert("state".into(), Value::Object(self.state.clone()));
        Value::Object(m)
    }
}

/// An integer as Python's `int(v)` takes it: an int, a float toward zero, a bool, or an integer text.
pub(crate) fn py_int(v: &Value) -> Result<i64, MmError> {
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => {
                let x = n.as_f64().unwrap_or(f64::NAN);
                if x.is_finite() && x.abs() < 9.2e18 {
                    Ok(x.trunc() as i64)
                } else {
                    Err(input_error("an integer out of range"))
                }
            }
        },
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::String(s) => {
            py_int_text(s).ok_or_else(|| input_error(format!("invalid literal for int(): {s}")))
        }
        _ => Err(input_error("int() needs a number or a text")),
    }
}

/// Python `int(text)` (base 10): mm-base's `py::parse_int`.
pub(crate) fn py_int_text(s: &str) -> Option<i64> {
    mm_base::py::parse_int(s)
}

/// `mmdecide.slot_decide`: one step of the slot controller. One step up at a time after a long GREEN with demand;
/// down at once. Without an active pin a count that would end the tick above slots.ceiling goes to the ceiling at
/// once, in any state. The state dict is returned updated (the input is not changed).
pub fn slot_decide(
    state: Option<&Map<String, Value>>,
    inp: &SlotInput,
    s: &Settings,
) -> Result<SlotDecision, MmError> {
    let v = state.map(|m| Value::Object(m.clone()));
    Ok(slot_decide_value_at(v.as_ref(), inp, PyNum::Float(inp.now), s)?.decision)
}

/// `slot_decide` with the state as Python holds it: None (no state yet) or any value; a value that is not a dict
/// (`[]`, `false`, `0`, `""`) is invalid state (`slot_state_clean`).
pub fn slot_decide_value(
    state: Option<&Value>,
    inp: &SlotInput,
    s: &Settings,
) -> Result<SlotOutcome, MmError> {
    slot_decide_value_at(state, inp, PyNum::Float(inp.now), s)
}

/// `slot_decide` with `now` as an exact Python number (it replaces `inp.now`): an int `now` is stored as an int in
/// the controller state, and every time comparison is exact (R2b B6).
pub fn slot_decide_at(
    state: Option<&Map<String, Value>>,
    inp: &SlotInput,
    now: PyNum,
    s: &Settings,
) -> Result<SlotDecision, MmError> {
    let v = state.map(|m| Value::Object(m.clone()));
    Ok(slot_decide_value_at(v.as_ref(), inp, now, s)?.decision)
}

fn slots_range(what: &str) -> MmError {
    MmError::new(
        "E_RANGE",
        format!("{what} is outside the 64-bit range"),
        "give a smaller slot count",
    )
}

/// `slot_decide` with `now` as an exact Python number (it replaces `inp.now`): an int `now` is stored as an int in
/// the controller state, and every time comparison is exact (R2b B6).
/// [`slot_decide_value`] with an exact `now` (the vectors' entry).
pub fn slot_decide_value_at(
    state: Option<&Value>,
    inp: &SlotInput,
    now: PyNum,
    s: &Settings,
) -> Result<SlotOutcome, MmError> {
    let (mut st, bad) = slot_state_clean(state, now)?;
    let now_v = now.to_value()?;
    let far_past = PyNum::Float(FAR_PAST);
    let slots = inp.slots;
    let ceiling_i64 = s.int("slots.ceiling")?.max(1);
    let yield_cap = inp.yield_cap.map(|c| c.max(1).min(ceiling_i64));
    let floor = match yield_cap {
        Some(cap) => s.int("slots.floor")?.min(cap),
        None => s.int("slots.floor")?,
    };
    let ceiling = s.num("slots.ceiling")?;
    if !st.contains_key("last_change") {
        st.insert("last_change".into(), now_v.clone());
    }
    st.entry("green_since").or_insert(Value::Null);
    if inp.events.iter().any(|e| e == "trim") {
        st.insert("last_trim".into(), now_v.clone());
    }
    if inp.mac_state == "RED" {
        st.insert("last_red".into(), now_v.clone());
    }
    let green = if inp.mac_state == "GREEN" {
        match st.get("green_since") {
            Some(v) if truthy(v) => v.clone(),
            _ => now_v.clone(),
        }
    } else {
        Value::Null
    };
    st.insert("green_since".into(), green);
    let demand = inp.waiting >= s.num("slots.raise_requires_waiting")? && inp.busy >= slots as f64;
    if !demand {
        st.insert("demand_since".into(), Value::Null);
    } else {
        let reset = match st.get("demand_since") {
            None | Some(Value::Null) => true,
            Some(_) => pnum_need(&st, "demand_since")?.gt(now),
        };
        if reset {
            st.insert("demand_since".into(), now_v.clone());
        }
    }
    let ov = inp.override_.as_ref().and_then(Value::as_object);
    let (pin, pin_bad) = slot_pin(inp.override_.as_ref(), now);
    let mut target: Option<i64> = None;
    let mut why: Option<String> = None;
    let mut hold_why: Option<String> = None;
    let amber_events: Vec<String> = inp
        .events
        .iter()
        .filter(|e| *e == "timing-failure" || *e == "guard-kill")
        .cloned()
        .collect();
    let mut ramp_handled = false;
    if yield_cap.is_none()
        && bad.is_empty()
        && inp.mac_state != "RED"
        && inp.mac_state != "AMBER"
        && amber_events.is_empty()
        && let Some(rt) = st
            .get("user_yield")
            .and_then(Value::as_object)
            .and_then(|u| u.get("restore_to"))
            .and_then(Value::as_i64)
    {
        let mut ramp_limit = rt.min(ceiling_i64);
        if let Some(p) = pin {
            ramp_limit = ramp_limit.min(p);
        }
        if slots < ramp_limit {
            ramp_handled = true;
            if inp.mac_state == "GREEN" {
                let step = s_pnum(s, "user_yield.ramp_up_step_s")?;
                let last_ramp_opt = st
                    .get("user_yield")
                    .and_then(Value::as_object)
                    .map(|u| pnum(u, "last_ramp_at"))
                    .transpose()?
                    .flatten();
                let last_ramp = match last_ramp_opt {
                    Some(t) => t,
                    None => {
                        // R2-3 (S2): missing or null last_ramp_at starts the step clock now (stored).
                        if let Some(Value::Object(u)) = st.get_mut("user_yield") {
                            u.insert("last_ramp_at".into(), now_v.clone());
                        }
                        now
                    }
                };
                if now.minus(last_ramp)?.ge(step) {
                    // a raise hold from a RED/AMBER step down or a state repair
                    // stops the ramp; restore_to and the step clock stay, and the ramp resumes after the hold
                    if let Some(h) = ramp_hold(&st, now, s)? {
                        hold_why = Some(h);
                    } else {
                        let next = slots
                            .checked_add(1)
                            .ok_or_else(|| slots_range("slots + 1"))?
                            .min(ramp_limit);
                        target = Some(next);
                        why = Some(format!(
                            "user_yield ramp-up: {slots} -> {next} (restore_to {rt})"
                        ));
                        if let Some(Value::Object(u)) = st.get_mut("user_yield") {
                            if next >= ramp_limit {
                                u.insert("restore_to".into(), Value::Null);
                                u.insert("last_ramp_at".into(), Value::Null);
                            } else {
                                u.insert("last_ramp_at".into(), now_v.clone());
                            }
                        }
                    }
                }
            }
        } else if let Some(Value::Object(u)) = st.get_mut("user_yield") {
            u.insert("restore_to".into(), Value::Null);
            u.insert("last_ramp_at".into(), Value::Null);
        }
    }
    if ramp_handled {
        // user_yield ramp-up owns this tick's raise decision
    } else if inp.mac_state == "RED" {
        if slots > floor {
            target = Some(floor);
            why = Some(format!("RED: {}", inp.reasons.join("; ")));
            mark_state_down(&mut st, &now_v);
        }
    } else if inp.mac_state == "AMBER" || !amber_events.is_empty() {
        if slots > floor
            && now
                .minus(pnum_or(&st, "last_down", far_past)?)?
                .ge(s_pnum(s, "slots.amber_step_interval_s")?)
        {
            let down = slots
                .checked_sub(1)
                .ok_or_else(|| slots_range("slots - 1"))?;
            target = Some(floor.max(down));
            mark_state_down(&mut st, &now_v);
            let mut parts: Vec<String> = if inp.mac_state == "AMBER" {
                inp.reasons.clone()
            } else {
                Vec::new()
            };
            parts.extend(amber_events);
            why = Some(format!("AMBER: {}", parts.join("; ")));
        }
    } else if let Some(p) = pin {
        if slots != p {
            target = Some(p);
            let reason = ov
                .and_then(|o| o.get("reason"))
                .map_or_else(String::new, py_str);
            why = Some(format!("pin: {reason}"));
        }
    } else if inp.mac_state == "GREEN" {
        let since = if demand {
            let g = pnum_need(&st, "green_since")?;
            let d = pnum_need(&st, "demand_since")?;
            // Python max(a, b): a unless b > a
            if d.gt(g) { d } else { g }
        } else {
            now
        };
        let hold = s_pnum(s, "slots.raise_green_minutes")?.times(PyNum::Int(60))?;
        let held = now.minus(since)?.ge(hold);
        let calm = now.minus(pnum_need(&st, "last_change")?)?.ge(hold);
        let no_red = now.minus(pnum_or(&st, "last_red", far_past)?)?.ge(s_pnum(
            s,
            "slots.hold_after_red_minutes",
        )?
        .times(PyNum::Int(60))?);
        let no_trim = now.minus(pnum_or(&st, "last_trim", far_past)?)?.ge(s_pnum(
            s,
            "slots.hold_after_trim_minutes",
        )?
        .times(PyNum::Int(60))?);
        if held
            && calm
            && no_red
            && no_trim
            && demand
            && !inp.wx_waiting
            && (slots as f64) < ceiling
        {
            match raise_hold(&st, inp, now, s, &bad)? {
                Some(h) => hold_why = Some(h),
                None => {
                    target = Some(
                        slots
                            .checked_add(1)
                            .ok_or_else(|| slots_range("slots + 1"))?,
                    );
                    why = Some(format!(
                        "GREEN {} min, {} waiting, all {} slots busy",
                        fmt_f(now.minus(since)?.to_f64() / 60.0, 0),
                        fmt_d(inp.waiting)?,
                        slots
                    ));
                }
            }
        }
    }
    if let (Some(t), Some(p)) = (target, pin)
        && t > p
    {
        target = Some(p);
    }
    if pin.is_none() {
        // above the ceiling without a pin (a lowered ceiling, an ended pin): down to the ceiling at once, in any state
        let ceiling = s.int("slots.ceiling")?;
        if target.unwrap_or(slots) > ceiling {
            target = Some(ceiling);
            why = Some(format!("above ceiling: {slots} > ceiling {ceiling}"));
        }
    }
    if let Some(cap) = yield_cap {
        let saved = st
            .get("user_yield")
            .and_then(Value::as_object)
            .and_then(|u| u.get("restore_to"))
            .and_then(Value::as_i64)
            .map_or(slots, |r| r.max(slots))
            .max(1)
            .min(ceiling_i64);
        if !matches!(st.get("user_yield"), Some(Value::Object(_))) {
            st.insert("user_yield".into(), Value::Object(Map::new()));
        }
        if let Some(Value::Object(u)) = st.get_mut("user_yield") {
            u.insert("restore_to".into(), Value::from(saved));
            u.insert("last_ramp_at".into(), now_v.clone());
        }
        // the cap binds when it lowers the count, and also when another rule (RED or AMBER with the floor lowered to
        // the cap) lands exactly on it: the why names user_yield (contract 1.4)
        let t = target.unwrap_or(slots);
        if t > cap || (target.is_some() && t == cap && slots > cap) {
            target = Some(cap);
            why = Some(
                inp.yield_why
                    .clone()
                    .unwrap_or_else(|| format!("user_yield cap {cap}")),
            );
        }
    }
    let mut problems: Vec<String> = Vec::new();
    if !bad.is_empty() {
        problems.push(format!("slot controller state invalid: {}", bad.join(", ")));
    }
    if let Some(r) = pin_bad {
        problems.push(format!("slot pin invalid: {r}"));
    }
    let problem = (!problems.is_empty()).then(|| problems.join("; "));
    match target {
        Some(t) if t != slots => Ok(SlotOutcome {
            decision: SlotDecision {
                slots: Some(t),
                why,
                state: slot_mark(&st, slots, Some(t), now)?,
            },
            held: None,
            problem,
        }),
        _ => Ok(SlotOutcome {
            decision: SlotDecision {
                slots: None,
                why: None,
                state: st,
            },
            held: hold_why,
            problem,
        }),
    }
}

/// `mmdecide.slot_pin(override, now)`: the active pin of override.json (`mm slots pin`) and why it is invalid.
/// `(Some(slots clamped to 1..16), None)` while it is active; `(None, None)` for no pin (null, no file) or an ended
/// one; else `(None, Some(reason))`: no pin, the tick goes on. Active: an object with a finite number `until` (not a
/// bool) later than now and an integer `slots` (not a bool; a float with an integer value, such as 7.0, counts). An
/// invalid `until` is reported even when `slots` is valid; `slots` is checked only while `until` is later than now.
pub fn slot_pin(override_: Option<&Value>, now: PyNum) -> (Option<i64>, Option<&'static str>) {
    let Some(o) = override_.filter(|v| !v.is_null()) else {
        return (None, None);
    };
    let Some(o) = o.as_object() else {
        return (None, Some("not an object"));
    };
    let until = match o.get("until") {
        None | Some(Value::Null) => return (None, Some("until missing")),
        Some(Value::Number(n)) => n,
        Some(_) => return (None, Some("until not a number")),
    };
    // float(until): an int too large for a float is Python's OverflowError, "not finite" too
    let uf = match mm_base::pyjson::number_to_f64(until) {
        Ok(f) if f.is_finite() => f,
        _ => return (None, Some("until not finite")),
    };
    let ended = match PyNum::from_number(until) {
        Ok(u) => u.le(now),
        // an int beyond the exact range of this port: its float is far from any time
        Err(_) => uf <= now.to_f64(),
    };
    if ended {
        return (None, None);
    }
    let n = match o.get("slots") {
        None | Some(Value::Null) => return (None, Some("slots missing")),
        Some(Value::Number(n)) => n,
        Some(_) => return (None, Some("slots not an integer")),
    };
    let pin = if mm_base::pyjson::is_int(n) {
        match n.as_str().trim_start_matches('-').len() {
            // a long int text is far outside 1..16: its sign decides
            l if l > 18 => {
                if n.as_str().starts_with('-') {
                    1
                } else {
                    16
                }
            }
            _ => n.as_str().parse::<i64>().map_or(1, |i| i.clamp(1, 16)),
        }
    } else {
        match mm_base::pyjson::number_to_f64(n) {
            Ok(f) if f.is_finite() && f.fract() == 0.0 => f.clamp(1.0, 16.0) as i64,
            _ => return (None, Some("slots not an integer")),
        }
    };
    (Some(pin), None)
}

/// `mmdecide.SLOT_STAMPS`: the controller state's times (epoch s).
pub const SLOT_STAMPS: [&str; 7] = [
    "last_change",
    "green_since",
    "demand_since",
    "last_red",
    "last_trim",
    "last_down",
    "raise_hold_since",
];
/// `mmdecide.SLOT_NULLABLE`: null is valid only where slot_decide itself writes null (the GREEN span when not GREEN,
/// the demand span without demand).
pub const SLOT_NULLABLE: [&str; 2] = ["green_since", "demand_since"];
/// `mmdecide.STAMP_FUTURE_S`: a stored time later than now by more than this is invalid.
pub const STAMP_FUTURE_S: i64 = 60;

/// `mmdecide.stamp_ok(v, now)`: a stored time is a finite number (not a bool), at most STAMP_FUTURE_S after now.
/// An int outside this port's exact range (i128) is not ok (NOT-PORTED: Python takes a huge negative int).
pub fn stamp_ok(v: &Value, now: PyNum) -> bool {
    let Value::Number(n) = v else {
        return false;
    };
    let Ok(t) = PyNum::from_number(n) else {
        return false;
    };
    if let PyNum::Float(f) = t
        && !f.is_finite()
    {
        return false;
    }
    match now.plus(PyNum::Int(i128::from(STAMP_FUTURE_S))) {
        Ok(limit) => t.le(limit),
        Err(_) => false,
    }
}

/// `mmdecide.slot_state_clean(state, now)`: the controller state with every invalid time repaired, and the names of
/// the invalid ones. A repair never delays a step down and never allows a raise: an invalid last_down is dropped,
/// green_since and demand_since restart (null), any other time becomes now, and raise_hold_since becomes now. A
/// null is valid only in SLOT_NULLABLE. None or null (no state yet) starts empty; any other value that is not a
/// dict counts as invalid (`state`) and starts as `{"raise_hold_since": now}`.
pub fn slot_state_clean(
    state: Option<&Value>,
    now: PyNum,
) -> Result<(Map<String, Value>, Vec<String>), MmError> {
    let now_v = now.to_value()?;
    let mut st = match state {
        None | Some(Value::Null) => return Ok((Map::new(), Vec::new())),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => {
            let mut m = Map::new();
            m.insert("raise_hold_since".into(), now_v);
            return Ok((m, vec!["state".into()]));
        }
    };
    let mut bad = Vec::new();
    for k in SLOT_STAMPS {
        let Some(v) = st.get(k) else {
            continue;
        };
        if (v.is_null() && SLOT_NULLABLE.contains(&k)) || (!v.is_null() && stamp_ok(v, now)) {
            continue;
        }
        bad.push(k.to_string());
        if k == "last_down" {
            st.shift_remove(k);
        } else if SLOT_NULLABLE.contains(&k) {
            st.insert(k.into(), Value::Null);
        } else {
            st.insert(k.into(), now_v.clone());
        }
    }
    if let Some(uy) = st.get("user_yield")
        && !crate::user_yield::user_yield_state_valid(uy, now)
    {
        bad.push("user_yield".to_string());
        st.shift_remove("user_yield");
    }
    if !bad.is_empty() {
        st.insert("raise_hold_since".into(), now_v);
    }
    Ok((st, bad))
}

/// `mmdecide.slot_mark(state, cur, final, now)`: the controller state after the tick's FINAL slot count (from cur
/// to final; None = unchanged): a change sets last_change, a lower count also last_down.
pub fn slot_mark(
    state: &Map<String, Value>,
    cur: i64,
    final_: Option<i64>,
    now: PyNum,
) -> Result<Map<String, Value>, MmError> {
    let now_v = now.to_value()?;
    let mut st = state.clone();
    if !st.contains_key("last_change") {
        st.insert("last_change".into(), now_v.clone());
    }
    if let Some(f) = final_
        && f != cur
    {
        st.insert("last_change".into(), now_v.clone());
        if f < cur {
            st.insert("last_down".into(), now_v);
        }
    }
    Ok(st)
}

/// The `user_yield` key that stamps the last step down by the machine state (RED or AMBER). A lowering by the
/// yield cap itself does not set it, so it starts no ramp hold.
pub const USER_YIELD_DOWN_HOLD_KEY: &str = "down_hold_at";

/// Stamp a RED/AMBER step down in the controller's `user_yield` object (only when that object exists: without
/// `[user_yield]` state the controller state is as before).
fn mark_state_down(st: &mut Map<String, Value>, now_v: &Value) {
    if let Some(Value::Object(u)) = st.get_mut("user_yield") {
        u.insert(USER_YIELD_DOWN_HOLD_KEY.into(), now_v.clone());
    }
}

/// The hold of a `[user_yield]` ramp-up step: None when the step may go on, else the text of the refusal. A
/// RED/AMBER step down (`user_yield.down_hold_at`) or a state repair (`raise_hold_since`) less than
/// `slots.raise_hold_after_down_minutes` ago holds the step (0 = off, as in `raise_hold`).
fn ramp_hold(st: &Map<String, Value>, now: PyNum, s: &Settings) -> Result<Option<String>, MmError> {
    let minutes = s_pnum(s, "slots.raise_hold_after_down_minutes")?;
    let hold = minutes.times(PyNum::Int(60))?;
    if !hold.truthy() {
        return Ok(None);
    }
    let down = match st.get("user_yield") {
        Some(Value::Object(u)) => pnum(u, USER_YIELD_DOWN_HOLD_KEY)?,
        _ => None,
    };
    if let Some(d) = down
        && now.minus(d)?.lt(hold)
    {
        return Ok(Some(format!(
            "user_yield ramp-up held: {} min since the last RED/AMBER step down < {} min",
            fmt_f(max0(now.minus(d)?).to_f64() / 60.0, 0),
            minutes.fmt_g()
        )));
    }
    if let Some(f) = pnum(st, "raise_hold_since")?
        && now.minus(f)?.lt(hold)
    {
        return Ok(Some(format!(
            "user_yield ramp-up held: {} min since the controller state was repaired < {} min",
            fmt_f(max0(now.minus(f)?).to_f64() / 60.0, 0),
            minutes.fmt_g()
        )));
    }
    Ok(None)
}

/// Python `max(0, x)`: 0 (an int) unless x > 0.
fn max0(x: PyNum) -> PyNum {
    if x.gt(PyNum::Int(0)) {
        x
    } else {
        PyNum::Int(0)
    }
}

/// `mmdecide.raise_hold(st, inp, now, s, bad)`: the hysteresis of a GREEN raise: None when it may go on, else the
/// text of the refusal.
pub fn raise_hold(
    st: &Map<String, Value>,
    inp: &SlotInput,
    now: PyNum,
    s: &Settings,
    bad: &[String],
) -> Result<Option<String>, MmError> {
    if !bad.is_empty() {
        return Ok(Some(format!(
            "raise held: controller state invalid ({})",
            bad.join(", ")
        )));
    }
    let margin = s_pnum(s, "slots.raise_free_margin_pct")?;
    if margin.truthy() {
        let Some(free) = inp.free_pct else {
            return Ok(Some("raise held: free memory unknown".into()));
        };
        let amber = s_pnum(s, "slots.amber_free_pct")?;
        let border = amber.plus(margin)?;
        if PyNum::Float(free).lt(border) {
            return Ok(Some(format!(
                "raise held: free {}% < {}% (amber {}% + margin {}%)",
                fmt_g(mm_base::py::round(free, 1)),
                border.fmt_g(),
                amber.fmt_g(),
                margin.fmt_g()
            )));
        }
    }
    let minutes = s_pnum(s, "slots.raise_hold_after_down_minutes")?;
    let hold = minutes.times(PyNum::Int(60))?;
    let down = pnum(st, "last_down")?;
    let fixed = pnum(st, "raise_hold_since")?;
    if hold.truthy()
        && let Some(d) = down
        && now.minus(d)?.lt(hold)
        && fixed.is_none_or(|f| d.ge(f))
    {
        return Ok(Some(format!(
            "raise held: {} min since the last step down < {} min",
            fmt_f(max0(now.minus(d)?).to_f64() / 60.0, 0),
            minutes.fmt_g()
        )));
    }
    if hold.truthy()
        && let Some(f) = fixed
        && now.minus(f)?.lt(hold)
    {
        return Ok(Some(format!(
            "raise held: {} min since the controller state was repaired < {} min",
            fmt_f(max0(now.minus(f)?).to_f64() / 60.0, 0),
            minutes.fmt_g()
        )));
    }
    Ok(None)
}
