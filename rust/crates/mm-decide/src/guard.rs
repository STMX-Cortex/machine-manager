// SPDX-License-Identifier: Apache-2.0
//! The delete guard (mmdecide.delete_guard).
//!
//! RULE (R2b B1): a fact of the wrong shape never leads to DELETE. Where the Python decides KEEP, the text is the
//! Python's; where the Python would raise (or would read a wrong-shaped value as "no live tool"), the file is kept
//! with a guard text that names the bad fact.

use crate::MmError;
use crate::pyfmt::{PyNum, cut, fmt_g, py_repr, py_str, truthy};
use serde_json::{Map, Value};

/// The facts gathered for one SAFE-AUTO candidate. Each flag is the truth of the Python `f.get(...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardFacts {
    pub enabled: bool,
    pub forbidden: bool,
    pub parent_ok: bool,
    pub symlink: bool,
    pub keep_file: bool,
    /// `[ok, why]`, or None when the age is unknown.
    pub untouched: Option<(bool, String)>,
    /// A hold reason (an empty text is no hold).
    pub held: Option<String>,
    /// The live tool names (`f["live_tools"][:3]` is what the guard shows).
    pub live_tools: Vec<String>,
    pub needs_no_live_tools: bool,
    pub age_minutes: f64,
    /// This is the re-check right before the delete (not read by the decision).
    pub recheck: bool,
    /// Set by `from_map` when `untouched` is truthy but not an `[ok, why]` pair: the guard keeps the file there.
    pub untouched_bad: Option<String>,
    /// Set by `from_map` when `live_tools` is truthy but not a list of names: the guard keeps the file there.
    pub live_tools_bad: Option<String>,
    /// Set by `from_map` when `age_minutes` is present but not a number: the guard keeps the file there.
    pub age_bad: Option<String>,
}

impl Default for GuardFacts {
    fn default() -> GuardFacts {
        GuardFacts {
            enabled: false,
            forbidden: false,
            parent_ok: false,
            symlink: false,
            keep_file: false,
            untouched: None,
            held: None,
            live_tools: Vec::new(),
            needs_no_live_tools: false,
            age_minutes: 0.0,
            recheck: false,
            untouched_bad: None,
            live_tools_bad: None,
            age_bad: None,
        }
    }
}

fn shown(v: &Value) -> String {
    cut(&py_repr(v), 60)
}

impl GuardFacts {
    /// From the facts dict, with the Python's tolerance. A value of the wrong shape is recorded (`*_bad`), never
    /// dropped: the guard then keeps the file at the step that reads it.
    pub fn from_map(f: &Map<String, Value>) -> Result<GuardFacts, MmError> {
        let t = |k: &str| f.get(k).is_some_and(truthy);
        let mut untouched_bad = None;
        let untouched = match f.get("untouched") {
            Some(v) if truthy(v) => match v.as_array().map(Vec::as_slice) {
                Some([ok, why]) => Some((truthy(ok), py_str(why))),
                _ => {
                    untouched_bad =
                        Some(format!("untouched is not an [ok, why] pair: {}", shown(v)));
                    None
                }
            },
            _ => None,
        };
        let held = match f.get("held") {
            Some(v) if truthy(v) => Some(py_str(v)),
            _ => None,
        };
        // Python: `if ... and f.get("live_tools")` then `",".join(f["live_tools"][:3])`
        let mut live_tools_bad = None;
        let live_tools = match f.get("live_tools") {
            Some(v) if !truthy(v) => Vec::new(),
            None => Vec::new(),
            Some(Value::Array(a)) => {
                let first: Vec<&Value> = a.iter().take(3).collect();
                if first.iter().all(|x| x.is_string()) {
                    first.iter().map(|x| py_str(x)).collect()
                } else {
                    live_tools_bad = Some(format!(
                        "live_tools holds a name that is not a text: {}",
                        shown(&Value::Array(a.clone()))
                    ));
                    Vec::new()
                }
            }
            // a text: its first 3 characters joined (Python slices and joins a str)
            Some(Value::String(s)) => s.chars().take(3).map(String::from).collect(),
            Some(v) => {
                live_tools_bad = Some(format!("live_tools is not a list: {}", shown(v)));
                Vec::new()
            }
        };
        let mut age_bad = None;
        let age_minutes = match f.get("age_minutes") {
            None => 0.0,
            Some(v) => match PyNum::arith(v) {
                Ok(Some(n)) => n.to_f64(),
                _ => {
                    age_bad = Some(format!("age_minutes is not a number: {}", shown(v)));
                    0.0
                }
            },
        };
        Ok(GuardFacts {
            enabled: t("enabled"),
            forbidden: t("forbidden"),
            parent_ok: t("parent_ok"),
            symlink: t("symlink"),
            keep_file: t("keep_file"),
            untouched,
            held,
            live_tools,
            needs_no_live_tools: t("needs_no_live_tools"),
            age_minutes,
            recheck: t("recheck"),
            untouched_bad,
            live_tools_bad,
            age_bad,
        })
    }
}

