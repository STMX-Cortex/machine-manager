// SPDX-License-Identifier: Apache-2.0
//! Supervisor cases from test_slot_ceiling{,_review}.py. Both slot files are fixtures.
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::arithmetic_side_effects
)]

use mm_tests_parity::{
    api::sup::{Opts, Supervisor, TestClock},
    *,
};
use serde_json::{Value, json};
use std::path::PathBuf;

const NOW: f64 = 1_800_000_000.0;

struct Case {
    td: TempData,
    clock: TestClock,
    sup: Supervisor,
    file: PathBuf,
}

impl Case {
    fn new(observe: bool, dry: bool, free: i64, safe_slots: i64, files: &[(&str, &str)]) -> Self {
        let td = temp_data("r6-slot");
        td.queue_dir(13);
        let file = td.root.join("test-slots");
        let clock = TestClock::new(NOW);
        write(&file, "13\n");
        td.write_settings(&[
            ("mode.observe", json!(observe)),
            ("mode.slot_writes", json!("test")),
            ("mode.slots_file", json!(s(&file))),
            ("slots.green_free_pct", json!(50)),
            ("slots.raise_green_minutes", json!(5)),
            ("safe_mode.slots", json!(safe_slots)),
        ]);
        for (name, body) in files {
            write(&td.data.join(name), body);
        }
        let sup = Supervisor::new(
            &td.profile(),
            Opts {
                clock: Some(clock.clone()),
                dry_run: dry,
                boot: Some(json!({"boot_time":1000,"panics":[],"missing_jobs":[]})),
                disk_free_gb: Some(200.0),
                sampler: Some(Box::new(move |now| {
                    sample_of(&[("free_pct", json!(free))], now)
                })),
                queue_read: Some(Box::new(|_, mut q| {
                    q.insert(
                        "busy".into(),
                        json!(
                            (0..16)
                                .map(|i| json!({"slot":format!(".slot.{i}"),"mode":"S",
                    "pid":null,"label":"fixture","since":NOW-60.0,"kind":null}))
                                .collect::<Vec<_>>()
                        ),
                    );
                    q.insert(
                        "tickets".into(),
                        json!(
                            (0..3)
                                .map(|i| json!({"name":format!("t{i}"),"mode":"S","age_s":60,
                    "label":"waiting","kind":null}))
                                .collect::<Vec<_>>()
                        ),
                    );
                    q
                })),
                ..Opts::default()
            },
        );
        Self {
            td,
            clock,
            sup,
            file,
        }
    }
    fn ticks(&mut self, count: usize) {
        for _ in 0..count {
            self.sup.tick();
            self.clock.add(60.0);
        }
    }
    fn slots(&self) -> i64 {
        read(&self.file)
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    }
    fn log(&self, name: &str) -> String {
        read(&self.td.data.join("state").join(name))
    }
}

#[test]
fn act_writes_once_records_one_change_and_holds_a_raise() {
    for free in [80, 45] {
        let mut case = Case::new(false, false, free, 5, &[]);
        case.ticks(1);
        assert_eq!(case.slots(), 10);
        assert!(
            case.log("decisions.log")
                .contains("SET slots 13 -> 10: above ceiling: 13 > ceiling 10")
        );
        assert_eq!(read(&case.td.data.join("queue/slots")).trim(), "13");
        if free == 80 {
            case.ticks(4);
            let changes = case.sup.state_get("slot_changes").unwrap();
            assert_eq!(changes.as_array().unwrap().len(), 1);
            assert_eq!(changes[0].as_f64(), Some(NOW));
            write(&case.file, "9\n");
            case.ticks(10);
            assert_eq!(case.slots(), 9);
            case.ticks(1);
            assert_eq!(case.slots(), 10);
        }
    }
}

