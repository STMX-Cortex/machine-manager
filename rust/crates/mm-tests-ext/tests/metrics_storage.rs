// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_metrics_storage.py (fleet storage families: core/mmprometheus_storage.py; crate mm-export,
//! C12).
//!
//! Labels and values, unknown/stale omission, opt-in emission, hostile rows, no sums, and the text budgets. The
//! Python tests patch STORAGE_TEXT_BYTES / RESPONSE_TEXT_BYTES; here `api::render_limited` passes them (a C12 test
//! hook). NOT-PORTED.md lists the NaN and infinite inputs JSON cannot hold.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

#[path = "common/export_api.rs"]
mod api;

use std::collections::BTreeSet;

use api::{Limits, Storage};
use mm_tests_ext::prom::{MID, NOW, document, machine, metric, resource, samples};
use mm_tests_ext::{base_settings, data_test, fx};
use regex::Regex;
use serde_json::{Value, json};

const FS: [&str; 6] = [
    "capacity_known",
    "size_bytes",
    "free_bytes",
    "available_bytes",
    "used_bytes",
    "read_only",
];
const DEV: [&str; 5] = [
    "rates_known",
    "read_bytes_per_second",
    "write_bytes_per_second",
    "read_ops_per_second",
    "write_ops_per_second",
];
const STATE: [&str; 4] = [
    "snapshot_fresh",
    "snapshot_timestamp_seconds",
    "inventory_state",
    "export_complete",
];
const RECORDS_MAX: usize = mm_storage::model::RECORDS_MAX;

fn family_set(state_only: bool) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = STATE
        .iter()
        .map(|n| format!("machine_manager_storage_{n}"))
        .collect();
    if !state_only {
        out.extend(
            FS.iter()
                .map(|f| format!("machine_manager_storage_filesystem_{f}")),
        );
        out.extend(
            DEV.iter()
                .map(|d| format!("machine_manager_storage_device_{d}")),
        );
    }
    out
}

/// FAMILIES.
fn all_families() -> BTreeSet<String> {
    family_set(false)
}

/// LINE.
fn line_re() -> Regex {
    Regex::new(
        r#"^machine_manager_[a-z0-9_]+\{(?:[a-z_]+="(?:[^"\\]|\\[\\"n])*",?)*\} [-+0-9.e]+$"#,
    )
    .unwrap()
}

/// `re.search(r"machine_manager_\w+", line).group()` (raises when absent; so does this).
fn first_name(line: &str) -> String {
    Regex::new(r"machine_manager_\w+")
        .unwrap()
        .find(line)
        .unwrap()
        .as_str()
        .to_string()
}

/// `legacy_fixture()`: the representative legacy exposition of tests/fixtures/metrics-legacy.prom.
fn legacy_fixture() -> String {
    let peers: Vec<api::Peer<'_>> = vec![
        (
            "remote-a",
            machine(&[
                ("machine_id", json!("remote-a")),
                ("readings", json!({"free_pct": 80, "cpu_pct": 12.5})),
            ]),
        ),
        ("remote-b", Value::Null),
        (
            "remote-c",
            machine(&[
                ("machine_id", json!("remote-c")),
                ("time", json!(NOW - 10000.0)),
            ]),
        ),
    ];
    let resources = document(
        &[
            resource(&[]),
            resource(&[
                ("id", json!("slots")),
                ("parent", json!("pool-a")),
                (
                    "capacity",
                    json!({"unit": "slots", "total": 8, "left": 4, "reserve": 1}),
                ),
            ]),
            resource(&[("id", json!("old")), ("read_time", json!(NOW - 1000.0))]),
        ],
        &[],
    );
    let status = machine(&[
        ("state", json!("AMBER")),
        ("mode", json!("observe")),
        (
            "readings",
            json!({"psi_some_pct": 2.5, "psi_full_pct": 0, "seg_pct": 10}),
        ),
    ]);
    api::render(
        MID,
        &status,
        &resources,
        &peers,
        NOW,
        &base_settings(&[]),
        &[],
    )
    .0
}

fn bytes_of(text: &str, families: &BTreeSet<String>) -> usize {
    text.lines()
        .filter(|l| families.contains(&first_name(l)))
        .map(|l| l.len() + 1)
        .sum()
}

/// `storage_bytes(text)`: encoded bytes of every storage-contract line (headers included), newline-terminated.
fn storage_bytes(text: &str) -> usize {
    bytes_of(text, &all_families())
}

/// `state_bytes(text)`.
fn state_bytes(text: &str) -> usize {
    bytes_of(text, &family_set(true))
}

/// `relabel(snapshot, ident)`.
fn relabel(snapshot: &Value, ident: &str) -> Value {
    let mut s = snapshot.clone();
    s["machine_id"] = json!(ident);
    s["capacity"]["machine_id"] = json!(ident);
    s["io"]["machine_id"] = json!(ident);
    s
}

/// `dense(long)`.
fn dense(long: bool) -> Value {
    let rows: Vec<Value> = (0..RECORDS_MAX)
        .map(|i| {
            let mount = format!(
                "/{}{i:03}",
                if long { "m".repeat(110) } else { "fs".into() }
            );
            fx::filesystem(
                &format!("fs-{i:03}"),
                &[&mount],
                fx::Fs {
                    group: json!(fx::group()),
                    ..fx::Fs::default()
                },
            )
        })
        .collect();
    let cases = vec!["actual-interval"; RECORDS_MAX];
    let mut io = fx::io_record(fx::MID, fx::NOW, &cases, "OK", None);
    if long {
        for row in io["devices"].as_array_mut().unwrap() {
            row["name"] = json!(format!(
                "{}{}",
                row["name"].as_str().unwrap(),
                "x".repeat(110)
            ));
        }
    }
    fx::snapshot_of(
        fx::MID,
        fx::NOW,
        Some(fx::capacity_record(
            fx::MID,
            fx::NOW,
            Some(rows),
            "OK",
            None,
        )),
        Some(io),
    )
}