/// The answer of `delete_guard`: verb DELETE, WOULD-DELETE or KEEP, and the guard text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardDecision {
    pub verb: String,
    pub guard: String,
}

impl GuardDecision {
    fn keep(guard: impl Into<String>) -> GuardDecision {
        GuardDecision {
            verb: "KEEP".into(),
            guard: guard.into(),
        }
    }
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("verb".into(), self.verb.clone().into());
        m.insert("guard".into(), self.guard.clone().into());
        Value::Object(m)
    }
}

/// `mmdecide.delete_guard`: the decision for one SAFE-AUTO candidate from its gathered facts.
pub fn delete_guard(f: &GuardFacts) -> GuardDecision {
    if f.forbidden {
        return GuardDecision::keep("forbidden path (protected)");
    }
    if !f.parent_ok {
        return GuardDecision::keep("not directly inside an allowed root");
    }
    if f.symlink {
        return GuardDecision::keep("symbolic link");
    }
    if f.keep_file {
        return GuardDecision::keep(".keep");
    }
    if let Some(bad) = &f.untouched_bad {
        return GuardDecision::keep(bad.clone());
    }
    let (ok, why) = f.untouched.clone().unwrap_or((false, "age unknown".into()));
    if !ok {
        return GuardDecision::keep(why);
    }
    if let Some(h) = &f.held
        && !h.is_empty()
    {
        return GuardDecision::keep(h.clone());
    }
    if f.needs_no_live_tools {
        if let Some(bad) = &f.live_tools_bad {
            return GuardDecision::keep(bad.clone());
        }
        if !f.live_tools.is_empty() {
            let first: Vec<&str> = f.live_tools.iter().take(3).map(String::as_str).collect();
            return GuardDecision::keep(format!("live_tools={}", first.join(",")));
        }
    }
    if let Some(bad) = &f.age_bad {
        return GuardDecision::keep(bad.clone());
    }
    let g = format!(
        "pass: age>{}min lsof=empty{}",
        fmt_g(f.age_minutes),
        if f.needs_no_live_tools {
            " live_tools=none"
        } else {
            ""
        }
    );
    GuardDecision {
        verb: if f.enabled {
            "DELETE".into()
        } else {
            "WOULD-DELETE".into()
        },
        guard: g,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decide(v: Value) -> GuardDecision {
        delete_guard(&GuardFacts::from_map(v.as_object().unwrap()).unwrap())
    }

    // R2b B1: Python returns KEEP "live_tools=r,u,s" for a text; the port must never DELETE here.
    #[test]
    fn live_tools_text_keeps_as_python() {
        let d = decide(
            json!({"enabled":true,"parent_ok":true,"untouched":[true,"ok"],"needs_no_live_tools":true,
            "live_tools":"rustc","age_minutes":60}),
        );
        assert_eq!(d, GuardDecision::keep("live_tools=r,u,s"));
    }

    #[test]
    fn wrong_shaped_facts_keep() {
        let base = json!({"enabled":true,"parent_ok":true,"untouched":[true,"ok"],"needs_no_live_tools":true,
            "age_minutes":60});
        for (k, v) in [
            ("live_tools", json!({"pid": "rustc"})),
            ("live_tools", json!(5)),
            ("live_tools", json!(true)),
            ("live_tools", json!([1, "a"])),
            ("untouched", json!("ab")),
            ("untouched", json!([true])),
            ("untouched", json!(1)),
            ("age_minutes", json!("60")),
            ("age_minutes", Value::Null),
        ] {
            let mut f = base.as_object().unwrap().clone();
            f.insert(k.into(), v.clone());
            let d = decide(Value::Object(f));
            assert_eq!(d.verb, "KEEP", "{k}={v}: {}", d.guard);
            assert!(d.guard.contains(k), "{k}={v}: {}", d.guard);
        }
    }

    #[test]
    fn normal_facts_unchanged() {
        let d = decide(
            json!({"enabled":true,"parent_ok":true,"untouched":[true,"ok"],"needs_no_live_tools":true,
            "live_tools":["1:a","2:b","3:c","4:d"],"age_minutes":60}),
        );
        assert_eq!(d, GuardDecision::keep("live_tools=1:a,2:b,3:c"));
        let d = decide(
            json!({"enabled":true,"parent_ok":true,"untouched":[true,"ok"],"needs_no_live_tools":true,
            "live_tools":[],"age_minutes":60}),
        );
        assert_eq!(d.verb, "DELETE");
        assert_eq!(d.guard, "pass: age>60min lsof=empty live_tools=none");
        // a wrong-shaped live_tools is not read when the rule needs no live-tool check (as the Python)
        let d = decide(
            json!({"enabled":false,"parent_ok":true,"untouched":[true,"ok"],"live_tools":{"x":1},
            "age_minutes":1.5}),
        );
        assert_eq!(d.verb, "WOULD-DELETE");
        // an earlier KEEP wins over a bad later fact, with the Python text
        let d = decide(json!({"forbidden":true,"age_minutes":"x","live_tools":7}));
        assert_eq!(d, GuardDecision::keep("forbidden path (protected)"));
    }
}
