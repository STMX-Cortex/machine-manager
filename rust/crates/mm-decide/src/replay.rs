// SPDX-License-Identifier: Apache-2.0
//! The pure replay (core/mmreplay.py): one-minute samples through the state machine, the slot controller and the
//! alerts (dedupe, bands, repeat and clear in memory).
//!
//! The alert conditions come from `mmalerts.evaluate`, which is in mm-alerts, a crate that depends on this one. So
//! `replay` takes the evaluator as an argument ([`Evaluate`]); mm-alerts (or the conformance runner) passes its own.

use crate::alerts::{Condition, alert_absent, alert_raise};
use crate::pyfmt::{arith, fnum, input_error};
use crate::slots::{SlotInput, slot_decide};
use crate::state::{Sample, classify};
use crate::{MmError, Settings};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// `mmalerts.evaluate(snap, s, now, active)`: the active conditions for one snapshot. `snap` holds what the replay
/// knows: `state` (`[state, reasons]`), and when they apply `kernel_events` and `resumed_gap_s`.
pub trait Evaluate {
    fn evaluate(
        &self,
        snap: &Map<String, Value>,
        s: &Settings,
        now: f64,
        active: &BTreeSet<String>,
    ) -> Result<Vec<Condition>, MmError>;
}

impl<F> Evaluate for F
where
    F: Fn(
        &Map<String, Value>,
        &Settings,
        f64,
        &BTreeSet<String>,
    ) -> Result<Vec<Condition>, MmError>,
{
    fn evaluate(
        &self,
        snap: &Map<String, Value>,
        s: &Settings,
        now: f64,
        active: &BTreeSet<String>,
    ) -> Result<Vec<Condition>, MmError> {
        self(snap, s, now, active)
    }
}

/// One row of the replay: `{i, state, reasons, slots, pushed: [[name, level, why]]}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayRow {
    pub i: usize,
    pub state: String,
    pub reasons: Vec<String>,
    pub slots: i64,
    pub pushed: Vec<[String; 3]>,
}

impl ReplayRow {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("i".into(), self.i.into());
        m.insert("state".into(), self.state.clone().into());
        m.insert("reasons".into(), Value::from(self.reasons.clone()));
        m.insert("slots".into(), self.slots.into());
        m.insert(
            "pushed".into(),
            Value::Array(
                self.pushed
                    .iter()
                    .map(|p| Value::from(p.to_vec()))
                    .collect(),
            ),
        );
        Value::Object(m)
    }
}

/// One replay sample: the reading keys and `t`, plus `busy` and `waiting` (default 0).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplaySample {
    pub sample: Sample,
    pub busy: f64,
    pub waiting: f64,
}

impl ReplaySample {
    pub fn from_value(v: &Value) -> Result<ReplaySample, MmError> {
        let d = v
            .as_object()
            .ok_or_else(|| input_error("a replay sample is not an object"))?;
        let n = |k: &str| match d.get(k) {
            None => Ok(0.0),
            Some(x) => arith(x).ok_or_else(|| input_error(format!("sample {k} is not a number"))),
        };
        Ok(ReplaySample {
            sample: Sample::from_map(d)?,
            busy: n("busy")?,
            waiting: n("waiting")?,
        })
    }
}

