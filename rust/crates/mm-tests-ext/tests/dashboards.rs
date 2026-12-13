// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_dashboards.py: keep the shipped Grafana dashboards compatible with the exporter (crate
//! mm-export, C12) and with the Prometheus rule tests. Only `dashboard_metric_families_are_exported` needs C12; the
//! others read the shipped files and run now.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "common/export_api.rs"]
mod api;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mm_tests_ext::prom::{MID, NOW, document, machine, resource};
use mm_tests_ext::{base_settings, code_dir, fx};
use regex::Regex;
use serde_json::{Value, json};

fn read_json(rel: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(code_dir().join(rel)).unwrap()).unwrap()
}

/// `sorted((CODE / "monitoring/grafana/dashboards").glob("*.json"))`: (file name, document).
fn dashboards() -> Vec<(String, Value)> {
    let dir = code_dir().join("monitoring/grafana/dashboards");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            (
                name,
                serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap(),
            )
        })
        .collect()
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}

/// The expression of panel `id` with `$job`, `${instance}` and `${machine}` filled as the test does.
fn panel_expr(dashboard: &str, id: i64) -> String {
    let board = read_json(dashboard);
    let panel = arr(&board["panels"])
        .iter()
        .find(|p| p["id"] == json!(id))
        .unwrap();
    let mut e = panel["targets"][0]["expr"]
        .as_str()
        .unwrap()
        .replace("$job", "machine-manager");
    for variable in ["instance", "machine"] {
        e = e.replace(&format!("${{{variable}}}"), ".*");
    }
    e
}

fn rule_case(name: &str) -> Value {
    let fixtures = read_json("monitoring/tests/alerts.test.yml");
    arr(&fixtures["tests"])
        .iter()
        .find(|t| t["name"] == name)
        .unwrap()
        .clone()
}

/// test_dashboards.py Dashboards.test_zero_storage_fixture_uses_the_shipped_dashboard_query
#[test]
fn zero_storage_fixture_uses_the_shipped_dashboard_query() {
    let expression = panel_expr("monitoring/grafana/dashboards/fleet.json", 8);
    let case = rule_case("zero storage size remains unknown");
    let want = json!({"expr": expression, "eval_time": "20m", "exp_samples": []});
    assert!(arr(&case["promql_expr_test"]).contains(&want), "{want}");
}

/// test_dashboards.py Dashboards.test_zero_filesystem_fixture_uses_the_shipped_storage_query
#[test]
fn zero_filesystem_fixture_uses_the_shipped_storage_query() {
    let expression = panel_expr("monitoring/grafana/dashboards/storage.json", 6);
    let case = rule_case("zero filesystem size remains unknown");
    let want = json!({"expr": expression, "eval_time": "30m", "exp_samples": []});
    assert!(arr(&case["promql_expr_test"]).contains(&want), "{want}");
}

/// test_dashboards.py Dashboards.test_dashboard_metric_families_are_exported
#[test]
fn dashboard_metric_families_are_exported() {
    let source = machine(&[(
        "readings",
        json!({"free_pct": 50, "cpu_pct": 30, "sys_pct": 5, "comp_mb": 10, "swap_used_mb": 2, "psi_some_pct": 1,
               "psi_full_pct": 0}),
    )]);
    let storage = [(MID, fx::snapshot(), true)];
    let (text, _) = api::render(
        MID,
        &source,
        &document(&[resource(&[])], &[]),
        &[],
        NOW,
        &base_settings(&[]),
        &storage,
    );
    let exported: BTreeSet<String> = Regex::new(r"(?m)^# TYPE (machine_manager_\w+)")
        .unwrap()
        .captures_iter(&text)
        .map(|c| c[1].to_string())
        .collect();
    let name = Regex::new(r"\bmachine_manager_\w+").unwrap();
    for (file, board) in dashboards() {
        for panel in arr(&board["panels"]) {
            for target in arr(&panel["targets"]) {
                let names: BTreeSet<String> = name
                    .find_iter(target["expr"].as_str().unwrap())
                    .map(|m| m.as_str().to_string())
                    .collect();
                let missing: Vec<&String> = names.difference(&exported).collect();
                assert!(
                    missing.is_empty(),
                    "{file} {}: dashboard uses a metric the exporter did not emit: {missing:?}",
                    panel["title"]
                );
            }
        }
    }
}

