// SPDX-License-Identifier: Apache-2.0
//! Decision cases from test_slot_ceiling.py and test_slot_ceiling_review.py.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::arithmetic_side_effects
)]

use mm_tests_parity::{Settings, api::decide::slot_decide, base_settings};
use serde_json::{Value, json};

const NOW: i64 = 1_800_000_000;

fn settings() -> Settings {
    base_settings(&[
        ("slots.green_free_pct", json!(50)),
        ("slots.raise_green_minutes", json!(5)),
    ])
}

fn calm() -> Value {
    json!({"last_change": NOW-3600, "green_since": NOW-3600, "demand_since": NOW-3600})
}

fn decide(state: &Value, patch: Value, s: &Settings) -> Value {
    let mut input = json!({"now": NOW, "mac_state": "GREEN", "reasons": ["x"], "slots": 13, "busy": 16,
        "waiting": 3, "wx_waiting": false, "override": null, "events": [], "free_pct": 80});
    input
        .as_object_mut()
        .unwrap()
        .extend(patch.as_object().unwrap().clone());
    slot_decide(state, &input, s)
}

#[test]
fn every_non_red_state_reaches_the_ceiling_in_one_step() {
    for state in ["GREEN", "STEADY", "AMBER", "UNKNOWN"] {
        for (slots, ceiling) in [(13, 10), (16, 3), (9, 6)] {
            let s = base_settings(&[("slots.ceiling", json!(ceiling))]);
            for history in [calm(), Value::Null, json!({}), json!({"last_down":NOW-10})] {
                let r = decide(&history, json!({"mac_state":state,"slots":slots}), &s);
                assert_eq!(r["slots"], ceiling, "{state} {history} {r}");
                assert_eq!(
                    r["why"],
                    format!("above ceiling: {slots} > ceiling {ceiling}")
                );
            }
        }
    }
}

#[test]
fn demand_raise_holds_and_events_do_not_protect_an_excess_count() {
    for patch in [
        json!({"busy":0}),
        json!({"waiting":0}),
        json!({"wx_waiting":true}),
        json!({"free_pct":51}),
        json!({"free_pct":null}),
        json!({"events":["trim"]}),
        json!({"events":["guard-kill"]}),
        json!({"events":["timing-failure"]}),
    ] {
        let r = decide(&calm(), patch.clone(), &settings());
        assert_eq!(
            (&r["slots"], &r["why"]),
            (&json!(10), &json!("above ceiling: 13 > ceiling 10")),
            "{patch}"
        );
    }
}

#[test]
fn existing_red_amber_and_at_or_below_ceiling_rules() {
    for (state, slots, target, why) in [
        ("RED", 13, json!(3), json!("RED: x")),
        ("RED", 3, Value::Null, Value::Null),
        ("AMBER", 11, json!(10), json!("AMBER: x")),
        ("AMBER", 10, json!(9), json!("AMBER: x")),
        ("GREEN", 10, Value::Null, Value::Null),
        ("STEADY", 9, Value::Null, Value::Null),
        (
            "GREEN",
            9,
            json!(10),
            json!("GREEN 60 min, 3 waiting, all 9 slots busy"),
        ),
    ] {
        let r = decide(
            &calm(),
            json!({"slots":slots,"mac_state":state}),
            &settings(),
        );
        assert_eq!((&r["slots"], &r["why"]), (&target, &why), "{state} {slots}");
    }
    assert!(
        decide(
            &calm(),
            json!({"slots":2,"busy":0,"waiting":0}),
            &settings()
        )["slots"]
            .is_null()
    );
}

#[test]
fn active_pin_precedence_and_integer_valued_floats() {
    for (state, slots, pin, target) in [
        ("STEADY", 13, json!(13), Value::Null),
        ("GREEN", 13, json!(13.0), Value::Null),
        ("GREEN", 13, json!(12.0), json!(12)),
        ("AMBER", 13, json!(13), json!(12)),
        ("RED", 13, json!(13), json!(3)),
        ("STEADY", 10, json!(20), json!(16)),
        ("STEADY", 10, json!(-3), json!(1)),
    ] {
        let r = decide(
            &calm(),
            json!({"slots":slots,"mac_state":state,
            "override":{"until":NOW+600,"slots":pin,"reason":"trial"}}),
            &settings(),
        );
        assert_eq!(r["slots"], target, "{state} {pin} {r}");
        assert!(r["problem"].is_null(), "{r}");
    }
}

#[test]
fn expiry_is_inclusive_and_precedes_slots_validation() {
    let mut history = calm();
    for (time, target) in [
        (NOW, Value::Null),
        (NOW + 60, Value::Null),
        (NOW + 120, json!(10)),
    ] {
        let r = decide(
            &history,
            json!({"now":time,"override":{"until":NOW+120,"slots":13}}),
            &settings(),
        );
        assert_eq!(r["slots"], target);
        assert!(r["problem"].is_null());
        history = r["state"].clone();
    }
    for pin in [
        Value::Null,
        json!({"until":NOW-1,"slots":"x"}),
        json!({"until":0}),
    ] {
        let r = decide(&calm(), json!({"override":pin}), &settings());
        assert_eq!(r["slots"], 10);
        assert!(r["problem"].is_null());
    }
}

