// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_metrics.py (Prometheus text: core/mmprometheus.py; crate mm-export, C12).
//!
//! Prometheus format, unit conversions, unknown and stale data, bounded hostile files, and the fleet export without
//! network. NOT-PORTED.md lists the CLI cases, the Supervisor case and the values JSON cannot hold.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::Path;
use std::time::{Duration, Instant};

use mm_tests_ext::prom::{MID, NOW, document, machine, metric, resource};
use mm_tests_ext::{TempDir, base_settings, data_test, machine_config, stamp};
use regex::Regex;
use serde_json::{Map, Value, json};

#[path = "common/export_api.rs"]
mod api;

/// `Export.text(status, resources, peers, now)`.
fn text(status: Option<Value>, resources: Option<Value>) -> String {
    text_at(status, resources, NOW)
}

fn text_at(status: Option<Value>, resources: Option<Value>, now: f64) -> String {
    api::render(
        MID,
        &status.unwrap_or_else(|| machine(&[])),
        &resources.unwrap_or(Value::Null),
        &[],
        now,
        &base_settings(&[]),
        &[],
    )
    .0
}

fn almost(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-7 * b.abs().max(1.0)
}

const M: (&str, &str) = ("machine_id", MID);

/// test_metrics.py Export.test_machine_values_use_ratios_and_byte_units
#[test]
fn machine_values_use_ratios_and_byte_units() {
    let t = text(None, None);
    for (name, expected) in [
        ("memory_available_ratio", 0.5),
        ("cpu_busy_ratio", 0.4127),
        ("swap_used_bytes", 100.0 * 1_048_576.0),
        ("memory_size_bytes", 32768.0 * 1_048_576.0),
        ("storage_size_bytes", 994.7e9),
        ("storage_available_bytes", 210.4e9),
        ("queue_slots", 6.0),
        ("queue_running_calls", 2.0),
    ] {
        let got = metric(&t, name, &[M]);
        assert!(almost(got, expected), "{name}: {got} != {expected}");
    }
    assert_eq!(metric(&t, "alerts_active", &[M, ("level", "ACTION")]), 0.0);
}

/// test_metrics.py Export.test_linux_psi_and_optional_mac_segment_metrics
#[test]
fn linux_psi_and_optional_mac_segment_metrics() {
    let t = text(
        Some(machine(&[(
            "readings",
            json!({"psi_some_pct": 2.5, "psi_full_pct": 0, "seg_pct": 10}),
        )])),
        None,
    );
    assert_eq!(metric(&t, "memory_psi_some_ratio", &[M]), 0.025);
    assert_eq!(metric(&t, "memory_psi_full_ratio", &[M]), 0.0);
    assert_eq!(metric(&t, "compressor_segments_ratio", &[M]), 0.1);
}

/// test_metrics.py Export.test_unknown_invalid_and_nonfinite_measurements_are_not_zero (the NaN and 10**1000
/// readings are not JSON: NOT-PORTED.md; their keys are left out, so their series must still be absent)
#[test]
fn unknown_invalid_and_nonfinite_measurements_are_not_zero() {
    let readings =
        json!({"free_pct": null, "cpu_pct": true, "swap_used_mb": -1, "psi_some_pct": 101});
    let t = text(Some(machine(&[("readings", readings)])), None);
    for name in [
        "memory_available_ratio",
        "cpu_busy_ratio",
        "compressor_bytes",
        "swap_used_bytes",
        "memory_psi_some_ratio",
        "cpu_system_ratio",
    ] {
        assert!(!t.contains(&format!("machine_manager_{name}")), "{name}");
    }
}

/// test_metrics.py Export.test_stale_and_far_future_status_export_only_health_and_source_time
#[test]
fn stale_and_far_future_status_export_only_health_and_source_time() {
    for timestamp in [NOW - 10000.0, NOW + 6.0] {
        let t = text(Some(machine(&[("time", json!(timestamp))])), None);
        assert_eq!(metric(&t, "machine_status_fresh", &[M]), 0.0, "{timestamp}");
        assert_eq!(metric(&t, "machine_state", &[M, ("state", "UNKNOWN")]), 1.0);
        assert_eq!(
            metric(&t, "machine_status_timestamp_seconds", &[M]),
            timestamp
        );
        assert!(!t.contains("machine_manager_storage_available_bytes"));
        assert!(!t.contains("machine_manager_queue_slots"));
    }
}

