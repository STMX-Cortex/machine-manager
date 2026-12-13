// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_storage.py (the pure storage contract, core/mmstorage.py; crate mm-storage, C4).
//!
//! Python passes any object; the Rust port takes JSON values at the vector entry point, so the inputs of the wrong
//! type (a bool, a float, a string) are kept. Values JSON cannot hold (NaN, infinity, 10**1000, a lone surrogate) are
//! listed in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use serde_json::{Value, json};

/// The adapter: the only place that names the mm-storage API. Unwired functions panic.
mod api {
    use mm_storage::model;
    use serde_json::{Value, json};

    /// `mmstorage.storage_id(kind, basis, value)`: Ok(id) or Err (ValueError).
    pub fn storage_id(kind: &str, basis: &str, value: &Value) -> Result<String, String> {
        let value = value.as_str().ok_or("invalid storage identity value")?;
        model::storage_id(kind, basis, value).map_err(|e| e.to_string())
    }

    /// `mmstorage.capacity(total, free, available)` with any JSON values (null = None).
    pub fn capacity(total: &Value, free: &Value, available: &Value) -> Result<Value, String> {
        model::capacity_value(total, free, available)
            .map(|c| c.to_value())
            .map_err(|e| e.to_string())
    }

    /// `mmstorage.select_mounts(category, mounts, include, exclude)` with any JSON values.
    pub fn select_mounts(
        category: &str,
        mounts: &Value,
        include: &Value,
        exclude: &Value,
    ) -> Result<Value, String> {
        let input =
            json!({"category": category, "mounts": mounts, "include": include, "exclude": exclude});
        mm_storage::vector_value("storage_mounts", &input)
            .ok_or("storage_mounts is not a vector function of mm-storage")?
            .map_err(|e| e.to_string())
    }

    /// `mmstorage.valid(record)`.
    pub fn valid(record: &Value) -> bool {
        model::valid(record)
    }

    /// `mmstorage.REASONS`.
    pub fn reasons() -> Vec<&'static str> {
        model::REASONS.to_vec()
    }
}

fn sid(kind: &str, value: &str) -> String {
    api::storage_id(kind, "native", &json!(value)).unwrap()
}

fn cap(t: i64, f: i64, a: i64) -> Value {
    api::capacity(&json!(t), &json!(f), &json!(a)).unwrap()
}

fn cap_none() -> Value {
    api::capacity(&Value::Null, &Value::Null, &Value::Null).unwrap()
}

/// `filesystem(value="root", mounts=None, **over)`.
fn filesystem(value: &str, mounts: Option<Vec<&str>>, over: &[(&str, Value)]) -> Value {
    let mut fs = json!({"id": sid("filesystem", value), "fs_type": "ext4", "category": "local",
        "mounts": mounts.unwrap_or_else(|| vec!["/"]), "read_only": false, "device_ids": [], "capacity_group": null,
        "capacity": cap(100, 30, 20), "capacity_reason": null});
    for (k, v) in over {
        fs[*k] = v.clone();
    }
    fs
}

fn sorted_by_id(mut rows: Vec<Value>) -> Vec<Value> {
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    rows
}

/// `record(filesystems=None, devices=None, **over)`.
fn record(filesystems: Vec<Value>, devices: Vec<Value>, over: &[(&str, Value)]) -> Value {
    let mut rec = json!({"schema_version": 1, "machine_id": "test-machine", "time": 1_800_000_000, "state": "OK",
        "reason": null, "devices": sorted_by_id(devices), "filesystems": sorted_by_id(filesystems)});
    for (k, v) in over {
        rec[*k] = v.clone();
    }
    rec
}

/// `assertValid`: valid, and still valid after a JSON round trip. (The JSON Schema half is in NOT-PORTED.md.)
fn assert_valid(value: &Value) {
    assert!(api::valid(value), "{value}");
    let again: Value = serde_json::from_str(&serde_json::to_string(value).unwrap()).unwrap();
    assert!(api::valid(&again), "{again}");
}

