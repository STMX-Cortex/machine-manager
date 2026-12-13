// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_guard_settings.py: `names.disk_command`, `slots.red_comp_mb`, `slots.green_disk_gb`, and
//! that the new defaults change nothing. Not ported here (supervisor, T4): DiskCommandSupervisor, GreenDiskSupervisor,
//! RedCompressor.test_the_reason_is_critical and the `mmsuper.critical` assertion of
//! RedCompressor.test_default_keeps_a_steady_large_compressor_amber (NOT-PORTED.md).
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
    Flat, NOW, alert_line, base_settings, classify, code_dir, defaults, evaluate, load_toml,
    profile_defaults, restored_without, schema_load, schema_validate, validate,
};
use serde_json::{Value, json};

const CMD: &str = "/opt/example/bin/disk-cleanup --full";

fn cl() -> Value {
    json!({"count": 2, "bytes": 3.3e9, "top": [{"rule": "R1", "path": "/w/a", "bytes": 3e9}]})
}

fn named(conds: &[Value], name: &str) -> Vec<Value> {
    conds
        .iter()
        .filter(|c| c["name"] == name)
        .cloned()
        .collect()
}

/// Python `calm(t, **kw)`.
fn calm(t: f64, kw: &Value) -> Value {
    common::with(
        &json!({"t": t, "free_pct": 80, "swap_used_mb": 0, "swap_total_mb": 0, "comp_mb": 500, "pressure": 1,
                "seg_pct": 1, "load1": 2, "load5": 2, "sys_pct": 10}),
        kw.clone(),
    )
}

/// Python `window(**kw)`: four calm samples a minute apart.
fn window(kw: Value) -> Value {
    Value::Array(
        (0..4)
            .map(|k| calm(NOW - 180.0 + 60.0 * f64::from(k), &kw))
            .collect(),
    )
}

/// `classify(...)[:2]` as a JSON pair.
fn state2(w: &Value, s: &Flat, disk: Option<f64>) -> Value {
    let r = classify(w, s, disk, false);
    json!([r[0], r[1]])
}

fn ev(snap: Value, active: &[&str], names: Option<Value>) -> Vec<Value> {
    evaluate(
        &snap,
        &base_settings(json!({})),
        NOW,
        active,
        names.as_ref(),
    )
}

fn set(over: Value) -> Flat {
    let mut f = base_settings(json!({}));
    for (k, v) in common::obj(over) {
        f.insert(k, v);
    }
    f
}

// ------------------------------------------------------------------------------------------- 1. names.disk_command

// from tests/test_guard_settings.py: DiskCommand.test_disk_low_names_the_profile_command
#[test]
fn disk_low_names_the_profile_command() {
    let c = named(
        &ev(
            json!({"disk_gb": 35.0}),
            &[],
            Some(json!({"disk_command": CMD})),
        ),
        "DISK_LOW",
    );
    let got: Vec<(Value, Value)> = c
        .iter()
        .map(|x| (x["level"].clone(), x["command"].clone()))
        .collect();
    assert_eq!(got, vec![(json!("ACTION"), json!(CMD))]);
    let line = alert_line(&common::with(&c[0], json!({"why": "new"})));
    assert!(line.ends_with(&format!(" | do: {CMD}")), "{line}");
}

// from tests/test_guard_settings.py: DiskCommand.test_disk_low_held_by_hysteresis_keeps_the_command
#[test]
fn disk_low_held_by_hysteresis_keeps_the_command() {
    let c = named(
        &ev(
            json!({"disk_gb": 42.0}),
            &["DISK_LOW"],
            Some(json!({"disk_command": CMD})),
        ),
        "DISK_LOW",
    );
    assert_eq!(
        c.iter().map(|x| x["command"].clone()).collect::<Vec<_>>(),
        vec![json!(CMD)]
    );
}

// from tests/test_guard_settings.py: DiskCommand.test_disk_not_low_raises_no_disk_low
#[test]
fn disk_not_low_raises_no_disk_low() {
    // disk.low_gb 40: 40.0 is not under it; with no earlier alert nothing fires, whatever the command
    assert_eq!(
        named(
            &ev(
                json!({"disk_gb": 40.0}),
                &[],
                Some(json!({"disk_command": CMD}))
            ),
            "DISK_LOW"
        ),
        Vec::<Value>::new()
    );
    assert_eq!(
        named(
            &ev(
                json!({"disk_gb": 39.9}),
                &[],
                Some(json!({"disk_command": CMD}))
            ),
            "DISK_LOW"
        )[0]["command"],
        CMD
    );
}

