// SPDX-License-Identifier: Apache-2.0
//! The pure parts of mmsuper.py: machine facts, the pause rules (critical, cap_holds, readings present), the cleanup
//! list part, the tick wait, and small Python-value helpers the loop uses.

use std::collections::HashMap;
use std::sync::OnceLock;

use mm_base::{MmError, Settings, py};
use regex::Regex;
use serde_json::{Map, Value};

use crate::deps::{Host, Obj, Proc};

/// The static facts status.json carries (mmsuper.FACT_KEYS).
pub const FACT_KEYS: [&str; 5] = ["cores", "p_cores", "e_cores", "cpu_model", "ram_mb"];

/// The other RED memory reasons, as mmdecide.classify builds them: memory is still under pressure, so the cap holds
/// back too, though these never start a pause (review F5).
pub const CAP_HOLD_PREFIXES: [&str; 2] = ["kernel memorystatus event", "compressor segments "];

/// The memory readings a tick needs for the cap to count it as clear: each feeds a RED memory reason (review F1).
pub const CAP_READINGS: [&str; 6] = [
    "free_pct",
    "swap_used_mb",
    "swap_total_mb",
    "comp_mb",
    "pressure",
    "seg_pct",
];

/// The reasons that start a pause (mmsuper.critical).
const CRITICAL_PREFIXES: [&str; 4] = [
    "kernel pressure 4",
    "swap +",
    "compressor +",
    "compressor at ",
];

/// Python `CAP_HOLD_SWAP = re.compile(r"^swap \S+ of \S+ MB and growing$")` (`$` also matches before a final line
/// feed).
fn cap_hold_swap() -> Option<&'static Regex> {
    static RX: OnceLock<Option<Regex>> = OnceLock::new();
    RX.get_or_init(|| Regex::new(r"\Aswap \S+ of \S+ MB and growing\n?\z").ok())
        .as_ref()
}

/// `mmsuper.machine_facts()`: the static facts for status.json, read once at start. A failed read gives None values,
/// never a failed start; the CPU name is system text, kept cleaned and short.
pub fn machine_facts(host: &dyn Host) -> Result<Obj, MmError> {
    let f = match host.machine_facts() {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let mut out = Map::new();
    for k in FACT_KEYS {
        // isinstance(v, int) and not bool: a JSON integer
        let v = match f.get(k) {
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Value::Number(n.clone()),
            _ => Value::Null,
        };
        out.insert(k.to_string(), v);
    }
    let cpu = match f.get("cpu_model") {
        Some(Value::String(s)) => {
            let c = mm_base::text::clean(s, "");
            Value::String(py::slice(&c, None, Some(120)).to_string())
        }
        _ => Value::Null,
    };
    out.insert("cpu_model".into(), cpu);
    let total = host.disk_total_gb().ok().flatten();
    out.insert(
        "disk_gb_total".into(),
        match total {
            Some(t) => fround(t, 1)?,
            None => Value::Null,
        },
    );
    Ok(out)
}

/// `mmsuper.critical(reasons)`: a RED reason that pauses the newest call.
pub fn critical(reasons: &[String]) -> bool {
    reasons
        .iter()
        .any(|r| CRITICAL_PREFIXES.iter().any(|p| r.starts_with(p)))
}

/// `mmsuper.cap_holds(mac_state, reasons)`: pause_newest_call.max_minutes must not end a pause on this tick's state.
pub fn cap_holds(mac_state: &str, reasons: &[String]) -> bool {
    mac_state == "RED"
        && (critical(reasons)
            || reasons.iter().any(|r| {
                CAP_HOLD_PREFIXES.iter().any(|p| r.starts_with(p))
                    || cap_hold_swap().is_some_and(|rx| rx.is_match(r))
            }))
}

/// Python `isinstance(v, (int, float)) and not isinstance(v, bool) and v == v`.
fn is_num(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(n)) if n.as_f64().is_some_and(|x| !x.is_nan()))
}

/// `mmsuper.memory_readings_present(complete, sample)`: classify's `complete` and every reading the cap needs present
/// (a number) in the sample.
pub fn memory_readings_present(complete: bool, sample: Option<&Obj>) -> bool {
    let Some(sample) = sample else {
        return false;
    };
    let linux = sample.get("linux").is_some_and(py::truthy);
    let keys: Vec<&str> = if linux {
        let mut k = vec!["free_pct", "swap_used_mb", "swap_total_mb"];
        // sample.get("psi_supported", 1)
        if sample.get("psi_supported").is_none_or(py::truthy) {
            k.push("pressure");
        }
        k
    } else {
        CAP_READINGS.to_vec()
    };
    complete && keys.iter().all(|k| is_num(sample.get(*k)))
}