// from tests/test_storage.py: Storage.test_uuid_identity_survives_case_and_spelling
#[test]
fn uuid_identity_survives_case_and_spelling() {
    let a = api::storage_id(
        "filesystem",
        "uuid",
        &json!("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa"),
    )
    .unwrap();
    let b = api::storage_id(
        "filesystem",
        "uuid",
        &json!("{AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA}"),
    )
    .unwrap();
    assert_eq!(a, b);
    assert_ne!(
        a,
        api::storage_id(
            "device",
            "uuid",
            &json!("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa")
        )
        .unwrap()
    );
    assert!(!a.contains("aaaaaaaa"));
}

// from tests/test_storage.py: Storage.test_native_and_session_identities_do_not_alias
#[test]
fn native_and_session_identities_do_not_alias() {
    let s = |v: &str| api::storage_id("device", "session", &json!(v)).unwrap();
    assert_ne!(sid("device", "disk"), s("disk"));
    assert_ne!(s("boot-a:ns-a:8:0"), s("boot-b:ns-a:8:0"));
    assert_ne!(s("boot-a:ns-a:8:0"), s("boot-a:ns-b:8:0"));
}

// from tests/test_storage.py: Storage.test_identity_inputs_are_bounded_and_do_not_get_rewritten
// (the case "a\ud800", a lone surrogate, cannot be a Rust string: NOT-PORTED.md)
#[test]
fn identity_inputs_are_bounded_and_do_not_get_rewritten() {
    let long = "x".repeat(1025);
    for (kind, basis, value) in [
        ("mount", "native", "x"),
        ("device", "label", "x"),
        ("device", "uuid", "not-a-uuid"),
        ("device", "native", ""),
        ("device", "native", "a\n"),
        ("device", "native", long.as_str()),
        ("device", "native", "a\u{202e}"),
    ] {
        assert!(
            api::storage_id(kind, basis, &json!(value)).is_err(),
            "{kind} {basis} {value:?}"
        );
    }
}

// from tests/test_storage.py: Storage.test_reserved_free_bytes_are_not_counted_as_used
#[test]
fn reserved_free_bytes_are_not_counted_as_used() {
    let c = cap(100, 30, 20);
    assert_eq!(
        c,
        json!({"total_bytes": 100, "free_bytes": 30, "available_bytes": 20, "used_bytes": 70})
    );
    assert_eq!(
        api::capacity(&json!(100), &Value::Null, &json!(20)).unwrap()["used_bytes"],
        Value::Null
    );
    assert_eq!(
        cap_none(),
        json!({"total_bytes": null, "free_bytes": null, "available_bytes": null, "used_bytes": null})
    );
    assert_eq!(
        cap(0, 0, 0),
        json!({"total_bytes": 0, "free_bytes": 0, "available_bytes": 0, "used_bytes": 0})
    );
    let big = api::capacity(&json!(i64::MAX), &json!(1), &json!(0)).unwrap();
    assert_eq!(big["used_bytes"], json!(i64::MAX - 1));
}

// from tests/test_storage.py: Storage.test_invalid_capacity_never_turns_into_zero_or_a_percentage
// (the NaN and infinity cases cannot be JSON values: NOT-PORTED.md)
#[test]
fn invalid_capacity_never_turns_into_zero_or_a_percentage() {
    let n = Value::Null;
    for (t, f, a) in [
        (json!(100), json!(101), json!(0)),
        (json!(100), json!(20), json!(30)),
        (n.clone(), json!(20), json!(30)),
        (json!(100), n.clone(), json!(101)),
        (json!(-1), json!(0), json!(0)),
        (json!(true), json!(0), json!(0)),
        (json!(100.0), json!(30), json!(20)),
        (json!("100"), json!(30), json!(20)),
        (json!(9_223_372_036_854_775_808_u64), json!(0), json!(0)),
    ] {
        assert!(api::capacity(&t, &f, &a).is_err(), "{t} {f} {a}");
    }
}