// from tests/test_guard_settings.py: DiskCommand.test_without_the_name_nothing_changes
#[test]
fn without_the_name_nothing_changes() {
    for names in [None, Some(json!({})), Some(json!({"disk_command": ""}))] {
        assert_eq!(
            named(
                &ev(json!({"disk_gb": 35.0}), &[], names.clone()),
                "DISK_LOW"
            )[0]["command"],
            Value::Null,
            "{names:?}"
        );
        assert_eq!(
            named(
                &ev(
                    json!({"disk_gb": 100.0, "cleanup": cl()}),
                    &[],
                    names.clone()
                ),
                "CLEANUP_LIST"
            )[0]["command"],
            "mm cleanup",
            "{names:?}"
        );
    }
}

// from tests/test_guard_settings.py: DiskCommand.test_cleanup_list_names_the_profile_command
#[test]
fn cleanup_list_names_the_profile_command() {
    for (disk, level) in [(45.0, "ATTENTION"), (100.0, "INFO")] {
        let c = named(
            &ev(
                json!({"disk_gb": disk, "cleanup": cl()}),
                &[],
                Some(json!({"disk_command": CMD})),
            ),
            "CLEANUP_LIST",
        );
        let got: Vec<(Value, Value)> = c
            .iter()
            .map(|x| (x["level"].clone(), x["command"].clone()))
            .collect();
        assert_eq!(got, vec![(json!(level), json!(CMD))]);
    }
}

// from tests/test_guard_settings.py: DiskCommand.test_other_disk_alerts_keep_their_commands
#[test]
fn other_disk_alerts_keep_their_commands() {
    let conds = ev(
        json!({"disk_gb": 50.0, "disk_rate_gb_h": 5.0}),
        &[],
        Some(json!({"disk_command": CMD})),
    );
    assert_eq!(named(&conds, "DISK_TREND")[0]["command"], Value::Null);
    let trim = named(
        &ev(
            json!({"disk_gb": 35.0, "trim": {"needed_min": 70}, "trim_needed_ok": true}),
            &[],
            Some(json!({"disk_command": CMD, "trim_command": "trim-by-hand"})),
        ),
        "TRIM_NEEDED",
    );
    assert_eq!(
        trim.iter()
            .map(|x| x["command"].clone())
            .collect::<Vec<_>>(),
        vec![json!("trim-by-hand")]
    );
}

// from tests/test_guard_settings.py: DiskCommand.test_profile_default_and_schema
#[test]
fn profile_default_and_schema() {
    assert_eq!(profile_defaults()["names"]["disk_command"], "");
    let schema = schema_load("profile");
    assert_eq!(
        schema_validate(
            &json!({"name": "x", "names": {"disk_command": CMD}}),
            &schema,
            None
        ),
        Vec::<String>::new()
    );
    assert!(
        !schema_validate(
            &json!({"name": "x", "names": {"disk_command": 7}}),
            &schema,
            None
        )
        .is_empty()
    );
    let example = load_toml(&code_dir().join("profiles").join("example.toml"));
    assert!(
        example["names"]
            .get("disk_command")
            .is_some_and(Value::is_string),
        "the example profile shows the key"
    );
}

// ------------------------------------------------------------------------------------------- 3. slots.red_comp_mb

// from tests/test_guard_settings.py: RedCompressor.test_default_is_off
#[test]
fn red_comp_default_is_off() {
    let s = base_settings(json!({}));
    assert_eq!(s["slots.red_comp_mb"], 0);
    let r = classify(&window(json!({"comp_mb": 99999})), &s, Some(100.0), false);
    assert_eq!(
        (&r[0], &r[1]),
        (&json!("AMBER"), &json!(["compressor 99999 MB"]))
    );
}

