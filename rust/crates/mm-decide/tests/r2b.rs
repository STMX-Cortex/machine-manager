// SPDX-License-Identifier: Apache-2.0
//! The concrete inputs of review R2b (B1, B2, B6, B9), with the Python reference results (core/mmdecide.py).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use mm_decide::*;
use serde_json::{Map, Value, json};

fn settings() -> Settings {
    let p = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../vectors/_settings/base.json"
    );
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    Settings::from_flat(v.as_object().unwrap().clone()).unwrap()
}

/// JSON text, so an exact integer and an int/float kind are both checked.
fn j(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn run(function: &str, input: Value) -> Result<Value, MmError> {
    vector(function, &input, &settings()).unwrap()
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

// B1: Python returns KEEP live_tools=r,u,s; the port returned DELETE.
#[test]
fn b1_live_tools_text_keeps() {
    let got = run(
        "delete_guard",
        j(r#"{"enabled":true,"parent_ok":true,"untouched":[true,"ok"],"needs_no_live_tools":true,"live_tools":"rustc","age_minutes":60}"#),
    )
    .unwrap();
    assert_eq!(
        got.to_string(),
        r#"{"verb":"KEEP","guard":"live_tools=r,u,s"}"#
    );
}

// B2.1: Python [] (distinct identities above 2**53 stay distinct).
#[test]
fn b2_resume_targets_exact() {
    let got = run(
        "resume_targets",
        j(r#"{"paused":{"42":9007199254740992},"current":{"42":9007199254740993}}"#),
    )
    .unwrap();
    assert_eq!(got.to_string(), "[]");
    let same = run(
        "resume_targets",
        j(r#"{"paused":{"42":9007199254740993},"current":{"42":9007199254740993}}"#),
    )
    .unwrap();
    assert_eq!(same.to_string(), "[42]");
}

// B2.2: Python pushes "worse by a band" and removes the ack.
#[test]
fn b2_band_delta_exact() {
    let got = run(
        "alert_raise",
        j(r#"{"entry":{"key":"X","name":"X","level":"ACTION","pushed_level":"ACTION","pushed_value":9007199254740992,"pushed_at":100,"count":1,"first":1,"last":100},
              "acked":true,"now":101,
              "cond":{"key":"X","name":"X","level":"ACTION","text":"t","value":9007199254740993,"band":1,"worse":"up","command":null,"investigate":null}}"#),
    )
    .unwrap();
    assert_eq!(got["push"], json!(true));
    assert_eq!(got["why"], json!("worse by a band"));
    assert_eq!(got["acked"], json!(false));
    assert_eq!(got["entry"]["count"].to_string(), "2");
}

// B2.3: Python POOL with these texts.
#[test]
fn b2_pool_budget_exact() {
    let got = run(
        "place",
        j(r#"{"req":{"kind":"k","shards":1},"ctx":{"now":1800000000.0,"wide_kind":"wide","kinds":{"machine_only":{},"pool":{"k":1}},
              "machine":{"id":"m","state":"RED","reasons":["x"],"queue":null},
              "pools":[{"id":"g","generic":true,"plan_cost":9007199254740992,"job_cost":0,"capacity_left":9007199254740993,"reserve":0,
                        "unit":"credits","source":"cached","stop_active":false,"guard_why":null,"guard":"skip"}]}}"#),
    )
    .unwrap();
    assert_eq!(
        got.to_string(),
        r#"{"place":"POOL","candidate":"g","reasons":["state RED: x","expected wait on m: ? min","g: 9.0072e+15 credits left (cached), worst case 9.0072e+15, reserve 0"],"need_guard":null}"#
    );
}

// B6.1: Python 9223372036854775808; the typed i64 counter may refuse (E_RANGE), never clamp.
#[test]
fn b6_self_check_counter_never_clamps() {
    let e = run(
        "self_check",
        j(r#"{"state":{"slow":9223372036854775807},"inp":{"now":0,"tick_s":999}}"#),
    )
    .unwrap_err();
    assert_eq!(e.code, "E_RANGE");
    let big = run(
        "self_check",
        j(r#"{"state":{"slow":9223372036854775808},"inp":{"now":0,"tick_s":999}}"#),
    )
    .unwrap_err();
    assert_eq!(big.code, "E_RANGE");
}

// B6.2: Python 9223372036854775808 for both counters.
#[test]
fn b6_counts_exact() {
    let inp = CountInput {
        now: 10.0,
        state: "RED".into(),
        reasons: vec![],
        alt_state: "RED".into(),
    };
    let c = count_state(
        Some(&obj(j(r#"{"ticks":{"RED":9223372036854775807}}"#))),
        &inp,
    )
    .unwrap();
    assert_eq!(c["ticks"]["RED"].to_string(), "9223372036854775808");
    let c = count_state(
        Some(&obj(j(r#"{"ticks":{"RED":100000000000000000000}}"#))),
        &inp,
    )
    .unwrap();
    assert_eq!(c["ticks"]["RED"].to_string(), "100000000000000000001");
    let got = run(
        "alert_raise",
        j(r#"{"entry":{"key":"X","name":"X","level":"ATTENTION","count":9223372036854775807,"pushed_at":0},"acked":false,"now":5,
              "cond":{"key":"X","name":"X","level":"ATTENTION","text":"t","value":1,"band":null}}"#),
    )
    .unwrap();
    assert_eq!(got["entry"]["count"].to_string(), "9223372036854775808");
}

// B6.3 and B6.4: Python left 9223372036854775808; running stays the exact int.
#[test]
fn b6_resources_exact() {
    let s = settings();
    let m = machine_resource(
        &j(r#"{"slots":9223372036854775807,"busy":-1,"state":"GREEN","time":100}"#),
        &json!("mid"),
        100.0,
        &s,
    )
    .unwrap();
    assert_eq!(
        Value::Object(m)["capacity"].to_string(),
        r#"{"unit":"slots","total":9223372036854775807,"left":9223372036854775808,"reserve":null}"#
    );
    let row = resource_row(&j(r#"{"load":{"running":100000000000000000000}}"#), 0.0, &s).unwrap();
    assert_eq!(row["running"].to_string(), "100000000000000000000");
    let row = resource_row(&j(r#"{"load":{"running":2.5,"queued":3.5}}"#), 0.0, &s).unwrap();
    assert_eq!(
        (row["running"].to_string(), row["queued"].to_string()),
        ("2".into(), "4".into())
    );
}

// B6: an int `now` keeps its kind through the vector adapters (Python writes 123, not 123.0).
#[test]
fn b6_int_now_keeps_kind() {
    let got = run(
        "alert_raise",
        j(r#"{"entry":null,"acked":false,"now":123,"cond":{"key":"X","name":"X","level":"ACTION","text":"t","value":9007199254740993,"band":1}}"#),
    )
    .unwrap();
    let e = &got["entry"];
    assert_eq!(
        (
            e["first"].to_string(),
            e["last"].to_string(),
            e["pushed_at"].to_string()
        ),
        ("123".into(), "123".into(), "123".into())
    );
    let got = run("slot_decide", j(r#"{"state":{},"inp":{"now":123,"mac_state":"RED","reasons":["r"],"slots":5,"busy":0,"waiting":0}}"#)).unwrap();
    assert_eq!(
        got.to_string(),
        r#"{"slots":3,"why":"RED: r","held":null,"problem":null,"state":{"last_change":123,"green_since":null,"last_red":123,"demand_since":null,"last_down":123}}"#
    );
    let got = run(
        "alert_absent",
        j(r#"{"entry":{"level":"ACTION"},"now":123}"#),
    )
    .unwrap();
    assert_eq!(
        got.to_string(),
        r#"{"clear":false,"push_cleared":false,"entry":{"level":"ACTION","absent_since":123}}"#
    );
    let got = run("reboot_check", j(r#"{"prev":{"boot_time":10,"last_tick":100},"cur":{"boot_time":200,"now":500,"panics":[]}}"#)).unwrap();
    assert_eq!(
        (got["uptime_s"].to_string(), got["down_s"].to_string()),
        ("300".into(), "400".into())
    );
    // a float now stays a float
    let got = run(
        "alert_absent",
        j(r#"{"entry":{"level":"ACTION"},"now":123.0}"#),
    )
    .unwrap();
    assert_eq!(got["entry"]["absent_since"].to_string(), "123.0");
}

// B9: Python inf; the port refuses with E_JSON_NUMBER instead of a null (unknown) wait.
#[test]
fn b9_expected_wait_overflow_is_an_error() {
    let e = run(
        "expected_wait",
        j(r#"{"q":{"slots":1,"tickets":[{},{}]},"medians":{},"default":1e308,"now":0}"#),
    )
    .unwrap_err();
    assert_eq!(e.code, "E_JSON_NUMBER");
    let q = Queue::from_value(Some(&j(r#"{"slots":1,"tickets":[{},{}]}"#))).unwrap();
    assert!(expected_wait(q.as_ref(), &Map::new(), 1e308, 0.0).is_err());
}