// from tests/test_storage.py: Storage.test_mount_aliases_do_not_duplicate_a_filesystem
#[test]
fn mount_aliases_do_not_duplicate_a_filesystem() {
    let fs = filesystem("root", Some(vec!["/", "/srv/data"]), &[]);
    assert_valid(&record(vec![fs.clone()], vec![], &[]));
    assert_eq!(
        api::select_mounts(
            "local",
            &json!(["/srv/data", "/", "/srv/data"]),
            &json!([]),
            &json!([])
        )
        .unwrap(),
        json!(["/", "/srv/data"])
    );
    assert!(!api::valid(&record(
        vec![fs.clone(), filesystem("bind", Some(vec!["/srv/data"]), &[])],
        vec![],
        &[]
    )));
    assert!(!api::valid(&record(vec![fs.clone(), fs], vec![], &[])));
}

// from tests/test_storage.py: Storage.test_default_selection_excludes_nonlocal_mounts_and_keeps_container_root
#[test]
fn default_selection_excludes_nonlocal_mounts_and_keeps_container_root() {
    let none = json!([]);
    for category in ["network", "memory", "pseudo", "unknown"] {
        assert_eq!(
            api::select_mounts(category, &json!(["/", "/mnt/test"]), &none, &none).unwrap(),
            json!([]),
            "{category}"
        );
    }
    assert_eq!(
        api::select_mounts("overlay", &json!(["/", "/srv/container"]), &none, &none).unwrap(),
        json!(["/"])
    );
    assert_eq!(
        api::select_mounts("local", &json!(["/mnt/read-only"]), &none, &none).unwrap(),
        json!(["/mnt/read-only"])
    );
}

// from tests/test_storage.py: Storage.test_explicit_selection_is_exact_and_excludes_win
#[test]
fn explicit_selection_is_exact_and_excludes_win() {
    assert_eq!(
        api::select_mounts(
            "network",
            &json!(["/mnt/a", "/mnt/a/child", "/mnt/b"]),
            &json!(["/mnt/a", "/mnt/b"]),
            &json!(["/mnt/b"])
        )
        .unwrap(),
        json!(["/mnt/a"])
    );
    assert_eq!(
        api::select_mounts("local", &json!(["/", "/srv"]), &json!([]), &json!(["/"])).unwrap(),
        json!(["/srv"])
    );
}

// from tests/test_storage.py: Storage.test_selection_rejects_ambiguous_or_oversized_paths
#[test]
fn selection_rejects_ambiguous_or_oversized_paths() {
    let none = json!([]);
    for path in [
        "", "relative", "//srv", "/a/", "/a//b", "/a/../b", "/./a", "/a\n", "/a|b",
    ] {
        assert!(
            api::select_mounts("local", &json!([path]), &none, &none).is_err(),
            "{path:?}"
        );
    }
    let roots = |n: usize| Value::from(vec!["/"; n]);
    assert!(api::select_mounts("local", &roots(33), &none, &none).is_err());
    assert!(api::select_mounts("local", &json!(["/"]), &roots(257), &none).is_err());
    assert!(api::select_mounts("local", &json!(["/"]), &none, &roots(257)).is_err());
    assert!(
        api::select_mounts("local", &json!("/"), &none, &none).is_err(),
        "a string is not a list"
    );
}