/// test_dashboards.py Dashboards.test_dashboard_queries_keep_producer_and_machine_filters
#[test]
fn dashboard_queries_keep_producer_and_machine_filters() {
    let agg = Regex::new(r"\b(rate|increase|sum)\s*\(").unwrap();
    let or_zero = Regex::new(r"\bor\s+(vector\s*\(\s*0|0\b)").unwrap();
    let dir = code_dir().join("monitoring/grafana/dashboards");
    for (file, board) in dashboards() {
        let raw = std::fs::read_to_string(dir.join(&file)).unwrap();
        assert!(
            !raw.contains(":regex"),
            "{file}: Prometheus must escape selected label values"
        );
        for panel in arr(&board["panels"]) {
            let what = format!("{file} {}", panel["title"]);
            for target in arr(&panel["targets"]) {
                let expr = target["expr"].as_str().unwrap();
                assert!(expr.contains("job=\"$job\""), "{what}");
                assert!(expr.contains("instance=~\"${instance}\""), "{what}");
                if expr.contains("machine_manager_") && !expr.contains("snapshot_valid") {
                    assert!(expr.contains("machine_id=~\"${machine}\""), "{what}");
                }
                assert!(!agg.is_match(expr), "{what}");
                assert!(!or_zero.is_match(expr), "{what}");
            }
            if panel["type"] == "timeseries" {
                assert_eq!(
                    panel["fieldConfig"]["defaults"]["custom"]["spanNulls"],
                    json!(false),
                    "{what}"
                );
            }
        }
    }
}

/// test_dashboards.py Dashboards.test_storage_dashboard_is_linked_and_shows_each_storage_family_without_totals
#[test]
fn storage_dashboard_is_linked_and_shows_each_storage_family_without_totals() {
    let mut boards: BTreeMap<String, Value> = dashboards().into_iter().collect();
    let storage = boards.remove("storage.json").unwrap();
    assert_eq!(storage["uid"], "mm-storage");
    let fleet = &boards["fleet.json"];
    assert!(
        arr(&fleet["links"])
            .iter()
            .any(|l| l["url"] == "/d/mm-storage")
    );
    let names = |b: &Value| {
        arr(&b["templating"]["list"])
            .iter()
            .map(|v| v["name"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&storage), names(fleet));
    let ids: BTreeSet<String> = arr(&storage["panels"])
        .iter()
        .map(|p| p["id"].to_string())
        .collect();
    assert_eq!(ids.len(), arr(&storage["panels"]).len());
    let exprs: Vec<&str> = arr(&storage["panels"])
        .iter()
        .flat_map(|p| {
            arr(&p["targets"])
                .iter()
                .map(|t| t["expr"].as_str().unwrap())
        })
        .collect();
    let exprs = exprs.join(" ");
    for name in [
        "snapshot_fresh",
        "snapshot_timestamp_seconds",
        "inventory_state",
        "filesystem_size_bytes",
        "filesystem_available_bytes",
        "filesystem_used_bytes",
        "device_read_bytes_per_second",
        "device_write_bytes_per_second",
        "device_read_ops_per_second",
        "device_write_ops_per_second",
    ] {
        assert!(
            exprs.contains(&format!("machine_manager_storage_{name}{{")),
            "{name}"
        );
    }
    let totals =
        Regex::new(r"\b(by|without)\s*\(|\b(avg|min|max|count|topk|bottomk|group)\s*\(").unwrap();
    assert!(!totals.is_match(&exprs));
}

/// `drops_name(step)`.
fn drops_name(step: &Value) -> bool {
    let empty = json!({});
    let options = step.get("options").unwrap_or(&empty);
    if step["id"] == "organize" {
        return options.get("excludeByName").and_then(|e| e.get("__name__")) == Some(&json!(true));
    }
    step["id"] == "filterFieldsByName"
        && options
            .get("exclude")
            .and_then(|e| e.get("names"))
            .and_then(Value::as_array)
            .is_some_and(|n| n.contains(&json!("__name__")))
}

/// test_dashboards.py Dashboards.test_merged_tables_drop_metric_names_before_joining_rows
#[test]
fn merged_tables_drop_metric_names_before_joining_rows() {
    let mut merged = 0;
    for (file, board) in dashboards() {
        for panel in arr(&board["panels"]) {
            let none = Vec::new();
            let steps = panel
                .get("transformations")
                .and_then(Value::as_array)
                .unwrap_or(&none);
            for (index, step) in steps.iter().enumerate() {
                if step["id"] == "merge" {
                    merged += 1;
                    let what = format!("{file} {}", panel["title"]);
                    assert_eq!(panel["type"], "table", "{what}");
                    assert!(
                        steps[..index].iter().any(drops_name),
                        "{what}: different __name__ values would split merged rows"
                    );
                }
            }
        }
    }
    assert!(merged >= 2);
}