/// A sample's `t` (Python `sample["t"]`; a missing or non-number t counts as 0).
pub fn sample_t(sample: &Obj) -> f64 {
    sample.get("t").and_then(Value::as_f64).unwrap_or(0.0)
}

/// `mmsuper.pause_readings_present(complete, window)`: no missing memory reading in classify's 60-second growth window
/// (including its one-second tolerance).
pub fn pause_readings_present(complete: bool, window: &[Obj]) -> bool {
    let Some(last) = window.last() else {
        return false;
    };
    let t_last = sample_t(last);
    window
        .iter()
        .filter(|s| t_last - sample_t(s) <= 60.0 + 1.0)
        .all(|s| memory_readings_present(complete, Some(s)))
}

/// `mmsuper.list_part(res)`: the cleanup list's part of a deletes result: its `list`, or the `cleanup` of a result
/// written before the list kept its own part.
pub fn list_part(res: Option<&Value>) -> Obj {
    let Some(Value::Object(res)) = res else {
        return Map::new();
    };
    if let Some(Value::Object(l)) = res.get("list") {
        return l.clone();
    }
    let mut out = Map::new();
    if let Some(c) = res.get("cleanup").filter(|c| py::truthy(c)) {
        out.insert("cleanup".into(), c.clone());
    }
    out
}

/// `mmsuper.tick_wait_s`: `--tick-seconds` when given (0 stays 0), else schedule.tick_s of the settings in force, else
/// the fallback's.
pub fn tick_wait_s(
    tick_seconds: Option<f64>,
    current: Option<&Settings>,
    fallback: &Settings,
) -> Result<f64, MmError> {
    if let Some(t) = tick_seconds {
        return Ok(t);
    }
    current.unwrap_or(fallback).num("schedule.tick_s")
}

/// `mmread.descendants(procs, root_pid)`: the root, then its descendants (depth first, as the Python's stack). The
/// Python loops forever on a ppid cycle; this copy stops after len(procs) + 1 entries.
pub fn descendants(procs: &[Proc], root: i64) -> Vec<i64> {
    let mut kids: HashMap<i64, Vec<i64>> = HashMap::new();
    for p in procs {
        let (Some(pid), Some(ppid)) = (int_of(p.get("pid")), int_of(p.get("ppid"))) else {
            continue;
        };
        kids.entry(ppid).or_default().push(pid);
    }
    let cap = procs.len().saturating_add(1);
    let mut out = Vec::new();
    let mut todo = vec![root];
    while let Some(pid) = todo.pop() {
        if out.len() >= cap {
            break;
        }
        out.push(pid);
        if let Some(k) = kids.get(&pid) {
            todo.extend(k.iter().copied());
        }
    }
    out
}

/// A JSON integer (or a whole float) as i64.
pub fn int_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64().and_then(|x| {
                #[allow(clippy::cast_possible_truncation)]
                let i = x as i64;
                #[allow(clippy::cast_precision_loss)]
                let back = i as f64;
                (back == x).then_some(i)
            })
        }),
        _ => None,
    }
}

/// A float as a JSON number. E_JSON_NUMBER for NaN and the infinities (never null: JSON RULE).
pub fn fnum(x: f64) -> Result<Value, MmError> {
    mm_base::pyjson::float_value(x)
}

/// `round(x, nd)` as a JSON number (Python's OverflowError and a non-finite value are errors).
pub fn fround(x: f64, nd: i32) -> Result<Value, MmError> {
    fnum(mm_base::py::round_checked(x, nd)?)
}

/// A number value as f64 (Python arithmetic on an int or a float).
pub fn f_of(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
}

/// Python `"%s" % x` of an optional int (None prints "None").
pub fn opt_int(v: Option<i64>) -> String {
    v.map_or_else(|| "None".to_string(), |x| x.to_string())
}

/// Python `"%s" % [pids]` (a list of ints: `[1, 2]`).
pub fn pid_list(pids: &[i64]) -> String {
    let parts: Vec<String> = pids.iter().map(ToString::to_string).collect();
    format!("[{}]", parts.join(", "))
}

/// Python `repr(e)` of an error the loop logs (the Rust error's code and text in Python's form).
pub fn err_repr(e: &MmError) -> String {
    format!("{}({})", e.code, py::repr_str(&e.to_string()))
}

