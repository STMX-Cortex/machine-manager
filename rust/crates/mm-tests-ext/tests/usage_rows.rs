// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_usage_rows.py, test_usage_rows_review.py, test_usage_rows_review_r2.py, _r3.py, _r4.py
//! and test_usage_rows_transcript.py (adapters/ad_deliver_claude.py read_usage and cache_5m: crate mm-adapters, C9;
//! the alert rules: mm-alerts, C2; settings and their schema: mm-base and mmschema).
//!
//! All state is synthetic and lives in a TempData child run. The Supervisor ticks (`tick_state`, `supervisor()`)
//! and `mmsuper.sizes_job` with a patched du and clock are not ported (NOT-PORTED.md). Values a serde value cannot
//! hold (`10**400`, NaN, Infinity, a 4301-digit integer) are written into the usage file as raw JSON text.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mm_base::Settings;
use mm_tests_ext::{TempData, base_flat, base_settings, data_test};
use serde_json::{Map, Value, json};

/// The adapter: the only place that names the mm-adapters API (read_usage, cache_5m). Unwired functions panic.
mod api {
    use mm_base::Settings;
    use serde_json::Value;
    use std::path::Path;

    /// `ad_deliver_claude.read_usage(file, now, s)`: the usage dict, or Null (None). s None = the defaults.
    pub fn read_usage(file: &Path, now: f64, s: Option<&Settings>) -> Value {
        let defaults = Settings::defaults();
        mm_adapters::read_usage(file, now, s.unwrap_or(&defaults))
            .map_or(Value::Null, |u| u.to_value())
    }

    /// `vector_functions.FUNCTIONS["read_usage"](input, s)`: the vector entry point of mm-adapters.
    pub fn read_usage_vector(input: &Value, s: &Settings) -> Value {
        match mm_adapters::vector("read_usage", input, s) {
            Some(Ok(v)) => v,
            Some(Err(e)) => panic!("vector read_usage failed: {e:?}"),
            None => panic!("vector read_usage is not registered"),
        }
    }

    /// `ad_deliver_claude.cache_5m(project, now)` (window default 3600): {"m5", "h1", "skipped", ...} or Null.
    pub fn cache_5m(project: &Path, now: f64) -> Value {
        mm_adapters::deliver_claude::cache_5m(project, now, 3600.0).unwrap_or(Value::Null)
    }
}

const NOW: f64 = 1_800_000_000.0;
/// test_usage_rows.LEVELS: row name -> output key.
const LEVELS: [(&str, &str); 3] = [
    ("claude_5h", "claude_5h"),
    ("claude_weekly", "claude_week"),
    ("codex_weekly", "codex_week"),
];
const WATCHED: [&str; 4] = ["claude_5h", "claude_weekly", "codex_weekly", "codex_5h"];
const USAGE_ALERTS: [&str; 5] = ["CODEX95", "CODEX98", "CLAUDE98", "FIVE_H", "CLAUDE_PROJ"];

/// `mmalerts.evaluate(snap, s, now)` (no active keys, the default names), as JSON conditions.
fn evaluate(snap: Value, s: &Settings, now: f64) -> Vec<mm_alerts::conditions::Condition> {
    let snap = snap.as_object().unwrap().clone();
    mm_alerts::conditions::evaluate(&snap, s, now, &BTreeSet::new(), None).unwrap()
}

/// (row, percent, expected alerts).
type Threshold = (&'static str, f64, &'static [(&'static str, &'static str)]);

/// Python equality of two JSON values (1 == 1.0).
fn py_eq(a: &Value, b: &Value) -> bool {
    mm_alerts::schema::py_eq(a, b)
}

/// test_usage_rows.state(): every watched row ok at 10%.
fn state() -> Value {
    let mut levels = Map::new();
    for k in WATCHED {
        levels.insert(
            k.into(),
            json!({"status": "ok", "used_percent": 10, "read_at": NOW - 60.0, "reset_at": NOW + 3600.0,
                   "age_seconds": 60, "window_minutes": 300}),
        );
    }
    json!({"checked_at": NOW, "max_age_seconds": 1800, "claude_weekly_projection": 50, "levels": levels})
}

/// The review files' state(): every row cached at 98%, projection 120.
fn review_state() -> Value {
    let mut levels = Map::new();
    for k in WATCHED {
        levels.insert(
            k.into(),
            json!({"status": "cached", "used_percent": 98, "read_at": NOW - 60.0, "reset_at": NOW + 3600.0}),
        );
    }
    json!({"checked_at": NOW, "max_age_seconds": 1800, "claude_weekly_projection": 120, "levels": levels})
}