/// test_metrics.py Export.test_valid_state_and_mode_are_one_hot
#[test]
fn valid_state_and_mode_are_one_hot() {
    let t = text(
        Some(machine(&[("state", json!("RED")), ("mode", json!("off"))])),
        None,
    );
    assert_eq!(metric(&t, "machine_state", &[M, ("state", "RED")]), 1.0);
    assert_eq!(metric(&t, "machine_state", &[M, ("state", "GREEN")]), 0.0);
    assert_eq!(metric(&t, "machine_mode", &[M, ("mode", "off")]), 1.0);
    assert_eq!(metric(&t, "machine_mode", &[M, ("mode", "act")]), 0.0);
}

/// test_metrics.py Export.test_bad_identity_version_kind_or_time_cannot_be_healthy
#[test]
fn bad_identity_version_kind_or_time_cannot_be_healthy() {
    for (k, v) in [
        ("machine_id", json!("someone-else")),
        ("schema_version", json!(true)),
        ("schema_version", json!(2)),
        ("kind", json!("pool")),
        ("time", json!(true)),
        ("time", json!(-1)),
        ("state", json!("invented")),
    ] {
        let t = text(Some(machine(&[(k, v.clone())])), None);
        assert_eq!(metric(&t, "machine_status_fresh", &[M]), 0.0, "{k}={v}");
        assert_eq!(
            metric(&t, "snapshot_valid", &[("source", "status")]),
            0.0,
            "{k}={v}"
        );
    }
}

/// test_metrics.py Export.test_resource_capacity_keeps_units_and_boolean_values
#[test]
fn resource_capacity_keeps_units_and_boolean_values() {
    let slots = resource(&[
        ("id", json!("slots")),
        (
            "capacity",
            json!({"unit": "slots", "total": 8, "left": 4, "reserve": 1}),
        ),
    ]);
    let t = text(None, Some(document(&[resource(&[]), slots], &[])));
    let labels = [
        M,
        ("resource", "pool"),
        ("id", "workers"),
        ("location", "cloud"),
        ("parent", ""),
    ];
    let with_unit: Vec<(&str, &str)> = labels
        .iter()
        .copied()
        .chain([("unit", "credits")])
        .collect();
    assert_eq!(metric(&t, "resource_capacity_left", &with_unit), 80.0);
    assert_eq!(metric(&t, "resource_running", &labels), 2.0);
    let with_key: Vec<(&str, &str)> = labels.iter().copied().chain([("key", "busy")]).collect();
    assert_eq!(metric(&t, "resource_value", &with_key), 1.0);
    assert!(t.contains("unit=\"slots\""));
}

/// test_metrics.py Export.test_stale_resource_file_cannot_refresh_itself_with_record_time
#[test]
fn stale_resource_file_cannot_refresh_itself_with_record_time() {
    let doc = document(
        &[resource(&[("time", json!(NOW))])],
        &[("time", json!(NOW - 10000.0))],
    );
    let t = text(None, Some(doc));
    assert!(t.contains("machine_manager_resource_fresh"));
    assert!(!t.contains("machine_manager_resource_capacity_left"));
}

/// test_metrics.py Export.test_source_read_freshness_and_future_timestamp_are_checked
#[test]
fn source_read_freshness_and_future_timestamp_are_checked() {
    for (k, v) in [
        ("read_time", json!(NOW - 61.0)),
        ("read_time", json!(NOW + 6.0)),
        ("read_time", Value::Null),
        ("state", json!("UNKNOWN")),
    ] {
        let t = text(None, Some(document(&[resource(&[(k, v.clone())])], &[])));
        assert!(
            !t.contains("machine_manager_resource_capacity_left"),
            "{k}={v}"
        );
    }
}

