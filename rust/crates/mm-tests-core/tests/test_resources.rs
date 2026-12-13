// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_resources.py, the decision parts: the resource readers never raise (Fuzz), a missing cpu_pct
//! changes no decision (CpuPct), queue_idle is the old IDLE_ROOM rule (QueueIdle), and the record schemas (the schema
//! parts of Verb.test_any_resource_without_a_code_change and PoolRecord.test_schema_rejects_bad_new_fields).
//! Not ported here: the `mm resources` verb (T1), the supervisor's writer and tick-error status (T4), the adapters'
//! records and runners (T5), the Linux and macOS facts and cpu_pct readings (T3); see NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::float_cmp
)]
#![allow(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

mod common;

use common::{
    NOW, base_settings, classify, machine_resource, queue_idle, resource_row, sample_problems,
    schema_load, schema_validate, stamp, with,
};
use mm_base::pyjson;
use serde_json::{Value, json};

fn facts() -> Value {
    json!({"cores": 12, "p_cores": 8, "e_cores": 4, "cpu_model": "Example M1 Pro", "ram_mb": 32768, "disk_gb_total": 994.7})
}

/// Python `status_rec(now, **over)`.
fn status_rec(now: f64, over: Value) -> Value {
    let rec = stamp(
        json!({"kind": "machine", "time": now, "state": "GREEN", "reasons": ["all readings in the green band"],
               "red_since": null, "mode": "observe", "slots": 6, "slots_would": 6, "busy": 3, "waiting": 0,
               "readings": {"free_pct": 50, "swap_used_mb": 100.0, "swap_total_mb": 2048.0, "comp_mb": 300.0,
                            "pressure": 1, "load5": 2.0, "sys_pct": 8.0, "cpu_pct": 41.27},
               "disk_gb": 210.4, "sampler": "fast", "alerts": {"ACTION": 0, "ATTENTION": 0, "INFO": 0},
               "facts": facts(), "calls": 2, "idle_minutes": null, "heartbeat": {"pid": 1, "tick": 3, "note": "ok"}}),
        "lab1",
    );
    with(&rec, over)
}

/// Python `resources_doc(now, recs, **over)`.
fn resources_doc(now: f64, recs: &[Value]) -> Value {
    let recs: Vec<Value> = recs.iter().map(|r| with(r, json!({"time": now}))).collect();
    stamp(
        json!({"kind": "resources", "time": now, "resources": recs}),
        "lab1",
    )
}

fn time_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

// from tests/test_resources.py: Verb.test_any_resource_without_a_code_change (the schema part; the verb's line is T1's)
#[test]
fn any_resource_without_a_code_change_schema_part() {
    let now = time_now();
    let rec = json!({"resource": "agent-service", "id": "tasks-1", "location": "cloud", "read_time": now - 30.0,
                     "stale_after_s": 600, "state": "GREEN", "why": null,
                     "capacity": {"unit": "tasks", "total": 20, "left": 7, "reserve": 2},
                     "load": {"running": 3, "queued": 0}, "values": [{"key": "credits_left", "value": 12.5}]});
    let doc = resources_doc(now, &[rec]);
    assert_eq!(
        schema_validate(&doc, &schema_load("resource"), None),
        Vec::<String>::new()
    );
}

// from tests/test_resources.py: PoolRecord.test_schema_rejects_bad_new_fields
#[test]
fn schema_rejects_bad_new_fields() {
    let st = status_rec(time_now(), json!({}));
    let schema = schema_load("status");
    assert_eq!(schema_validate(&st, &schema, None), Vec::<String>::new());
    for bad in [
        json!({"facts": {"cores": "12"}}),
        json!({"facts": {"gpu": 1}}),
        json!({"calls": 1.5}),
        json!({"idle_minutes": "3"}),
        json!({"money": {"used_usd": 1}}),
        json!({"runners": []}),
        json!({"runners_error": null}),
    ] {
        assert!(
            !schema_validate(&with(&st, bad.clone()), &schema, None).is_empty(),
            "{bad}"
        );
    }
}

// ------------------------------------------------------------------------------------------------ Fuzz

/// A small seeded generator (splitmix64). Python's `random.Random(20261025)` gives another sequence; the property is
/// the same: the readers never raise.
struct Rnd(u64);

