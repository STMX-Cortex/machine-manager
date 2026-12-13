// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_storage_fleet.py (fleet storage export: core/mmstorage_fleet.py, core/mmfleet.py and
//! core/mmserve.py, crate mm-export, C12; the mode-exact atomic write: mm-base).
//!
//! Peers are fetcher replacements or loopback fixture servers; nothing leaves the machine. The Python module
//! constants the tests read (ATTEMPT, PEER_ERROR, SNAPSHOT_BYTES, CACHE_BYTES, STORAGE_FRESH_S, KEYS, MAX_PEERS) are
//! written here with their Python values. NOT-PORTED.md lists the CLI cases and the dropped mocks.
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
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use api::{ReaderHooks, Serve, ServeHooks};
use mm_tests_ext::{
    FakeHttp, TempData, TempDir, base_settings, code_dir, data_test, file_tree, http_request, now,
    plist_dict, with,
};
use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;
const LOCAL: &str = "test-machine";
/// `mmstorage_fleet.ATTEMPT`.
const ATTEMPT: &str = "fleet-storage-attempt.json";
/// `mmstorage_fleet.PEER_ERROR`.
const PEER_ERROR: &str = "storage unavailable or invalid";
/// `mmstorage_fleet.SNAPSHOT_BYTES`.
const SNAPSHOT_BYTES: usize = 8 << 20;
/// `mmstorage_fleet.CACHE_BYTES`.
const CACHE_BYTES: usize = SNAPSHOT_BYTES + 4096;
/// `mmstorage_fleet.STORAGE_FRESH_S`.
const STORAGE_FRESH_S: f64 = 300.0;
/// `mmstorage_fleet.KEYS`.
const KEYS: [&str; 6] = [
    "kind",
    "schema_version",
    "machine_id",
    "time",
    "capacity",
    "io",
];
/// `mmfleet.MAX_PEERS`.
const MAX_PEERS: usize = 32;
const UNAVAILABLE: &[u8] = b"storage snapshot unavailable\n";

// ------------------------------------------------------------------------------------------------ fixtures

/// test_storage.filesystem(value, mounts, **over).
fn ts_filesystem(value: &str, mounts: &[&str], over: &[(&str, Value)]) -> Value {
    let cap = mm_storage::model::capacity(Some(100), Some(30), Some(20))
        .unwrap()
        .to_value();
    let mounts: Vec<&str> = if mounts.is_empty() {
        vec!["/"]
    } else {
        mounts.to_vec()
    };
    with(
        json!({"id": mm_storage::model::storage_id("filesystem", "native", value).unwrap(), "fs_type": "ext4",
               "category": "local", "mounts": mounts, "read_only": false, "device_ids": [], "capacity_group": null,
               "capacity": cap, "capacity_reason": null}),
        over,
    )
}

/// test_storage.record(filesystems, **over) (no devices).
fn ts_record(mut filesystems: Vec<Value>, over: &[(&str, Value)]) -> Value {
    filesystems.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    with(
        json!({"schema_version": 1, "machine_id": "test-machine", "time": 1800000000, "state": "OK", "reason": null,
               "devices": [], "filesystems": filesystems}),
        over,
    )
}

fn counters(rb: u64, wb: u64, ro: u64, wo: u64) -> Value {
    let v = json!({"read_bytes": rb, "write_bytes": wb, "read_ops": ro, "write_ops": wo});
    assert!(mm_storage::io::Counters::from_value(&v).is_some());
    v
}

/// test_storage_io.row(tick=tick, count=count).
fn tio_row(tick: i64, count: Value) -> Value {
    json!({"key": "8:0", "generation": "1", "name": "/dev/sda", "scope": "whole_device",
           "time": 1000.0 + tick as f64 / 1e9, "monotonic_ns": tick, "counters": count, "reason": null})
}

/// test_storage_io.snapshot(rows).
fn tio_snapshot(rows: Vec<Value>) -> Value {
    json!({"boot": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "domain": "fixture-v1", "time": 1100,
           "monotonic_ns": 100_000_000_000_i64, "state": "OK", "reason": null, "devices": rows})
}

/// test_storage_io.observed().
fn tio_observed() -> Value {
    let before = tio_snapshot(vec![tio_row(1_000_000_000, counters(1000, 2000, 10, 20))]);
    let after = tio_snapshot(vec![tio_row(3_000_000_000, counters(3000, 6000, 30, 60))]);
    mm_storage::io::observation(
        "test-machine",
        Some(&before),
        &after,
        mm_storage::num::Num::Int(1),
        None,
    )
    .unwrap()
}

/// `capacity(mid, t, filesystems, **over)`.
fn capacity(mid: &str, t: f64, filesystems: Option<Vec<Value>>, over: &[(&str, Value)]) -> Value {
    let mut all = vec![("machine_id", json!(mid)), ("time", json!(t))];
    all.extend(over.iter().cloned());
    ts_record(
        filesystems.unwrap_or_else(|| vec![ts_filesystem("root", &[], &[])]),
        &all,
    )
}

/// `io(mid, t)`.
fn io(mid: &str, t: f64) -> Value {
    let mut rec = tio_observed();
    rec["machine_id"] = json!(mid);
    rec["time"] = json!(t);
    rec
}

/// `snap(mid, t, **over)`.
fn snap_with(mid: &str, t: f64, filesystems: Option<Vec<Value>>, over: &[(&str, Value)]) -> Value {
    api::sf_build(
        mid,
        &capacity(mid, t, filesystems, over),
        &io(mid, t + 1.0),
        None,
    )
    .unwrap()
}

fn snap(mid: &str, t: f64) -> Value {
    snap_with(mid, t, None, &[])
}

/// `many_filesystems(n)`.
fn many_filesystems(n: usize) -> Vec<Value> {
    (0..n)
        .map(|i| ts_filesystem(&format!("fs-{i}"), &[&format!("/data/volume-{i:03}")], &[]))
        .collect()
}

fn dumps(doc: &Value) -> Vec<u8> {
    api::sf_dumps(doc).into_bytes()
}

fn with_extra(doc: &Value) -> Value {
    let mut d = doc.clone();
    d["extra"] = json!(1);
    d
}

fn machine_config(ident: &str, over: &[(&str, Value)]) -> Value {
    mm_tests_ext::machine_config(ident, over)
}

const STORAGE_URL: &str = "https://example.invalid/storage.json";

/// A fetcher that answers every peer with `body` and counts its calls.
fn counting(
    body: Vec<u8>,
) -> (
    Arc<AtomicUsize>,
    impl Fn(&Value) -> Result<Vec<u8>, String> + Send + Sync,
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    (calls, move |_cfg: &Value| {
        c.fetch_add(1, Ordering::SeqCst);
        Ok(body.clone())
    })
}