/// test_metrics.py Export.test_missing_resources_do_not_hide_a_healthy_machine
#[test]
fn missing_resources_do_not_hide_a_healthy_machine() {
    let (t, healthy) = api::render(
        MID,
        &machine(&[]),
        &Value::Null,
        &[],
        NOW,
        &base_settings(&[]),
        &[],
    );
    assert!(healthy);
    assert_eq!(
        metric(&t, "snapshot_valid", &[("source", "resources")]),
        0.0
    );
    assert!(t.contains("machine_manager_memory_available_ratio"));
}

/// test_metrics.py Export.test_unthresholded_resources_export_numeric_values_only
#[test]
fn unthresholded_resources_export_numeric_values_only() {
    let values = json!([{"key": "used_5h_pct", "value": 60}, {"key": "executable", "value": "/opt/do-not-run"},
                        {"key": "token", "value": "secret-text"}]);
    let t = text(
        None,
        Some(document(
            &[resource(&[("state", Value::Null), ("values", values)])],
            &[],
        )),
    );
    assert!(t.contains("key=\"used_5h_pct\""));
    assert!(!t.contains("secret-text"));
    assert!(!t.contains("do-not-run"));
}

/// test_metrics.py Export.test_labels_are_masked_escaped_and_never_interpreted_as_metric_names
#[test]
fn labels_are_masked_escaped_and_never_interpreted_as_metric_names() {
    let token = format!("{}{}{}", "gh", "p_", "a".repeat(36)); // built at run time (test_public)
    let rec = resource(&[
        ("id", json!(format!("worker\"\\\n{token}"))),
        ("why", json!("sensitive note")),
        ("values", json!([{"key": token, "value": 1}])),
    ]);
    let t = text(None, Some(document(&[rec], &[])));
    assert!(!t.contains(&token));
    assert!(!t.contains("sensitive note"));
    assert!(Regex::new(r#"worker\\"\\\\?"#).unwrap().is_match(&t), "{t}");
    let shape = Regex::new(
        r#"^machine_manager_[a-z0-9_]+\{(?:[a-z_]+="(?:[^"\\]|\\[\\"n])*",?)*\} [-+0-9.e]+$"#,
    )
    .unwrap();
    for line in t.lines().filter(|l| !l.starts_with('#')) {
        assert!(shape.is_match(line), "{line}");
    }
}

/// test_metrics.py Export.test_duplicate_records_and_cleaned_ids_never_duplicate_series
#[test]
fn duplicate_records_and_cleaned_ids_never_duplicate_series() {
    let recs = [
        resource(&[("id", json!("a\nb"))]),
        resource(&[("id", json!("a\tb"))]),
        resource(&[("id", json!("same")), ("parent", json!("pool-a"))]),
        resource(&[("id", json!("same")), ("parent", json!("pool-b"))]),
    ];
    let t = text(None, Some(document(&recs, &[])));
    let lines: Vec<&str> = t
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit_once(' ').unwrap().0)
        .collect();
    let unique: std::collections::BTreeSet<&&str> = lines.iter().collect();
    assert_eq!(lines.len(), unique.len());
    assert!(t.contains("parent=\"pool-a\""));
    assert!(t.contains("parent=\"pool-b\""));
}

/// test_metrics.py Export.test_record_and_value_caps_bound_series_counts
#[test]
fn record_and_value_caps_bound_series_counts() {
    let mut records: Vec<Value> = (0..1005)
        .map(|i| resource(&[("id", json!(format!("worker-{i}")))]))
        .collect();
    records[0]["values"] = json!(
        (0..100)
            .map(|i| json!({"key": format!("v{i}"), "value": i}))
            .collect::<Vec<_>>()
    );
    let t = text(None, Some(document(&records, &[])));
    assert!(!t.contains("id=\"worker-999\""));
    assert!(!t.contains("key=\"v64\""));
    assert!(t.contains("key=\"v63\""));
    assert!(t.len() < 3 << 20);
}

/// test_metrics.py Export.test_exposition_is_deterministic_and_declares_each_family_once
#[test]
fn exposition_is_deterministic_and_declares_each_family_once() {
    let t = text(None, Some(document(&[resource(&[])], &[])));
    assert_eq!(t, text(None, Some(document(&[resource(&[])], &[]))));
    let names: Vec<&str> = t
        .lines()
        .filter(|l| l.starts_with("# TYPE"))
        .map(|l| l.split_whitespace().nth(2).unwrap())
        .collect();
    let unique: std::collections::BTreeSet<&&str> = names.iter().collect();
    assert_eq!(names.len(), unique.len());
    assert!(t.ends_with('\n'));
}

/// test_metrics.py Export.test_snapshot_reader_rejects_malformed_unbounded_or_ambiguous_json
#[test]
fn snapshot_reader_rejects_malformed_unbounded_or_ambiguous_json() {
    let d = TempDir::new("metrics");
    let path = d.join("snapshot.json");
    let deep = format!("{}0{}", "[".repeat(40), "]".repeat(40));
    let long = format!("\"{}\"", "x".repeat(1000));
    for raw in [
        &br#"{"x":1,"x":2}"#[..],
        br#"{"x":NaN}"#,
        br#"{"x":1e999}"#,
        deep.as_bytes(),
        long.as_bytes(),
        b"\xff",
        b"not json",
    ] {
        std::fs::write(&path, raw).unwrap();
        assert!(
            api::read_snapshot(&path, 512).is_null(),
            "{}",
            String::from_utf8_lossy(&raw[..raw.len().min(40)])
        );
    }
    std::fs::write(&path, r#"{"ok":0}"#).unwrap();
    assert_eq!(api::read_snapshot(&path, 512), json!({"ok": 0}));
}

/// test_metrics.py Export.test_snapshot_reader_never_follows_links_or_waits_on_special_files
#[test]
fn snapshot_reader_never_follows_links_or_waits_on_special_files() {
    let d = TempDir::new("metrics");
    let target = d.join("target");
    std::fs::write(&target, r#"{"ok":1}"#).unwrap();
    let link = d.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let fifo = d.join("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let started = Instant::now();
    for path in [
        link.as_path(),
        fifo.as_path(),
        d.path(),
        d.join("missing").as_path(),
    ] {
        assert!(
            api::read_snapshot(path, 512).is_null(),
            "{}",
            path.display()
        );
    }
    assert!(started.elapsed() < Duration::from_millis(500));
}

data_test!(
    /// test_metrics.py Export.test_collected_peers_export_memory_cpu_and_storage_without_network (the fleet's
    /// status_url is example.invalid; export reads files only)
    collected_peers_export_memory_cpu_and_storage_without_network,
    |t| {
        let mut profile: Map<String, Value> = t.profile();
        profile.insert("machines".into(), json!([machine_config("remote-a", &[]), machine_config("remote-b", &[])]));
        let remote = machine(&[("machine_id", json!("remote-a")), ("readings", json!({"free_pct": 80, "cpu_pct": 12.5}))]);
        t.write(&t.path(&["status.json"]), &machine(&[]).to_string());
        let fleet = stamp(
            json!({"kind": "fleet", "time": NOW, "machines": [
                {"id": "remote-a", "collected_at": NOW, "status": remote, "error": null},
                {"id": "remote-b", "collected_at": NOW, "status": null, "error": "unavailable"}]}),
            "lab1",
        );
        t.write(&t.path(&["fleet.json"]), &fleet.to_string());
        let (text, healthy) = api::export(&profile, &base_settings(&[]), NOW);
        assert!(healthy);
        assert_eq!(metric(&text, "cpu_busy_ratio", &[("machine_id", "remote-a")]), 0.125);
        assert_eq!(metric(&text, "storage_available_bytes", &[("machine_id", "remote-a")]), 210.4e9);
        assert_eq!(metric(&text, "machine_status_fresh", &[("machine_id", "remote-b")]), 0.0);
        let (expired, _) = api::export(&profile, &base_settings(&[]), NOW + 10000.0);
        assert!(!expired.contains("machine_manager_storage_available_bytes{machine_id=\"remote-a\"}"));
    }
);

/// The machine fixture is a valid stamped status record (a helper check that runs now).
#[test]
fn machine_fixture_is_stamped() {
    let m = machine(&[]);
    assert_eq!(m["machine_id"], MID);
    assert_eq!(m["schema_version"], 1);
    assert_eq!(
        document(&[resource(&[])], &[])["resources"][0]["time"],
        json!(NOW)
    );
    assert!(Path::new(&mm_tests_ext::code_dir().join("schemas")).is_dir());
}