impl Rnd {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn random(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn choice<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

// from tests/test_resources.py: Fuzz.test_rows_never_raise
// 10 ** 30 and 10 ** 400 are exact ints, as in Python. float("nan"), float("inf") and -float("inf") are a documented
// exception (rust/PORT.md, JSON numbers; review R1): a value cannot hold them, and the port refuses them where a
// record enters (pyjson::loads: E_JSON_NUMBER), checked at the end. The generator is a seeded splitmix64, not
// Python's Mersenne Twister. The usage_resources records come from the delivery adapter, T5. NOT-PORTED.md.
#[test]
fn rows_never_raise() {
    let mut rnd = Rnd(20261025);
    let s = base_settings(json!({}));
    let now = NOW;
    let mut deep = json!([]);
    for _ in 0..50 {
        deep = json!([deep]);
    }
    let odd = vec![
        json!([]),
        json!("x"),
        json!({}),
        Value::Null,
        json!(true),
        json!(false),
        deep,
        json!("y".repeat(5000)),
        json!(-1),
        json!(0),
        big(30),
        big(400),
        json!(1.5),
        json!(now),
        json!(now - 30.0),
        json!("GREEN"),
        json!("Pool"),
        json!({"unit": "x"}),
        json!([{"key": "a", "value": 1.5}]),
    ];
    let keys = [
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
    ];
    let fact_keys = [
        "cores",
        "p_cores",
        "e_cores",
        "cpu_model",
        "ram_mb",
        "disk_gb_total",
    ];
    for n in 0..2000 {
        let mut rec = serde_json::Map::new();
        for k in keys {
            if rnd.random() < 0.8 {
                rec.insert(k.into(), rnd.choice(&odd));
            }
        }
        let sub = |rnd: &mut Rnd, names: &[&str]| -> Value {
            if rnd.random() < 0.5 {
                Value::Object(
                    names
                        .iter()
                        .map(|k| ((*k).to_string(), rnd.choice(&odd)))
                        .collect(),
                )
            } else {
                rnd.choice(&odd)
            }
        };
        rec.insert(
            "capacity".into(),
            sub(&mut rnd, &["unit", "total", "left", "reserve"]),
        );
        rec.insert("load".into(), sub(&mut rnd, &["running", "queued"]));
        let count = rnd.below(80);
        let values: Vec<Value> = (0..count)
            .map(|_| {
                if rnd.below(2) == 0 {
                    let key = rnd.choice(&[
                        json!("a"),
                        json!("b_1"),
                        json!("state"),
                        json!("Bad"),
                        Value::Null,
                    ]);
                    let key = if key.is_null() { rnd.choice(&odd) } else { key };
                    json!({"key": key, "value": rnd.choice(&odd)})
                } else {
                    rnd.choice(&odd)
                }
            })
            .collect();
        rec.insert("values".into(), Value::Array(values));
        let mut st = serde_json::Map::new();
        for k in [
            "time",
            "state",
            "reasons",
            "slots",
            "busy",
            "calls",
            "waiting",
            "disk_gb",
            "idle_minutes",
            "machine_id",
        ] {
            st.insert(k.into(), rnd.choice(&odd));
        }
        let f = if n % 2 == 1 {
            Value::Object(
                fact_keys
                    .iter()
                    .map(|k| ((*k).to_string(), rnd.choice(&odd)))
                    .collect(),
            )
        } else {
            rnd.choice(&odd)
        };
        st.insert("facts".into(), f);
        let r = if n % 3 != 0 {
            Value::Object(
                ["free_pct", "cpu_pct"]
                    .iter()
                    .map(|k| ((*k).to_string(), rnd.choice(&odd)))
                    .collect(),
            )
        } else {
            rnd.choice(&odd)
        };
        st.insert("readings".into(), r);
        let st = if n % 7 != 0 {
            Value::Object(st)
        } else {
            rnd.choice(&odd)
        };
        let mid = rnd.choice(&odd);
        let recs = [
            Value::Object(rec),
            rnd.choice(&odd),
            machine_resource(&st, &mid, now, &s),
        ];
        for r in &recs {
            let row = resource_row(r, now, &s);
            assert!(row.is_object(), "{row}");
            pyjson::loads(&pyjson::dumps_default(&row)).unwrap();
        }
    }
    // the odd values a value cannot hold are refused where a record enters, never read as null
    for text in [
        "NaN",
        "Infinity",
        "-Infinity",
        "1e400",
        r#"[{"key": "a", "value": NaN}]"#,
        r#"{"resource": "pool", "id": "p", "values": [{"key": "v", "value": Infinity}]}"#,
    ] {
        assert_eq!(
            pyjson::loads(text).unwrap_err().code,
            "E_JSON_NUMBER",
            "{text}"
        );
    }
    // the big ints stay exact through a row's JSON text
    for zeros in [30, 400] {
        let doc = pyjson::dumps_default(&json!({"v": big(zeros)}));
        assert_eq!(doc, format!("{{\"v\": 1{}}}", "0".repeat(zeros)));
        assert_eq!(pyjson::loads(&doc).unwrap()["v"], big(zeros));
    }
}

/// Python `10 ** zeros`, an exact int.
fn big(zeros: usize) -> Value {
    pyjson::int_value_from_text(&format!("1{}", "0".repeat(zeros))).unwrap()
}

// ------------------------------------------------------------------------------------------------ CpuPct

// from tests/test_resources.py: CpuPct.test_a_missing_cpu_pct_changes_no_decision
// (the mmdecide part; mmsuper.memory_readings_present is T4's)
#[test]
fn a_missing_cpu_pct_changes_no_decision() {
    let s = base_settings(json!({}));
    let sample = json!({"t": 0, "free_pct": 80, "swap_used_mb": 1, "swap_total_mb": 2048, "comp_mb": 1, "pressure": 1,
                        "seg_pct": 1, "load1": 1, "load5": 1, "sys_pct": 5});
    let without = with(&sample, json!({"cpu_pct": null}));
    assert_eq!(sample_problems(&without), sample_problems(&sample));
    assert_eq!(
        classify(&json!([without]), &s, Some(100.0), false),
        classify(&json!([sample]), &s, Some(100.0), false)
    );
}

// ------------------------------------------------------------------------------------------------ QueueIdle

/// Python `old_idle(q, state)`: the supervisor's IDLE_ROOM condition before queue_idle (the reference).
fn old_idle(q: &Value, state: &str) -> bool {
    let truthy = mm_base::py::truthy;
    if !truthy(q) || !truthy(&q["slots"]) {
        return false;
    }
    let busy = q["busy"].as_array().unwrap().len() as f64;
    busy < q["slots"].as_f64().unwrap() && !truthy(&q["tickets"]) && state == "GREEN"
}

// from tests/test_resources.py: QueueIdle.test_queue_idle_equals_the_old_rule
#[test]
fn queue_idle_equals_the_old_rule() {
    let b = json!({"slot": ".slot.1", "pid": 1, "since": 1.0});
    let queues = [
        Value::Null,
        json!({}),
        json!({"slots": null, "busy": [], "tickets": []}),
        json!({"slots": 0, "busy": [], "tickets": []}),
        json!({"slots": 3, "busy": [], "tickets": []}),
        json!({"slots": 3, "busy": [b, b], "tickets": []}),
        json!({"slots": 3, "busy": [b, b, b], "tickets": []}),
        json!({"slots": 3, "busy": [b], "tickets": [{"mode": "S"}]}),
        json!({"slots": 2, "busy": [b, b, b], "tickets": []}),
    ];
    let len_of = |v: &Value| json!(v.as_array().map_or(0, Vec::len));
    for q in &queues {
        for state in ["GREEN", "STEADY", "AMBER", "RED", "UNKNOWN"] {
            let present = q.as_object().is_some_and(|o| !o.is_empty());
            let new = present
                && queue_idle(
                    &q["slots"],
                    &len_of(&q["busy"]),
                    &len_of(&q["tickets"]),
                    state,
                );
            assert_eq!(new, old_idle(q, state), "{q} {state}");
        }
    }
    for (slots, busy, waiting) in [
        (json!("3"), json!(0), json!(0)),
        (json!(3), Value::Null, json!(0)),
        (json!(3), json!(0), Value::Null),
        (json!(true), json!(0), json!(0)),
    ] {
        assert!(
            !queue_idle(&slots, &busy, &waiting, "GREEN"),
            "{slots} {busy} {waiting}"
        );
    }
}
