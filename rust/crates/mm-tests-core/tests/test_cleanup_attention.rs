// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_cleanup_attention.py: the cleanup size warning (CleanupAttention, CleanupSetting) and the
//! profile schema of the worktree keep patterns (KeepProfileValidation, without its `mminstall.check` part). Not
//! ported here: WorktreeKeep (mmdelete, T4) and the `mm check` part (mminstall); see NOT-PORTED.md.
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
    Loader, alert_line, base_settings, defaults, evaluate, load_profile, num, restored_without,
    schema_load, schema_validate, settings_json_schema, write_settings,
};
use serde_json::{Value, json};

const KEY: &str = "deletes.cleanup_attention_gb";

/// Python `CleanupAttention.condition(size, limit=10, disk=100, path="/work/done", names=None)`.
fn condition(size: Value, limit: Value, disk: Value, path: &str, names: Option<Value>) -> Value {
    let snap = json!({"disk_gb": disk, "cleanup": {"count": 1, "bytes": size, "top": [{"rule": "R1", "path": path,
                                                                                         "bytes": size}]}});
    let settings = base_settings(json!({KEY: limit}));
    evaluate(&snap, &settings, 1_800_000_000.0, &[], names.as_ref())
        .into_iter()
        .find(|c| c["name"] == "CLEANUP_LIST")
        .unwrap()
}

fn cond(size: Value) -> Value {
    condition(size, json!(10), json!(100), "/work/done", None)
}

/// Python `old_text(size, path="/work/done")`.
fn old_text(size: &Value, path: &str) -> String {
    let size_text = if size.is_null() {
        "?".to_string()
    } else {
        format!("{} GB", mm_base::py::fmt_f(num(size) / 1e9, 1))
    };
    format!("1 delete candidates for the recipient, {size_text}; largest: R1 {path} ({size_text})")
}

fn level_text(c: &Value) -> (Value, Value) {
    (c["level"].clone(), c["text"].clone())
}

