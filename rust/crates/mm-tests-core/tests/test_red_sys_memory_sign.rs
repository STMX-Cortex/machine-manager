// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_red_sys_memory_sign.py. R-1: sustained system CPU needs a current memory sign before it can
//! cause RED. Not ported here: RedSysDelivery.test_cpu_alone_leaves_launch_gate_open_with_red_control (the launch gate
//! is in the delivery adapter, T5). The float("nan")/float("inf") values of
//! RedSysSettings.test_compressor_growth_accepts_range_and_rejects_bad_values test a documented exception
//! (settings_compressor_growth_nan_and_inf_are_refused_where_they_enter; NOT-PORTED.md).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::float_cmp
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::{
    Loader, NOW, base_settings, classify, defaults, evaluate, settings_json_schema, validate, with,
    write_settings, write_settings_text,
};
use mm_base::pyjson;
use serde_json::{Value, json};

const NEEDS_SIGN: &str = "slots.red_sys_needs_memory_sign";
const COMP_GROWTH: &str = "slots.red_sys_comp_growth_mb_60s";
const RED_REASON: &str = "system CPU > 40% in 2 samples";
const NO_SIGN_REASON: &str = "system CPU > 40% in 2 samples, no memory sign";
const AMBER_REASON: &str = "system CPU > 30% in 2 samples";

/// Python `window(**columns)`: two complete, minute-spaced samples; values are pairs, oldest first.
fn window(columns: Value) -> Vec<Value> {
    let columns = common::obj(columns);
    (0..2)
        .map(|i| {
            let mut row = common::obj(json!({"t": NOW - 60.0 + 60.0 * f64::from(i), "free_pct": 80.0, "pressure": 1,
                "swap_used_mb": 500.0, "swap_total_mb": 2048.0, "comp_mb": 300.0, "seg_pct": 5.0, "load1": 2.0,
                "load5": 2.0, "sys_pct": 50.0}));
            for (k, pair) in &columns {
                row.insert(k.clone(), pair[i as usize].clone());
            }
            Value::Object(row)
        })
        .collect()
}

/// Python `decide(rows=None, **over)`.
fn decide(rows: Option<Vec<Value>>, over: Value) -> Value {
    let rows = rows.unwrap_or_else(|| window(json!({})));
    classify(
        &Value::Array(rows),
        &base_settings(over),
        Some(100.0),
        false,
    )
}