fn collect_with(profile: &Map<String, Value>, at: f64, body: Vec<u8>) -> Vec<(String, bool)> {
    let fetch = move |_cfg: &Value| Ok(body.clone());
    api::sf_collect(profile, Some(at), Some(&fetch), None)
}

fn collect_each(
    profile: &Map<String, Value>,
    at: f64,
    f: impl Fn(&str) -> Vec<u8> + Send + Sync,
) -> Vec<(String, bool)> {
    let fetch = move |cfg: &Value| Ok(f(cfg["id"].as_str().unwrap()));
    api::sf_collect(profile, Some(at), Some(&fetch), None)
}

fn exported(profile: &Map<String, Value>, at: f64) -> Vec<(String, Value, bool)> {
    api::sf_exported_snapshots(profile, at, &ReaderHooks::default())
}

fn entry(id: &str, doc: Value, fresh: bool) -> (String, Value, bool) {
    (id.to_string(), doc, fresh)
}

fn peer(id: &str, fresh_ok: bool) -> Vec<(String, bool)> {
    vec![(id.to_string(), fresh_ok)]
}

fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

fn is_root() -> bool {
    let out = std::process::Command::new("id").arg("-u").output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim() == "0"
}

fn mkfifo(p: &Path) {
    assert!(
        std::process::Command::new("mkfifo")
            .arg(p)
            .status()
            .unwrap()
            .success()
    );
}

fn schema(name: &str) -> Value {
    mm_alerts::schema::load_from(&code_dir().join("schemas"), name).unwrap()
}

fn schema_errors(doc: &Value, schema: &Value) -> Vec<String> {
    mm_alerts::schema::validate(doc, schema).unwrap()
}

// ------------------------------------------------------------------------------------------------ Validator

/// test_storage_fleet.py Validator.test_snapshot_matches_schema_validator_and_time_rule
#[test]
fn snapshot_matches_schema_validator_and_time_rule() {
    let doc = snap(LOCAL, NOW);
    assert!(api::sf_valid(&doc));
    assert_eq!(
        schema_errors(&doc, &schema("storage-snapshot")),
        Vec::<String>::new()
    );
    let keys: BTreeSet<&str> = doc
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, KEYS.into_iter().collect());
    assert_eq!(doc["time"], json!(NOW));
    let text = api::sf_dumps(&doc);
    assert!(api::sf_valid(&serde_json::from_str(&text).unwrap()));
    assert!(text.is_ascii() && text.ends_with("}\n"));
}

/// test_storage_fleet.py Validator.test_schema_embeds_exact_copies_of_both_record_schemas
#[test]
fn schema_embeds_exact_copies_of_both_record_schemas() {
    let full = schema("storage-snapshot");
    let (mut cap, mut rate) = (schema("storage"), schema("storage-io"));
    let defs = cap.as_object_mut().unwrap().remove("$defs").unwrap();
    for (name, value) in defs.as_object().unwrap() {
        assert_eq!(&full["$defs"][name], value, "{name}");
    }
    cap.as_object_mut().unwrap().remove("$schema");
    rate.as_object_mut().unwrap().remove("$schema");
    assert_eq!(full["$defs"]["storage"], cap);
    assert_eq!(full["$defs"]["storage_io"], rate);
    assert!(!schema_errors(&with_extra(&snap(LOCAL, NOW)), &full).is_empty());
    let mut bad = snap(LOCAL, NOW);
    bad["capacity"]["state"] = json!("BROKEN");
    assert!(!schema_errors(&bad, &full).is_empty());
}

/// test_storage_fleet.py Validator.test_envelope_keys_identity_and_time_are_rejected (without `time=nan`:
/// NOT-PORTED.md)
#[test]
fn envelope_keys_identity_and_time_are_rejected() {
    let good = snap(LOCAL, NOW);
    assert!(!api::sf_valid(&Value::Null));
    assert!(!api::sf_valid(&json!([good.clone()])));
    let mut no_io = good.clone();
    no_io.as_object_mut().unwrap().remove("io");
    let cases = [
        with_extra(&good),
        no_io,
        with(good.clone(), &[("kind", json!("storage"))]),
        with(good.clone(), &[("schema_version", json!(2))]),
        with(good.clone(), &[("schema_version", json!(true))]),
        with(good.clone(), &[("machine_id", json!("other"))]),
        with(good.clone(), &[("machine_id", Value::Null)]),
        with(good.clone(), &[("time", json!(NOW + 1.0))]),
        with(good.clone(), &[("time", json!(NOW - 1.0))]),
        with(good.clone(), &[("time", json!(true))]),
        with(good.clone(), &[("time", json!("1800000000.0"))]),
    ];
    for doc in cases {
        let mut shown = doc.clone();
        if let Some(m) = shown.as_object_mut() {
            m.remove("capacity");
            m.remove("io");
        }
        assert!(!api::sf_valid(&doc), "{shown}");
    }
}

/// test_storage_fleet.py Validator.test_sub_record_identity_and_validity_are_checked
#[test]
fn sub_record_identity_and_validity_are_checked() {
    let good = snap(LOCAL, NOW);
    for (key, field, value) in [
        ("capacity", "machine_id", json!("other")),
        ("io", "machine_id", json!("other")),
        ("capacity", "state", json!("BROKEN")),
        ("io", "kind", json!("storage")),
        ("capacity", "schema_version", json!(2)),
        ("io", "devices", json!("x")),
    ] {
        let mut doc = good.clone();
        doc[key][field] = value;
        assert!(!api::sf_valid(&doc), "{key}.{field}");
    }
    let mut doc = good.clone();
    doc["capacity"]["filesystems"][0]["capacity"]["used_bytes"] = json!(1);
    assert!(!api::sf_valid(&doc));
    assert!(
        api::sf_build(
            LOCAL,
            &capacity("other", NOW, None, &[]),
            &io(LOCAL, NOW + 1.0),
            None
        )
        .is_err()
    );
    let broken = with(io(LOCAL, NOW + 1.0), &[("state", json!("BROKEN"))]);
    assert!(api::sf_build(LOCAL, &capacity(LOCAL, NOW, None, &[]), &broken, None).is_err());
}