#[test]
fn off_observe_and_dry_run_log_one_would_and_preserve_the_slot_file() {
    for (observe, dry, guards) in [
        (true, false, &[][..]),
        (false, true, &[][..]),
        (
            false,
            false,
            &[("off.json", r#"{"off":true,"reason":"fixture"}"#)][..],
        ),
    ] {
        let mut c = Case::new(observe, dry, 80, 5, guards);
        c.ticks(3);
        assert_eq!(c.slots(), 13);
        assert_eq!(
            c.log("decisions.log")
                .matches("WOULD slots 13 -> 10: above ceiling: 13 > ceiling 10")
                .count(),
            1
        );
    }
}

#[test]
fn broken_controls_preserve_both_the_guard_and_slots() {
    for name in ["off.json", "safe.json"] {
        for body in ["[]", "{}", "{"] {
            let mut c = Case::new(false, false, 45, 5, &[(name, body)]);
            c.ticks(3);
            assert_eq!(c.slots(), 13, "{name} {body}");
            assert_eq!(read(&c.td.data.join(name)), body);
            assert!(c.sup.signals_sent().is_empty());
        }
    }
}

#[test]
fn safe_mode_first_caps_slots_then_allows_further_reductions() {
    for cap in [5, 12] {
        let mut c = Case::new(false, false, 80, cap, &[]);
        write(
            &c.td.data.join("safe.json"),
            r#"{"safe":true,"reason":"fixture","slot_write":null}"#,
        );
        c.ticks(1);
        assert_eq!(c.slots(), cap);
        c.ticks(2);
        assert_eq!(c.slots(), cap.min(10));
    }
}

#[test]
fn an_active_pin_expires_at_the_deadline() {
    let mut c = Case::new(false, false, 80, 5, &[]);
    write_json(
        &c.td.data.join("override.json"),
        &json!({"until":NOW+180.0,"slots":13}),
    );
    c.ticks(3);
    assert_eq!(c.slots(), 13);
    c.ticks(1);
    assert_eq!(c.slots(), 10);
}

#[test]
fn held_pin_alert_is_deduped_and_logs_a_changed_reason() {
    let mut c = Case::new(
        false,
        false,
        80,
        5,
        &[("override.json", r#"{"slots":13,"until":"later"}"#)],
    );
    c.ticks(3);
    let held = c.sup.state_get("held").unwrap();
    let a = &held["SLOT_STATE:pin"];
    assert_eq!(a["name"], "SLOT_STATE");
    assert_eq!(a["level"], "ATTENTION");
    assert_eq!(a["command"], "mm slots unpin");
    assert_eq!(
        a["text"],
        "slot pin invalid: until not a number; override.json is not used, no pin (mm slots pin or mm slots unpin replaces it)"
    );
    assert_eq!(c.slots(), 10);
    assert!(
        c.td.pushed()
            .iter()
            .any(|p| p["name"] == "SLOT_STATE" && p["text"] == a["text"])
    );
    assert_eq!(
        c.log("recovery.log").matches("slot pin invalid:").count(),
        1
    );
    write(&c.td.data.join("override.json"), r#"{"slots":13}"#);
    c.ticks(2);
    assert_eq!(
        c.log("recovery.log").matches("slot pin invalid:").count(),
        2
    );
    assert!(
        c.log("recovery.log")
            .contains("slot pin invalid: until missing")
    );
}

#[test]
fn bad_pin_and_bad_state_have_separate_held_alerts() {
    let mut c = Case::new(
        false,
        false,
        80,
        5,
        &[
            ("override.json", "[]"),
            (
                "state/controller.json",
                r#"{"controller":{"last_down":"broken","last_change":1799996400}}"#,
            ),
        ],
    );
    c.ticks(1);
    let held = c.sup.state_get("held").unwrap();
    assert_eq!(c.slots(), 10);
    assert!(
        held["SLOT_STATE"]["text"]
            .as_str()
            .unwrap()
            .contains("slot controller state invalid: last_down")
    );
    assert!(
        held["SLOT_STATE:pin"]["text"]
            .as_str()
            .unwrap()
            .contains("slot pin invalid: not an object")
    );
}

#[test]
fn absent_null_and_unparseable_override_are_quiet() {
    for guards in [
        &[][..],
        &[("override.json", "null")][..],
        &[("override.json", "{bad")][..],
    ] {
        let mut c = Case::new(false, false, 80, 5, guards);
        c.ticks(1);
        assert_eq!(c.slots(), 10);
        assert!(c.sup.state_get("held").unwrap_or(Value::Null)["SLOT_STATE:pin"].is_null());
    }
}

fn review_pin_tick(doc: &str, free: i64, slots: i64, reason: Option<&str>) {
    let mut case = Case::new(false, false, free, 5, &[("override.json", doc)]);
    case.ticks(1);
    let snapshot = read_json(&case.td.data.join("status.json"));
    assert_eq!(snapshot["time"].as_f64(), Some(NOW), "{snapshot}");
    assert_eq!(snapshot["mode"], "act");
    if free < 35 {
        assert_eq!(snapshot["state"], "RED");
    } else {
        assert!(matches!(
            snapshot["state"].as_str(),
            Some("GREEN" | "STEADY")
        ));
    }
    assert_eq!(case.slots(), slots, "{doc}");
    let held = case.sup.state_get("held").unwrap_or(Value::Null);
    let pin = &held["SLOT_STATE:pin"];
    if let Some(reason) = reason {
        assert_eq!(pin["name"], "SLOT_STATE");
        assert_eq!(pin["level"], "ATTENTION");
        assert_eq!(pin["command"], "mm slots unpin");
        assert_eq!(
            pin["text"],
            format!(
                "slot pin invalid: {reason}; override.json is not used, no pin (mm slots pin or mm slots unpin replaces it)"
            )
        );
        assert!(
            case.td
                .pushed()
                .iter()
                .any(|a| a["key"] == "SLOT_STATE:pin" && a["text"] == pin["text"])
        );
    } else {
        assert!(pin.is_null(), "{pin}");
    }
}

#[test]
fn review_overflowing_until_preserves_the_calm_tick() {
    review_pin_tick(
        r#"{"slots":13,"until":1e999}"#,
        80,
        10,
        Some("until not finite"),
    );
}

#[test]
fn review_overflowing_until_preserves_the_red_tick() {
    review_pin_tick(
        r#"{"slots":13,"until":1e999}"#,
        25,
        3,
        Some("until not finite"),
    );
}

#[test]
fn review_overflowing_slots_are_not_an_integer() {
    review_pin_tick(
        r#"{"slots":1e999,"until":1800000600}"#,
        80,
        10,
        Some("slots not an integer"),
    );
}

#[test]
fn review_huge_integer_slots_clamp_at_both_ends() {
    let magnitude = format!("1{}", "0".repeat(400));
    for (sign, slots) in [("", 16), ("-", 1)] {
        let doc = format!(r#"{{"slots":{sign}{magnitude},"until":1800000600}}"#);
        review_pin_tick(&doc, 80, slots, None);
    }
}

fn integer_over_python_digit_limit() -> String {
    format!("1{}", "0".repeat(4300))
}

#[test]
fn recheck_overlong_integer_in_ignored_field_discards_the_file() {
    let digits = integer_over_python_digit_limit();
    let doc = format!(r#"{{"slots":13,"until":1800000600,"x":{digits}}}"#);
    review_pin_tick(&doc, 80, 10, None);
}

#[test]
fn recheck_overwritten_overlong_integer_still_discards_the_file() {
    let digits = integer_over_python_digit_limit();
    let doc = format!(r#"{{"slots":13,"until":1800000600,"x":{digits},"x":0}}"#);
    review_pin_tick(&doc, 80, 10, None);
}

#[test]
fn recheck_overlong_until_discards_the_file_without_a_pin_problem() {
    let digits = integer_over_python_digit_limit();
    let doc = format!(r#"{{"slots":13,"until":{digits}}}"#);
    review_pin_tick(&doc, 80, 10, None);
}

fn check_nonfinite_reason(token: &str, expected: &str) {
    let doc = format!(r#"{{"slots":8,"until":1800000600,"reason":{token}}}"#);
    check_pin_reason(&doc, expected);
}

fn check_pin_reason(doc: &str, expected: &str) -> std::time::Duration {
    let mut c = Case::new(false, false, 80, 5, &[("override.json", doc)]);
    let start = std::time::Instant::now();
    c.ticks(1);
    let elapsed = start.elapsed();
    let decisions = c.log("decisions.log");
    assert_eq!(c.slots(), 8, "{decisions}");
    assert!(
        decisions
            .lines()
            .any(|l| l.ends_with(&format!("SET slots 13 -> 8: pin: {expected}"))),
        "{decisions}"
    );
    assert!(c.sup.state_get("held").unwrap_or(Value::Null)["SLOT_STATE:pin"].is_null());
    elapsed
}

#[test]
fn recheck_nan_reason_is_logged_as_python_text() {
    check_nonfinite_reason("NaN", "nan");
}

#[test]
fn recheck_infinite_reason_is_logged_as_python_text() {
    check_nonfinite_reason("Infinity", "inf");
}

#[test]
fn recheck_top_level_infinity_is_a_non_object_pin() {
    review_pin_tick("Infinity", 80, 10, Some("not an object"));
}

#[test]
fn recheck3_duplicate_reason_uses_the_last_object_and_value() {
    let doc = r#"{"slots":8,"until":1800000600,"reason":{"x":Infinity},"reason":{"x":0,"x":NaN}}"#;
    check_pin_reason(doc, "{'x': nan}");
}

#[test]
fn recheck3_ignored_nonfinite_array_preserves_the_pin() {
    let doc = r#"{"slots":8,"until":1800000600,"reason":"fixture","ignored":[NaN,NaN,NaN]}"#;
    check_pin_reason(doc, "fixture");
}

#[test]
fn recheck3_large_ignored_array_preserves_the_pin_within_five_seconds() {
    let zeros = "0,".repeat(99_999);
    let doc =
        format!(r#"{{"slots":8,"until":1800000600,"reason":"fixture","ignored":[{zeros}NaN]}}"#);
    let elapsed = check_pin_reason(&doc, "fixture");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "tick took {elapsed:?}"
    );
}

fn run_delete_worker(case: &mut Case, settings: Settings, rules: Value) {
    let ctx = mm_super::DeleteCtx {
        cfg: [("rules".into(), rules), ("cleanup".into(), json!([]))]
            .into_iter()
            .collect(),
        extra: vec![("user_tmp".into(), s(&case.td.root))],
    };
    let inner = &mut case.sup.inner;
    let deletes = inner.deps.deletes.clone();
    assert!(inner.deletes.kick(NOW, move || {
        mm_super::jobs::deletes_job(
            deletes.as_ref(),
            &settings,
            NOW,
            false,
            &ctx,
            true,
            &Default::default(),
            "fixture",
        )
        .map_err(|error| error.to_string())
    }));
    inner.deletes.join();
}

fn delete_failure_texts(case: &mut Case) -> Vec<String> {
    case.sup.inner.slow_jobs = true;
    case.sup.inner.seams.deletes_kick = Some(Box::new(|_| false));
    case.ticks(1);
    case.td
        .pushed()
        .into_iter()
        .filter(|alert| alert["name"] == "DELETES_FAILED")
        .map(|alert| alert["text"].as_str().unwrap().to_owned())
        .collect()
}

fn check_missing_delete_root(rules: Value) {
    use std::fs;

    let mut case = Case::new(false, false, 80, 5, &[]);
    let data = case.td.data.clone();
    let saved = case.td.root.join("saved-data");
    let settings = case.td.s();
    // Run the supervisor's delete worker alone so unrelated tick writers cannot restore the directory.
    fs::rename(&data, &saved).unwrap();
    run_delete_worker(&mut case, settings, rules);
    let paths = [
        data.clone(),
        data.join("state"),
        data.join("state/deletes-last.json"),
        data.join("state/cleanup-list.json"),
    ];
    let created: Vec<_> = paths.iter().filter(|p| p.exists()).collect();
    // Restore the fixture for the tick that consumes the worker's result and publishes the alert.
    if data.exists() {
        fs::rename(&data, case.td.root.join("job-created-data")).unwrap();
    }
    fs::rename(&saved, &data).unwrap();
    let failed = delete_failure_texts(&mut case);
    assert!(
        !failed.is_empty() && created.is_empty(),
        "DELETES_FAILED={failed:?}, job created {created:?}"
    );
}

#[test]
fn recheck4_supervisor_reports_missing_delete_root_without_creating_job_state() {
    check_missing_delete_root(json!([{"id":"S1","type":"own_files","files":["rotation"]}]));
}

#[test]
fn final_case_empty_rules_still_refuse_a_missing_delete_root() {
    check_missing_delete_root(json!([]));
}

#[test]
fn final_case_supervisor_reports_cleanup_log_and_state_write_errors_together() {
    use std::{fs, os::unix::fs::symlink, sync::Arc};

    let mut case = Case::new(false, false, 80, 5, &[]);
    let data = &case.td.data;
    let log = data.join("deletes.log");
    symlink("absent-audit-target", &log).unwrap();
    fs::create_dir(data.join("state/deletes-last.json")).unwrap();

    let deletes = mm_super::RealDeletes::default();
    *deletes.cleanup_list_fault.lock().unwrap() = Some("fixture cleanup-list failure".into());
    case.sup.inner.deps.deletes = Arc::new(deletes);
    let settings = case.td.s();
    run_delete_worker(&mut case, settings, json!([]));
    let alerts = delete_failure_texts(&mut case);
    let log_error = alerts
        .iter()
        .any(|text| text.contains("deletes.log") && text.contains("not written"));
    let state_error = alerts.iter().any(|text| {
        text.contains("deletes-last.json") || text.to_lowercase().contains("is a directory")
    });
    assert!(log_error && state_error, "DELETES_FAILED={alerts:?}");
}