fn no_sign() -> Value {
    json!(["AMBER", [NO_SIGN_REASON, AMBER_REASON], true])
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_default_cpu_alone_is_amber_with_both_cpu_reasons
#[test]
fn default_cpu_alone_is_amber_with_both_cpu_reasons() {
    assert_eq!(decide(None, json!({})), no_sign());
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_explicit_true_requires_memory_sign
#[test]
fn explicit_true_requires_memory_sign() {
    let r = decide(None, json!({NEEDS_SIGN: true}));
    assert_eq!(
        json!([r[0], r[1]]),
        json!(["AMBER", [NO_SIGN_REASON, AMBER_REASON]])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_each_memory_sign_alone_authorizes_cpu_red
#[test]
fn each_memory_sign_alone_authorizes_cpu_red() {
    // Swap +1 and compressor +257 are below the independent RED growth limits.
    for sign in [
        json!({"pressure": [1, 2]}),
        json!({"swap_used_mb": [500, 501]}),
        json!({"comp_mb": [300, 557]}),
    ] {
        assert_eq!(
            decide(Some(window(sign.clone())), json!({})),
            json!(["RED", [RED_REASON], true]),
            "{sign}"
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_pressure_warning_needs_only_current_sample
#[test]
fn pressure_warning_needs_only_current_sample() {
    for pressure in [2, 3] {
        assert_eq!(
            decide(Some(window(json!({"pressure": [1, pressure]}))), json!({})),
            json!(["RED", [RED_REASON], true])
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_past_pressure_warning_is_not_a_current_memory_sign
#[test]
fn past_pressure_warning_is_not_a_current_memory_sign() {
    assert_eq!(
        decide(Some(window(json!({"pressure": [2, 1]}))), json!({})),
        no_sign()
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_swap_growth_is_strictly_positive
#[test]
fn swap_growth_is_strictly_positive() {
    // 500 + delta for delta -1, 0, 0.01 (Python gives 499, 500 and 500.01)
    for (cur, state) in [
        (json!(499), "AMBER"),
        (json!(500), "AMBER"),
        (json!(500.0 + 0.01), "RED"),
    ] {
        assert_eq!(
            decide(Some(window(json!({"swap_used_mb": [500, cur]}))), json!({}))[0],
            state,
            "{cur}"
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_compressor_growth_default_and_configured_boundaries
#[test]
fn compressor_growth_default_and_configured_boundaries() {
    for limit in [256, 64] {
        // 300 + limit + offset for offset -0.01, 0, 0.01 (Python: float, int, float)
        let base = 300 + limit;
        for (cur, state) in [
            (json!(f64::from(base) + -0.01), "AMBER"),
            (json!(base), "AMBER"),
            (json!(f64::from(base) + 0.01), "RED"),
        ] {
            let result = decide(
                Some(window(json!({"comp_mb": [300, cur]}))),
                json!({COMP_GROWTH: limit}),
            );
            let reasons = if state == "RED" {
                json!([RED_REASON])
            } else {
                json!([NO_SIGN_REASON, AMBER_REASON])
            };
            assert_eq!(
                result,
                json!([state, reasons, true]),
                "limit={limit} comp={cur}"
            );
        }
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_memory_growth_uses_last_sixty_seconds_not_old_baseline
#[test]
fn memory_growth_uses_last_sixty_seconds_not_old_baseline() {
    for (field, old, recent) in [("swap_used_mb", 0, 500), ("comp_mb", 0, 600)] {
        let mut rows = window(json!({field: [recent, recent]}));
        let first = with(&rows[0], json!({"t": NOW - 120.0, field: old}));
        rows.insert(0, first);
        // R-1 item 4 preserves the independent AMBER rule for the older swap growth.
        let mut reasons = vec![json!(NO_SIGN_REASON)];
        if field == "swap_used_mb" {
            reasons.push(json!("swap +500 MB over its 30-min base"));
        }
        reasons.push(json!(AMBER_REASON));
        assert_eq!(
            decide(Some(rows), json!({})),
            json!(["AMBER", reasons, true]),
            "{field}"
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_swap_growth_uses_recent_minimum_not_only_previous_sample
#[test]
fn swap_growth_uses_recent_minimum_not_only_previous_sample() {
    let mut rows = window(json!({"swap_used_mb": [500, 501]}));
    let mid = with(&rows[0], json!({"t": NOW - 30.0, "swap_used_mb": 502}));
    rows.insert(1, mid);
    assert_eq!(
        decide(Some(rows), json!({})),
        json!(["RED", [RED_REASON], true])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_false_preserves_old_red_result_byte_for_byte
#[test]
fn false_preserves_old_red_result_byte_for_byte() {
    assert_eq!(
        decide(None, json!({NEEDS_SIGN: false})),
        json!(["RED", [RED_REASON], true])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_one_high_sample_or_short_history_is_not_sustained
#[test]
fn one_high_sample_or_short_history_is_not_sustained() {
    let w = window(json!({}));
    for rows in [
        window(json!({"sys_pct": [10, 50]})),
        w[1..].to_vec(),
        vec![with(&w[0], json!({"t": NOW - 10.0})), w[1].clone()],
    ] {
        for over in [json!({}), json!({NEEDS_SIGN: false})] {
            assert_eq!(
                decide(Some(rows.clone()), over.clone()),
                json!(["STEADY", ["system CPU not under 25%"], true]),
                "{rows:?} {over}"
            );
        }
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_cpu_limit_is_strict_even_with_memory_sign
#[test]
fn cpu_limit_is_strict_even_with_memory_sign() {
    assert_eq!(
        decide(Some(window(json!({"sys_pct": [40, 40]}))), json!({})),
        json!(["AMBER", [AMBER_REASON], true])
    );
    let result = decide(
        Some(window(json!({"sys_pct": [40, 40], "pressure": [2, 2]}))),
        json!({}),
    );
    assert_eq!(
        result,
        json!(["AMBER", ["kernel pressure 2 (warn)", AMBER_REASON], true])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_reason_numbers_and_sustain_count_follow_settings
#[test]
fn reason_numbers_and_sustain_count_follow_settings() {
    let mut rows = window(json!({"sys_pct": [48, 49]}));
    let first = with(&rows[0], json!({"t": NOW - 120.0}));
    rows.insert(0, first);
    let result = decide(
        Some(rows),
        json!({"slots.red_sys_pct": 47.5, "slots.sustain_samples": 3}),
    );
    assert_eq!(
        result,
        json!([
            "AMBER",
            [
                "system CPU > 47.5% in 3 samples, no memory sign",
                "system CPU > 30% in 3 samples"
            ],
            true
        ])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_existing_amber_cpu_rule_survives_below_red_limit
#[test]
fn existing_amber_cpu_rule_survives_below_red_limit() {
    assert_eq!(
        decide(Some(window(json!({"sys_pct": [35, 35]}))), json!({})),
        json!(["AMBER", [AMBER_REASON], true])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_independent_red_free_rule_still_wins
#[test]
fn independent_red_free_rule_still_wins() {
    assert_eq!(
        decide(Some(window(json!({"free_pct": [30, 30]}))), json!({})),
        json!(["RED", ["free 30% < 35%"], true])
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysMemorySign.test_missing_memory_sign_readings_do_not_authorize_red
#[test]
fn missing_memory_sign_readings_do_not_authorize_red() {
    for field in ["pressure", "swap_used_mb", "comp_mb"] {
        let mut rows = window(json!({}));
        rows[1].as_object_mut().unwrap().shift_remove(field);
        assert_eq!(
            decide(Some(rows), json!({})),
            json!(["AMBER", [NO_SIGN_REASON, AMBER_REASON], field == "pressure"]),
            "{field}"
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_default_requires_sign
#[test]
fn settings_default_requires_sign() {
    assert_eq!(defaults().get(NEEDS_SIGN), Some(&json!(true)));
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_default_compressor_growth_is_256_mb
#[test]
fn settings_default_compressor_growth_is_256_mb() {
    assert_eq!(defaults().get(COMP_GROWTH), Some(&json!(256)));
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_both_settings_are_registered_and_have_schema_ranges
#[test]
fn settings_both_settings_are_registered_and_have_schema_ranges() {
    let props = settings_json_schema()["properties"].clone();
    assert!(props.get(NEEDS_SIGN).is_some());
    assert!(props.get(COMP_GROWTH).is_some());
    assert_eq!(props[NEEDS_SIGN], json!({"type": "boolean"}));
    assert_eq!(
        (
            common::num(&props[COMP_GROWTH]["minimum"]),
            common::num(&props[COMP_GROWTH]["maximum"])
        ),
        (1.0, 100000.0)
    );
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_boolean_accepts_only_booleans
#[test]
fn settings_boolean_accepts_only_booleans() {
    for value in [true, false] {
        assert_eq!(
            validate(&base_settings(json!({NEEDS_SIGN: value}))),
            Vec::<String>::new(),
            "valid={value}"
        );
    }
    for value in [
        json!(0),
        json!(1),
        json!("true"),
        json!("false"),
        Value::Null,
    ] {
        assert!(
            validate(&base_settings(json!({NEEDS_SIGN: value})))
                .iter()
                .any(|p| p.starts_with(&format!("{NEEDS_SIGN}:"))),
            "invalid={value}"
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_compressor_growth_accepts_range_and_rejects_bad_values
// (the float("nan") and float("inf") values: settings_compressor_growth_nan_and_inf_are_refused_where_they_enter)
#[test]
fn settings_compressor_growth_accepts_range_and_rejects_bad_values() {
    for value in [1, 256, 100000] {
        assert_eq!(
            validate(&base_settings(json!({COMP_GROWTH: value}))),
            Vec::<String>::new(),
            "valid={value}"
        );
    }
    for value in [
        json!(0),
        json!(100001),
        json!(true),
        json!("256"),
        Value::Null,
    ] {
        assert!(
            validate(&base_settings(json!({COMP_GROWTH: value})))
                .iter()
                .any(|p| p.starts_with(&format!("{COMP_GROWTH}:"))),
            "invalid={value}"
        );
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_compressor_growth_accepts_range_and_rejects_bad_values,
// the float("nan") and float("inf") values. A documented exception, not Python equality (rust/PORT.md, JSON numbers;
// review R1): a settings value cannot hold NaN or an infinity, so the port refuses them where they enter. In
// settings.toml they are the settings problem "Unsupported TOML number ..." and the last good settings stay (Python:
// tomllib reads a float, validate gives a problem that starts with the key); in JSON they are E_JSON_NUMBER.
data_test! {
    fn settings_compressor_growth_nan_and_inf_are_refused_where_they_enter(data) {
        write_settings(data, &[(COMP_GROWTH, json!(700))]);
        let mut st = Loader::new();
        assert_eq!(st.load().unwrap()[COMP_GROWTH], json!(700));
        assert_eq!(st.problem(), None);
        for text in ["nan", "inf"] {
            write_settings_text(data, &[(COMP_GROWTH, text)]);
            assert_eq!(st.load().unwrap()[COMP_GROWTH], json!(700), "invalid={text}");
            let problem = st.problem().unwrap_or_default();
            assert!(
                problem.contains(&format!("Unsupported TOML number {text} at {COMP_GROWTH}")),
                "invalid={text}: {problem}"
            );
        }
        for text in ["NaN", "Infinity", "-Infinity", "1e400"] {
            let doc = format!("{{\"{COMP_GROWTH}\": {text}}}");
            assert_eq!(pyjson::loads(&doc).unwrap_err().code, "E_JSON_NUMBER", "{doc}");
        }
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_owner_settings_file_overrides_both_values_and_behavior
data_test! {
    fn settings_owner_settings_file_overrides_both_values_and_behavior(data) {
        for (needs, limit) in [(false, 64), (true, 700)] {
            write_settings(data, &[(NEEDS_SIGN, json!(needs)), (COMP_GROWTH, json!(limit))]);
            let mut settings = Loader::new();
            let loaded = settings.load();
            assert_eq!(settings.problem(), None);
            let loaded = loaded.unwrap();
            assert_eq!((&loaded[NEEDS_SIGN], &loaded[COMP_GROWTH]), (&json!(needs), &json!(limit)));
            let w = Value::Array(window(json!({})));
            assert_eq!(classify(&w, &loaded, None, false)[0], if needs { "AMBER" } else { "RED" });
        }
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysSettings.test_bad_owner_override_keeps_last_good_settings
data_test! {
    fn settings_bad_owner_override_keeps_last_good_settings(data) {
        for (key, value) in [(NEEDS_SIGN, json!("false")), (COMP_GROWTH, json!(0)), (COMP_GROWTH, json!(100001))] {
            let mut settings = Loader::new();
            let good = settings.load();
            assert!(good.is_some());
            write_settings(data, &[(key, value.clone())]);
            assert_eq!(settings.load(), good, "{key}={value}");
            assert!(settings.problem().is_some());
            write_settings(data, &[]);
        }
    }
}

// from tests/test_red_sys_memory_sign.py: RedSysDelivery.test_cpu_alone_produces_amber_alert_without_mem_red
#[test]
fn delivery_cpu_alone_produces_amber_alert_without_mem_red() {
    let r = decide(None, json!({}));
    let conditions = evaluate(
        &json!({"state": [r[0], r[1]]}),
        &base_settings(json!({})),
        NOW,
        &[],
        None,
    );
    assert!(!conditions.iter().any(|c| c["name"] == "MEM_RED"));
    let got: Vec<(Value, Value)> = conditions
        .iter()
        .map(|c| (c["name"].clone(), c["level"].clone()))
        .collect();
    assert_eq!(got, vec![(json!("MEM_AMBER"), json!("ATTENTION"))]);
}