/// test_storage_fleet.py Validator.test_bounded_strict_reader
#[test]
fn bounded_strict_reader() {
    let dir = TempDir::new("storage-fleet");
    let root = dir.path();
    let good = root.join("good.json");
    std::fs::write(&good, dumps(&snap(LOCAL, NOW))).unwrap();
    assert_eq!(api::sf_read(&good, SNAPSHOT_BYTES), snap(LOCAL, NOW));
    assert!(api::sf_read(&good, 100).is_null(), "byte bound");
    let deep = format!("{}{}", "[".repeat(33), "]".repeat(33));
    for (name, raw) in [
        ("deep", deep.as_bytes()),
        ("dup", b"{\"a\":1,\"a\":2}".as_slice()),
        ("nan", b"{\"a\":NaN}".as_slice()),
        ("inf", b"{\"a\":Infinity}".as_slice()),
        ("big", b"{\"a\":1e999}".as_slice()),
        ("text", b"not json".as_slice()),
        ("utf", b"\xff".as_slice()),
    ] {
        let path = root.join(name);
        std::fs::write(&path, raw).unwrap();
        assert!(api::sf_read(&path, SNAPSHOT_BYTES).is_null(), "{name}");
    }
    assert!(api::sf_read(&root.join("shallow"), 10).is_null(), "missing");
    std::fs::write(
        root.join("shallow"),
        format!("{}{}", "[".repeat(31), "]".repeat(31)),
    )
    .unwrap();
    assert!(!api::sf_read(&root.join("shallow"), 1000).is_null());
    std::os::unix::fs::symlink(&good, root.join("link")).unwrap();
    assert!(
        api::sf_read(&root.join("link"), SNAPSHOT_BYTES).is_null(),
        "no links"
    );
    mkfifo(&root.join("fifo"));
    assert!(
        api::sf_read(&root.join("fifo"), SNAPSHOT_BYTES).is_null(),
        "no FIFO waits"
    );
}

/// test_storage_fleet.py Validator.test_oversize_fallback_truncates_largest_then_both
#[test]
fn oversize_fallback_truncates_largest_then_both() {
    let (cap, rate) = (
        capacity(LOCAL, NOW, Some(many_filesystems(128)), &[]),
        io(LOCAL, NOW + 1.0),
    );
    let full = api::sf_build(LOCAL, &cap, &rate, None).unwrap();
    assert_eq!(full["capacity"]["state"], "OK");
    let size = api::sf_dumps(&full).len();
    assert_eq!(
        api::sf_build(LOCAL, &cap, &rate, Some(size)).unwrap(),
        full,
        "exactly at the bound is kept"
    );
    let doc = api::sf_build(LOCAL, &cap, &rate, Some(size - 1)).unwrap();
    assert_eq!(
        (&doc["capacity"]["state"], &doc["capacity"]["reason"]),
        (&json!("UNKNOWN"), &json!("truncated"))
    );
    assert_eq!(
        (&doc["capacity"]["devices"], &doc["capacity"]["filesystems"]),
        (&json!([]), &json!([]))
    );
    assert_eq!(
        doc["capacity"]["time"],
        json!(NOW),
        "source time kept, not refreshed"
    );
    assert_eq!(doc["io"], full["io"]);
    assert!(api::sf_valid(&doc));
    assert!(!api::sf_complete(&doc));
    let both = api::sf_build(LOCAL, &cap, &rate, Some(api::sf_dumps(&doc).len() - 1)).unwrap();
    assert_eq!(
        [&both["capacity"]["reason"], &both["io"]["reason"]],
        [&json!("truncated"), &json!("truncated")]
    );
    assert_eq!(
        (&both["io"]["devices"], &both["io"]["removed_ids"]),
        (&json!([]), &json!([]))
    );
    assert!(api::sf_valid(&both));
    assert!(api::sf_build(LOCAL, &cap, &rate, Some(100)).is_err());
}

/// test_storage_fleet.py Validator.test_build_masks_text_like_the_storage_command
#[test]
fn build_masks_text_like_the_storage_command() {
    let fs = ts_filesystem("root", &["/srv/TOKEN=hunter2hunter2hunter2"], &[]);
    let doc = api::sf_build(
        LOCAL,
        &capacity(LOCAL, NOW, Some(vec![fs]), &[]),
        &io(LOCAL, NOW + 1.0),
        None,
    )
    .unwrap();
    assert!(api::sf_valid(&doc));
    assert!(!api::sf_dumps(&doc).contains("hunter2"));
    assert!(
        api::sf_clean_text(&doc),
        "a masked snapshot is stable under the peer check"
    );
}

// ------------------------------------------------------------------------------------------------ Serve

fn host(t: &TempData, hooks: ServeHooks) -> Option<Serve> {
    match Serve::start(&t.profile(), "127.0.0.1", hooks) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            println!("skipped: loopback sockets unavailable in command sandbox");
            None
        }
        Err(e) => panic!("server start: {e}"),
    }
}

fn write_storage(t: &TempData, text: &[u8]) {
    std::fs::write(t.path(&["storage.json"]), text).unwrap();
}

data_test!(
    /// test_storage_fleet.py Serve.test_fresh_valid_snapshot_is_served_and_head_has_no_body
    fresh_valid_snapshot_is_served_and_head_has_no_body,
    |t| {
        let doc = snap(LOCAL, now());
        write_storage(&t, serde_json::to_string_pretty(&doc).unwrap().as_bytes()); // re-serialized, not raw bytes
        let Some(server) = host(&t, ServeHooks::default()) else { return };
        let p = server.port();
        let r = http_request("127.0.0.1", p, "GET", "/storage.json", &[]);
        assert_eq!(r.status, 200);
        assert_eq!(r.header("Content-Type"), Some("application/json"));
        assert_eq!(r.header("Cache-Control"), Some("no-store"));
        assert_eq!(r.body, dumps(&doc));
        assert_eq!(r.header("Content-Length").unwrap().parse::<usize>().unwrap(), r.body.len());
        let h = http_request("127.0.0.1", p, "HEAD", "/storage.json", &[]);
        assert_eq!((h.status, h.body.as_slice()), (200, b"".as_slice()));
        assert_eq!(h.header("Content-Length"), r.header("Content-Length"));
        assert_eq!(http_request("127.0.0.1", p, "GET", "/storage.json?x=1", &[]).status, 404);
        assert_eq!(http_request("127.0.0.1", p, "POST", "/storage.json", &[]).status, 405);
        assert_eq!(http_request("127.0.0.1", p, "GET", "/-/healthy", &[]).status, 200);
        assert!(server.stop());
    }
);