fn cache_action_disk_gb() -> i64 {
    base_settings(json!({}))["disk.cache_action_disk_gb"]
        .as_i64()
        .unwrap()
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_size_boundary_uses_decimal_gb_and_preserves_alert_fields
#[test]
fn size_boundary_uses_decimal_gb_and_preserves_alert_fields() {
    for (size, level, suffix) in [
        (10_000_000_000_i64 - 1, "INFO", ""),
        (10_000_000_000, "ATTENTION", "; list over 10 GB"),
        (10_000_000_000 + 1, "ATTENTION", "; list over 10 GB"),
    ] {
        let c = cond(json!(size));
        let text = old_text(&json!(size), "/work/done") + suffix;
        assert_eq!(
            c,
            json!({"key": "CLEANUP_LIST", "name": "CLEANUP_LIST", "level": level, "text": text,
                             "value": size as f64 / 1e9, "band": 10, "worse": "up", "command": "mm cleanup",
                             "investigate": null}),
            "size={size}"
        );
    }
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_zero_disables_size_warning_for_a_huge_list
#[test]
fn zero_disables_size_warning_for_a_huge_list() {
    let c = condition(json!(100_000e9), json!(0), json!(100), "/work/done", None);
    assert_eq!(
        level_text(&c),
        (
            json!("INFO"),
            json!(old_text(&json!(100_000e9), "/work/done"))
        )
    );
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_unknown_size_counts_as_zero
#[test]
fn unknown_size_counts_as_zero() {
    let c = condition(Value::Null, json!(0.1), json!(100), "/work/done", None);
    assert_eq!(c["level"], "INFO");
    assert_eq!(num(&c["value"]), 0.0);
    assert_eq!(c["text"], old_text(&Value::Null, "/work/done"));
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_low_disk_alone_preserves_old_text
#[test]
fn low_disk_alone_preserves_old_text() {
    let disk = cache_action_disk_gb() - 1;
    for (size, limit) in [
        (json!(1e9), json!(10)),
        (json!(100_000e9), json!(0)),
        (Value::Null, json!(10)),
    ] {
        let c = condition(size.clone(), limit.clone(), json!(disk), "/work/done", None);
        assert_eq!(
            level_text(&c),
            (json!("ATTENTION"), json!(old_text(&size, "/work/done"))),
            "{size} {limit}"
        );
    }
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_both_reasons_preserve_old_text
#[test]
fn both_reasons_preserve_old_text() {
    let c = condition(
        json!(11e9),
        json!(10),
        json!(cache_action_disk_gb() - 1),
        "/work/done",
        None,
    );
    assert_eq!(
        level_text(&c),
        (
            json!("ATTENTION"),
            json!(old_text(&json!(11e9), "/work/done"))
        )
    );
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_disk_boundary_is_not_low_disk
#[test]
fn disk_boundary_is_not_low_disk() {
    let disk = json!(cache_action_disk_gb());
    let c = condition(json!(1e9), json!(10), disk.clone(), "/work/done", None);
    assert_eq!(
        level_text(&c),
        (json!("INFO"), json!(old_text(&json!(1e9), "/work/done")))
    );
    let c = condition(json!(10e9), json!(10), disk, "/work/done", None);
    assert!(c["text"].as_str().unwrap().ends_with("; list over 10 GB"));
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_size_warning_with_unknown_disk_and_fractional_setting
#[test]
fn size_warning_with_unknown_disk_and_fractional_setting() {
    let c = condition(json!(2.5e9), json!(2.5), Value::Null, "/work/done", None);
    assert_eq!(
        level_text(&c),
        (
            json!("ATTENTION"),
            json!(old_text(&json!(2.5e9), "/work/done") + "; list over 2.5 GB")
        )
    );
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_profile_command_is_preserved
#[test]
fn profile_command_is_preserved() {
    let command = "/opt/example/bin/cleanup --list";
    let c = condition(
        json!(10e9),
        json!(10),
        json!(100),
        "/work/done",
        Some(json!({"disk_command": command})),
    );
    assert_eq!(c["command"], command);
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_saved_settings_without_the_new_key_use_the_default
data_test! {
    fn saved_settings_without_the_new_key_use_the_default(data) {
        let settings = restored_without(data, &[KEY]);
        assert_eq!(settings[KEY], 10);
        let snap = json!({"disk_gb": 100, "cleanup": {"count": 1, "bytes": 10e9}});
        let c = evaluate(&snap, &settings, 1_800_000_000.0, &[], None).into_iter().find(|c| c["name"] == "CLEANUP_LIST").unwrap();
        assert_eq!(c["level"], "ATTENTION");
        assert!(c["text"].as_str().unwrap().ends_with("; list over 10 GB"));
    }
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_long_paths_and_commands_keep_the_alert_line_within_200_characters
#[test]
fn long_paths_and_commands_keep_the_alert_line_within_200_characters() {
    for (size, disk) in [(1e9, 100), (10e9, 100), (10e9, 1)] {
        let path = format!("/work/{}", "long-folder/".repeat(50));
        let command = format!("/opt/example/{}cleanup", "long-folder/".repeat(50));
        let c = condition(
            json!(size),
            json!(10),
            json!(disk),
            &path,
            Some(json!({"disk_command": command})),
        );
        let line = alert_line(&c);
        assert!(line.chars().count() <= 200, "{line}");
        assert!(!line.contains('\n'));
        assert!(line.contains(" | do: mm explain CLEANUP_LIST"), "{line}");
    }
}

// from tests/test_cleanup_attention.py: CleanupAttention.test_no_candidates_means_no_cleanup_alert
#[test]
fn no_candidates_means_no_cleanup_alert() {
    let settings = base_settings(json!({KEY: 1}));
    for cleanup in [Value::Null, json!({"count": 0, "bytes": 100e9})] {
        let conds = evaluate(
            &json!({"disk_gb": 1, "cleanup": cleanup}),
            &settings,
            1_800_000_000.0,
            &[],
            None,
        );
        assert!(
            !conds.iter().any(|c| c["name"] == "CLEANUP_LIST"),
            "{cleanup}"
        );
    }
}

// from tests/test_cleanup_attention.py: CleanupSetting.test_default_and_schema_agree
#[test]
fn default_and_schema_agree() {
    assert_eq!(defaults()[KEY], 10);
    let schema = schema_load("settings");
    assert_eq!(schema, settings_json_schema());
    assert_eq!(
        schema["properties"][KEY],
        json!({"type": "number", "minimum": 0, "maximum": 10000})
    );
}

// from tests/test_cleanup_attention.py: CleanupSetting.test_boundary_settings_are_accepted
data_test! {
    fn boundary_settings_are_accepted(data) {
        for limit in [0, 10000] {
            write_settings(data, &[(KEY, json!(limit))]);
            let mut settings = Loader::new();
            assert_eq!(settings.load().unwrap()[KEY], limit);
            assert!(settings.problem().is_none_or(|p| p.is_empty()), "{limit}");
        }
    }
}

// from tests/test_cleanup_attention.py: CleanupSetting.test_out_of_range_settings_are_refused
data_test! {
    fn out_of_range_settings_are_refused(data) {
        for limit in [-1, 10001] {
            write_settings(data, &[(KEY, json!(limit))]);
            let mut settings = Loader::new();
            settings.load();
            assert!(settings.problem().unwrap_or_default().contains(KEY), "{limit}");
        }
    }
}

// from tests/test_cleanup_attention.py: KeepProfileValidation.test_keep_patterns_accept_lists_and_refuse_bad_fields_as_profile_errors
// (the schema and load_profile parts; the `mminstall.check` part is not ported)
data_test! {
    fn keep_patterns_accept_lists_and_refuse_bad_fields_as_profile_errors(data) {
        for (value, valid) in [(json!([]), true), (json!(["journal-*", "other-?"]), true), (json!("journal-*"), false),
                               (json!([""]), false), (json!([42]), false), (json!(42), false)] {
            let raw = json!({"name": "fixture", "deletes": {"cleanup": [
                {"id": "R1", "type": "git_worktrees", "repo": "/repo", "roots": ["/trees"], "merged_into": "main",
                 "keep": value}]}});
            let problems = schema_validate(&raw, &schema_load("profile"), None);
            if valid {
                assert_eq!(problems, Vec::<String>::new(), "{value}");
            } else {
                assert!(!problems.is_empty(), "{value}");
                assert!(problems.iter().all(|p| p.contains("$.deletes.cleanup[0]")), "{problems:?}");
            }
            let path = data.parent().unwrap().join("profile.toml");
            std::fs::write(&path, format!("name = \"fixture\"\n[[deletes.cleanup]]\nid = \"R1\"\ntype = \"git_worktrees\"\n\
                repo = \"/repo\"\nroots = [\"/trees\"]\nmerged_into = \"main\"\nkeep = {}\n", py_dumps(&value))).unwrap();
            if valid {
                assert_eq!(load_profile(Some(&path))["deletes"]["cleanup"][0]["keep"], value);
            }
        }
    }
}

/// `json.dumps(value)` (mm-base).
fn py_dumps(v: &Value) -> String {
    mm_base::pyjson::dumps_default(v)
}

// from tests/test_cleanup_attention.py: KeepProfileValidation.test_other_rule_types_keep_their_existing_extra_fields
#[test]
fn other_rule_types_keep_their_existing_extra_fields() {
    for rule_type in ["git_branches", "stale_children", "paths"] {
        let raw = json!({"name": "fixture", "deletes": {"cleanup": [
            {"id": "R1", "type": rule_type, "keep": "unrelated extra field"}]}});
        assert_eq!(
            schema_validate(&raw, &schema_load("profile"), None),
            Vec::<String>::new(),
            "{rule_type}"
        );
    }
}