/// One change of a row: Some(value) sets the key, None removes it (Python MISSING).
type Over = Vec<(&'static str, Option<Value>)>;

/// test_usage_rows.invalid_rows(): (label, change, stale reason pattern).
fn invalid_rows() -> Vec<(String, Over, Option<&'static str>)> {
    let mut cases: Vec<(String, Over, Option<&'static str>)> = vec![
        (
            "unknown".into(),
            vec![("status", Some(json!("unknown")))],
            Some("unknown"),
        ),
        (
            "unrecognised-status".into(),
            vec![("status", Some(json!("error")))],
            Some("error"),
        ),
        (
            "old-ok".into(),
            vec![
                ("read_at", Some(json!(NOW - 1801.0))),
                ("age_seconds", Some(json!(0))),
            ],
            Some(r"age|old|expir|\d"),
        ),
        (
            "old-cached".into(),
            vec![
                ("status", Some(json!("cached"))),
                ("read_at", Some(json!(NOW - 1801.0))),
            ],
            Some(r"age|old|expir|\d"),
        ),
        (
            "reset-ok".into(),
            vec![("reset_at", Some(json!(NOW - 1.0)))],
            Some("window reset"),
        ),
        (
            "reset-cached".into(),
            vec![
                ("status", Some(json!("cached"))),
                ("reset_at", Some(json!(NOW - 1.0))),
            ],
            Some("window reset"),
        ),
        (
            "reset-at-now".into(),
            vec![("reset_at", Some(json!(NOW)))],
            Some("window reset"),
        ),
        (
            "future-read".into(),
            vec![("read_at", Some(json!(NOW + 86400.0)))],
            Some(r"future|ahead|age|\d"),
        ),
    ];
    for key in ["status", "used_percent", "read_at"] {
        for (label, value) in [
            ("missing", None),
            ("null", Some(Value::Null)),
            ("boolean", Some(json!(true))),
            ("list", Some(json!([]))),
            ("object", Some(json!({}))),
            ("string", Some(json!("98"))),
        ] {
            cases.push((format!("{key}-{label}"), vec![(key, value)], None));
        }
    }
    cases
}

fn change_row(d: &mut Value, level: &str, over: &Over) {
    let row = d["levels"][level].as_object_mut().unwrap();
    for (k, v) in over {
        match v {
            None => {
                row.remove(*k);
            }
            Some(v) => {
                row.insert(k.to_string(), v.clone());
            }
        }
    }
}

fn usage_file(t: &TempData) -> PathBuf {
    t.data.join("usage.json")
}

/// Write the usage file as JSON text (Python json.dump).
fn write_text(t: &TempData, text: &str) -> PathBuf {
    let p = usage_file(t);
    std::fs::write(&p, text).unwrap();
    p
}

/// `read(d)`: read_usage with the defaults (Python passes no settings).
fn read(t: &TempData, d: &Value) -> Value {
    api::read_usage(&write_text(t, &d.to_string()), NOW, None)
}

/// `usage_alerts(u)`: sorted (name, level) of the usage alerts.
fn usage_alerts(t: &TempData, u: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = evaluate(json!({ "usage": u }), &t.s(), NOW)
        .into_iter()
        .filter(|c| USAGE_ALERTS.contains(&c.name.as_str()))
        .map(|c| (c.name, c.level))
        .collect();
    out.sort();
    out
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

// --------------------------------------------------------------------------------------------- test_usage_rows

data_test!(
    /// test_usage_rows.py UsageRows.test_item1_invalid_rows_are_unknown_under_a_fresh_outer_check
    item1_invalid_rows_are_unknown_under_a_fresh_outer_check,
    |t| {
        for (level, output) in LEVELS {
            for (label, over, _) in invalid_rows() {
                let mut d = state();
                d["levels"][level]["used_percent"] = json!(98);
                change_row(&mut d, level, &over);
                let u = read(&t, &d);
                assert!(u.is_object(), "{level} {label}: a bad row must not discard its valid siblings");
                assert!(u[output].is_null(), "{level} {label}");
                for (sibling, key) in LEVELS {
                    if sibling != level {
                        assert!(py_eq(&u[key], &json!(10)), "{level} {label}: {key}");
                    }
                }
            }
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item1_missing_or_malformed_individual_row_preserves_siblings
    item1_missing_or_malformed_individual_row_preserves_siblings,
    |t| {
        for (level, output) in LEVELS {
            for row in [None, Some(Value::Null), Some(json!([])), Some(json!("bad")), Some(json!(98)), Some(json!(true))] {
                let mut d = state();
                match &row {
                    None => {
                        d["levels"].as_object_mut().unwrap().remove(level);
                    }
                    Some(r) => d["levels"][level] = r.clone(),
                }
                let u = read(&t, &d);
                assert!(u.is_object(), "{level} {row:?}");
                assert!(u[output].is_null(), "{level} {row:?}");
                let others: Vec<&Value> = LEVELS.iter().filter(|(k, _)| *k != level).map(|(_, key)| &u[*key]).collect();
                assert!(others.iter().all(|v| py_eq(v, &json!(10))), "{level} {row:?}: {others:?}");
            }
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item1_state_max_age_controls_each_row_including_the_boundary
    item1_state_max_age_controls_each_row_including_the_boundary,
    |t| {
        for status in ["ok", "cached"] {
            for (age, expected) in [(119.0, json!(98)), (120.0, json!(98)), (121.0, Value::Null)] {
                let mut d = state();
                d["max_age_seconds"] = json!(120);
                let row = &mut d["levels"]["codex_weekly"];
                row["status"] = json!(status);
                row["used_percent"] = json!(98);
                row["read_at"] = json!(NOW - age);
                assert!(py_eq(&read(&t, &d)["codex_week"], &expected), "{status} {age}");
            }
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item2_unknown_levels_raise_no_level_alert_and_are_not_zero
    item2_unknown_levels_raise_no_level_alert_and_are_not_zero,
    |t| {
        for (level, output) in LEVELS {
            for (label, over, _) in invalid_rows() {
                let mut d = state();
                d["levels"][level]["used_percent"] = json!(98);
                change_row(&mut d, level, &over);
                let u = read(&t, &d);
                assert_eq!(usage_alerts(&t, &u), vec![], "{level} {label}");
                assert!(u.is_object(), "{level} {label}");
                assert!(u[output].is_null(), "{level} {label}");
            }
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item2_codex_unknown_does_not_raise_either_threshold
    item2_codex_unknown_does_not_raise_either_threshold,
    |t| {
        for percent in [95, 98] {
            let mut d = state();
            d["levels"]["codex_weekly"]["status"] = json!("unknown");
            d["levels"]["codex_weekly"]["used_percent"] = json!(percent);
            assert_eq!(usage_alerts(&t, &read(&t, &d)), vec![], "{percent}");
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item4_projection_is_unknown_when_its_weekly_row_is_not_current
    item4_projection_is_unknown_when_its_weekly_row_is_not_current,
    |t| {
        for (label, over, _) in invalid_rows() {
            let mut d = state();
            d["claude_weekly_projection"] = json!(120);
            change_row(&mut d, "claude_weekly", &over);
            let u = read(&t, &d);
            assert!(u.is_object(), "{label}");
            assert!(u["proj"].is_null(), "{label}");
            assert_eq!(usage_alerts(&t, &u), vec![], "{label}");
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item5_current_ok_and_cached_rows_preserve_percentages_and_no_stale_sources:
    /// the read half (the tick half: NOT-PORTED.md)
    item5_current_ok_and_cached_rows_preserve_percentages,
    |t| {
        for status in ["ok", "cached"] {
            let mut d = state();
            for row in d["levels"].as_object_mut().unwrap().values_mut() {
                row["status"] = json!(status);
            }
            let u = read(&t, &d);
            for (_, key) in LEVELS {
                assert!(py_eq(&u[key], &json!(10)), "{status} {key}");
            }
            assert!(py_eq(&u["proj"], &json!(50)), "{status}");
            assert_eq!(usage_alerts(&t, &u), vec![], "{status}");
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item5_current_zero_and_float_percentages_are_preserved
    item5_current_zero_and_float_percentages_are_preserved,
    |t| {
        for percent in [json!(0), json!(0.0), json!(97.5)] {
            let mut d = state();
            d["levels"]["codex_weekly"]["used_percent"] = percent.clone();
            assert!(py_eq(&read(&t, &d)["codex_week"], &percent), "{percent}");
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item5_optional_reset_and_derived_age_do_not_invalidate_current_rows: the
    /// read half (the tick half: NOT-PORTED.md)
    item5_optional_reset_and_derived_age_do_not_invalidate_current_rows,
    |t| {
        for reset in [None, Some(Value::Null), Some(json!("not-a-number")), Some(json!([])), Some(json!({}))] {
            let mut d = state();
            let over: Over = vec![
                ("reset_at", reset.clone()),
                ("used_percent", Some(json!(98))),
                ("age_seconds", Some(json!(999999))),
                ("window_minutes", Some(Value::Null)),
            ];
            change_row(&mut d, "codex_weekly", &over);
            assert_eq!(usage_alerts(&t, &read(&t, &d)), pairs(&[("CODEX98", "ACTION")]), "{reset:?}");
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item5_existing_default_alert_thresholds_do_not_change
    item5_existing_default_alert_thresholds_do_not_change,
    |t| {
        let cases: [Threshold; 10] = [
            ("codex_weekly", 94.9, &[]),
            ("codex_weekly", 95.0, &[("CODEX95", "ATTENTION")]),
            ("codex_weekly", 97.9, &[("CODEX95", "ATTENTION")]),
            ("codex_weekly", 98.0, &[("CODEX98", "ACTION")]),
            ("claude_weekly", 97.9, &[]),
            ("claude_weekly", 98.0, &[("CLAUDE98", "ACTION")]),
            ("claude_5h", 84.9, &[]),
            ("claude_5h", 85.0, &[("FIVE_H", "ATTENTION")]),
            ("claude_5h", 97.9, &[("FIVE_H", "ATTENTION")]),
            ("claude_5h", 98.0, &[("CLAUDE98", "ACTION"), ("FIVE_H", "ATTENTION")]),
        ];
        for status in ["ok", "cached"] {
            for (level, percent, expected) in cases {
                let mut d = state();
                d["levels"][level]["status"] = json!(status);
                // Python passes ints for 95, 98, 85 and floats for the others; the read keeps either.
                d["levels"][level]["used_percent"] =
                    if percent.fract() == 0.0 { json!(percent as i64) } else { json!(percent) };
                assert_eq!(usage_alerts(&t, &read(&t, &d)), pairs(expected), "{status} {level} {percent}");
            }
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item5_current_weekly_projection_uses_existing_strict_threshold
    item5_current_weekly_projection_uses_existing_strict_threshold,
    |t| {
        for status in ["ok", "cached"] {
            for (projection, expected) in [(json!(95), vec![]), (json!(95.1), pairs(&[("CLAUDE_PROJ", "ATTENTION")]))] {
                let mut d = state();
                d["levels"]["claude_weekly"]["status"] = json!(status);
                d["claude_weekly_projection"] = projection.clone();
                assert!(py_eq(&read(&t, &d)["proj"], &projection), "{status} {projection}");
                assert_eq!(usage_alerts(&t, &read(&t, &d)), expected, "{status} {projection}");
            }
        }
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item5_existing_settings_still_control_current_alert_thresholds
    item5_existing_settings_still_control_current_alert_thresholds,
    |t| {
        t.write_settings(&[
            ("usage.codex_attention_pct", json!(90)),
            ("usage.codex_action_pct", json!(92)),
            ("usage.claude_action_pct", json!(93)),
            ("usage.claude_5h_attention_pct", json!(80)),
            ("usage.claude_projection_pct", json!(110)),
        ]);
        let mut d = state();
        d["levels"]["codex_weekly"]["used_percent"] = json!(92);
        d["levels"]["claude_weekly"]["used_percent"] = json!(93);
        d["levels"]["claude_5h"]["used_percent"] = json!(80);
        d["claude_weekly_projection"] = json!(111);
        assert_eq!(
            usage_alerts(&t, &read(&t, &d)),
            pairs(&[("CLAUDE98", "ACTION"), ("CLAUDE_PROJ", "ATTENTION"), ("CODEX98", "ACTION"), ("FIVE_H", "ATTENTION")])
        );
    }
);

data_test!(
    /// test_usage_rows.py UsageRows.test_item6_unreadable_or_malformed_state_marks_the_whole_source_stale: the read
    /// half (the tick half: NOT-PORTED.md)
    item6_unreadable_or_malformed_state_reads_as_none,
    |t| {
        let path = usage_file(&t);
        let cases: [(&str, Option<&str>); 10] = [
            ("missing", None),
            ("directory", None),
            ("empty", Some("")),
            ("truncated", Some("{\"levels\":")),
            ("array", Some("[]")),
            ("null", Some("null")),
            ("string", Some("\"bad\"")),
            ("number", Some("98")),
            ("bad-check-time", Some("{\"checked_at\": \"bad\", \"levels\": {}}")),
            ("bad-levels", Some("{\"checked_at\": 1800000000, \"levels\": []}")),
        ];
        for (label, text) in cases {
            if path.is_dir() {
                std::fs::remove_dir(&path).unwrap();
            } else if path.exists() {
                std::fs::remove_file(&path).unwrap();
            }
            if label == "directory" {
                std::fs::create_dir(&path).unwrap();
            } else if let Some(text) = text {
                std::fs::write(&path, text).unwrap();
            }
            assert!(api::read_usage(&path, NOW, None).is_null(), "{label}");
        }
    }
);

// --------------------------------------------------------------------------------------------- review (round 1)

data_test!(
    /// test_usage_rows_review.py UsageRowsReview.test_one_oversized_row_number_cannot_discard_current_siblings
    one_oversized_row_number_cannot_discard_current_siblings,
    |t| {
        for field in ["used_percent", "read_at", "reset_at"] {
            let mut d = review_state();
            d["levels"]["codex_5h"][field] = json!("HUGE");
            let text = d.to_string().replace("\"HUGE\"", &format!("1{}", "0".repeat(400)));
            let got = api::read_usage(&write_text(&t, &text), NOW, None);
            assert!(got.is_object(), "{field}: one row discarded current weekly readings and projection");
            assert!(py_eq(&got["codex_week"], &json!(98)), "{field}");
            assert!(py_eq(&got["proj"], &json!(120)), "{field}");
        }
    }
);

data_test!(
    /// test_usage_rows_review.py UsageRowsReview.test_read_usage_vectors_apply_their_supplied_settings
    read_usage_vectors_apply_their_supplied_settings,
    |t| {
        let mut d = review_state();
        d["levels"]["codex_weekly"]["read_at"] = json!(NOW + 1.0);
        let s = base_settings(&[("usage.read_clock_allowance_s", json!(0))]);
        let got = api::read_usage(&write_text(&t, &d.to_string()), NOW, Some(&s));
        assert!(got["codex_week"].is_null());
        let got = api::read_usage_vector(&json!({"state": d, "now": NOW}), &s);
        assert!(got["codex_week"].is_null(), "the vector adapter silently uses the default allowance");
    }
);

data_test!(
    /// test_usage_rows_review.py UsageRowsReview.test_default_clock_allowance_and_inclusive_boundaries
    default_clock_allowance_and_inclusive_boundaries,
    |t| {
        assert_eq!(mm_base::settings::defaults()["usage.read_clock_allowance_s"], json!(5));
        for status in ["ok", "cached"] {
            for allowance in [0.0, 5.0, 60.0] {
                for (offset, expected) in [(allowance, json!(98)), (allowance + 0.25, Value::Null)] {
                    let mut d = review_state();
                    d["levels"]["codex_weekly"]["status"] = json!(status);
                    d["levels"]["codex_weekly"]["read_at"] = json!(NOW + offset);
                    let s = base_settings(&[("usage.read_clock_allowance_s", json!(allowance as i64))]);
                    let got = api::read_usage(&write_text(&t, &d.to_string()), NOW, Some(&s));
                    assert!(py_eq(&got["codex_week"], &expected), "{status} {allowance} {offset}");
                }
            }
        }
    }
);

/// test_usage_rows_review.py UsageRowsReview.test_clock_setting_validation_and_generated_schema_agree (mm-base and
/// mmschema only, so it runs now)
#[test]
fn clock_setting_validation_and_generated_schema_agree() {
    let schema =
        mm_alerts::schema::load_from(&mm_tests_ext::code_dir().join("schemas"), "settings")
            .unwrap();
    assert_eq!(schema, mm_base::settings::settings_json_schema());
    for (allowance, valid) in [
        (json!(0), true),
        (json!(5), true),
        (json!(60), true),
        (json!(-0.25), false),
        (json!(60.25), false),
        (json!(true), false),
        (json!("5"), false),
    ] {
        let flat = base_flat(&[("usage.read_clock_allowance_s", allowance.clone())]);
        assert_eq!(
            mm_base::settings::validate(&flat, None).is_empty(),
            valid,
            "{allowance}"
        );
        let problems = mm_alerts::schema::validate(&Value::Object(flat), &schema).unwrap();
        assert_eq!(problems.is_empty(), valid, "{allowance}: {problems:?}");
    }
}

// --------------------------------------------------------------------------------------------- review round 2

const R2_ALERTS: [&str; 4] = ["CODEX98", "CLAUDE98", "FIVE_H", "CLAUDE_PROJ"];

fn r2_alert_names(t: &TempData, usage: &Value) -> BTreeSet<String> {
    evaluate(json!({ "usage": usage }), &t.s(), NOW)
        .into_iter()
        .filter(|c| R2_ALERTS.contains(&c.name.as_str()))
        .map(|c| c.name)
        .collect()
}

fn r2_all() -> BTreeSet<String> {
    R2_ALERTS.iter().map(|s| s.to_string()).collect()
}

/// review_state() with codex_5h's `field` written as the raw JSON number text `number`.
fn r2_text(field: &str, number: &str) -> String {
    let mut d = review_state();
    d["levels"]["codex_5h"][field] = json!("NUMBER_TOKEN");
    d.to_string().replace("\"NUMBER_TOKEN\"", number)
}

/// Python's default int_max_str_digits (4300) plus one: an integer Python's json.loads refuses to convert.
fn over_digit_limit() -> String {
    "1".repeat(4301)
}

data_test!(
    /// test_usage_rows_review_r2.py UsageRowsReviewR2.test_integer_above_decoder_digit_limit_preserves_sibling_rows
    /// (the digit count is Python's default limit, 4300, plus one)
    integer_above_decoder_digit_limit_preserves_sibling_rows,
    |t| {
        for field in ["used_percent", "read_at", "reset_at"] {
            let got = api::read_usage(
                &write_text(&t, &r2_text(field, &over_digit_limit())),
                NOW,
                Some(&t.s()),
            );
            assert!(
                got.is_object(),
                "{field}: valid JSON with one invalid row lost all siblings"
            );
            assert!(got["codex_5h"].is_null(), "{field}");
            assert!(
                got["stale_levels"].get("codex_5h").is_some(),
                "{field}: {}",
                got["stale_levels"]
            );
            for key in ["claude_5h", "claude_week", "codex_week"] {
                assert!(py_eq(&got[key], &json!(98)), "{field} {key}");
            }
            assert!(py_eq(&got["proj"], &json!(120)), "{field}");
        }
    }
);

data_test!(
    /// test_usage_rows_review_r2.py UsageRowsReviewR2.test_integer_above_decoder_digit_limit_preserves_sibling_alerts
    integer_above_decoder_digit_limit_preserves_sibling_alerts,
    |t| {
        let got = api::read_usage(
            &write_text(&t, &review_state().to_string()),
            NOW,
            Some(&t.s()),
        );
        assert_eq!(r2_alert_names(&t, &got), r2_all());
        for field in ["used_percent", "read_at", "reset_at"] {
            let got = api::read_usage(
                &write_text(&t, &r2_text(field, &over_digit_limit())),
                NOW,
                Some(&t.s()),
            );
            assert_eq!(
                r2_alert_names(&t, &got),
                r2_all(),
                "{field}: an invalid Codex 5-hour number hid alerts"
            );
        }
    }
);

data_test!(
    /// test_usage_rows_review_r2.py UsageRowsReviewR2.test_nonfinite_and_float_overflow_rows_preserve_siblings
    nonfinite_and_float_overflow_rows_preserve_siblings,
    |t| {
        let huge = format!("1{}", "0".repeat(400));
        let values = ["NaN".to_string(), "Infinity".to_string(), "-Infinity".to_string(), huge.clone(), format!("-{huge}")];
        for field in ["used_percent", "read_at", "reset_at"] {
            for value in &values {
                let got = api::read_usage(&write_text(&t, &r2_text(field, value)), NOW, Some(&t.s()));
                let what = format!("{field} {}", &value[..value.len().min(12)]);
                assert!(got.is_object(), "{what}");
                assert!(got["codex_5h"].is_null(), "{what}");
                assert!(got["stale_levels"].get("codex_5h").is_some(), "{what}");
                assert_eq!(r2_alert_names(&t, &got), r2_all(), "{what}");
            }
        }
    }
);

// --------------------------------------------------------------------------------------------- transcripts

/// A UTC timestamp "%Y-%m-%dT%H:%M:%S.000Z" for Unix seconds t.
fn utc_stamp(t: f64) -> String {
    let ts = jiff_like_utc(t as i64);
    format!("{ts}.000Z")
}

/// "%Y-%m-%dT%H:%M:%S" in UTC (civil-from-days, no time zone database needed).
fn jiff_like_utc(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (h, m, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}")
}

/// `record(mid, m5, h1, age)`: one transcript line's object.
fn record(mid: Value, m5: i64, h1: i64, age: f64) -> Value {
    json!({"timestamp": utc_stamp(NOW - age), "message": {"id": mid, "usage": {"cache_creation": {
        "ephemeral_5m_input_tokens": m5, "ephemeral_1h_input_tokens": h1}}}})
}

/// `transcript(name, lines)`: <root>/<name>/session/subagents/agent.jsonl with the lines, mtime NOW.
fn transcript(t: &TempData, name: &str, lines: &[String]) -> PathBuf {
    let project = t.root.join(name);
    let sub = project.join("session").join("subagents");
    std::fs::create_dir_all(&sub).unwrap();
    let path = sub.join("agent.jsonl");
    std::fs::write(
        &path,
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
    set_mtime(&path, NOW);
    project
}

fn set_mtime(path: &Path, t: f64) {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(t);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn counts(cache: &Value) -> (Value, Value) {
    assert!(cache.is_object(), "{cache}");
    (cache["m5"].clone(), cache["h1"].clone())
}

fn assert_counts(cache: &Value, m5: i64, h1: i64) {
    let (a, b) = counts(cache);
    assert!(py_eq(&a, &json!(m5)) && py_eq(&b, &json!(h1)), "{cache}");
}

fn cache_conditions(t: &TempData, cache: &Value) -> Vec<(String, String)> {
    evaluate(json!({ "cache5m": cache }), &t.s(), NOW)
        .into_iter()
        .filter(|c| c.name == "CACHE_5M")
        .map(|c| (c.name, c.level))
        .collect()
}

fn line(v: &Value) -> String {
    mm_base::pyjson::dumps_default(v)
}

/// test_usage_rows_transcript.malformed_lines(). The deep line's depth is 2000 (Python: 2 * the recursion limit).
fn malformed_lines() -> Vec<(&'static str, String)> {
    let rec = record(json!("after"), 90_000_000, 90_000_000, 60.0);
    let stamp = rec["timestamp"].clone();
    let list_id = record(json!(["bad"]), 90_000_000, 90_000_000, 60.0);
    let object_id = record(json!({"bad": "id"}), 90_000_000, 90_000_000, 60.0);
    let depth = 2000;
    vec![
        ("list-line", line(&json!([rec]))),
        ("string-line", line(&json!("ephemeral_5m"))),
        (
            "string-message",
            line(&json!({"timestamp": stamp, "message": "ephemeral_5m"})),
        ),
        (
            "list-message",
            line(&json!({"timestamp": stamp, "message": [rec["message"]]})),
        ),
        ("list-id", line(&list_id)),
        ("object-id", line(&object_id)),
        (
            "string-usage",
            line(&json!({"timestamp": stamp, "message": {"id": "after", "usage": "ephemeral_5m"}})),
        ),
        (
            "list-usage",
            line(&json!({"timestamp": stamp, "message": {"id": "after", "usage": [rec]}})),
        ),
        (
            "string-cache-creation",
            line(
                &json!({"timestamp": stamp, "message": {"id": "after", "usage": {"cache_creation": "ephemeral_5m"}}}),
            ),
        ),
        (
            "list-cache-creation",
            line(
                &json!({"timestamp": stamp, "message": {"id": "after", "usage": {"cache_creation": [rec]}}}),
            ),
        ),
        (
            "deep-nesting",
            format!(
                "{{\"ephemeral_5m\":{}0{}}}",
                "[".repeat(depth),
                "]".repeat(depth)
            ),
        ),
    ]
}

fn good_lines() -> (String, String) {
    (
        line(&record(json!("before"), 2_000_000, 250_000, 60.0)),
        line(&record(json!("after"), 3_000_000, 750_000, 60.0)),
    )
}

#[test]
fn utc_stamp_matches_python_strftime() {
    // time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(1800000000 - 60)) == "2027-01-15T07:59:00"
    assert_eq!(utc_stamp(NOW - 60.0), "2027-01-15T07:59:00.000Z");
    assert_eq!(utc_stamp(0.0), "1970-01-01T00:00:00.000Z");
}

data_test!(
    /// test_usage_rows_transcript.py UsageRowsTranscript.test_recent_matching_transcript_produces_cache_5m_condition
    recent_matching_transcript_produces_cache_5m_condition,
    |t| {
        let project = transcript(&t, "recent", &[line(&record(json!("recent"), 3_000_000, 1_000_000, 60.0))]);
        let cache = api::cache_5m(&project, NOW);
        assert_counts(&cache, 3_000_000, 1_000_000);
        assert!(py_eq(&cache["skipped"], &json!(0)));
        assert_eq!(cache_conditions(&t, &cache), pairs(&[("CACHE_5M", "ATTENTION")]));
    }
);

data_test!(
    /// test_usage_rows_transcript.py UsageRowsTranscript.test_recent_transcript_below_volume_or_share_threshold_does_not_alert
    recent_transcript_below_volume_or_share_threshold_does_not_alert,
    |t| {
        for (name, m5, h1) in [("low-volume", 500_000, 0), ("low-share", 3_000_000, 40_000_000)] {
            let project = transcript(&t, name, &[line(&record(json!(name), m5, h1, 60.0))]);
            let cache = api::cache_5m(&project, NOW);
            assert_counts(&cache, m5, h1);
            assert!(py_eq(&cache["skipped"], &json!(0)), "{name}");
            assert_eq!(cache_conditions(&t, &cache), vec![], "{name}");
        }
    }
);

data_test!(
    /// test_usage_rows_transcript.py UsageRowsTranscript.test_unexpected_shapes_are_skipped_and_other_lines_still_count
    unexpected_shapes_are_skipped_and_other_lines_still_count,
    |t| {
        let (before, after) = good_lines();
        for (name, bad) in malformed_lines() {
            let project = transcript(&t, name, &[before.clone(), bad, after.clone()]);
            let cache = api::cache_5m(&project, NOW);
            assert_counts(&cache, 5_000_000, 1_000_000);
            assert!(py_eq(&cache["skipped"], &json!(1)), "{name}: {cache}");
            assert_eq!(
                cache_conditions(&t, &cache),
                pairs(&[("CACHE_5M", "ATTENTION")]),
                "{name}"
            );
        }
    }
);

data_test!(
    /// test_usage_rows_transcript.py UsageRowsTranscript.test_old_and_duplicate_transcript_messages_do_not_inflate_recent_counts
    old_and_duplicate_transcript_messages_do_not_inflate_recent_counts,
    |t| {
        let recent = line(&record(json!("recent"), 3_000_000, 1_000_000, 60.0));
        // One second beyond the one-hour transcript window, in a freshly modified file.
        let old = line(&record(json!("old"), 90_000_000, 90_000_000, 3601.0));
        let project = transcript(&t, "window", &[old, recent.clone(), recent]);
        let cache = api::cache_5m(&project, NOW);
        assert_counts(&cache, 3_000_000, 1_000_000);
        assert!(py_eq(&cache["skipped"], &json!(2)), "{cache}");
        assert_eq!(cache_conditions(&t, &cache), pairs(&[("CACHE_5M", "ATTENTION")]));
    }
);

data_test!(
    /// test_usage_rows_review_r3.py UsageRowsReviewR3.test_in_range_transcript_counts_do_not_hide_usage_alerts
    in_range_transcript_counts_do_not_hide_usage_alerts,
    |t| {
        let in_range = format!("1{}", "0".repeat(308));
        let usage = json!({"codex_week": 99, "codex_5h": null, "claude_5h": null, "claude_week": null, "proj": null,
                           "stale_levels": {}});
        let cases: [(&str, Vec<(String, String)>); 3] = [
            ("control, ordinary counts", vec![("2000000".into(), "10".into())]),
            ("one line, both counts", vec![(in_range.clone(), in_range.clone())]),
            ("two lines, 5-minute counts", vec![(in_range.clone(), "0".into()), (in_range.clone(), "0".into())]),
        ];
        for (case, (name, lines)) in cases.iter().enumerate() {
            let sub = t.root.join(format!("projects-{case}")).join("sess").join("subagents");
            std::fs::create_dir_all(&sub).unwrap();
            let path = sub.join("agent.jsonl");
            let ts = format!("{}.000Z", jiff_like_utc((NOW - 60.0) as i64));
            let text: String = lines
                .iter()
                .enumerate()
                .map(|(i, (m5, h1))| {
                    format!(
                        "{{\"timestamp\": \"{ts}\", \"message\": {{\"id\": \"msg-{i}\", \"usage\": {{\"cache_creation\": \
                         {{\"ephemeral_5m_input_tokens\": {m5}, \"ephemeral_1h_input_tokens\": {h1}}}}}}}}}\n"
                    )
                })
                .collect();
            std::fs::write(&path, text).unwrap();
            set_mtime(&path, NOW - 60.0);
            let cache = api::cache_5m(&t.root.join(format!("projects-{case}")), NOW);
            assert!(cache.is_object(), "{name}");
            let snap = json!({"cache5m": cache, "usage": usage}).as_object().unwrap().clone();
            let got = mm_alerts::conditions::evaluate(&snap, &t.s(), NOW, &BTreeSet::new(), None)
                .unwrap_or_else(|e| panic!("{name}: transcript counts made the alert evaluation fail: {e}"));
            assert!(got.iter().any(|c| c.name == "CODEX98"), "{name}");
        }
    }
);

// --------------------------------------------------------------------------------------------- review round 4

data_test!(
    /// test_usage_rows_review_r4.py UsageRowsReviewR4.test_ordinary_counts_at_configured_share_threshold_do_not_gain_an_alert
    ordinary_counts_at_configured_share_threshold_do_not_gain_an_alert,
    |t| {
        let mut settings = t.s();
        settings.set("other.cache_5m_share_pct", json!(60));
        let (m5, h1) = (3_000_000.0_f64, 2_000_000.0_f64);
        let old_share = m5 * 100.0 / (m5 + h1).max(1.0);
        assert_eq!(old_share, settings.num("other.cache_5m_share_pct").unwrap());
        let got = evaluate(json!({"cache5m": {"m5": m5, "h1": h1}}), &settings, NOW);
        let names: Vec<&str> = got.iter().map(|c| c.name.as_str()).collect();
        assert!(!names.contains(&"CACHE_5M"), "{names:?}");
    }
);

data_test!(
    /// test_usage_rows_review_r4.py UsageRowsReviewR4.test_ordinary_counts_keep_the_previously_displayed_cache_percentage
    ordinary_counts_keep_the_previously_displayed_cache_percentage,
    |t| {
        let (m5, h1) = (3_000_000.0_f64, 5_000_000.0_f64);
        let old_share = m5 * 100.0 / (m5 + h1).max(1.0);
        assert_eq!(format!("{old_share:.0}%"), "38%");
        let got: Vec<_> = evaluate(json!({"cache5m": {"m5": m5, "h1": h1}}), &t.s(), NOW)
            .into_iter()
            .filter(|c| c.name == "CACHE_5M")
            .collect();
        assert_eq!(got.len(), 1);
        assert!(got[0].text.contains("(38%)"), "{}", got[0].text);
    }
);