data_test!(
    /// test_storage_fleet.py Serve.test_missing_invalid_stale_future_or_foreign_snapshots_are_503
    missing_invalid_stale_future_or_foreign_snapshots_are_503,
    |t| {
        let at = now();
        let Some(server) = host(&t, ServeHooks::default()) else { return };
        let p = server.port();
        let get = || http_request("127.0.0.1", p, "GET", "/storage.json", &[]);
        let r = get();
        assert_eq!((r.status, r.body.as_slice()), (503, UNAVAILABLE));
        let docs: Vec<Vec<u8>> = vec![
            dumps(&snap(LOCAL, at - STORAGE_FRESH_S - 1.0)),
            dumps(&snap(LOCAL, at + 60.0)),
            dumps(&snap("other", at)),
            dumps(&with_extra(&snap(LOCAL, at))),
            b"not json".to_vec(),
            b"{\"a\":1,\"a\":2}".to_vec(),
        ];
        for doc in docs {
            write_storage(&t, &doc);
            let what = String::from_utf8_lossy(&doc[..doc.len().min(60)]).to_string();
            let r = get();
            assert_eq!((r.status, r.body.as_slice()), (503, UNAVAILABLE), "{what}");
            let h = http_request("127.0.0.1", p, "HEAD", "/storage.json", &[]);
            assert_eq!((h.status, h.body.as_slice()), (503, b"".as_slice()), "{what}");
        }
        std::fs::remove_file(t.path(&["storage.json"])).unwrap();
        let target = t.root.join("elsewhere.json");
        std::fs::write(&target, dumps(&snap(LOCAL, at))).unwrap();
        std::os::unix::fs::symlink(&target, t.path(&["storage.json"])).unwrap();
        assert_eq!(get().status, 503, "links are not followed");
        assert!(server.stop());
    }
);

data_test!(
    /// test_storage_fleet.py Serve.test_host_rule_and_no_writes_or_collection (black box: the data files are
    /// unchanged; the collect/write_atomic mocks are NOT-PORTED)
    host_rule_and_no_writes_or_collection,
    |t| {
        write_storage(&t, &dumps(&snap(LOCAL, now())));
        let before = file_tree(&t.data);
        let Some(server) = host(&t, ServeHooks::default()) else { return };
        let p = server.port();
        for h in ["public.example", "localhost.evil", "127.0.0.1.evil"] {
            assert_eq!(http_request("127.0.0.1", p, "GET", "/storage.json", &[("Host", h)]).status, 403, "{h}");
        }
        assert_eq!(http_request("127.0.0.1", p, "GET", "/storage.json", &[("Host", "localhost:9877")]).status, 200);
        assert!(server.stop());
        assert_eq!(file_tree(&t.data), before);
    }
);

data_test!(
    /// test_storage_fleet.py Serve.test_oversized_reserialization_is_503
    oversized_reserialization_is_503,
    |t| {
        write_storage(&t, &dumps(&snap(LOCAL, now())));
        let hooks = ServeHooks { snapshot_bytes: Some(100), ..ServeHooks::default() };
        let Some(server) = host(&t, hooks) else { return };
        assert_eq!(http_request("127.0.0.1", server.port(), "GET", "/storage.json", &[]).status, 503);
        assert!(server.stop());
    }
);

// ------------------------------------------------------------------------------------------------ Collect

/// `Collect.fleet_profile(*configs)`.
fn fleet_profile(t: &TempData, configs: &[Value]) -> Map<String, Value> {
    let mut p = t.profile();
    let configs = if configs.is_empty() {
        vec![
            machine_config("peer-a", &[("storage_url", json!(STORAGE_URL))]),
            machine_config("peer-b", &[]),
        ]
    } else {
        configs.to_vec()
    };
    p.insert("machines".into(), json!(configs));
    p
}

/// `Collect.cache(ident)`.
fn cache(t: &TempData, ident: &str) -> Value {
    let text =
        std::fs::read_to_string(t.path(&["fleet-storage", &format!("{ident}.json")])).unwrap();
    serde_json::from_str(&text).unwrap()
}