/// The first `n` code points (Python `s[:n]`).
pub fn head(s: &str, n: i64) -> String {
    py::slice(s, None, Some(n)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_non_finite_float_is_an_error_never_null() {
        assert_eq!(fnum(1.5).unwrap(), json!(1.5));
        assert_eq!(fnum(f64::NAN).unwrap_err().code, "E_JSON_NUMBER");
        assert_eq!(fnum(f64::INFINITY).unwrap_err().code, "E_JSON_NUMBER");
        assert_eq!(fround(2.345_6, 1).unwrap(), json!(2.3));
        assert!(fround(f64::NAN, 1).is_err());
    }

    fn obj(v: Value) -> Obj {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn critical_and_cap_holds() {
        let r = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(critical(&r(&["kernel pressure 4 (critical)"])));
        assert!(critical(&r(&["x", "swap +900 MB in 60 s"])));
        assert!(!critical(&r(&["free 30% < 35%"])));
        assert!(cap_holds("RED", &r(&["compressor segments 90% >= 85%"])));
        assert!(cap_holds("RED", &r(&["swap 3900 of 4096 MB and growing"])));
        assert!(!cap_holds(
            "RED",
            &r(&["swap 3900 of 4096 MB and growing fast"])
        ));
        assert!(!cap_holds("AMBER", &r(&["kernel pressure 4"])));
        assert!(!cap_holds("RED", &r(&["free 30% < 35%"])));
    }

    #[test]
    fn readings_present() {
        let full = obj(
            json!({"t": 100, "free_pct": 80, "swap_used_mb": 1, "swap_total_mb": 2, "comp_mb": 3,
                              "pressure": 1, "seg_pct": 1}),
        );
        assert!(memory_readings_present(true, Some(&full)));
        assert!(!memory_readings_present(false, Some(&full)));
        let mut miss = full.clone();
        miss.insert("seg_pct".into(), Value::Null);
        assert!(!memory_readings_present(true, Some(&miss)));
        let linux = obj(
            json!({"t": 1, "linux": 1, "psi_supported": 0, "free_pct": 1, "swap_used_mb": 1,
                               "swap_total_mb": 2}),
        );
        assert!(memory_readings_present(true, Some(&linux)));
        let mut psi = linux.clone();
        psi.insert("psi_supported".into(), json!(1));
        assert!(!memory_readings_present(true, Some(&psi)));
        assert!(!memory_readings_present(true, None));
        // the window: a gap older than 61 s does not count
        let mut old = miss.clone();
        old.insert("t".into(), json!(38));
        assert!(pause_readings_present(true, &[old.clone(), full.clone()]));
        old.insert("t".into(), json!(39));
        assert!(!pause_readings_present(true, &[old, full]));
        assert!(!pause_readings_present(true, &[]));
    }

    #[test]
    fn list_part_forms() {
        assert_eq!(list_part(None), Map::new());
        assert_eq!(list_part(Some(&json!([1]))), Map::new());
        assert_eq!(
            list_part(Some(&json!({"list": {"a": 1}, "cleanup": {"b": 2}}))),
            obj(json!({"a": 1}))
        );
        assert_eq!(
            list_part(Some(&json!({"cleanup": {"b": 2}}))),
            obj(json!({"cleanup": {"b": 2}}))
        );
        assert_eq!(list_part(Some(&json!({"cleanup": {}}))), Map::new());
    }

    #[test]
    fn descendants_order_and_cycle() {
        let procs: Vec<Proc> = [(1, 0), (2, 1), (3, 1), (4, 2), (9, 8)]
            .iter()
            .map(|(p, pp)| obj(json!({"pid": p, "ppid": pp})))
            .collect();
        assert_eq!(descendants(&procs, 1), vec![1, 3, 2, 4]);
        assert_eq!(descendants(&procs, 7), vec![7]);
        let cyc: Vec<Proc> = [(1, 2), (2, 1)]
            .iter()
            .map(|(p, pp)| obj(json!({"pid": p, "ppid": pp})))
            .collect();
        assert_eq!(descendants(&cyc, 1).len(), 3);
    }

    #[test]
    fn tick_wait() {
        let d = Settings::defaults();
        assert_eq!(tick_wait_s(Some(0.0), None, &d).unwrap(), 0.0);
        assert_eq!(
            tick_wait_s(None, None, &d).unwrap(),
            d.num("schedule.tick_s").unwrap()
        );
    }

    #[test]
    fn text_helpers() {
        assert_eq!(pid_list(&[1, 22]), "[1, 22]");
        assert_eq!(pid_list(&[]), "[]");
        assert_eq!(opt_int(None), "None");
        assert_eq!(int_of(Some(&json!(4.0))), Some(4));
        assert_eq!(int_of(Some(&json!(4.5))), None);
    }
}