// from tests/test_guard_settings.py: RedCompressor.test_default_keeps_a_steady_large_compressor_amber
// (classify part; the `mmsuper.critical` assertion belongs to the supervisor tests)
#[test]
fn red_comp_default_keeps_a_steady_large_compressor_amber() {
    let s = base_settings(json!({}));
    for comp in [99999, 100000, 100001, 120000, 250000] {
        let r = classify(&window(json!({"comp_mb": comp})), &s, Some(100.0), false);
        assert_eq!(
            r,
            json!(["AMBER", [format!("compressor {comp} MB")], true]),
            "comp_mb={comp}"
        );
    }
}

// from tests/test_guard_settings.py: RedCompressor.test_zero_is_off_at_any_size
#[test]
fn red_comp_zero_is_off_at_any_size() {
    let s = set(json!({"slots.red_comp_mb": 0}));
    assert_eq!(
        state2(&window(json!({"comp_mb": 250000})), &s, Some(100.0)),
        json!(["AMBER", ["compressor 250000 MB"]])
    );
}

// from tests/test_guard_settings.py: RedCompressor.test_the_top_of_the_range_is_a_real_ceiling
#[test]
fn red_comp_the_top_of_the_range_is_a_real_ceiling() {
    let s = set(json!({"slots.red_comp_mb": 100000}));
    assert_eq!(
        state2(&window(json!({"comp_mb": 100000})), &s, Some(100.0)),
        json!(["AMBER", ["compressor 100000 MB"]])
    );
    assert_eq!(
        state2(&window(json!({"comp_mb": 100001})), &s, Some(100.0)),
        json!(["RED", ["compressor at 100001 MB (near its ceiling)"]])
    );
}

// from tests/test_guard_settings.py: RedCompressor.test_over_the_value_is_red_with_its_reason
#[test]
fn red_comp_over_the_value_is_red_with_its_reason() {
    let s = set(json!({"slots.red_comp_mb": 6000}));
    assert_eq!(
        state2(&window(json!({"comp_mb": 6000.4})), &s, Some(100.0)),
        json!(["RED", ["compressor at 6000 MB (near its ceiling)"]])
    );
    assert_eq!(
        state2(&window(json!({"comp_mb": 7000})), &s, Some(100.0)),
        json!(["RED", ["compressor at 7000 MB (near its ceiling)"]])
    );
}

// from tests/test_guard_settings.py: RedCompressor.test_at_or_under_the_value_is_not_red
#[test]
fn red_comp_at_or_under_the_value_is_not_red() {
    let s = set(json!({"slots.red_comp_mb": 6000}));
    for (comp, want) in [
        (6000, json!(["AMBER", ["compressor 6000 MB"]])),
        (5000, json!(["GREEN", ["all readings in the green band"]])),
    ] {
        assert_eq!(
            state2(&window(json!({"comp_mb": comp})), &s, Some(100.0)),
            want,
            "comp={comp}"
        );
    }
}

// from tests/test_guard_settings.py: RedCompressor.test_a_missing_compressor_reading_never_fires
#[test]
fn red_comp_a_missing_compressor_reading_never_fires() {
    let s = set(json!({"slots.red_comp_mb": 1}));
    assert_ne!(
        classify(&window(json!({"comp_mb": null})), &s, Some(100.0), false)[0],
        "RED"
    );
}

// from tests/test_guard_settings.py: RedCompressor.test_range
#[test]
fn red_comp_range() {
    for bad in [json!(-1), json!(100001), json!("6000"), json!(true)] {
        assert!(
            !validate(&set(json!({"slots.red_comp_mb": bad}))).is_empty(),
            "{bad}"
        );
    }
    for good in [0, 1, 6000, 100000] {
        assert_eq!(
            validate(&set(json!({"slots.red_comp_mb": good}))),
            Vec::<String>::new(),
            "{good}"
        );
    }
}

// ------------------------------------------------------------------------------------------- 4. slots.green_disk_gb

// from tests/test_guard_settings.py: GreenDisk.test_zero_follows_recover_gb
#[test]
fn green_disk_zero_follows_recover_gb() {
    let s = base_settings(json!({}));
    assert_eq!(
        (&s["slots.green_disk_gb"], &s["disk.recover_gb"]),
        (&json!(0), &json!(45))
    );
    assert_eq!(
        state2(&window(json!({})), &s, Some(44.9)),
        json!(["STEADY", ["disk under 45 GB"]])
    );
    assert_eq!(
        classify(&window(json!({})), &s, Some(45.0), false)[0],
        "GREEN"
    );
}