data_test!(
    /// test_storage_fleet.py Collect.test_profile_storage_keys_are_optional_and_validated (without
    /// `storage_stale_after_s=nan`: NOT-PORTED.md)
    profile_storage_keys_are_optional_and_validated,
    |t| {
        let cfgs = api::fleet_configs(&fleet_profile(&t, &[])).unwrap();
        let cfgs = cfgs.as_array().unwrap();
        assert_eq!(cfgs.iter().map(|c| c["storage_stale_after_s"].clone()).collect::<Vec<_>>(), [json!(300), json!(300)]);
        assert!(cfgs[1].get("storage_url").is_none());
        let machines = json!(fleet_profile(&t, &[])["machines"]);
        assert_eq!(schema_errors(&machines, &schema("profile")["properties"]["machines"]), Vec::<String>::new());
        for (k, v) in [
            ("storage_url", json!("file:///tmp/storage.json")),
            ("storage_url", json!("https://user:password@example.com/storage.json")),
            ("storage_url", json!("https://example.invalid/s#frag")),
            ("storage_url", json!("")),
            ("storage_stale_after_s", json!(0)),
            ("storage_stale_after_s", json!(3601)),
            ("storage_stale_after_s", json!(true)),
        ] {
            let e = api::fleet_configs(&fleet_profile(&t, &[machine_config("peer-a", &[(k, v.clone())])])).unwrap_err();
            assert!(!e.contains("password"), "{k}={v}: {e}");
        }
        for url in ["https://example.invalid/storage.json?token=abc123", "https://example.invalid/storage.json?"] {
            let e = api::fleet_configs(&fleet_profile(&t, &[machine_config("peer-a", &[("storage_url", json!(url))])]))
                .unwrap_err();
            assert!(e.contains("storage URL must not contain a query string"), "{url}: {e}");
            assert!(!e.contains("abc123"), "{url}: {e}");
        }
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_good_peer_snapshot_is_cached_and_peers_without_url_are_untouched
    good_peer_snapshot_is_cached_and_peers_without_url_are_untouched,
    |t| {
        let other = t.path(&["fleet-storage", "peer-b.json"]);
        std::fs::create_dir(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "owner data").unwrap();
        let doc = snap("peer-a", NOW - 10.0);
        assert_eq!(collect_with(&fleet_profile(&t, &[]), NOW, dumps(&doc)), peer("peer-a", true));
        assert_eq!(
            cache(&t, "peer-a"),
            json!({"kind": "fleet_storage", "schema_version": 1, "machine_id": LOCAL, "id": "peer-a",
                   "collected_at": NOW, "snapshot": doc, "error": null})
        );
        assert_eq!(mode_of(&t.path(&["fleet-storage", "peer-a.json"])), 0o600);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "owner data");
        let mut names: Vec<String> = std::fs::read_dir(other.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["peer-a.json", "peer-b.json"]);
        let marker = t.path(&[ATTEMPT]);
        let m: Value = serde_json::from_str(&std::fs::read_to_string(&marker).unwrap()).unwrap();
        assert_eq!(m, json!({"kind": "fleet_storage_attempt", "schema_version": 1, "machine_id": LOCAL, "time": NOW}));
        assert_eq!(mode_of(&marker), 0o600);
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_bad_responses_write_null_and_never_revive_the_old_good_file
    bad_responses_write_null_and_never_revive_the_old_good_file,
    |t| {
        let (profile, good) = (fleet_profile(&t, &[]), snap("peer-a", NOW));
        let mut masked = good.clone();
        masked["capacity"]["filesystems"][0]["mounts"] = json!(["/srv/TOKEN=hunter2hunter2hunter2"]);
        assert!(api::sf_valid(&masked));
        let big = dumps(&snap_with("peer-a", NOW, Some(many_filesystems(128)), &[]));
        let responses: Vec<(&str, Option<Vec<u8>>)> = vec![
            ("wrong machine", Some(dumps(&snap("peer-b", NOW)))),
            ("stale", Some(dumps(&snap("peer-a", NOW - 300.0)))),
            ("future", Some(dumps(&snap("peer-a", NOW + 6.0)))),
            ("invalid", Some(dumps(&with_extra(&good)))),
            ("duplicate", Some(b"{\"kind\":1,\"kind\":2}".to_vec())),
            ("nan", Some(b"{\"time\":NaN}".to_vec())),
            ("masked text", Some(dumps(&masked))),
            ("oversize", Some(big.clone())),
            ("404", None),
        ];
        for (name, response) in responses {
            collect_with(&profile, NOW, dumps(&good));
            assert!(!cache(&t, "peer-a")["snapshot"].is_null(), "{name}");
            let fetch = move |_cfg: &Value| match &response {
                Some(r) => Ok(r.clone()),
                None => Err("HTTP 404 https://example.invalid/storage.json".to_string()),
            };
            assert_eq!(api::sf_collect(&profile, Some(NOW), Some(&fetch), Some(big.len() - 1)), peer("peer-a", false));
            let rec = cache(&t, "peer-a");
            assert_eq!(
                (&rec["snapshot"], &rec["error"], &rec["collected_at"]),
                (&Value::Null, &json!(PEER_ERROR), &json!(NOW)),
                "{name}"
            );
            assert!(!rec.to_string().contains("hunter2"), "{name}");
            assert_eq!(exported(&profile, NOW)[0], entry("peer-a", Value::Null, false), "{name}");
        }
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_attempt_marker_failure_fetches_nothing_and_exits_1 (a folder at the marker
    /// path makes the marker write fail without a mock; the `mm collect` part is CLI: NOT-PORTED)
    attempt_marker_failure_fetches_nothing_and_exits_1,
    |t| {
        std::fs::create_dir(t.path(&[ATTEMPT])).unwrap();
        std::fs::write(t.path(&[ATTEMPT, "keep"]), "x").unwrap();
        let (calls, fetch) = counting(dumps(&snap("peer-a", NOW)));
        assert_eq!(api::sf_collect(&fleet_profile(&t, &[]), Some(NOW), Some(&fetch), None), peer("peer-a", false));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(!t.path(&["fleet-storage"]).exists());
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_failed_replace_and_unlink_leave_the_old_entry_not_fresh
    failed_replace_and_unlink_leave_the_old_entry_not_fresh,
    |t| {
        if is_root() {
            println!("skipped: root ignores directory permissions");
            return;
        }
        let (profile, good) = (fleet_profile(&t, &[]), snap("peer-a", NOW));
        collect_with(&profile, NOW, dumps(&good));
        assert_eq!(exported(&profile, NOW + 1.0)[0], entry("peer-a", good.clone(), true));
        let folder = t.path(&["fleet-storage"]);
        // neither a new temp file, a rename nor an unlink can succeed
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let got = collect_with(&profile, NOW + 10.0, dumps(&good));
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(got, peer("peer-a", false));
        assert_eq!(cache(&t, "peer-a")["collected_at"], json!(NOW), "the old entry is still there");
        assert_eq!(exported(&profile, NOW + 11.0)[0], entry("peer-a", good, false));
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_linked_or_non_directory_cache_is_neither_read_nor_written
    linked_or_non_directory_cache_is_neither_read_nor_written,
    |t| {
        let (profile, good) = (fleet_profile(&t, &[]), snap("peer-a", NOW));
        collect_with(&profile, NOW, dumps(&good));
        let (folder, elsewhere) = (t.path(&["fleet-storage"]), t.root.join("elsewhere"));
        std::fs::rename(&folder, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        let before = file_tree(&elsewhere);
        assert_eq!(exported(&profile, NOW + 1.0)[0], entry("peer-a", Value::Null, false));
        let (calls, fetch) = counting(dumps(&good));
        assert_eq!(api::sf_collect(&profile, Some(NOW + 2.0), Some(&fetch), None), peer("peer-a", false));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(file_tree(&elsewhere), before);
        assert!(std::fs::symlink_metadata(&folder).unwrap().file_type().is_symlink());
        std::fs::remove_file(&folder).unwrap();
        std::fs::write(&folder, "not a directory").unwrap();
        assert_eq!(exported(&profile, NOW + 3.0)[0], entry("peer-a", Value::Null, false));
        assert_eq!(api::sf_collect(&profile, Some(NOW + 3.0), Some(&fetch), None), peer("peer-a", false));
        assert_eq!(std::fs::read_to_string(&folder).unwrap(), "not a directory");
    }
);

/// `Collect.http_fixture(bodies)`: a loopback server; a missing path is 404 "missing".
fn http_fixture(bodies: Vec<(&'static str, Vec<u8>)>) -> FakeHttp {
    let respond: mm_tests_ext::Respond = Arc::new(move |w, req, _release| {
        let (status, body) = match bodies.iter().find(|(p, _)| *p == req.path) {
            Some((_, b)) => (200, b.clone()),
            None => (404, b"missing".to_vec()),
        };
        let head = format!(
            "HTTP/1.0 {status} {}\r\nContent-Length: {}\r\n\r\n",
            mm_tests_ext::reason(status),
            body.len()
        );
        // the worker hangs up on purpose when a body exceeds its limit
        if w.write_all(head.as_bytes()).is_ok() {
            let _ = w.write_all(&body);
        }
    });
    FakeHttp::start(respond)
}

data_test!(
    /// test_storage_fleet.py Collect.test_worker_validates_and_canonicalizes_while_status_keeps_its_limit
    worker_validates_and_canonicalizes_while_status_keeps_its_limit,
    |t| {
        let at = now();
        let doc = snap("peer-a", at);
        let server = http_fixture(vec![
            ("/status", b"x".repeat((1 << 20) + 10)),
            ("/good", serde_json::to_string_pretty(&doc).unwrap().into_bytes()),
            ("/stale", dumps(&snap("peer-a", at - 400.0))),
        ]);
        let base = server.url.clone();
        let status_cfg =
            machine_config("remote-a", &[("status_url", json!(format!("{base}/status"))), ("timeout_s", json!(10))]);
        assert!(api::fleet_fetch(&status_cfg).is_err(), "status: 1 MiB, unchanged");
        let p = fleet_profile(
            &t,
            &[machine_config("peer-a", &[("storage_url", json!(format!("{base}/good"))), ("timeout_s", json!(10))])],
        );
        let mut cfg = api::fleet_configs(&p).unwrap()[0].clone();
        assert_eq!(api::sf_fetch(&cfg).unwrap(), dumps(&doc), "canonical output, not the raw body");
        for path in ["/stale", "/missing"] {
            cfg["storage_url"] = json!(format!("{base}{path}"));
            assert!(api::sf_fetch(&cfg).is_err(), "{path}");
        }
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_marker_unlink_failure_fetches_nothing (a folder at the marker path makes
    /// the unlink fail without a mock)
    marker_unlink_failure_fetches_nothing,
    |t| {
        let (profile, good) = (fleet_profile(&t, &[]), snap("peer-a", NOW));
        collect_with(&profile, NOW, dumps(&good));
        let marker = t.path(&[ATTEMPT]);
        std::fs::remove_file(&marker).unwrap();
        std::fs::create_dir(&marker).unwrap();
        std::fs::write(marker.join("keep"), "x").unwrap();
        let (calls, fetch) = counting(dumps(&good));
        assert_eq!(api::sf_collect(&profile, Some(NOW + 10.0), Some(&fetch), None), peer("peer-a", false));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(&marker).unwrap();
        assert_eq!(
            api::sf_collect(&profile, Some(NOW + 20.0), Some(&fetch), None),
            peer("peer-a", true),
            "a missing marker is fine"
        );
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_worker_checks_freshness_with_the_clock_after_the_response (the
    /// worker_output and collector parts; `worker_main` with mocked `_http` and clock is NOT-PORTED)
    worker_checks_freshness_with_the_clock_after_the_response,
    |t| {
        let doc = snap("peer-a", NOW + 7.0); // the peer wrote it while the 7 s request was running
        let cfg = json!({"id": "peer-a", "storage_stale_after_s": 300});
        assert!(api::sf_worker_output(&dumps(&doc), &cfg, NOW).is_err());
        assert_eq!(
            collect_with(&fleet_profile(&t, &[]), NOW + 7.0, dumps(&doc)),
            peer("peer-a", true),
            "the collector's later check uses its own clock"
        );
    }
);

data_test!(
    /// test_storage_fleet.py Collect.test_wide_json_is_rejected_in_the_worker_not_parsed_by_the_collector (the
    /// result; the json.loads spy and the _strict_json mock are NOT-PORTED)
    wide_json_is_rejected_in_the_worker_not_parsed_by_the_collector,
    |t| {
        let wide = [b"[".to_vec(), b"0,".repeat(999_999), b"0]".to_vec()].concat(); // 2 MB, inside the byte bound
        assert!(wide.len() < SNAPSHOT_BYTES);
        let server = http_fixture(vec![("/wide", wide)]);
        let p = fleet_profile(
            &t,
            &[machine_config(
                "peer-a",
                &[("storage_url", json!(format!("{}/wide", server.url))), ("timeout_s", json!(10))],
            )],
        );
        assert_eq!(api::sf_collect(&p, None, None, None), peer("peer-a", false));
        assert!(cache(&t, "peer-a")["snapshot"].is_null());
    }
);

// ------------------------------------------------------------------------------------------------ Files

data_test!(
    /// test_storage_fleet.py Files.test_mode_write_ignores_fifo_and_hard_link_at_the_old_temp_name (mm-base
    /// write_atomic_mode)
    mode_write_ignores_fifo_and_hard_link_at_the_old_temp_name,
    |t| {
        let target = t.path(&["storage.json"]);
        let planted = t.path(&[&format!(".storage.json.{}.tmp", std::process::id())]);
        let victim = t.root.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        for plant in 0..2 {
            if plant == 0 {
                mkfifo(&planted);
            } else {
                std::fs::hard_link(&victim, &planted).unwrap();
            }
            let tgt = target.clone();
            let done = std::thread::spawn(move || mm_base::fs::write_atomic_mode(&tgt, "new\n", 0o600));
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while !done.is_finished() && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(done.is_finished(), "never blocks on a planted FIFO");
            done.join().unwrap().unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n");
            assert_eq!(mode_of(&target), 0o600);
            let ft = std::fs::symlink_metadata(&planted).unwrap().file_type();
            use std::os::unix::fs::FileTypeExt;
            assert!(ft.is_fifo() || std::fs::read_to_string(&planted).unwrap() == "keep");
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
            let mut temps: Vec<String> = std::fs::read_dir(&t.data)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with(".storage.json"))
                .collect();
            temps.sort();
            assert_eq!(temps, [planted.file_name().unwrap().to_string_lossy().to_string()]);
            std::fs::remove_file(&planted).unwrap();
            std::fs::remove_file(&target).unwrap();
        }
    }
);

data_test!(
    /// test_storage_fleet.py Files.test_mode_write_removes_its_temp_file_on_failure_and_default_path_is_unchanged
    /// (mm-base; a folder at the target makes the rename fail where Python patches os.replace)
    mode_write_removes_its_temp_file_on_failure_and_default_path_is_unchanged,
    |t| {
        let target = t.path(&["storage.json"]);
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep"), "x").unwrap();
        assert!(mm_base::fs::write_atomic_mode(&target, "x", 0o600).is_err());
        let temps: Vec<PathBuf> = std::fs::read_dir(&t.data)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(".storage.json"))
            .collect();
        assert_eq!(temps, Vec::<PathBuf>::new());
        std::fs::remove_dir_all(&target).unwrap();
        mm_base::fs::write_atomic(&target, "plain").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "plain");
    }
);

/// test_storage_fleet.py Files.test_service_deadlines_cover_status_and_storage_phases
#[test]
fn service_deadlines_cover_status_and_storage_phases() {
    let unit = |name: &str| -> std::collections::BTreeMap<String, String> {
        std::fs::read_to_string(code_dir().join("monitoring/systemd").join(name))
            .unwrap()
            .lines()
            .filter(|l| l.contains('=') && !l.starts_with('#'))
            .map(|l| {
                let (k, v) = l.split_once('=').unwrap();
                (k.to_string(), v.to_string())
            })
            .collect()
    };
    let rounds = MAX_PEERS.div_ceil(4);
    assert!(
        unit("mm-collect.service")["TimeoutStartSec"]
            .parse::<usize>()
            .unwrap()
            > 2 * rounds * 30 + 60
    );
    let storage = unit("mm-storage.service");
    assert_eq!(storage["SuccessExitStatus"], "1");
    assert!(storage["ExecStart"].contains("storage record"));
    assert_eq!(unit("mm-storage.timer")["OnUnitInactiveSec"], "60");
    let plist = plist_dict(
        &std::fs::read_to_string(
            code_dir().join("monitoring/launchd/org.machine-manager.storage.plist"),
        )
        .unwrap(),
    );
    assert_eq!(
        (
            &plist["StartInterval"],
            &plist["Umask"],
            &json!(plist["ProgramArguments"].as_array().unwrap()[1..3])
        ),
        (&json!(60), &json!(0o077), &json!(["storage", "record"]))
    );
}

// ------------------------------------------------------------------------------------------------ Exported

/// `Exported.profile_with(**over)`.
fn profile_with(t: &TempData, over: &[(&str, Value)]) -> Map<String, Value> {
    let mut a = vec![("storage_url", json!(STORAGE_URL))];
    a.extend(over.iter().cloned());
    let mut p = t.profile();
    p.insert(
        "machines".into(),
        json!([
            machine_config("peer-a", &a),
            machine_config("peer-b", &[]),
            machine_config(
                "peer-c",
                &[(
                    "storage_url",
                    json!("https://example.invalid/c/storage.json")
                )]
            )
        ]),
    );
    p
}

fn write_local(t: &TempData, text: &[u8]) {
    write_storage(t, text);
}

fn each_peer(at: f64) -> impl Fn(&str) -> Vec<u8> + Send + Sync {
    move |id: &str| dumps(&snap(id, at))
}

data_test!(
    /// test_storage_fleet.py Exported.test_local_only_when_the_file_exists
    local_only_when_the_file_exists,
    |t| {
        let profile = t.profile();
        assert_eq!(exported(&profile, NOW), Vec::new());
        let doc = snap(LOCAL, NOW);
        write_local(&t, &dumps(&doc));
        assert_eq!(exported(&profile, NOW + 10.0), [entry(LOCAL, doc.clone(), true)]);
        assert_eq!(exported(&profile, NOW + STORAGE_FRESH_S), [entry(LOCAL, doc.clone(), false)]);
        assert_eq!(exported(&profile, NOW - 6.0), [entry(LOCAL, doc.clone(), false)], "future");
        assert_eq!(exported(&profile, NOW - 5.0), [entry(LOCAL, doc.clone(), true)]);
        for text in [b"not json".to_vec(), dumps(&with_extra(&doc)), dumps(&snap("other", NOW)), Vec::new()] {
            write_local(&t, &text);
            assert_eq!(exported(&profile, NOW), [entry(LOCAL, Value::Null, false)]);
        }
        std::fs::remove_file(t.path(&["storage.json"])).unwrap();
        std::os::unix::fs::symlink(t.root.join("missing"), t.path(&["storage.json"])).unwrap();
        assert_eq!(exported(&profile, NOW), [entry(LOCAL, Value::Null, false)], "dangling link exists");
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_peer_freshness_needs_collection_and_source_age
    peer_freshness_needs_collection_and_source_age,
    |t| {
        let profile = profile_with(&t, &[("storage_stale_after_s", json!(120))]);
        let doc = snap("peer-a", NOW - 100.0);
        let d = dumps(&doc);
        collect_each(&profile, NOW, move |id| if id == "peer-a" { d.clone() } else { Vec::new() });
        write_local(&t, &dumps(&snap(LOCAL, NOW)));
        assert_eq!(
            exported(&profile, NOW + 10.0),
            [entry(LOCAL, snap(LOCAL, NOW), true), entry("peer-a", doc.clone(), true), entry("peer-c", Value::Null, false)]
        );
        assert_eq!(exported(&profile, NOW + 25.0)[1], entry("peer-a", doc.clone(), false), "source age 125");
        assert_eq!(exported(&profile, NOW - 6.0)[1], entry("peer-a", doc, false), "collected in future");
        // A fresh source does not hide an old collection.
        let young = snap("peer-a", NOW + 3.0); // source age stays below the limit when collection age reaches it
        collect_with(&profile, NOW, dumps(&young));
        assert_eq!(exported(&profile, NOW + 119.0)[1], entry("peer-a", young.clone(), true));
        assert_eq!(exported(&profile, NOW + 120.0)[1], entry("peer-a", young, false), "collection age");
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_missing_invalid_or_foreign_peer_caches_are_none
    missing_invalid_or_foreign_peer_caches_are_none,
    |t| {
        let profile = profile_with(&t, &[]);
        assert_eq!(exported(&profile, NOW), [entry("peer-a", Value::Null, false), entry("peer-c", Value::Null, false)]);
        collect_each(&profile, NOW, each_peer(NOW));
        let path = t.path(&["fleet-storage", "peer-a.json"]);
        let good: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(exported(&profile, NOW)[0].2);
        let mut no_error = good.clone();
        no_error.as_object_mut().unwrap().remove("error");
        let recs = [
            with_extra(&good),
            with(good.clone(), &[("id", json!("peer-c"))]),
            with(good.clone(), &[("machine_id", json!("central"))]),
            with(good.clone(), &[("kind", json!("fleet"))]),
            with(good.clone(), &[("collected_at", Value::Null)]),
            with(good.clone(), &[("snapshot", snap("peer-c", NOW))]),
            with(good.clone(), &[("snapshot", with(good["snapshot"].clone(), &[("time", json!(NOW + 1.0))]))]),
            with(good.clone(), &[("error", json!(PEER_ERROR))]),
            with(good.clone(), &[("error", json!("other text"))]),
            with(good.clone(), &[("error", json!(""))]),
            with(good.clone(), &[("snapshot", Value::Null), ("error", Value::Null)]),
            no_error,
        ];
        for rec in recs {
            std::fs::write(&path, rec.to_string()).unwrap();
            assert_eq!(exported(&profile, NOW)[0], entry("peer-a", Value::Null, false), "{rec:.120}");
        }
        std::fs::write(&path, format!("{}{}", good, " ".repeat(CACHE_BYTES + 1))).unwrap();
        assert_eq!(exported(&profile, NOW)[0], entry("peer-a", Value::Null, false), "byte bound");
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_peers_need_a_valid_attempt_marker_no_older_than_the_entry
    peers_need_a_valid_attempt_marker_no_older_than_the_entry,
    |t| {
        let profile = profile_with(&t, &[]);
        collect_each(&profile, NOW, each_peer(NOW));
        assert_eq!(exported(&profile, NOW).iter().map(|x| x.2).collect::<Vec<_>>(), [true, true]);
        let marker = t.path(&[ATTEMPT]);
        let good: Value = serde_json::from_str(&std::fs::read_to_string(&marker).unwrap()).unwrap();
        let none = [entry("peer-a", Value::Null, false), entry("peer-c", Value::Null, false)];
        for doc in [
            with(good.clone(), &[("machine_id", json!("other"))]),
            with_extra(&good),
            with(good.clone(), &[("kind", json!("fleet"))]),
            with(good.clone(), &[("schema_version", json!(2))]),
            with(good.clone(), &[("time", Value::Null)]),
        ] {
            std::fs::write(&marker, doc.to_string()).unwrap();
            assert_eq!(exported(&profile, NOW), none, "{doc}");
        }
        std::fs::remove_file(&marker).unwrap();
        assert_eq!(exported(&profile, NOW), none);
        // a later attempt whose entries were never written
        std::fs::write(&marker, with(good, &[("time", json!(NOW + 1.0))]).to_string()).unwrap();
        assert_eq!(
            exported(&profile, NOW + 2.0),
            [entry("peer-a", snap("peer-a", NOW), false), entry("peer-c", snap("peer-c", NOW), false)]
        );
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_checked_documents_are_reused_until_the_file_changes (the results; the
    /// `valid` call counts are a Python mechanism: NOT-PORTED)
    checked_documents_are_reused_until_the_file_changes,
    |t| {
        let profile = profile_with(&t, &[]);
        collect_each(&profile, NOW, each_peer(NOW));
        write_local(&t, &dumps(&snap(LOCAL, NOW)));
        let first = exported(&profile, NOW);
        assert_eq!(first.iter().map(|x| x.2).collect::<Vec<_>>(), [true, true, true]);
        let again: Vec<(String, Value, bool)> =
            first[..1].iter().cloned().chain(first[1..].iter().map(|(i, d, _)| (i.clone(), d.clone(), true))).collect();
        assert_eq!(exported(&profile, NOW + 1.0), again);
        let later = snap("peer-a", NOW + 2.0); // a new collection replaces the file
        let l = dumps(&later);
        collect_each(&profile, NOW + 2.0, move |id| if id == "peer-a" { l.clone() } else { dumps(&snap(id, NOW + 2.0)) });
        let got = exported(&profile, NOW + 3.0);
        assert_eq!(got[1], entry("peer-a", later, true));
        std::fs::write(t.path(&["fleet-storage", "peer-a.json"]), "not json").unwrap();
        assert_eq!(exported(&profile, NOW + 3.0)[1], entry("peer-a", Value::Null, false));
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_peers_after_the_read_deadline_are_unknown_for_that_scrape
    peers_after_the_read_deadline_are_unknown_for_that_scrape,
    |t| {
        let profile = profile_with(&t, &[]);
        collect_each(&profile, NOW, each_peer(NOW));
        write_local(&t, &dumps(&snap(LOCAL, NOW)));
        let hooks = ReaderHooks { read_deadline_s: Some(-1.0), ..ReaderHooks::default() };
        let got = api::sf_exported_snapshots(&profile, NOW, &hooks);
        assert_eq!((got[0].0.as_str(), got[0].2), (LOCAL, true));
        assert_eq!(got[1..], [entry("peer-a", Value::Null, false), entry("peer-c", Value::Null, false)]);
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_a_deadline_never_starves_the_same_peers
    a_deadline_never_starves_the_same_peers,
    |t| {
        let profile = profile_with(&t, &[]);
        collect_each(&profile, NOW, each_peer(NOW));
        let tick = Arc::new(AtomicU64::new(0));
        let c = Arc::clone(&tick);
        // itertools.count(0, 1.5): the deadline passes after one peer check in each scrape
        let clock: Arc<dyn Fn() -> f64 + Send + Sync> =
            Arc::new(move || c.fetch_add(1, Ordering::SeqCst) as f64 * 1.5);
        let hooks = ReaderHooks { monotonic: Some(clock), ..ReaderHooks::default() };
        let first = api::sf_exported_snapshots(&profile, NOW, &hooks);
        let second = api::sf_exported_snapshots(&profile, NOW, &hooks);
        assert_eq!(first.iter().map(|x| x.2).collect::<Vec<_>>(), [true, false]); // profile order is kept
        assert_eq!(
            second.iter().map(|x| x.2).collect::<Vec<_>>(),
            [false, true],
            "the next scrape starts with the peer not reached"
        );
        assert_eq!(exported(&profile, NOW).iter().map(|x| x.2).collect::<Vec<_>>(), [true, true]);
    }
);

data_test!(
    /// test_storage_fleet.py Exported.test_reader_is_read_only (black box: no path under the root is added or
    /// removed; the fetch/write/collect mocks are NOT-PORTED)
    reader_is_read_only,
    |t| {
        let profile = profile_with(&t, &[]);
        write_local(&t, &dumps(&snap(LOCAL, NOW)));
        let before = file_tree(&t.root);
        assert_eq!(exported(&profile, NOW).len(), 3);
        assert_eq!(file_tree(&t.root), before);
    }
);

// ------------------------------------------------------------------------------------------------ Export

data_test!(
    /// test_storage_fleet.py Export.test_export_reads_local_and_peer_storage_and_nothing_without_opt_in
    export_reads_local_and_peer_storage_and_nothing_without_opt_in,
    |t| {
        let mut profile = t.profile();
        profile.insert(
            "machines".into(),
            json!([machine_config("peer-a", &[("storage_url", json!(STORAGE_URL))]), machine_config("peer-b", &[])]),
        );
        let (plain, _) = api::export(&t.profile(), &base_settings(&[]), NOW);
        assert!(!plain.contains("machine_manager_storage_"));
        write_storage(&t, &dumps(&snap(LOCAL, NOW)));
        collect_with(&profile, NOW, dumps(&snap("peer-a", NOW)));
        let (text, _) = api::export(&profile, &base_settings(&[]), NOW + 10.0);
        for ident in [LOCAL, "peer-a"] {
            assert!(text.contains(&format!("machine_manager_storage_snapshot_fresh{{machine_id=\"{ident}\"}} 1")));
            let re = regex::Regex::new(&format!(
                r#"machine_manager_storage_filesystem_size_bytes\{{[^}}]*machine_id="{ident}""#
            ))
            .unwrap();
            assert!(re.is_match(&text), "{ident}");
        }
        let peer_b = regex::Regex::new(r#"machine_manager_storage_\w+\{[^}]*machine_id="peer-b""#).unwrap();
        assert!(!peer_b.is_match(&text));
        let (stale, _) = api::export(&profile, &base_settings(&[]), NOW + 10.0 + STORAGE_FRESH_S);
        assert!(stale.contains(&format!("machine_manager_storage_snapshot_fresh{{machine_id=\"{LOCAL}\"}} 0")));
        assert!(!stale.contains("machine_manager_storage_filesystem_size_bytes"));
    }
);