#[test]
fn malformed_pin_reasons_and_fallback_in_each_state() {
    let mut cases = Vec::new();
    for v in [
        json!([]),
        json!([13, NOW + 600]),
        json!("x"),
        json!(""),
        json!(13),
        json!(0),
        json!(true),
        json!(false),
    ] {
        cases.push((v, "not an object"));
    }
    for v in [
        json!({}),
        json!({"slots":13}),
        json!({"slots":13,"until":null}),
    ] {
        cases.push((v, "until missing"));
    }
    for until in [json!("soon"), json!(true), json!(false)] {
        cases.push((json!({"slots":13,"until":until}), "until not a number"));
    }
    // A valid JSON integer beyond the finite f64 range. Literal NaN/Infinity are rejected by the port's JSON reader.
    let huge: Value = serde_json::from_str(&format!("1{}", "0".repeat(400))).unwrap();
    cases.push((json!({"slots":13,"until":huge}), "until not finite"));
    for v in [
        json!({"until":NOW+600}),
        json!({"slots":null,"until":NOW+600}),
    ] {
        cases.push((v, "slots missing"));
    }
    for slots in [json!("13"), json!(true), json!(7.5)] {
        cases.push((
            json!({"slots":slots,"until":NOW+600}),
            "slots not an integer",
        ));
    }
    for (pin, reason) in cases {
        for (state, slots, target) in [
            ("GREEN", 13, json!(10)),
            ("AMBER", 13, json!(10)),
            ("RED", 13, json!(3)),
            ("STEADY", 13, json!(10)),
            ("STEADY", 5, Value::Null),
        ] {
            let r = decide(
                &calm(),
                json!({"mac_state":state,"slots":slots,"override":pin}),
                &settings(),
            );
            assert_eq!(
                r["problem"],
                format!("slot pin invalid: {reason}"),
                "{pin} {state} {r}"
            );
            assert_eq!(r["slots"], target, "{pin} {state} {r}");
        }
    }
}

#[test]
fn both_controller_and_pin_problems_are_reported() {
    let mut st = calm();
    st["last_down"] = json!("broken");
    let r = decide(&st, json!({"override":{"slots":13}}), &settings());
    assert_eq!(
        r["problem"],
        "slot controller state invalid: last_down; slot pin invalid: until missing"
    );
    assert_eq!(r["slots"], 10);
}

#[test]
fn normal_step_down_records_time_and_holds_the_next_raise() {
    let r = decide(&calm(), json!({}), &settings());
    assert_eq!(r["slots"], 10);
    for key in ["last_change", "last_down"] {
        assert_eq!(r["state"][key].as_f64(), Some(NOW as f64));
    }
    for (after, target) in [
        (60, Value::Null),
        (300, Value::Null),
        (360, Value::Null),
        (894, Value::Null),
        (900, json!(10)),
    ] {
        let next = decide(&r["state"], json!({"now":NOW+after,"slots":9}), &settings());
        assert_eq!(next["slots"], target, "{after} {next}");
        if after == 360 {
            assert_eq!(
                next["held"],
                "raise held: 6 min since the last step down < 15 min"
            );
        }
    }
}

#[test]
fn changing_the_ceiling_once_leaves_the_next_hour_quiet() {
    let mut history = calm();
    let mut slots = 13;
    let mut changes = Vec::new();
    for minute in 0..60 {
        let r = decide(
            &history,
            json!({"now":NOW+60*minute,"slots":slots}),
            &settings(),
        );
        history = r["state"].clone();
        if let Some(target) = r["slots"].as_i64() {
            changes.push((minute, slots, target));
            slots = target;
        }
    }
    assert_eq!(changes, [(0, 13, 10)]);
}

#[test]
fn a_recent_down_red_trim_or_repaired_state_never_delays_the_ceiling() {
    for key in ["last_down", "last_red", "last_trim"] {
        let mut st = calm();
        st[key] = json!(NOW - 1);
        assert_eq!(decide(&st, json!({}), &settings())["slots"], 10, "{key}");
    }
    for st in [
        json!({"last_down":"broken"}),
        json!({"last_change":null}),
        json!([]),
        json!(false),
    ] {
        let r = decide(&st, json!({}), &settings());
        assert_eq!(r["slots"], 10, "{st}");
        assert!(r["problem"].is_string(), "{st}");
    }
}

#[test]
fn zero_hold_still_requires_five_green_minutes() {
    let s = base_settings(&[
        ("slots.green_free_pct", json!(50)),
        ("slots.raise_green_minutes", json!(5)),
        ("slots.raise_hold_after_down_minutes", json!(0)),
    ]);
    let st = decide(&calm(), json!({}), &s)["state"].clone();
    for (seconds, want) in [(294, Value::Null), (300, json!(10))] {
        assert_eq!(
            decide(&st, json!({"now":NOW+seconds,"slots":9}), &s)["slots"],
            want
        );
    }
}
