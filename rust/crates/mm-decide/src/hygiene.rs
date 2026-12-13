// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene (core/mmdecide.py, README.md "Worktree and cache hygiene"): the pure decisions of
//! `mm reclaim` and of the cleanup-list pass. `worktree_stale` names the hygiene state of one git worktree,
//! `cache_bloat` the state of one cache, `reclaim_refusal` the first refusal of one `mm reclaim` item in
//! [`REFUSAL_ORDER`].

use crate::MmError;
use crate::num::PyNum;
use crate::pyfmt::{input_error, truthy};
use serde_json::{Map, Value};

/// The order in which `mm reclaim` names a refusal (the first fact present wins). Cheap facts come first; the facts
/// that start a process (hold_command, lsof) come last, so a caller may gather them only when nothing before refused.
/// walk_unknown (the item's bounded walk did not finish, so the protect globs and forbidden_parts below it were not
/// checked) follows protected: it is the unchecked part of R4 and refuses whatever the item's stale state.
pub const REFUSAL_ORDER: [&str; 17] = [
    "gone",
    "changed",
    "kept",
    "link",
    "protected",
    "walk_unknown",
    "holds_unreadable",
    "held",
    "pinned",
    "locked",
    "dirty",
    "unmerged",
    "fresh",
    "queue_busy",
    "held_command",
    "in_use_unknown",
    "in_use",
];

fn state(st: &str, why: impl Into<String>, immediate: bool) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("state".into(), Value::from(st));
    m.insert("why".into(), Value::from(why.into()));
    m.insert("immediate".into(), Value::Bool(immediate));
    m
}

fn flag(f: &Map<String, Value>, k: &str) -> bool {
    f.get(k).is_some_and(truthy)
}

/// A value Python's arithmetic takes (a number or a bool), or the TypeError as E_INPUT.
fn number(v: &Value, what: &str) -> Result<PyNum, MmError> {
    PyNum::arith(v)?.ok_or_else(|| input_error(format!("{what} is not a number")))
}

/// `mmdecide.worktree_stale(f, now)`: the hygiene state of one git worktree. f: pinned, pin_unknown, locked, clean,
/// superseded (truth values), newest_mtime (epoch s or None: the walk did not finish), stale_hours (number; None:
/// the rule finds no stale tree by age). The first rule that holds decides: PINNED, LOCKED, DIRTY, STALE
/// (superseded: immediate), UNKNOWN (no age), FRESH for a newest mtime in the future (the clock stepped back), STALE
/// (untouched stale_hours or longer; equal to the limit is STALE), FRESH. A missing `clean` counts as not clean.
/// Returns {"state", "why", "immediate"}.
pub fn worktree_stale(f: &Map<String, Value>, now: f64) -> Result<Map<String, Value>, MmError> {
    worktree_stale_at(f, PyNum::Float(now))
}

/// [`worktree_stale`] with `now` as an exact Python number (an int `now` stays exact, as in Python).
pub fn worktree_stale_at(
    f: &Map<String, Value>,
    now: PyNum,
) -> Result<Map<String, Value>, MmError> {
    if flag(f, "pinned") {
        return Ok(state("PINNED", "pinned", false));
    }
    if flag(f, "pin_unknown") {
        return Ok(state(
            "PINNED",
            "pin set unknown (pins_file unreadable): kept",
            false,
        ));
    }
    if flag(f, "locked") {
        return Ok(state("LOCKED", "git marks it locked", false));
    }
    if !flag(f, "clean") {
        return Ok(state("DIRTY", "uncommitted or untracked changes", false));
    }
    if flag(f, "superseded") {
        return Ok(state("STALE", "superseded", true));
    }
    let m = match f.get("newest_mtime") {
        None | Some(Value::Null) => {
            return Ok(state("UNKNOWN", "age unknown (walk did not finish)", false));
        }
        Some(v) => number(v, "newest_mtime")?,
    };
    if m.gt(now) {
        return Ok(state("FRESH", "mtime in the future", false));
    }
    let hours = match f.get("stale_hours") {
        None | Some(Value::Null) => return Ok(state("FRESH", "no stale_hours", false)),
        Some(v) => number(v, "stale_hours")?,
    };
    let diff = now.minus(m)?;
    let age = diff.to_f64() / 3600.0;
    let limit = hours.times(PyNum::Int(3600))?;
    if diff.ge(limit) {
        return Ok(state(
            "STALE",
            format!(
                "untouched {} h (limit {} h)",
                mm_base::py::fmt_f(age, 1),
                hours.fmt_g()
            ),
            false,
        ));
    }
    Ok(state(
        "FRESH",
        format!(
            "touched {} h ago (limit {} h)",
            mm_base::py::fmt_f(age, 1),
            hours.fmt_g()
        ),
        false,
    ))
}

