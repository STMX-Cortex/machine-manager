// SPDX-License-Identifier: Apache-2.0
//! The helpers that have no vectors, and the Python formatting, against values printed by the Python reference
//! (core/mmdecide.py, CPython 3 `%` formatting, `repr` and `round`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use mm_decide::pyfmt::{fmt_f, fmt_g};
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

fn map(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn percent_formats_like_python() {
    let g: Vec<String> = [
        0.5,
        2.5e-5,
        999999.5,
        1e6,
        123456789.0,
        0.1 + 0.2,
        -1234.5678,
        1e-4,
        9.9999995e-5,
    ]
    .iter()
    .map(|x| fmt_g(*x))
    .collect();
    assert_eq!(
        g,
        [
            "0.5",
            "2.5e-05",
            "1e+06",
            "1e+06",
            "1.23457e+08",
            "0.3",
            "-1234.57",
            "0.0001",
            "0.0001"
        ]
    );
    let f0: Vec<String> = [0.5, 1.5, 2.5, 44.5, -0.5, 1e20]
        .iter()
        .map(|x| fmt_f(*x, 0))
        .collect();
    assert_eq!(f0, ["0", "2", "2", "44", "-0", "100000000000000000000"]);
    let f1: Vec<String> = [0.05, 0.15, 0.25, 0.35, 2.675]
        .iter()
        .map(|x| fmt_f(*x, 1))
        .collect();
    assert_eq!(f1, ["0.1", "0.1", "0.2", "0.3", "2.7"]);
    let r: Vec<String> = [0.1 + 0.2, 1e22, 1.5e-7, 123456789012345.6, 5e-324]
        .iter()
        .map(|x| py::float_repr(*x))
        .collect();
    assert_eq!(
        r,
        [
            "0.30000000000000004",
            "1e+22",
            "1.5e-07",
            "123456789012345.6",
            "5e-324"
        ]
    );
    let rd: Vec<f64> = [0.05, 0.15, 0.25, 2.675, -0.05]
        .iter()
        .map(|x| py::round(*x, 1))
        .collect();
    assert_eq!(rd, [0.1, 0.1, 0.2, 2.7, -0.1]);
}

#[test]
fn linux_sample_like_python() {
    let s = settings();
    let a = linux_sample(
        &map(json!({"linux": 1, "psi_some_pct": 20, "psi_full_pct": 5, "pressure": 9, "x": 1})),
        &s,
    );
    assert_eq!(
        Value::Object(a.unwrap()).to_string(),
        r#"{"linux":1,"psi_some_pct":20,"psi_full_pct":5,"pressure":2,"x":1}"#
    );
    let b = linux_sample(
        &map(json!({"linux": 1, "psi_some_pct": true, "psi_full_pct": 5})),
        &s,
    )
    .unwrap();
    assert_eq!(b["pressure"], Value::Null);
    let c = linux_sample(
        &map(json!({"linux": true, "psi_some_pct": 5, "psi_full_pct": 50})),
        &s,
    )
    .unwrap();
    assert_eq!(c["pressure"], json!(4));
    let mac = map(json!({"pressure": 9, "t": 1}));
    assert_eq!(linux_sample(&mac, &s).unwrap(), mac);
}

#[test]
fn disk_rate_and_reason_kind_like_python() {
    assert_eq!(
        disk_rate(
            &[(0.0, 100.0), (1000.0, 99.0), (3600.0, 98.0), (4000.0, 97.0)],
            0.0
        ),
        Some(2.4)
    );
    assert_eq!(disk_rate(&[(0.0, 1.0), (100.0, 0.5)], 0.0), None);
    assert_eq!(disk_rate(&[], 0.0), None);
    assert_eq!(
        reason_kind("swap +512 MB in 60 s; load5 3.25 > -2"),
        "swap N MB in N s; loadN N > N"
    );
    assert_eq!(reason_kind("x\u{661}\u{662}\u{663}y"), "xNy");
}

#[test]
fn count_state_like_python() {
    let i1 = CountInput {
        now: 10.0,
        state: "RED".into(),
        reasons: vec!["free 4% < 5%".into()],
        alt_state: "AMBER".into(),
    };
    let c = count_state(None, &i1).unwrap();
    let i2 = CountInput {
        now: 20.0,
        state: "RED".into(),
        reasons: vec!["free 3% < 5%".into()],
        alt_state: "RED".into(),
    };
    let c = count_state(Some(&c), &i2).unwrap();
    assert_eq!(
        Value::Object(c).to_string(),
        r#"{"since":10.0,"ticks":{"RED":2},"red_rules":{"free N% < N%":2},"red_episodes":1,"last_state":"RED","alt_ticks":{"AMBER":1,"RED":1},"updated":20.0}"#
    );
}

#[test]
fn queue_idle_status_fresh_gap_like_python() {
    let s = settings();
    assert!(queue_idle(&json!(4), &json!(1), &json!(0), "GREEN"));
    assert!(!queue_idle(&json!(4), &json!(4), &json!(0), "GREEN"));
    assert!(!queue_idle(&json!(4.0), &json!(1), &json!(0), "GREEN"));
    assert!(!queue_idle(&json!(true), &json!(0), &json!(0), "GREEN"));
    assert!(!queue_idle(&json!(0), &json!(0), &json!(0), "GREEN"));
    assert_eq!(status_gap_s(&s).unwrap(), 60.0);
    assert!(status_fresh(&json!({"time": 100}), 130.0, &s).unwrap());
    assert!(!status_fresh(&json!({"time": 100}), 170.0, &s).unwrap());
    assert!(!status_fresh(&Value::Null, 1.0, &s).unwrap());
}

#[test]
fn py_eq_is_not_vacuous() {
    assert!(py_eq(&json!([1, {"a": 2.0}]), &json!([1.0, {"a": 2}])));
    assert!(py_eq(&json!(true), &json!(1)));
    assert!(!py_eq(&json!([1, 2]), &json!([1, 3])));
    assert!(!py_eq(&json!({"a": 1}), &json!({"b": 1})));
    assert!(!py_eq(&json!("1"), &json!(1)));
    assert!(!py_eq(&Value::Null, &json!(0)));
}

#[test]
fn vector_answers_only_its_functions() {
    let s = settings();
    assert!(vector("mask", &json!({}), &s).is_none());
    assert!(vector("replay", &json!({}), &s).is_none());
    assert!(vector("classify", &json!({}), &s).unwrap().is_err());
    assert_eq!(exit_code("POOL"), Some(10));
    assert_eq!(exit_code("WAIT"), Some(20));
}

#[test]
fn replay_with_a_quiet_evaluator() {
    let s = settings();
    let samples: Vec<ReplaySample> = (0..3)
        .map(|i| {
            ReplaySample::from_value(&json!({"t": 1800000000.0 + 60.0 * f64::from(i), "free_pct": 80.0, "swap_used_mb": 500.0,
                "swap_total_mb": 2048.0, "comp_mb": 300.0, "pressure": 1, "load1": 2.0, "load5": 2.0, "sys_pct": 5.0}))
            .unwrap()
        })
        .collect();
    let quiet =
        |_: &Map<String, Value>, _: &Settings, _: f64, _: &std::collections::BTreeSet<String>| {
            Ok::<Vec<Condition>, MmError>(Vec::new())
        };
    let rows = replay(&samples, 5, &s, &[], false, &quiet).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|r| r.state == "GREEN" && r.slots == 5 && r.pushed.is_empty())
    );
}