/// `mmreplay.replay`: one row per sample.
pub fn replay(
    samples: &[ReplaySample],
    start_slots: i64,
    s: &Settings,
    kernel_times: &[f64],
    wx_waiting: bool,
    ev: &dyn Evaluate,
) -> Result<Vec<ReplayRow>, MmError> {
    let mut ctl: Map<String, Value> = Map::new();
    let mut active: Map<String, Value> = Map::new(); // key -> entry, in insertion order (a Python dict)
    let acks: BTreeSet<String> = BTreeSet::new();
    let mut slots = start_slots;
    let mut window: Vec<Sample> = Vec::new();
    let mut out: Vec<ReplayRow> = Vec::new();
    let mut prev_t: Option<f64> = None;
    let resume_gap = s.num("other.resume_gap_s")?;
    for (i, x) in samples.iter().enumerate() {
        let now = x.sample.t;
        window.push(x.sample.clone());
        window.retain(|w| now - w.t <= 1900.0);
        let kev = kernel_times.iter().any(|k| {
            let d = now - k;
            (0.0..120.0).contains(&d)
        });
        let c = classify(&window, s, None, kev)?;
        let busy = if (slots as f64) < x.busy {
            slots as f64
        } else {
            x.busy
        };
        let inp = SlotInput {
            now,
            mac_state: c.state.clone(),
            reasons: c.reasons.clone(),
            slots,
            busy,
            waiting: x.waiting,
            wx_waiting,
            override_: None,
            events: Vec::new(),
            free_pct: x.sample.free_pct.filter(|f| f.is_finite()),
            yield_cap: None,
            yield_why: None,
        };
        let r = slot_decide(Some(&ctl), &inp, s)?;
        ctl = r.state;
        if let Some(n) = r.slots {
            slots = n;
        }
        let mut snap = Map::new();
        snap.insert(
            "state".into(),
            Value::Array(vec![c.state.clone().into(), Value::from(c.reasons.clone())]),
        );
        if kev {
            let mut e = Map::new();
            e.insert("kind".into(), "suspending".into());
            e.insert("process".into(), "AppA".into());
            e.insert("pid".into(), 4242.into());
            e.insert("why".into(), "swap exhaustion".into());
            e.insert("time".into(), "replay".into());
            snap.insert("kernel_events".into(), Value::Array(vec![Value::Object(e)]));
        }
        if let Some(p) = prev_t
            && now - p > resume_gap
        {
            snap.insert("resumed_gap_s".into(), fnum(now - p)?);
        }
        prev_t = Some(now);
        let mut pushed: Vec<[String; 3]> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let keys: BTreeSet<String> = active.keys().cloned().collect();
        for cond in ev.evaluate(&snap, s, now, &keys)? {
            seen.insert(cond.key.clone());
            let entry = active.get(&cond.key).and_then(Value::as_object);
            let a = alert_raise(entry, acks.contains(&cond.key), &cond, now, s)?;
            active.insert(cond.key.clone(), Value::Object(a.entry));
            if a.push {
                pushed.push([
                    cond.name.clone(),
                    cond.level.clone(),
                    a.why.unwrap_or_default(),
                ]);
            }
        }
        let gone: Vec<String> = active
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect();
        for key in gone {
            let entry = active
                .get(&key)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let a = alert_absent(&entry, now, s)?;
            if a.clear {
                if let Some(ent) = active.shift_remove(&key)
                    && a.push_cleared
                {
                    let name = ent
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    pushed.push([name, "INFO".into(), "cleared".into()]);
                }
            } else {
                active.insert(key, Value::Object(a.entry));
            }
        }
        out.push(ReplayRow {
            i,
            state: c.state,
            reasons: c.reasons,
            slots,
            pushed,
        });
    }
    Ok(out)
}

/// The `replay` vector (`tests/vector_functions.py`): `{samples, start_slots, kernel_times?}`, with the caller's
/// evaluator (mm-alerts passes `mmalerts.evaluate`).
pub fn replay_vector(input: &Value, s: &Settings, ev: &dyn Evaluate) -> Result<Value, MmError> {
    let d = input
        .as_object()
        .ok_or_else(|| input_error("input is not an object"))?;
    let samples = d
        .get("samples")
        .and_then(Value::as_array)
        .ok_or_else(|| input_error("samples is missing"))?
        .iter()
        .map(ReplaySample::from_value)
        .collect::<Result<Vec<_>, _>>()?;
    let start = d
        .get("start_slots")
        .and_then(Value::as_i64)
        .ok_or_else(|| input_error("start_slots is missing"))?;
    let kernel: Vec<f64> = match d.get("kernel_times") {
        Some(Value::Array(a)) => a.iter().filter_map(arith).collect(),
        _ => Vec::new(),
    };
    let rows = replay(&samples, start, s, &kernel, false, ev)?;
    Ok(Value::Array(rows.iter().map(ReplayRow::to_value).collect()))
}