/// `completeness(text, storage)`: storage_export_complete per machine.
fn completeness(text: &str, storage: &[Storage<'_>]) -> Vec<u8> {
    storage
        .iter()
        .map(|(m, _, _)| {
            let re = Regex::new(&format!(
                r#"(?m)^machine_manager_storage_export_complete\{{machine_id="{}"\}} ([01])$"#,
                regex::escape(m)
            ))
            .unwrap();
            re.captures(text).unwrap()[1].parse().unwrap()
        })
        .collect()
}

/// `render(*storage, peers=peers)`.
fn render_with(storage: &[Storage<'_>], peers: &[api::Peer<'_>], limits: Limits) -> String {
    api::render_limited(
        MID,
        &machine(&[]),
        &Value::Null,
        peers,
        NOW,
        &base_settings(&[]),
        storage,
        limits,
    )
    .0
}

fn render(storage: &[Storage<'_>]) -> String {
    render_with(storage, &[], Limits::default())
}

fn storage_limit(n: usize) -> Limits {
    Limits {
        storage_text_bytes: Some(n),
        ..Limits::default()
    }
}

fn response_limit(n: usize) -> Limits {
    Limits {
        response_text_bytes: Some(n),
        ..Limits::default()
    }
}

type Labels = Vec<(&'static str, String)>;

/// `fs_labels(name, mount, fs_type, group)`.
fn fs_labels(name: &str, mount: &str, fs_type: &str, group: &str) -> Labels {
    vec![
        ("machine_id", MID.into()),
        ("filesystem_id", fx::sid("filesystem", name)),
        ("mount", mount.into()),
        ("fs_type", fs_type.into()),
        ("capacity_group", group.into()),
    ]
}

fn root_labels() -> Labels {
    fs_labels("root", "/", "ext4", "")
}

/// `dev_labels(name)`.
fn dev_labels(name: &str) -> Labels {
    vec![
        ("machine_id", MID.into()),
        ("device_id", fx::device_id(name)),
        ("device", name.into()),
        ("scope", "whole_device".into()),
    ]
}

fn with_label(mut l: Labels, key: &'static str, value: &str) -> Labels {
    for (k, v) in &mut l {
        if *k == key {
            *v = value.into();
        }
    }
    l
}

/// `metric(text, name, **labels)` with owned label values.
fn mv(text: &str, name: &str, labels: &Labels) -> f64 {
    let l: Vec<(&str, &str)> = labels.iter().map(|(k, v)| (*k, v.as_str())).collect();
    metric(text, name, &l)
}

fn state(text: &str, ident: &str, source: &str, st: &str) -> f64 {
    metric(
        text,
        "storage_inventory_state",
        &[("machine_id", ident), ("source", source), ("state", st)],
    )
}

/// `storage_samples(text)`: storage series keys (the legacy storage_size/available families excluded).
fn storage_samples(text: &str) -> Vec<String> {
    samples(text)
        .into_keys()
        .filter(|k| {
            k.starts_with("machine_manager_storage_")
                && !k.starts_with("machine_manager_storage_size_bytes{")
                && !k.starts_with("machine_manager_storage_available_bytes{")
        })
        .collect()
}

/// `families(text)`.
fn families(text: &str) -> BTreeSet<String> {
    let all = all_families();
    Regex::new(r"(?m)^# TYPE (machine_manager_storage_\w+)")
        .unwrap()
        .captures_iter(text)
        .map(|c| c[1].to_string())
        .filter(|n| all.contains(n))
        .collect()
}

fn row_keys(text: &str) -> Vec<String> {
    samples(text)
        .into_keys()
        .filter(|k| k.contains("_filesystem_") || k.contains("_device_"))
        .collect()
}

fn fresh(snapshot: Value) -> Vec<(&'static str, Value, bool)> {
    vec![(MID, snapshot, true)]
}

// ------------------------------------------------------------------------------------------------ StorageMetrics

/// test_metrics_storage.py StorageMetrics.test_fixtures_pass_the_storage_validators_and_envelope_rules
/// (mmstorage_fleet.valid is checked in storage_fleet.rs)
#[test]
fn fixtures_pass_the_storage_validators_and_envelope_rules() {
    let snap = fx::snapshot();
    assert!(mm_storage::model::valid(&snap["capacity"]));
    assert!(mm_storage::io::valid(&snap["io"]));
    let keys: BTreeSet<&str> = snap
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "kind",
            "schema_version",
            "machine_id",
            "time",
            "capacity",
            "io"
        ])
    );
    let t = snap["capacity"]["time"]
        .as_f64()
        .unwrap()
        .min(snap["io"]["time"].as_f64().unwrap());
    assert_eq!(snap["time"], json!(t));
}