// from tests/test_storage.py: Storage.test_apfs_volumes_share_a_capacity_domain_without_merging_volumes
#[test]
fn apfs_volumes_share_a_capacity_domain_without_merging_volumes() {
    let group = json!(sid("capacity", "apfs-container"));
    let rows = vec![
        filesystem(
            "apfs-system",
            Some(vec!["/"]),
            &[
                ("fs_type", json!("apfs")),
                ("read_only", json!(true)),
                ("capacity_group", group.clone()),
            ],
        ),
        filesystem(
            "apfs-data",
            Some(vec!["/System/Volumes/Data"]),
            &[("fs_type", json!("apfs")), ("capacity_group", group)],
        ),
    ];
    let rec = record(rows, vec![], &[]);
    assert_valid(&rec);
    let fss = rec["filesystems"].as_array().unwrap();
    let ids: std::collections::BTreeSet<String> = fss.iter().map(|f| f["id"].to_string()).collect();
    let groups: std::collections::BTreeSet<String> = fss
        .iter()
        .map(|f| f["capacity_group"].to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(groups.len(), 1);
    assert_valid(&record(
        vec![filesystem("root", None, &[("capacity_group", Value::Null)])],
        vec![],
        &[],
    ));
}

// from tests/test_storage.py: Storage.test_devices_and_filesystems_have_many_to_many_links
#[test]
fn devices_and_filesystems_have_many_to_many_links() {
    let devices: Vec<Value> = ["disk-a", "disk-b"]
        .iter()
        .map(|n| json!({"id": sid("device", n), "name": n, "kind": "block", "size_bytes": 100}))
        .collect();
    let mut refs: Vec<String> = devices
        .iter()
        .map(|d| d["id"].as_str().unwrap().to_owned())
        .collect();
    refs.sort();
    let r = json!(refs);
    assert_valid(&record(
        vec![
            filesystem("root", None, &[("device_ids", r.clone())]),
            filesystem("other", Some(vec!["/data"]), &[("device_ids", r.clone())]),
        ],
        devices.clone(),
        &[],
    ));
    assert!(!api::valid(&record(
        vec![filesystem("root", None, &[("device_ids", r)])],
        devices[..1].to_vec(),
        &[]
    )));
    let mut dup = devices.clone();
    dup.push(devices[0].clone());
    assert!(!api::valid(&record(vec![], dup, &[])));
}

// from tests/test_storage.py: Storage.test_unknown_inventory_is_distinct_from_successfully_empty_inventory
#[test]
fn unknown_inventory_is_distinct_from_successfully_empty_inventory() {
    assert_valid(&record(vec![], vec![], &[]));
    for reason in api::reasons() {
        assert_valid(&record(
            vec![],
            vec![],
            &[("state", json!("UNKNOWN")), ("reason", json!(reason))],
        ));
        assert_valid(&record(
            vec![filesystem("root", None, &[])],
            vec![],
            &[("state", json!("PARTIAL")), ("reason", json!(reason))],
        ));
    }
    assert!(!api::valid(&record(
        vec![filesystem("root", None, &[])],
        vec![],
        &[
            ("state", json!("UNKNOWN")),
            ("reason", json!("read_failed"))
        ]
    )));
    assert!(!api::valid(&record(
        vec![],
        vec![],
        &[("state", json!("UNKNOWN"))]
    )));
    assert!(!api::valid(&record(
        vec![],
        vec![],
        &[("reason", json!("read_failed"))]
    )));
}

// from tests/test_storage.py: Storage.test_capacity_failure_keeps_discovered_metadata_and_reason
#[test]
fn capacity_failure_keeps_discovered_metadata_and_reason() {
    for c in [
        cap_none(),
        api::capacity(&json!(100), &Value::Null, &json!(20)).unwrap(),
    ] {
        let mut rec = record(
            vec![filesystem(
                "root",
                None,
                &[
                    ("capacity", c),
                    ("capacity_reason", json!("permission_denied")),
                ],
            )],
            vec![],
            &[],
        );
        assert_valid(&rec);
        rec["filesystems"][0]["capacity_reason"] = Value::Null;
        assert!(!api::valid(&rec));
    }
    assert!(!api::valid(&record(
        vec![filesystem(
            "root",
            None,
            &[("capacity_reason", json!("read_failed"))]
        )],
        vec![],
        &[]
    )));
}

// from tests/test_storage.py: Storage.test_semantic_validation_rejects_bad_counters_and_metadata
// (the case total_bytes=NaN cannot be a JSON value: NOT-PORTED.md)
#[test]
fn semantic_validation_rejects_bad_counters_and_metadata() {
    for (field, value) in [
        ("used_bytes", json!(99)),
        ("used_bytes", json!(true)),
        ("available_bytes", json!(-1)),
        ("free_bytes", json!(101)),
    ] {
        let mut rec = record(vec![filesystem("root", None, &[])], vec![], &[]);
        rec["filesystems"][0]["capacity"][field] = value.clone();
        assert!(!api::valid(&rec), "{field} {value}");
    }
    for (field, value) in [
        ("read_only", json!(1)),
        ("mounts", json!(["/", "/"])),
        ("mounts", json!(["/b", "/a"])),
        ("device_ids", json!(["missing"])),
        ("category", json!("bad")),
        ("capacity_group", json!(sid("device", "wrong-kind"))),
        ("fs_type", json!("a\n")),
    ] {
        let mut rec = record(vec![filesystem("root", None, &[])], vec![], &[]);
        rec["filesystems"][0][field] = value.clone();
        assert!(!api::valid(&rec), "{field} {value}");
    }
}

// from tests/test_storage.py: Storage.test_record_limits_versions_timestamps_and_unknown_fields
// (time=inf, time=nan and time=10**1000 cannot be JSON values: NOT-PORTED.md)
#[test]
fn record_limits_versions_timestamps_and_unknown_fields() {
    let rows: Vec<Value> = (0..129)
        .map(|i| {
            let m = format!("/data/{i}");
            filesystem(&i.to_string(), Some(vec![m.as_str()]), &[])
        })
        .collect();
    assert_valid(&record(rows[..128].to_vec(), vec![], &[]));
    assert!(!api::valid(&record(rows, vec![], &[])));
    let devices: Vec<Value> = (0..129)
        .map(|i| json!({"id": sid("device", &i.to_string()), "name": format!("disk-{i}"), "kind": "virtual", "size_bytes": null}))
        .collect();
    assert_valid(&record(vec![], devices[..128].to_vec(), &[]));
    assert!(!api::valid(&record(vec![], devices, &[])));
    let mut aliases: Vec<String> = (0..33).map(|i| format!("/data/{i}")).collect();
    aliases.sort();
    let a32: Vec<&str> = aliases[..32].iter().map(String::as_str).collect();
    let a33: Vec<&str> = aliases.iter().map(String::as_str).collect();
    assert_valid(&record(
        vec![filesystem("root", Some(a32), &[("read_only", Value::Null)])],
        vec![],
        &[],
    ));
    assert!(!api::valid(&record(
        vec![filesystem("root", Some(a33), &[])],
        vec![],
        &[]
    )));
    for (field, value) in [
        ("time", json!(true)),
        ("time", json!(-1)),
        ("schema_version", json!(2)),
        ("schema_version", json!(true)),
        ("machine_id", json!("a".repeat(121))),
        ("machine_id", json!("a\n")),
    ] {
        assert!(
            !api::valid(&record(vec![], vec![], &[(field, value.clone())])),
            "{field} {value}"
        );
    }
    assert!(!api::valid(&record(
        vec![],
        vec![],
        &[("unexpected", json!(true))]
    )));
    for value in [
        Value::Null,
        json!([]),
        json!({}),
        record(vec![], vec![], &[("devices", json!([null]))]),
        record(vec![], vec![], &[("filesystems", json!([null]))]),
    ] {
        assert!(!api::valid(&value), "{value}");
    }
}

// from tests/test_storage.py: Storage.test_validation_does_not_mutate_input
// (`valid` takes `&Value`: the borrow checker already forbids a change; the comparison is kept)
#[test]
fn validation_does_not_mutate_input() {
    let rec = record(vec![filesystem("root", None, &[])], vec![], &[]);
    let before = rec.clone();
    assert_valid(&rec);
    assert_eq!(rec, before);
}