/// `mmdecide.cache_bloat(nbytes, max_gb)`: "BLOAT" when a cache holds max_gb GB (10^9 bytes) or more, "OK" below,
/// "UNKNOWN" when its size is unknown (None). The bytes compare exactly with the float limit, as Python's int does.
pub fn cache_bloat(nbytes: Option<u64>, max_gb: f64) -> &'static str {
    match nbytes {
        None => "UNKNOWN",
        Some(n) => {
            if PyNum::Int(i128::from(n)).ge(PyNum::Float(max_gb * 1e9)) {
                "BLOAT"
            } else {
                "OK"
            }
        }
    }
}

/// [`cache_bloat`] of JSON values (the vector function): nbytes an int of any size up to the port's range, or null;
/// max_gb a number (Python raises for anything else: E_INPUT).
pub fn cache_bloat_value(nbytes: &Value, max_gb: &Value) -> Result<&'static str, MmError> {
    let limit = number(max_gb, "max_gb")?.times(PyNum::Float(1e9))?;
    match nbytes {
        Value::Null => Ok("UNKNOWN"),
        v => Ok(if number(v, "nbytes")?.ge(limit) {
            "BLOAT"
        } else {
            "OK"
        }),
    }
}

/// `mmdecide.reclaim_refusal(f)`: the refusal of one `mm reclaim` item from its facts, or None (eligible). f: {reason
/// word: detail}, where a detail is a non-empty text (or another true value) when that refusal holds, and a missing
/// key or a false value when it does not. Returns {"reason": word, "detail": text} for the first word of
/// [`REFUSAL_ORDER`] that holds (the detail is "" when the value is not a text).
pub fn reclaim_refusal(f: &Map<String, Value>) -> Option<Map<String, Value>> {
    for k in REFUSAL_ORDER {
        if let Some(v) = f.get(k).filter(|v| truthy(v)) {
            let mut m = Map::new();
            m.insert("reason".into(), Value::from(k));
            m.insert("detail".into(), Value::from(v.as_str().unwrap_or_default()));
            return Some(m);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    fn st(f: Value, now: f64) -> (String, String, bool) {
        let m = worktree_stale(&obj(f), now).unwrap();
        (
            m["state"].as_str().unwrap().to_string(),
            m["why"].as_str().unwrap().to_string(),
            m["immediate"].as_bool().unwrap(),
        )
    }

    #[test]
    fn states_in_order() {
        let base = json!({"clean": true, "newest_mtime": 0.0, "stale_hours": 24});
        let with = |k: &str, v: Value| {
            let mut m = obj(base.clone());
            m.insert(k.into(), v);
            Value::Object(m)
        };
        assert_eq!(st(with("pinned", json!(true)), 1e6).0, "PINNED");
        assert_eq!(
            st(with("pin_unknown", json!(true)), 1e6).1,
            "pin set unknown (pins_file unreadable): kept"
        );
        assert_eq!(st(with("locked", json!(true)), 1e6).0, "LOCKED");
        assert_eq!(st(with("clean", json!(false)), 1e6).0, "DIRTY");
        assert_eq!(st(json!({}), 1e6).0, "DIRTY");
        assert_eq!(
            st(with("superseded", json!(true)), 0.0),
            ("STALE".into(), "superseded".into(), true)
        );
        assert_eq!(st(with("newest_mtime", Value::Null), 1e6).0, "UNKNOWN");
        assert_eq!(
            st(with("newest_mtime", json!(10.0)), 5.0).1,
            "mtime in the future"
        );
        assert_eq!(
            st(with("stale_hours", Value::Null), 5.0).1,
            "no stale_hours"
        );
        assert_eq!(
            st(base.clone(), 86400.0),
            (
                "STALE".into(),
                "untouched 24.0 h (limit 24 h)".into(),
                false
            )
        );
        assert_eq!(
            st(base.clone(), 86399.0).1,
            "touched 24.0 h ago (limit 24 h)"
        );
        assert!(worktree_stale(&obj(with("newest_mtime", json!("x"))), 1.0).is_err());
    }

    #[test]
    fn bloat() {
        assert_eq!(cache_bloat(None, 1.0), "UNKNOWN");
        assert_eq!(cache_bloat(Some(999_999_999), 1.0), "OK");
        assert_eq!(cache_bloat(Some(1_000_000_000), 1.0), "BLOAT");
        assert_eq!(cache_bloat(Some(u64::MAX), 1e30), "OK");
        assert_eq!(cache_bloat_value(&json!(5), &json!(0)).unwrap(), "BLOAT");
        assert!(cache_bloat_value(&json!(5), &Value::Null).is_err());
    }

    #[test]
    fn refusal_order() {
        assert_eq!(reclaim_refusal(&Map::new()), None);
        let f = obj(json!({"in_use": "pid 1", "gone": "", "fresh": true, "dirty": "x"}));
        assert_eq!(
            reclaim_refusal(&f),
            Some(obj(json!({"reason": "dirty", "detail": "x"})))
        );
        let f = obj(json!({"in_use": "pid 1", "fresh": true}));
        assert_eq!(
            reclaim_refusal(&f),
            Some(obj(json!({"reason": "fresh", "detail": ""})))
        );
    }
}