// from tests/test_guard_settings.py: GreenDisk.test_own_value_replaces_recover_gb_for_green
#[test]
fn green_disk_own_value_replaces_recover_gb_for_green() {
    let s = set(json!({"slots.green_disk_gb": 30}));
    assert_eq!(
        classify(&window(json!({})), &s, Some(44.0), false)[0],
        "GREEN"
    );
    assert_eq!(
        classify(&window(json!({})), &s, Some(30.0), false)[0],
        "GREEN"
    );
    assert_eq!(
        state2(&window(json!({})), &s, Some(29.9)),
        json!(["STEADY", ["disk under 30 GB"]])
    );
    assert_eq!(
        classify(&window(json!({})), &s, Some(19.0), false)[0],
        "RED"
    ); // red_disk_gb 20 still holds
}

// from tests/test_guard_settings.py: GreenDisk.test_a_higher_value_holds_green_longer
#[test]
fn green_disk_a_higher_value_holds_green_longer() {
    let s = set(json!({"slots.green_disk_gb": 80}));
    assert_eq!(
        state2(&window(json!({})), &s, Some(79.0)),
        json!(["STEADY", ["disk under 80 GB"]])
    );
    assert_eq!(
        classify(&window(json!({})), &s, Some(80.0), false)[0],
        "GREEN"
    );
}

// from tests/test_guard_settings.py: GreenDisk.test_no_disk_reading_does_not_block_green
#[test]
fn green_disk_no_disk_reading_does_not_block_green() {
    assert_eq!(
        classify(
            &window(json!({})),
            &set(json!({"slots.green_disk_gb": 80})),
            None,
            false
        )[0],
        "GREEN"
    );
}

// from tests/test_guard_settings.py: GreenDisk.test_range_and_pair
#[test]
fn green_disk_range_and_pair() {
    for bad in [json!(-1), json!(10001), json!("30")] {
        assert!(
            !validate(&set(json!({"slots.green_disk_gb": bad}))).is_empty(),
            "{bad}"
        );
    }
    assert_eq!(
        validate(&set(json!({"slots.green_disk_gb": 0}))),
        Vec::<String>::new()
    );
    assert_eq!(
        validate(&set(json!({"slots.green_disk_gb": 20}))),
        Vec::<String>::new()
    ); // = red_disk_gb
    assert_eq!(
        validate(&set(json!({"slots.green_disk_gb": 10000}))),
        Vec::<String>::new()
    );
    assert_eq!(
        validate(&set(json!({"slots.green_disk_gb": 19.9}))),
        vec!["slots.green_disk_gb must be 0 or >= slots.red_disk_gb"]
    );
    assert_eq!(
        validate(&set(
            json!({"slots.green_disk_gb": 5, "slots.red_disk_gb": 0})
        )),
        Vec::<String>::new()
    );
}

// ------------------------------------------------------------------------------------------- defaults change nothing

// from tests/test_guard_settings.py: DefaultsChangeNothing.test_new_defaults
#[test]
fn defaults_new_defaults() {
    let d = defaults();
    assert_eq!(
        [
            &d["slots.red_comp_mb"],
            &d["slots.green_disk_gb"],
            &d["pause_newest_call.max_minutes"]
        ],
        [&json!(0), &json!(0), &json!(0)]
    );
    assert_eq!(validate(&d), Vec::<String>::new());
}

// from tests/test_guard_settings.py: DefaultsChangeNothing.test_classify_is_the_same_without_the_new_keys
data_test! {
    fn defaults_classify_is_the_same_without_the_new_keys(data) {
        // Last good settings saved by an older table (without the new keys) are restored over the defaults, so they
        // give the same state and reasons as the defaults.
        let new = base_settings(json!({}));
        let old = restored_without(data, &["slots.red_comp_mb", "slots.green_disk_gb"]);
        assert_eq!(old, new);
        let cases = [window(json!({})), window(json!({"comp_mb": 9000})), window(json!({"free_pct": 30})),
                     window(json!({"pressure": 4})), window(json!({"free_pct": 52}))];
        for w in &cases {
            for disk in [None, Some(15.0), Some(41.0), Some(44.9), Some(45.0), Some(100.0)] {
                assert_eq!(classify(w, &new, disk, false), classify(w, &old, disk, false));
            }
        }
    }
}