/// test_metrics_storage.py StorageMetrics.test_fresh_snapshot_exports_every_family_with_exact_labels_and_values
#[test]
fn fresh_snapshot_exports_every_family_with_exact_labels_and_values() {
    let text = render(&fresh(fx::snapshot()));
    assert_eq!(families(&text), all_families());
    assert_eq!(
        metric(&text, "storage_snapshot_fresh", &[("machine_id", MID)]),
        1.0
    );
    assert_eq!(
        metric(
            &text,
            "storage_snapshot_timestamp_seconds",
            &[("machine_id", MID)]
        ),
        NOW
    );
    assert_eq!(
        metric(&text, "storage_export_complete", &[("machine_id", MID)]),
        1.0
    );
    for source in ["capacity", "io"] {
        for (st, value) in [("OK", 1.0), ("PARTIAL", 0.0), ("UNKNOWN", 0.0)] {
            assert_eq!(state(&text, MID, source, st), value, "{source} {st}");
        }
    }
    let root = root_labels();
    for (name, value) in [
        ("capacity_known", 1.0),
        ("size_bytes", 100.0),
        ("free_bytes", 30.0),
        ("available_bytes", 20.0),
        ("used_bytes", 70.0),
        ("read_only", 0.0),
    ] {
        assert_eq!(
            mv(&text, &format!("storage_filesystem_{name}"), &root),
            value,
            "{name}"
        );
    }
    let mut big = fs_labels("large", "/large", "xfs", "");
    big.sort();
    let inner: Vec<String> = big.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
    assert!(text.contains(&format!(
        "machine_manager_storage_filesystem_size_bytes{{{}}} 9223372036854775807",
        inner.join(",")
    )));
    let busy = dev_labels("actual-interval");
    for (name, value) in [
        ("rates_known", 1.0),
        ("read_bytes_per_second", 1000.0),
        ("write_bytes_per_second", 2000.0),
        ("read_ops_per_second", 10.0),
        ("write_ops_per_second", 20.0),
    ] {
        assert_eq!(
            mv(&text, &format!("storage_device_{name}"), &busy),
            value,
            "{name}"
        );
    }
    let idle = dev_labels("idle");
    assert_eq!(
        mv(&text, "storage_device_read_bytes_per_second", &idle),
        0.0
    ); // a measured zero stays
    let line = line_re();
    for l in text.lines().filter(|l| !l.starts_with('#')) {
        assert!(line.is_match(l), "{l}");
    }
}

/// test_metrics_storage.py StorageMetrics.test_mount_is_first_sorted_alias_and_null_group_is_empty
#[test]
fn mount_is_first_sorted_alias_and_null_group_is_empty() {
    let text = render(&fresh(fx::snapshot()));
    let data = fs_labels("data", "/Volumes/Data", "apfs", &fx::group());
    assert_eq!(mv(&text, "storage_filesystem_size_bytes", &data), 100.0);
    assert!(!text.contains("mount=\"/data\""));
    assert_eq!(
        mv(&text, "storage_filesystem_size_bytes", &root_labels()),
        100.0
    );
}

/// test_metrics_storage.py StorageMetrics.test_unknown_capacity_is_omitted_never_zero
#[test]
fn unknown_capacity_is_omitted_never_zero() {
    let text = render(&fresh(fx::snapshot()));
    let remote = fs_labels("remote", "/mnt/remote", "nfs", "");
    assert_eq!(mv(&text, "storage_filesystem_capacity_known", &remote), 0.0);
    let partial = fs_labels("partial", "/srv", "ext4", "");
    assert_eq!(
        mv(&text, "storage_filesystem_capacity_known", &partial),
        0.0
    );
    assert_eq!(mv(&text, "storage_filesystem_size_bytes", &partial), 100.0);
    assert_eq!(
        mv(&text, "storage_filesystem_available_bytes", &partial),
        20.0
    );
    let series = samples(&text);
    for name in ["size_bytes", "free_bytes", "available_bytes", "used_bytes"] {
        let p = format!("machine_manager_storage_filesystem_{name}");
        assert!(
            !series
                .keys()
                .any(|k| k.starts_with(&p) && k.contains("mount=\"/mnt/remote\"")),
            "{name}"
        );
    }
    for name in ["free_bytes", "used_bytes"] {
        let p = format!("machine_manager_storage_filesystem_{name}");
        assert!(
            !series
                .keys()
                .any(|k| k.starts_with(&p) && k.contains("mount=\"/srv\"")),
            "{name}"
        );
    }
    let zero = fs_labels("zero", "/boot/efi", "vfat", "");
    assert_eq!(mv(&text, "storage_filesystem_size_bytes", &zero), 0.0); // real zero size is exported
}

