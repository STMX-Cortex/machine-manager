// SPDX-License-Identifier: Apache-2.0
//! The vector functions of this crate (tests/vector_functions.py): input JSON in, the Python result as JSON out.

use crate::pyfmt::{arith, fnum, input_error, need_num, pnum_need, truthy};
use crate::*;
use serde_json::{Map, Number, Value};

/// The functions `vector` answers (replay needs mm-alerts' evaluator: see `replay_vector`).
pub const VECTOR_FUNCTIONS: [&str; 21] = [
    "classify",
    "slot_decide",
    "alert_raise",
    "alert_absent",
    "delete_guard",
    "place",
    "place_fleet",
    "drill_stop",
    "expected_wait",
    "sample_problems",
    "self_check",
    "crash_loop",
    "resume_targets",
    "reboot_check",
    "resource_row",
    "machine_resource",
    "cap_records",
    "timing_warnings",
    "worktree_stale",
    "cache_bloat",
    "reclaim_refusal",
];

fn key<'a>(d: &'a Map<String, Value>, k: &str) -> Result<&'a Value, MmError> {
    d.get(k)
        .ok_or_else(|| input_error(format!("input {k} is missing")))
}

fn need_obj<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, MmError> {
    v.as_object()
        .ok_or_else(|| input_error(format!("{what} is not an object")))
}

fn obj<'a>(d: &'a Map<String, Value>, k: &str) -> Result<&'a Map<String, Value>, MmError> {
    key(d, k)?
        .as_object()
        .ok_or_else(|| input_error(format!("input {k} is not an object")))
}

/// `None` or `{}` -> None (Python `if not entry`), else the dict.
fn opt_obj<'a>(
    d: &'a Map<String, Value>,
    k: &str,
) -> Result<Option<&'a Map<String, Value>>, MmError> {
    match d.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => Ok(Some(o)),
        Some(_) => Err(input_error(format!("input {k} is not an object"))),
    }
}

fn run(function: &str, i: &Map<String, Value>, s: &Settings) -> Result<Value, MmError> {
    Ok(match function {
        "classify" => {
            let window = key(i, "window")?
                .as_array()
                .ok_or_else(|| input_error("window is not a list"))?
                .iter()
                .map(Sample::from_value)
                .collect::<Result<Vec<_>, _>>()?;
            let disk = match i.get("disk_gb") {
                None | Some(Value::Null) => None,
                Some(v) => Some(arith(v).ok_or_else(|| input_error("disk_gb is not a number"))?),
            };
            classify(&window, s, disk, i.get("kernel_event").is_some_and(truthy))?.to_value()
        }
        "slot_decide" => {
            // the kind of `now` is kept (an int `now` is stored as an int)
            let inp_v = key(i, "inp")?;
            let inp = SlotInput::from_value(inp_v)?;
            let now = pnum_need(need_obj(inp_v, "inp")?, "now")?;
            slot_decide_value_at(i.get("state"), &inp, now, s)?.to_value()
        }
        "alert_raise" => alert_raise_at(
            opt_obj(i, "entry")?,
            truthy(key(i, "acked")?),
            &Condition::from_value(key(i, "cond")?)?,
            pnum_need(i, "now")?,
            s,
        )?
        .to_value(),
        "alert_absent" => alert_absent_at(obj(i, "entry")?, pnum_need(i, "now")?, s)?.to_value(),
        "delete_guard" => delete_guard(&GuardFacts::from_map(i)?).to_value(),
        "place" | "place_fleet" => {
            let req = PlaceRequest::from_value(key(i, "req")?)?;
            let ctx = PlaceContext::from_value(key(i, "ctx")?)?;
            if function == "place" {
                place(&req, &ctx, s)?
            } else {
                place_fleet(&req, &ctx, s)?
            }
            .to_value()
        }
        "drill_stop" => drill_stop(&DrillInput::from_map(i)?, s)?.map_or(Value::Null, Value::from),
        "expected_wait" => {
            let q = Queue::from_value(i.get("q"))?;
            let medians = obj(i, "medians")?;
            match expected_wait_at(
                q.as_ref(),
                medians,
                pnum_need(i, "default")?,
                need_num(i, "now")?,
            )? {
                Some(w) => fnum(w)?,
                None => Value::Null,
            }
        }
        "sample_problems" => Value::from(sample_problems(obj(i, "sample")?)),
        "self_check" => self_check(
            &SelfState::from_value(key(i, "state")?)?,
            &SelfInput::from_map(obj(i, "inp")?)?,
            s,
        )?
        .to_value(),
        "crash_loop" => {
            let starts = key(i, "starts")?
                .as_array()
                .ok_or_else(|| input_error("starts is not a list"))?
                .iter()
                .map(|v| {
                    v.as_number()
                        .cloned()
                        .ok_or_else(|| input_error("a start is not a number"))
                })
                .collect::<Result<Vec<Number>, _>>()?;
            crash_loop(&starts, need_num(i, "now")?, s)?.to_value()
        }
        "resume_targets" => Value::from(resume_targets(obj(i, "paused")?, obj(i, "current")?)?),
        "reboot_check" => {
            let prev = match i.get("prev") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_object()
                        .ok_or_else(|| input_error("prev is not an object"))?,
                ),
            };
            reboot_check(prev, obj(i, "cur")?)?.map_or(Value::Null, |r| r.to_value())
        }
        "resource_row" => {
            let row = resource_row(key(i, "rec")?, need_num(i, "now")?, s)?;
            Value::Array(
                row.into_iter()
                    .map(|(k, v)| Value::Array(vec![Value::from(k), v]))
                    .collect(),
            )
        }
        "machine_resource" => Value::Object(machine_resource(
            key(i, "st")?,
            key(i, "mid")?,
            need_num(i, "now")?,
            s,
        )?),
        "cap_records" => Value::Array(cap_records(key(i, "recs")?, key(i, "t")?)),
        "timing_warnings" => {
            let ctx = TimingContext {
                service: i.get("service").is_some_and(truthy),
                pool: i.get("pool").is_some_and(truthy),
            };
            Value::from(timing_warnings(&ctx, s)?)
        }
        "worktree_stale" => Value::Object(worktree_stale_at(obj(i, "f")?, pnum_need(i, "now")?)?),
        "cache_bloat" => Value::from(cache_bloat_value(
            i.get("nbytes").unwrap_or(&Value::Null),
            key(i, "max_gb")?,
        )?),
        "reclaim_refusal" => reclaim_refusal(obj(i, "f")?).map_or(Value::Null, Value::Object),
        _ => return Err(input_error(format!("unknown function {function}"))),
    })
}

/// The vector entry point (PORT.md): `None` = not this crate's function. `replay` is answered by the crate that has
/// `mmalerts.evaluate` (mm-alerts), through [`replay_vector`].
pub fn vector(function: &str, input: &Value, s: &Settings) -> Option<Result<Value, MmError>> {
    if !VECTOR_FUNCTIONS.contains(&function) {
        return None;
    }
    Some(match input.as_object() {
        Some(i) => run(function, i, s),
        None => Err(input_error("the vector input is not an object")),
    })
}