/// test_metrics_storage.py StorageMetrics.test_null_read_only_and_null_rates_are_omitted
#[test]
fn null_read_only_and_null_rates_are_omitted() {
    let text = render(&fresh(fx::snapshot()));
    assert!(
        !Regex::new(r#"storage_filesystem_read_only\{[^}]*mount="/Volumes/Data""#)
            .unwrap()
            .is_match(&text)
    );
    let other = fs_labels("other", "/Volumes/Other", "apfs", &fx::group());
    assert_eq!(mv(&text, "storage_filesystem_read_only", &other), 1.0);
    for name in ["reset", "invalid-interval", "first-sample"] {
        assert_eq!(
            mv(&text, "storage_device_rates_known", &dev_labels(name)),
            0.0,
            "{name}"
        );
        let re = Regex::new(&format!(r#"_per_second\{{[^}}]*device="{name}""#)).unwrap();
        assert!(!re.is_match(&text), "{name}");
    }
}

/// test_metrics_storage.py StorageMetrics.test_stale_or_missing_snapshot_exports_only_freshness_time_and_unknown_state
#[test]
fn stale_or_missing_snapshot_exports_only_freshness_time_and_unknown_state() {
    for (snapshot, is_fresh, stamp) in [
        (fx::snapshot(), false, true),
        (Value::Null, false, false),
        (Value::Null, true, false),
        (
            fx::snapshot_of("someone-else", fx::NOW, None, None),
            true,
            false,
        ),
        (json!([]), true, false),
        (json!("snapshot"), true, false),
    ] {
        let what = format!("{snapshot:.40} fresh={is_fresh}");
        let text = render(&[(MID, snapshot, is_fresh)]);
        assert_eq!(
            metric(&text, "storage_snapshot_fresh", &[("machine_id", MID)]),
            0.0,
            "{what}"
        );
        for source in ["capacity", "io"] {
            assert_eq!(state(&text, MID, source, "UNKNOWN"), 1.0, "{what}");
            assert_eq!(state(&text, MID, source, "OK"), 0.0, "{what}");
        }
        assert_eq!(
            text.contains("storage_snapshot_timestamp_seconds"),
            stamp,
            "{what}"
        );
        assert!(!text.contains("storage_export_complete"), "{what}");
        assert!(
            !samples(&text)
                .keys()
                .any(|k| k.starts_with("machine_manager_storage_filesystem_")
                    || k.starts_with("machine_manager_storage_device_")),
            "{what}"
        );
    }
}

/// test_metrics_storage.py StorageMetrics.test_partial_and_unknown_inventories_keep_their_state
#[test]
fn partial_and_unknown_inventories_keep_their_state() {
    let snap = fx::snapshot_of(
        fx::MID,
        fx::NOW,
        Some(fx::capacity_record(
            fx::MID,
            fx::NOW,
            None,
            "PARTIAL",
            Some("timeout"),
        )),
        Some(fx::io_record(
            fx::MID,
            fx::NOW,
            &fx::IO_CASES,
            "UNKNOWN",
            Some("truncated"),
        )),
    );
    let text = render(&fresh(snap));
    assert_eq!(state(&text, MID, "capacity", "PARTIAL"), 1.0);
    assert_eq!(state(&text, MID, "io", "UNKNOWN"), 1.0);
    assert_eq!(
        mv(&text, "storage_filesystem_size_bytes", &root_labels()),
        100.0
    );
    assert!(!text.contains("machine_manager_storage_device_"));
}

/// test_metrics_storage.py StorageMetrics.test_only_listed_machines_get_series
#[test]
fn only_listed_machines_get_series() {
    let text = render(&[(MID, fx::snapshot(), true), ("peer-b", Value::Null, false)]);
    assert!(text.contains("storage_snapshot_fresh{machine_id=\"peer-b\"} 0"));
    assert!(!text.contains("machine_id=\"peer-c\""));
    let re = Regex::new(&format!(r#"machine_id="({MID}|peer-b)""#)).unwrap();
    for line in storage_samples(&text) {
        assert!(re.is_match(&line), "{line}");
    }
    let peers = [("peer-c", machine(&[("machine_id", json!("peer-c"))]))];
    let text = render_with(&[], &peers, Limits::default());
    assert!(
        families(&text).is_empty(),
        "no storage tuples means no storage series at all"
    );
    assert!(
        !Regex::new(r#"storage_snapshot_\w+\{machine_id="peer-c""#)
            .unwrap()
            .is_match(&text)
    );
}

/// test_metrics_storage.py StorageMetrics.test_peer_snapshot_keeps_its_own_identity
#[test]
fn peer_snapshot_keeps_its_own_identity() {
    let peer = fx::snapshot_of("peer-b", fx::NOW, None, None);
    let text = render(&[(MID, fx::snapshot(), true), ("peer-b", peer, true)]);
    let peer_root = with_label(root_labels(), "machine_id", "peer-b");
    assert_eq!(
        mv(&text, "storage_filesystem_size_bytes", &peer_root),
        100.0
    );
    assert_eq!(
        mv(&text, "storage_filesystem_size_bytes", &root_labels()),
        100.0
    );
}

/// test_metrics_storage.py StorageMetrics.test_legacy_output_is_byte_identical_without_storage (`storage=()` and
/// `storage=iter(())` are the same empty slice here)
#[test]
fn legacy_output_is_byte_identical_without_storage() {
    let s = base_settings(&[]);
    let legacy = api::render(MID, &machine(&[]), &Value::Null, &[], NOW, &s, &[]);
    assert_eq!(
        legacy,
        api::render(MID, &machine(&[]), &Value::Null, &[], NOW, &s, &[])
    );
    assert!(families(&legacy.0).is_empty());
    let with_storage = api::render(
        MID,
        &machine(&[]),
        &Value::Null,
        &[],
        NOW,
        &s,
        &fresh(fx::snapshot()),
    );
    assert_eq!(
        with_storage.1, legacy.1,
        "storage never changes the local health exit"
    );
    let all = all_families();
    let old: Vec<&str> = with_storage
        .0
        .lines()
        .filter(|l| !all.contains(&first_name(l)))
        .collect();
    assert_eq!(old, legacy.0.lines().collect::<Vec<_>>());
}

/// test_metrics_storage.py StorageMetrics.test_labels_are_masked_cleaned_and_escaped
#[test]
fn labels_are_masked_cleaned_and_escaped() {
    let token = format!("gh{}{}", "p_", "a".repeat(36));
    let mut snap = fx::snapshot();
    for f in snap["capacity"]["filesystems"].as_array_mut().unwrap() {
        if f["mounts"] == json!(["/"]) {
            f["mounts"] = json!([format!("/odd\"\\\n{token}")]);
            f["fs_type"] = json!(format!("ext4\t{token}"));
            break;
        }
    }
    snap["io"]["devices"][0]["name"] = json!(format!("disk {token}"));
    let text = render(&fresh(snap));
    assert!(!text.contains(&token));
    assert!(text.contains(r#"mount="/odd\"\\?"#));
    let line = line_re();
    for l in text.lines().filter(|l| !l.starts_with('#')) {
        assert!(line.is_match(l), "{l}");
    }
}

/// test_metrics_storage.py StorageMetrics.test_duplicate_tuples_rows_and_colliding_labels_never_duplicate_series
#[test]
fn duplicate_tuples_rows_and_colliding_labels_never_duplicate_series() {
    let mut snap = fx::snapshot();
    let fs0 = snap["capacity"]["filesystems"][0].clone();
    snap["capacity"]["filesystems"]
        .as_array_mut()
        .unwrap()
        .push(fs0);
    let dev0 = snap["io"]["devices"][0].clone();
    snap["io"]["devices"].as_array_mut().unwrap().push(dev0);
    let text = render(&[
        (MID, snap.clone(), true),
        (MID, snap, true),
        (MID, Value::Null, false),
    ]);
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.rsplit_once(' ').unwrap().0)
        .collect();
    assert_eq!(lines.len(), lines.iter().collect::<BTreeSet<_>>().len());
    let names: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("# TYPE"))
        .map(|l| l.split_whitespace().nth(2).unwrap())
        .collect();
    assert_eq!(names.len(), names.iter().collect::<BTreeSet<_>>().len());
    assert_eq!(
        metric(&text, "storage_snapshot_fresh", &[("machine_id", MID)]),
        1.0
    ); // first tuple wins
}

/// test_metrics_storage.py StorageMetrics.test_malformed_rows_are_skipped_without_inventing_values (without the
/// `read_ops_per_s=nan` row and the `time=inf` snapshot: NOT-PORTED.md)
#[test]
fn malformed_rows_are_skipped_without_inventing_values() {
    let snap = fx::snapshot();
    let mut fs = snap["capacity"]["filesystems"][0].clone();
    fs["mounts"] = json!(["/bad-fs"]);
    let cap = fs["capacity"].clone();
    let w = |base: &Value, k: &str, v: Value| {
        let mut x = base.clone();
        x[k] = v;
        x
    };
    let bad_fs = vec![
        Value::Null,
        json!("row"),
        json!({}),
        w(&fs, "mounts", json!([])),
        w(&fs, "mounts", json!("/bad-fs")),
        w(&fs, "mounts", json!([1])),
        w(&fs, "id", Value::Null),
        w(&fs, "fs_type", json!(7)),
        w(&fs, "capacity_group", json!(5)),
        w(&fs, "capacity", Value::Null),
        w(&fs, "capacity", w(&cap, "total_bytes", Value::Null)), // null reason claims known, value missing
        w(&fs, "capacity", w(&cap, "free_bytes", json!(true))),
        w(&fs, "capacity", w(&cap, "used_bytes", json!(-1))),
    ];
    let dev = w(
        snap["io"]["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["rate_reason"].is_null())
            .unwrap(),
        "name",
        json!("bad-dev"),
    );
    let rates = dev["rates"].clone();
    let bad_dev = vec![
        Value::Null,
        json!({}),
        w(&dev, "scope", json!("partition")),
        w(&dev, "name", json!("")),
        w(&dev, "id", json!(3)),
        w(&dev, "rates", json!([])),
        w(&dev, "rates", w(&rates, "read_ops_per_s", json!("1"))),
        w(&dev, "rates", w(&rates, "read_ops_per_s", json!(-1))),
        w(&dev, "rates", w(&rates, "read_ops_per_s", Value::Null)),
    ];
    let broken = json!({"machine_id": MID, "time": NOW,
                        "capacity": {"machine_id": MID, "state": "OK", "filesystems": bad_fs},
                        "io": {"machine_id": MID, "state": "OK", "devices": bad_dev}});
    let text = render(&fresh(broken));
    assert_eq!(
        metric(&text, "storage_snapshot_fresh", &[("machine_id", MID)]),
        1.0
    );
    assert!(!text.contains("bad-"));
    assert!(row_keys(&text).is_empty());
    for (snap, stamp, states) in [
        (
            json!({"machine_id": MID, "time": NOW, "capacity": "x", "io": {"machine_id": "other", "state": "OK"}}),
            true,
            ["UNKNOWN", "UNKNOWN"],
        ),
        (
            json!({"machine_id": MID, "time": -1,
                   "capacity": {"machine_id": MID, "state": "OK", "filesystems": "x"},
                   "io": {"machine_id": MID, "state": "PARTIAL", "devices": null}}),
            false,
            ["OK", "PARTIAL"],
        ),
    ] {
        let what = snap.to_string();
        let text = render(&fresh(snap));
        assert_eq!(
            metric(&text, "storage_snapshot_fresh", &[("machine_id", MID)]),
            1.0,
            "{what}"
        );
        assert_eq!(
            text.contains("storage_snapshot_timestamp_seconds"),
            stamp,
            "{what}"
        );
        for (source, st) in ["capacity", "io"].into_iter().zip(states) {
            assert_eq!(state(&text, MID, source, st), 1.0, "{what} {source}");
        }
        assert!(row_keys(&text).is_empty(), "{what}");
    }
}

/// test_metrics_storage.py StorageMetrics.test_unknown_inventory_rows_are_ignored_and_rows_are_capped
#[test]
fn unknown_inventory_rows_are_ignored_and_rows_are_capped() {
    let mut snap = fx::snapshot();
    snap["io"]["state"] = json!("UNKNOWN"); // a defensive reader view: UNKNOWN never exports rows
    let text = render(&fresh(snap));
    assert!(!text.contains("machine_manager_storage_device_"));
    let rows: Vec<Value> = (0..140)
        .map(|i| fx::fs(&format!("fs-{i:03}"), &[&format!("/fs-{i:03}")]))
        .collect();
    let mut snap = fx::snapshot();
    snap["capacity"]["filesystems"] = json!(rows);
    let text = render(&fresh(snap));
    let n = samples(&text)
        .keys()
        .filter(|k| k.starts_with("machine_manager_storage_filesystem_size_bytes"))
        .count();
    assert_eq!(n, RECORDS_MAX);
}

/// test_metrics_storage.py StorageMetrics.test_maximum_inventory_fits_the_documented_series_budget
#[test]
fn maximum_inventory_fits_the_documented_series_budget() {
    let rows: Vec<Value> = (0..RECORDS_MAX)
        .map(|i| fx::fs(&format!("fs-{i:03}"), &[&format!("/fs-{i:03}")]))
        .collect();
    let cases: Vec<&str> = (0..RECORDS_MAX).map(|i| fx::IO_CASES[i % 2]).collect();
    let snap = fx::snapshot_of(
        fx::MID,
        fx::NOW,
        Some(fx::capacity_record(
            fx::MID,
            fx::NOW,
            Some(rows),
            "OK",
            None,
        )),
        Some(fx::io_record(fx::MID, fx::NOW, &cases, "OK", None)),
    );
    assert!(mm_storage::model::valid(&snap["capacity"]) && mm_storage::io::valid(&snap["io"]));
    let series = storage_samples(&render(&fresh(snap)));
    assert_eq!(series.len(), 128 * 6 + 128 * 5 + 9);
    assert!(series.len() * 33 <= 33 * (128 * 7 + 128 * 5));
}

/// test_metrics_storage.py StorageMetrics.test_never_a_sum_each_filesystem_and_device_is_its_own_series
#[test]
fn never_a_sum_each_filesystem_and_device_is_its_own_series() {
    let text = render(&fresh(fx::snapshot()));
    let other =
        Regex::new(r#"^[a-z_]+\{machine_id="[^"]+"(,source="[a-z]+",state="[A-Z]+")?\}$"#).unwrap();
    for key in storage_samples(&text) {
        let name = key.split('{').next().unwrap();
        if name.contains("_filesystem_") {
            assert!(key.contains("filesystem_id="), "{key}");
        } else if name.contains("_device_") {
            assert!(key.contains("device_id="), "{key}");
        } else {
            assert!(other.is_match(&key), "{key}");
        }
    }
    let g = format!("capacity_group=\"{}\"", fx::group());
    let group = storage_samples(&text)
        .into_iter()
        .filter(|k| {
            k.starts_with("machine_manager_storage_filesystem_size_bytes") && k.contains(&g)
        })
        .count();
    assert_eq!(
        group, 2,
        "volumes sharing a container stay separate, never a container total"
    );
}

/// test_metrics_storage.py StorageMetrics.test_renderer_reports_freshness_and_is_deterministic
#[test]
fn renderer_reports_freshness_and_is_deterministic() {
    assert!(api::storage_add(MID, &fx::snapshot(), true, None).0);
    assert!(!api::storage_add(MID, &fx::snapshot(), false, None).0);
    assert_eq!(
        render(&fresh(fx::snapshot())),
        render(&fresh(fx::snapshot()))
    );
    serde_json::to_string(&fx::snapshot()).unwrap(); // fixtures stay JSON-serializable for file-based callers
}

// ------------------------------------------------------------------------------------------------ StorageBudget

/// `StorageBudget.machines(count, snapshot)`.
fn machines(count: usize, snapshot: Option<Value>) -> Vec<(String, Value)> {
    let snapshot = snapshot.unwrap_or_else(fx::snapshot);
    (0..count)
        .map(|i| {
            let ident = format!("m-{i:02}");
            let s = relabel(&snapshot, &ident);
            (ident, s)
        })
        .collect()
}

fn tuples(m: &[(String, Value)]) -> Vec<Storage<'_>> {
    m.iter()
        .map(|(i, s)| (i.as_str(), s.clone(), true))
        .collect()
}

fn one_machine_bytes() -> usize {
    storage_bytes(&render(&tuples(&machines(1, None))))
}

/// test_metrics_storage.py StorageBudget.test_budget_omits_whole_machines_in_order_and_reports_them
#[test]
fn budget_omits_whole_machines_in_order_and_reports_them() {
    let limit = (one_machine_bytes() as f64 * 2.5) as usize;
    let full = row_keys(&render(&tuples(&machines(1, None)))).len();
    let m4 = machines(4, None);
    let text = render_with(&tuples(&m4), &[], storage_limit(limit));
    assert!(storage_bytes(&text) <= limit);
    let series = samples(&text);
    for (index, complete) in [1.0, 1.0, 0.0, 0.0].into_iter().enumerate() {
        let ident = format!("m-{index:02}");
        assert_eq!(
            metric(&text, "storage_export_complete", &[("machine_id", &ident)]),
            complete,
            "{ident}"
        );
        assert_eq!(
            metric(&text, "storage_snapshot_fresh", &[("machine_id", &ident)]),
            1.0,
            "{ident}"
        );
        assert_eq!(state(&text, &ident, "io", "OK"), 1.0, "{ident}");
        let mid = format!("machine_id=\"{ident}\"");
        let rows = series
            .keys()
            .filter(|k| k.contains(&mid) && (k.contains("_filesystem_") || k.contains("_device_")))
            .count();
        assert_eq!(rows, if complete == 1.0 { full } else { 0 }, "{ident}"); // never part of a machine
    }
}

/// test_metrics_storage.py StorageBudget.test_a_later_smaller_machine_can_still_fit
#[test]
fn a_later_smaller_machine_can_still_fit() {
    let small = fx::snapshot_of(
        fx::MID,
        fx::NOW,
        Some(fx::capacity_record(
            fx::MID,
            fx::NOW,
            Some(fx::filesystems()[..1].to_vec()),
            "OK",
            None,
        )),
        Some(fx::io_record(fx::MID, fx::NOW, &["idle"], "OK", None)),
    );
    let m2 = machines(2, None);
    let mut storage = tuples(&m2);
    storage.push(("small", relabel(&small, "small"), true));
    storage.push(("stale", Value::Null, false));
    let limit = (one_machine_bytes() as f64 * 1.5) as usize;
    let text = render_with(&storage, &[], storage_limit(limit));
    assert!(storage_bytes(&text) <= limit);
    assert_eq!(
        metric(&text, "storage_export_complete", &[("machine_id", "m-00")]),
        1.0
    );
    assert_eq!(
        metric(&text, "storage_export_complete", &[("machine_id", "m-01")]),
        0.0
    );
    assert_eq!(
        metric(&text, "storage_export_complete", &[("machine_id", "small")]),
        1.0
    );
    assert!(!text.contains("storage_export_complete{machine_id=\"stale\""));
    assert_eq!(
        metric(&text, "storage_snapshot_fresh", &[("machine_id", "stale")]),
        0.0
    );
}

/// test_metrics_storage.py StorageBudget.test_tiny_budget_still_exports_state_and_completeness
#[test]
fn tiny_budget_still_exports_state_and_completeness() {
    let (ok, text) = api::storage_add(MID, &fx::snapshot(), true, Some(100));
    assert!(!ok);
    assert_eq!(
        metric(&text, "storage_export_complete", &[("machine_id", MID)]),
        0.0
    );
    assert_eq!(state(&text, MID, "capacity", "OK"), 1.0);
    assert!(!text.contains("_filesystem_"));
    let empty = fx::snapshot_of(
        fx::MID,
        fx::NOW,
        Some(fx::capacity_record(
            fx::MID,
            fx::NOW,
            Some(Vec::new()),
            "OK",
            None,
        )),
        Some(fx::io_record(fx::MID, fx::NOW, &[], "OK", None)),
    );
    assert!(api::storage_add(MID, &empty, true, Some(0)).0);
}

/// test_metrics_storage.py StorageBudget.test_dense_fleet_stays_within_the_real_budget
#[test]
fn dense_fleet_stays_within_the_real_budget() {
    let m = machines(33, Some(dense(true)));
    let storage = tuples(&m);
    let text = render(&storage);
    assert!(storage_bytes(&text) <= api::storage_text_bytes());
    let complete = completeness(&text, &storage);
    assert_eq!(
        complete[0], 1,
        "the local machine comes first and is exported"
    );
    assert!(complete.contains(&0));
    let mut sorted = complete.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(complete, sorted, "equal machines fill the budget in order");
    let exported: usize = complete.iter().map(|&c| usize::from(c)).sum();
    assert_eq!(
        text.matches("\nmachine_manager_storage_filesystem_size_bytes{")
            .count(),
        exported * RECORDS_MAX
    );
    assert!(text.len() < 9 << 20);
}

// ------------------------------------------------------------------------------------------------ response budget

/// `big_resources(count, values)`: legacy records near the label caps.
fn big_resources(count: usize, values: usize) -> Value {
    let recs: Vec<Value> = (0..count)
        .map(|i| {
            let vals: Vec<Value> = (0..values)
                .map(|v| json!({"key": format!("v{v}"), "value": v}))
                .collect();
            resource(&[
                ("id", json!(format!("{}{i:04}", "i".repeat(116)))),
                ("parent", json!(format!("{}{i:04}", "p".repeat(116)))),
                ("location", json!("l".repeat(120))),
                ("values", json!(vals)),
            ])
        })
        .collect();
    document(&recs, &[])
}

/// test_metrics_storage.py StorageResponseBudget.test_budget_is_what_legacy_text_leaves_under_the_response_target
#[test]
fn budget_is_what_legacy_text_leaves_under_the_response_target() {
    assert_eq!(
        api::response_text_bytes(),
        api::serve_response_bytes() - (1 << 20)
    );
    assert_eq!(api::budget_for(0), api::storage_text_bytes());
    assert_eq!(api::budget_for(10 << 20), 5 << 20);
    assert_eq!(api::budget_for(15 << 20), 0);
    assert_eq!(api::budget_for(40 << 20), 0);
}

/// test_metrics_storage.py StorageResponseBudget.test_machine_that_exactly_fills_the_budget_is_exported
#[test]
fn machine_that_exactly_fills_the_budget_is_exported() {
    let m = machines(3, None);
    let storage = tuples(&m);
    let full = render(&storage);
    let exact = storage_bytes(&full); // actual storage text, one header per family
    assert_eq!(render_with(&storage, &[], storage_limit(exact)), full);
    let short = render_with(&storage, &[], storage_limit(exact - 1));
    assert_eq!(completeness(&short, &storage), [1, 1, 0]);
    assert!(storage_bytes(&short) < exact);
}

/// test_metrics_storage.py StorageResponseBudget.test_full_legacy_text_leaves_only_state_series
#[test]
fn full_legacy_text_leaves_only_state_series() {
    let m = machines(2, Some(dense(false))); // each machine's measurements exceed the state reserve left over
    let storage = tuples(&m);
    let legacy = render(&[]);
    let target = legacy.len() + api::state_reserve_bytes() * (storage.len() + 1);
    let text = render_with(&storage, &[], response_limit(target));
    assert!(text.len() <= target);
    assert_eq!(completeness(&text, &storage), [0, 0]);
    assert_eq!(text.len(), legacy.len() + state_bytes(&text));
    let all = all_families();
    let old: Vec<&str> = text
        .lines()
        .filter(|l| !all.contains(&first_name(l)))
        .collect();
    assert_eq!(old, legacy.lines().collect::<Vec<_>>());
}

/// test_metrics_storage.py StorageResponseBudget.test_no_storage_line_when_its_state_series_would_not_fit
#[test]
fn no_storage_line_when_its_state_series_would_not_fit() {
    // Legacy text just under the cap must never be pushed over it, even by the small state series.
    let m = machines(2, None);
    let storage = tuples(&m);
    let legacy = render(&[]);
    let target = legacy.len() + api::state_reserve_bytes() * (storage.len() + 1) - 1;
    assert_eq!(render_with(&storage, &[], response_limit(target)), legacy);
}

/// test_metrics_storage.py StorageResponseBudget.test_state_reserve_covers_the_longest_machine_id
#[test]
fn state_reserve_covers_the_longest_machine_id() {
    // 120 three-byte characters plus escapes: each machine's always-emitted lines fit its reserve, and all family
    // headers fit the one extra reserve.
    let one = format!("{}a", "\u{4e2d}".repeat(119));
    let two = format!("{}b", "\u{4e2d}".repeat(119));
    assert_eq!(one.chars().count(), 120);
    for is_fresh in [true, false] {
        let texts: Vec<String> = [vec![one.as_str()], vec![one.as_str(), two.as_str()]]
            .iter()
            .map(|ids| {
                let storage: Vec<Storage<'_>> = ids
                    .iter()
                    .map(|m| (*m, relabel(&fx::snapshot(), m), is_fresh))
                    .collect();
                render(&storage)
            })
            .collect();
        let (first, both) = (state_bytes(&texts[0]), state_bytes(&texts[1]));
        assert!(
            both - first <= api::state_reserve_bytes(),
            "fresh={is_fresh}"
        );
        assert!(both <= api::state_reserve_bytes() * 3, "fresh={is_fresh}");
    }
}

/// test_metrics_storage.py StorageResponseBudget.test_large_legacy_resources_plus_storage_stay_under_the_response_target
#[test]
fn large_legacy_resources_plus_storage_stay_under_the_response_target() {
    // A 2 MiB response target keeps memory small; legacy text takes over half of it, as 8+ MiB would of 15 MiB.
    let target = 2 << 20;
    let m = machines(4, Some(dense(true)));
    let storage = tuples(&m);
    let text = api::render_limited(
        MID,
        &machine(&[]),
        &big_resources(48, 64),
        &[],
        NOW,
        &base_settings(&[]),
        &storage,
        response_limit(target),
    )
    .0;
    let total = text.len();
    let legacy_bytes = total - storage_bytes(&text); // legacy lines are unchanged by storage (golden test)
    assert!(legacy_bytes > target / 2);
    assert!(total <= target); // state lines are inside the budget too
    assert!(storage_bytes(&text) - state_bytes(&text) <= target - legacy_bytes);
    let complete = completeness(&text, &storage);
    let mut sorted = complete.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(complete, sorted);
    assert!(complete.contains(&0));
    assert!(complete.contains(&1));
    let exported: usize = complete.iter().map(|&c| usize::from(c)).sum();
    assert_eq!(
        text.matches("\nmachine_manager_storage_filesystem_size_bytes{")
            .count(),
        exported * RECORDS_MAX
    );
    for (ident, _, _) in &storage {
        assert!(text.contains(&format!(
            "machine_manager_storage_snapshot_fresh{{machine_id=\"{ident}\"}} 1"
        )));
    }
}

// ------------------------------------------------------------------------------------------------ StorageExport

/// test_metrics_storage.py StorageExport.test_legacy_output_matches_main_byte_for_byte
#[test]
fn legacy_output_matches_main_byte_for_byte() {
    let golden = std::fs::read_to_string(
        mm_tests_ext::code_dir().join("tests/fixtures/metrics-legacy.prom"),
    )
    .unwrap();
    assert_eq!(legacy_fixture(), golden);
    let text = api::render(
        MID,
        &machine(&[]),
        &Value::Null,
        &[],
        NOW,
        &base_settings(&[]),
        &[],
    )
    .0;
    assert!(families(&text).is_empty());
}

data_test!(
    /// test_metrics_storage.py StorageExport.test_export_without_storage_inputs_has_no_storage_series
    export_without_storage_inputs_has_no_storage_series,
    |t| {
        let (text, _) = api::export(&t.profile(), &base_settings(&[]), NOW);
        assert!(families(&text).is_empty());
    }
);

/// The golden file exists and holds legacy families only (a helper check that runs now).
#[test]
fn golden_file_has_no_storage_families() {
    let golden = std::fs::read_to_string(
        mm_tests_ext::code_dir().join("tests/fixtures/metrics-legacy.prom"),
    )
    .unwrap();
    assert!(golden.starts_with("# HELP machine_manager_"));
    assert!(families(&golden).is_empty());
    let line = line_re();
    for l in golden.lines().filter(|l| !l.starts_with('#')) {
        assert!(line.is_match(l), "{l}");
    }
}
