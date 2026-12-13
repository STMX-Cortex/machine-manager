// SPDX-License-Identifier: Apache-2.0
//! The coder's tests of the macOS collector, after tests/test_storage_darwin.py (T3 ports that file 1:1).
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used
)] // test code

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use mm_storage_collect::common::{self, Env};
use mm_storage_collect::darwin::{self, GroupLimits, ProbeOs};
use mm_storage_collect::run::Bounded;
use mm_storage_collect::{Fail, Res, model};
use serde_json::{Map, Value, json};

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const VOL: &str = "11111111-1111-1111-1111-111111111111";
const OTHER: &str = "22222222-2222-2222-2222-222222222222";
const POOL: &str = "33333333-3333-3333-3333-333333333333";
const POOL4: &str = "44444444-4444-4444-4444-444444444444";

fn mount_full(path: &str, fsid: i64, dev: Option<&str>, fs: &str, ro: bool) -> Value {
    json!({"mount": path, "fs_type": fs, "category": darwin::category(fs), "fsid": [fsid, 0], "dev": dev,
           "read_only": ro})
}

fn mount(path: &str, fsid: i64, dev: &str) -> Value {
    mount_full(path, fsid, Some(dev), "apfs", false)
}

fn root() -> Value {
    mount("/", 1, "disk3s1")
}

fn disk(dev: &str, vol: Option<&str>) -> Value {
    json!({"dev": dev, "uuid": null, "volume_uuid": vol, "size_bytes": 1000})
}

fn volume(vol: &str, container: &str, pool: &str) -> Value {
    json!({"volume_uuid": vol, "container": container, "container_uuid": pool})
}

fn cap(total: u64, free: u64, avail: u64) -> Value {
    model::capacity(Some(total), Some(free), Some(avail)).unwrap()
}

fn sid(kind: &str, basis: &str, value: &str) -> String {
    model::storage_id(kind, basis, value).unwrap()
}

type Reply = (Option<Value>, Option<&'static str>);

struct Fx {
    platform: &'static str,
    rows: Vec<Value>,
    disks: Vec<Value>,
    volumes: Value,
    replies: HashMap<String, Reply>,
    info: HashMap<String, Reply>,
    failures: HashMap<String, &'static str>,
    calls: Vec<(String, Option<Value>)>,
}

impl Fx {
    fn new() -> Fx {
        Fx {
            platform: "darwin",
            rows: vec![root()],
            disks: vec![disk("disk3s1", Some(VOL))],
            volumes: json!({"disk3s1": volume(VOL, "disk3", POOL)}),
            replies: HashMap::new(),
            info: HashMap::new(),
            failures: HashMap::new(),
            calls: Vec::new(),
        }
    }

    fn rows(mut self, rows: Vec<Value>) -> Fx {
        self.rows = rows;
        self
    }

    fn meta(mut self, disks: Vec<Value>, volumes: Value) -> Fx {
        self.disks = disks;
        self.volumes = volumes;
        self
    }

    fn reply(mut self, path: &str, reply: Reply) -> Fx {
        self.replies.insert(path.to_string(), reply);
        self
    }

    fn info(mut self, dev: &str, reply: Reply) -> Fx {
        self.info.insert(dev.to_string(), reply);
        self
    }
}

impl Env for Fx {
    fn platform(&self) -> &str {
        self.platform
    }

    fn time(&mut self) -> f64 {
        1_800_000_000.0
    }

    fn monotonic(&mut self) -> f64 {
        0.0
    }

    fn work(&mut self, mode: &str, payload: Option<&Value>, _timeout: f64) -> Reply {
        self.calls.push((mode.to_string(), payload.cloned()));
        if let Some(f) = self.failures.get(mode) {
            return (None, Some(f));
        }
        match mode {
            "--mounts" => (
                Some(json!({"boot": BOOT, "mounts": self.rows, "reason": null})),
                None,
            ),
            "--disks" => (Some(json!({"disks": self.disks, "reason": null})), None),
            "--apfs" => (Some(json!({"volumes": self.volumes, "reason": null})), None),
            "--info" => {
                let dev = payload.unwrap().as_str().unwrap();
                self.info.get(dev).cloned().unwrap_or((
                    Some(
                        json!({"volume_uuid": null, "snapshot_uuid": null, "snapshot": false,
                                "container": null}),
                    ),
                    None,
                ))
            }
            _ => {
                let path = payload.unwrap()["path"].as_str().unwrap().to_string();
                if let Some(r) = self.replies.get(&path) {
                    return r.clone();
                }
                // `bypath = {r["mount"]: r for r in rows}`: the last row of a path.
                let row = self
                    .rows
                    .iter()
                    .rev()
                    .find(|r| r["mount"] == path.as_str())
                    .unwrap()
                    .clone();
                (
                    Some(json!({"row": row, "capacity": cap(1000, 300, 200), "reason": null})),
                    None,
                )
            }
        }
    }
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn run_limited(
    mut fx: Fx,
    include: &[&str],
    exclude: &[&str],
    limits: GroupLimits,
) -> (Value, Vec<(String, Option<Value>)>) {
    let rec = darwin::collect_limited(
        &mut fx,
        "test-machine",
        &strings(include),
        &strings(exclude),
        5.0,
        limits,
    )
    .unwrap();
    assert!(model::valid(&rec), "{rec}");
    (rec, fx.calls)
}

fn run(fx: Fx) -> (Value, Vec<(String, Option<Value>)>) {
    run_limited(fx, &[], &[], GroupLimits::default())
}

fn files(rec: &Value) -> &Vec<Value> {
    rec["filesystems"].as_array().unwrap()
}

fn by_mounts(rec: &Value, mounts: Value) -> &Value {
    files(rec).iter().find(|f| f["mounts"] == mounts).unwrap()
}

fn set_of(rec: &Value, key: &str) -> HashSet<String> {
    files(rec).iter().map(|f| f[key].to_string()).collect()
}

fn probes(calls: &[(String, Option<Value>)]) -> Vec<String> {
    calls
        .iter()
        .filter(|(m, _)| m == "--probe")
        .map(|(_, p)| p.as_ref().unwrap()["path"].as_str().unwrap().to_string())
        .collect()
}

// ---------------------------------------------------------------- Collector

#[test]
fn apfs_volumes_keep_individual_capacity_and_share_only_a_group() {
    let rows = vec![root(), mount("/System/Volumes/Data", 2, "disk3s2")];
    let reply = json!({"row": rows[1], "capacity": cap(900, 250, 100), "reason": null});
    let (rec, _) = run(Fx::new()
        .rows(rows)
        .meta(
            vec![disk("disk3s1", Some(VOL)), disk("disk3s2", Some(OTHER))],
            json!({"disk3s1": volume(VOL, "disk3", POOL), "disk3s2": volume(OTHER, "disk3", POOL)}),
        )
        .reply("/System/Volumes/Data", (Some(reply), None)));
    assert_eq!(rec["state"], "OK");
    assert_eq!(files(&rec).len(), 2);
    assert_eq!(set_of(&rec, "capacity_group").len(), 1);
    assert_eq!(
        files(&rec)[0]["capacity_group"],
        sid("capacity", "uuid", POOL)
    );
    let totals: HashSet<u64> = files(&rec)
        .iter()
        .map(|f| f["capacity"]["total_bytes"].as_u64().unwrap())
        .collect();
    assert_eq!(totals, HashSet::from([900, 1000]));
    assert!(rec.get("total_bytes").is_none());
}

#[test]
fn aliases_are_one_record_with_first_capacity_and_mixed_ro() {
    let rows = vec![
        root(),
        mount_full("/alias", 1, Some("disk3s1"), "apfs", true),
    ];
    let reply = json!({"row": rows[1], "capacity": cap(1000, 200, 100), "reason": null});
    let (rec, _) = run(Fx::new().rows(rows).reply("/alias", (Some(reply), None)));
    assert_eq!(files(&rec).len(), 1);
    let fs = &files(&rec)[0];
    assert_eq!(fs["mounts"], json!(["/", "/alias"]));
    assert_eq!(fs["read_only"], Value::Null);
    assert_eq!(fs["capacity"], cap(1000, 300, 200));
}

#[test]
fn uuid_identity_survives_rename_and_snapshot_does_not_merge_with_live_volume() {
    let (first, _) = run(Fx::new());
    let (renamed, _) = run(Fx::new().rows(vec![mount("/new", 1, "disk3s1")]));
    assert_eq!(files(&first)[0]["id"], files(&renamed)[0]["id"]);
    let rows = vec![mount("/", 1, "disk3s1s1"), mount("/live", 2, "disk3s1")];
    let snap =
        json!({"volume_uuid": VOL, "snapshot_uuid": OTHER, "snapshot": true, "container": "disk3"});
    let (rec, _) = run(Fx::new().rows(rows).info("disk3s1s1", (Some(snap), None)));
    assert_eq!(files(&rec).len(), 2);
    assert_eq!(set_of(&rec, "id").len(), 2);
    assert_eq!(set_of(&rec, "capacity_group").len(), 1);
}

#[test]
fn root_snapshot_listed_by_diskutil_keeps_its_uuid_and_container_group() {
    let rows = || {
        vec![
            mount_full("/", 1, Some("disk3s1s1"), "apfs", true),
            mount("/System/Volumes/Data", 2, "disk3s5"),
        ]
    };
    let disks = || {
        vec![
            disk("disk3s1", Some(VOL)),
            disk("disk3s1s1", Some(OTHER)),
            disk("disk3s5", Some(POOL4)),
        ]
    };
    let volumes =
        || json!({"disk3s1": volume(VOL, "disk3", POOL), "disk3s5": volume(POOL4, "disk3", POOL)});
    let snap = json!({"volume_uuid": OTHER, "snapshot_uuid": OTHER, "snapshot": true, "container": "disk3"});
    let fx = || Fx::new().rows(rows()).meta(disks(), volumes());
    let (first, calls) = run(fx().info("disk3s1s1", (Some(snap.clone()), None)));
    let (second, _) = run(fx().info("disk3s1s1", (Some(snap.clone()), None)));
    let infos: Vec<&Value> = calls
        .iter()
        .filter(|(m, _)| m == "--info")
        .map(|(_, p)| p.as_ref().unwrap())
        .collect();
    assert_eq!(infos, [&json!("disk3s1s1")]);
    assert_eq!(first["state"], "OK");
    let root = by_mounts(&first, json!(["/"]));
    assert_eq!(root["id"], sid("filesystem", "uuid", OTHER));
    assert_eq!(root["capacity_group"], sid("capacity", "uuid", POOL));
    assert_eq!(
        set_of(&first, "capacity_group"),
        HashSet::from([root["capacity_group"].to_string()])
    );
    let ids = |r: &Value| files(r).iter().map(|f| f["id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&first), ids(&second));
    let (failed, _) = run(fx().info("disk3s1s1", (None, Some("timeout"))));
    let root = by_mounts(&failed, json!(["/"]));
    assert_eq!(
        (&failed["state"], &failed["reason"]),
        (&json!("PARTIAL"), &json!("timeout"))
    );
    assert!(root["id"].as_str().unwrap().contains(":session:"));
    assert_eq!(root["capacity_group"], Value::Null);
}

#[test]
fn cloned_volume_and_container_uuids_do_not_merge_native_objects() {
    let (rec, _) = run(Fx::new()
        .rows(vec![root(), mount("/clone", 2, "disk4s1")])
        .meta(
            vec![disk("disk3s1", Some(VOL)), disk("disk4s1", Some(VOL))],
            json!({"disk3s1": volume(VOL, "disk3", POOL), "disk4s1": volume(VOL, "disk4", POOL)}),
        ));
    assert_eq!(files(&rec).len(), 2);
    assert!(
        files(&rec)
            .iter()
            .all(|f| f["id"].as_str().unwrap().contains(":session:"))
    );
    assert_eq!(set_of(&rec, "capacity_group").len(), 2);
}

#[test]
fn duplicate_device_uuid_falls_back_and_missing_topology_remains_unknown() {
    let mut a = disk("disk3s1", Some(VOL));
    let mut b = disk("disk4s1", Some(OTHER));
    a["uuid"] = json!(POOL);
    b["uuid"] = json!(POOL);
    let (rec, _) = run(Fx::new()
        .rows(vec![
            root(),
            mount_full("/other", 2, Some("disk4s1"), "hfs", false),
        ])
        .meta(vec![a, b], json!({})));
    let devices = rec["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    assert!(
        devices
            .iter()
            .all(|d| d["id"].as_str().unwrap().contains(":session:"))
    );
    assert!(files(&rec).iter().all(|f| f["capacity_group"].is_null()));
}

#[test]
fn session_fallback_changes_between_observations_instead_of_claiming_stability() {
    let (a, _) = run(Fx::new().meta(vec![], json!({})));
    let (b, _) = run(Fx::new().meta(vec![], json!({})));
    assert_ne!(files(&a)[0]["id"], files(&b)[0]["id"]);
    assert!(files(&a)[0]["id"].as_str().unwrap().contains(":session:"));
    assert_eq!(files(&a)[0]["device_ids"], json!([]));
}

#[test]
fn default_filtering_and_exact_include_exclude_precede_path_access() {
    let rows = || {
        vec![
            root(),
            mount_full("/remote", 2, None, "smbfs", false),
            mount_full("/dev", 3, None, "devfs", false),
            mount_full("/unknown", 4, None, "osxfuse", false),
        ]
    };
    let (_, calls) = run(Fx::new().rows(rows()));
    assert_eq!(probes(&calls), ["/"]);
    let (rec, calls) = run_limited(
        Fx::new().rows(rows()),
        &["/remote"],
        &["/"],
        GroupLimits::default(),
    );
    assert_eq!(probes(&calls), ["/remote"]);
    assert_eq!(files(&rec)[0]["category"], "network");
}

#[test]
fn autofs_and_children_remain_metadata_only() {
    let rows = vec![
        mount_full("/auto", 2, None, "autofs", false),
        mount_full("/auto/remote", 3, None, "nfs", false),
    ];
    let (rec, calls) = run_limited(
        Fx::new().rows(rows).meta(vec![], json!({})),
        &["/auto", "/auto/remote"],
        &[],
        GroupLimits::default(),
    );
    assert!(probes(&calls).is_empty());
    assert!(!files(&rec).is_empty());
    assert!(
        files(&rec)
            .iter()
            .all(|f| f["capacity_reason"] == "unsupported")
    );
}

#[test]
fn secret_shaped_paths_are_omitted_not_rewritten() {
    let (rec, calls) = run(Fx::new().rows(vec![root(), mount("/TOKEN=secret-data", 2, "disk4s1")]));
    assert_eq!(rec["reason"], "invalid_data");
    assert!(!rec.to_string().contains("secret-data"));
    assert!(!probes(&calls).iter().any(|p| p == "/TOKEN=secret-data"));
}

#[test]
fn changed_mount_is_not_attributed_to_discovered_filesystem() {
    let replies = [
        json!({"row": mount("/", 99, "disk3s1"), "capacity": cap(1000, 300, 200), "reason": null}),
        json!({"row": null, "capacity": model::capacity_none(), "reason": "read_failed"}),
    ];
    for reply in replies {
        let (rec, _) = run(Fx::new().reply("/", (Some(reply), None)));
        assert_eq!(rec["state"], "PARTIAL");
        assert_eq!(rec["filesystems"], json!([]));
    }
}

#[test]
fn capacity_failure_keeps_metadata_with_null_bytes() {
    for reason in ["timeout", "permission_denied", "invalid_data"] {
        let (rec, _) = run(Fx::new().reply("/", (None, Some(reason))));
        assert_eq!(files(&rec)[0]["capacity"], model::capacity_none());
        assert_eq!(files(&rec)[0]["capacity_reason"], reason);
    }
}

#[test]
fn a_later_healthy_alias_supplies_capacity() {
    let (rec, _) = run(Fx::new()
        .rows(vec![root(), mount("/alias", 1, "disk3s1")])
        .reply("/", (None, Some("permission_denied"))));
    assert_eq!(files(&rec)[0]["capacity_reason"], Value::Null);
    assert_eq!(files(&rec)[0]["capacity"], cap(1000, 300, 200));
}

#[test]
fn record_and_alias_limits_are_partial() {
    let rows: Vec<Value> = (0..4)
        .map(|n| mount(&format!("/v{n}"), n + 1, &format!("disk{n}s1")))
        .collect();
    let limits = GroupLimits {
        records: 2,
        ..GroupLimits::default()
    };
    let (rec, _) = run_limited(
        Fx::new().rows(rows).meta(vec![], json!({})),
        &[],
        &[],
        limits,
    );
    assert_eq!(
        (files(&rec).len(), &rec["reason"]),
        (2, &json!("truncated"))
    );
    let rows: Vec<Value> = (0..4)
        .map(|n| mount(&format!("/v{n}"), 1, "disk3s1"))
        .collect();
    let limits = GroupLimits {
        mounts: 2,
        ..GroupLimits::default()
    };
    let (rec, _) = run_limited(Fx::new().rows(rows), &[], &[], limits);
    assert_eq!(
        (
            files(&rec)[0]["mounts"].as_array().unwrap().len(),
            &rec["reason"]
        ),
        (2, &json!("truncated"))
    );
}

#[test]
fn missing_diskutil_preserves_capacity_with_explicit_partial_inventory() {
    let mut fx = Fx::new();
    fx.failures.insert("--disks".into(), "read_failed");
    fx.failures.insert("--apfs".into(), "timeout");
    let (rec, _) = run(fx);
    assert_eq!(rec["state"], "PARTIAL");
    assert_eq!(rec["devices"], json!([]));
    assert_eq!(files(&rec)[0]["capacity"], cap(1000, 300, 200));
    assert_eq!(files(&rec)[0]["capacity_group"], Value::Null);
}

#[test]
fn duplicate_snapshot_uuid_across_fsids_is_disambiguated() {
    let extra =
        json!({"volume_uuid": VOL, "snapshot_uuid": OTHER, "snapshot": true, "container": null});
    let (rec, _) = run(Fx::new()
        .rows(vec![
            mount("/", 1, "disk3s1s1"),
            mount("/clone", 2, "disk4s1s1"),
        ])
        .meta(vec![], json!({}))
        .info("disk3s1s1", (Some(extra.clone()), None))
        .info("disk4s1s1", (Some(extra), None)));
    assert_eq!(rec["state"], "PARTIAL");
    assert_eq!(set_of(&rec, "id").len(), 2);
    assert!(
        files(&rec)
            .iter()
            .all(|f| f["id"].as_str().unwrap().contains(":session:"))
    );
}

#[test]
fn bad_arguments_and_wrong_platform_do_not_start_workers() {
    let mut fx = Fx::new();
    for timeout in [0.0, 31.0, f64::INFINITY, f64::NAN, 0.04] {
        assert!(darwin::collect_with(&mut fx, "test-machine", &[], &[], timeout).is_err());
    }
    assert!(
        darwin::collect_with(&mut fx, "test-machine", &strings(&["relative"]), &[], 5.0).is_err()
    );
    assert!(darwin::collect_with(&mut fx, "bad\nmachine", &[], &[], 5.0).is_err());
    fx.platform = "linux";
    let rec = darwin::collect_with(&mut fx, "test-machine", &[], &[], 5.0).unwrap();
    assert!(model::valid(&rec));
    assert_eq!(rec["reason"], "unsupported");
    assert!(fx.calls.is_empty());
}

#[test]
fn a_json_null_reply_is_python_none() {
    // `_work` may return a JSON null document (Python `None` with no reason): the record then has a null capacity
    // without a reason, `model.valid` rejects it, and Python returns the invalid_data envelope.
    let mut fx = Fx::new().reply("/", (Some(Value::Null), None));
    let rec = darwin::collect_with(&mut fx, "test-machine", &[], &[], 5.0).unwrap();
    assert!(model::valid(&rec));
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("UNKNOWN"), &json!("invalid_data"))
    );
    assert_eq!(rec["filesystems"], json!([]));
}

#[test]
fn discovery_deadline_and_metadata_failure_are_explicit() {
    let mut fx = Fx::new();
    fx.failures.insert("--mounts".into(), "timeout");
    let rec = darwin::collect_with(&mut fx, "test-machine", &[], &[], 0.1).unwrap();
    assert!(model::valid(&rec));
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("UNKNOWN"), &json!("timeout"))
    );
}

// ---------------------------------------------------------------- Probe

struct FakeOs {
    fsids: Vec<i32>,
    bavail: u64,
    next_fd: i32,
    closed: Vec<i32>,
}

impl FakeOs {
    fn new(changed: bool, hidden: bool, invalid: bool) -> FakeOs {
        FakeOs {
            fsids: vec![if hidden { 9 } else { 1 }, if changed { 9 } else { 1 }],
            bavail: if invalid { 40 } else { 20 },
            next_fd: 10,
            closed: Vec::new(),
        }
    }
}

impl ProbeOs for FakeOs {
    fn open_evtonly(&mut self, _path: &str) -> Res<i32> {
        let fd = self.next_fd;
        self.next_fd = self.next_fd.saturating_add(1);
        Ok(fd)
    }

    fn close(&mut self, fd: i32) {
        self.closed.push(fd);
    }

    fn fstatfs(&mut self, _fd: i32) -> Res<mm_sys::StatFs> {
        let fsid = self.fsids.remove(0);
        Ok(mm_sys::StatFs {
            bsize: 10,
            iosize: 0,
            blocks: 100,
            bfree: 30,
            bavail: self.bavail,
            files: 0,
            ffree: 0,
            fsid: [fsid, 0],
            owner: 0,
            fs_type_number: 0,
            flags: 0,
            subtype: 0,
            fstype: b"apfs".to_vec(),
            mount: b"/".to_vec(),
            source: b"/dev/disk3s1".to_vec(),
            flags_ext: 0,
        })
    }
}

#[test]
fn descriptor_capacity_and_both_descriptors_closed() {
    let mut os = FakeOs::new(false, false, false);
    let result = darwin::probe(&mut os, "/", &[root()]).unwrap();
    assert_eq!(result["capacity"], cap(1000, 300, 200));
    assert_eq!(result["reason"], Value::Null);
    assert_eq!(result["row"], root());
    assert_eq!(os.closed, [11, 10]);
}

#[test]
fn hidden_or_changed_mount_does_not_supply_capacity() {
    for (changed, hidden) in [(true, false), (false, true)] {
        let mut os = FakeOs::new(changed, hidden, false);
        let result = darwin::probe(&mut os, "/", &[root()]).unwrap();
        assert_eq!(result["row"], Value::Null);
        assert_eq!(result["capacity"], model::capacity_none());
        assert!(os.closed.contains(&10));
    }
}

#[test]
fn inconsistent_capacity_is_rejected() {
    let mut os = FakeOs::new(false, false, true);
    let err = darwin::probe(&mut os, "/", &[root()]).unwrap_err();
    assert_eq!(err.reason(), "invalid_data");
    assert_eq!(os.closed, [10]);
}

#[test]
fn mount_rows_reject_long_or_non_ascii_metadata() {
    let mut os = FakeOs::new(false, false, false);
    let mut st = os.fstatfs(10).unwrap();
    assert_eq!(darwin::mount_row(&st).unwrap(), root());
    st.source = b"/dev/not-a-disk".to_vec();
    assert_eq!(darwin::mount_row(&st).unwrap()["dev"], Value::Null);
    st.flags = mm_sys::MNT_RDONLY;
    assert_eq!(darwin::mount_row(&st).unwrap()["read_only"], true);
    let mut bad = st.clone();
    bad.fstype = vec![0xe9];
    assert!(matches!(darwin::mount_row(&bad), Err(Fail::Invalid(_))));
    let mut bad = st.clone();
    bad.fstype = vec![b'a'; 16];
    assert!(darwin::mount_row(&bad).is_err());
    let mut bad = st;
    bad.mount = vec![b'a'; 1024];
    assert!(darwin::mount_row(&bad).is_err());
}

// ---------------------------------------------------------------- Workers

fn ok(raw: &[u8]) -> Bounded {
    Bounded {
        rc: Some(0),
        out: raw.to_vec(),
        error: None,
    }
}

#[test]
fn fixed_diskutil_commands_and_sanitized_info() {
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
         <key>DeviceIdentifier</key><string>disk3s1</string>\
         <key>VolumeUUID</key><string>{VOL}</string>\
         <key>VolumeName</key><string>PRIVATE</string>\
         <key>APFSContainerReference</key><string>disk3</string>\
         <key>APFSSnapshotUUID</key><string>{OTHER}</string>\
         <key>APFSSnapshot</key><true/></dict></plist>\n"
    );
    let dev = json!("disk3s1");
    let (info, error) = darwin::interpret("--info", Some(&dev), &ok(plist.as_bytes()));
    assert_eq!(error, None);
    let info = info.unwrap();
    assert!(!info.to_string().contains("PRIVATE"));
    assert_eq!(
        info,
        json!({"volume_uuid": VOL, "snapshot_uuid": OTHER, "container": "disk3", "snapshot": true})
    );
    assert_eq!(
        darwin::diskutil_argv("--info", Some(&dev)).unwrap(),
        ["/usr/sbin/diskutil", "info", "-plist", "disk3s1"]
    );
    assert_eq!(
        darwin::diskutil_argv("--disks", None).unwrap(),
        ["/usr/sbin/diskutil", "list", "-plist"]
    );
    assert_eq!(
        darwin::diskutil_argv("--apfs", None).unwrap(),
        ["/usr/sbin/diskutil", "apfs", "list", "-plist"]
    );
    assert_eq!(
        darwin::diskutil_argv("--info", Some(&json!("/dev/disk3s1; rm"))),
        None
    );
    let other = json!("disk4s1");
    assert_eq!(
        darwin::interpret("--info", Some(&other), &ok(plist.as_bytes())),
        (None, Some("invalid_data"))
    );
}

#[test]
fn worker_failure_does_not_echo_stderr_or_accept_nonfinite_json() {
    for raw in [&b"{\"x\":NaN}"[..], b"{\"x\":1,\"x\":2}", b"not-json"] {
        assert_eq!(
            darwin::interpret("--mounts", None, &ok(raw)),
            (None, Some("invalid_data"))
        );
    }
    assert_eq!(
        darwin::interpret("--disks", None, &ok(b"<?xml?>bad")),
        (None, Some("invalid_data"))
    );
    let timed_out = Bounded {
        rc: None,
        out: b"PRIVATE".to_vec(),
        error: Some("read command timed out".into()),
    };
    assert_eq!(
        darwin::interpret("--mounts", None, &timed_out),
        (None, Some("timeout"))
    );
    assert_eq!(
        darwin::interpret("--mounts", None, &ok(b"{\"error\":\"permission_denied\"}")),
        (None, Some("permission_denied"))
    );
    let failed = Bounded {
        rc: Some(1),
        out: Vec::new(),
        error: None,
    };
    assert_eq!(
        darwin::interpret("--mounts", None, &failed),
        (None, Some("read_failed"))
    );
}

#[test]
fn worker_main_arguments() {
    assert_eq!(darwin::worker_main(&strings(&["--bogus"])), (2, None));
    assert_eq!(darwin::worker_main(&strings(&["--probe"])), (2, None));
    assert_eq!(
        darwin::worker_main(&strings(&["--probe", "not json"])),
        (0, Some("{\"error\":\"invalid_data\"}".into()))
    );
    let rel = json!({"path": "relative", "candidates": []}).to_string();
    assert_eq!(
        darwin::worker_main(&strings(&["--probe", &rel])),
        (0, Some("{\"error\":\"invalid_data\"}".into()))
    );
}

struct ShellWorker {
    argv: Vec<String>,
}

impl Env for ShellWorker {
    fn platform(&self) -> &str {
        "darwin"
    }
    fn time(&mut self) -> f64 {
        common::wall_time()
    }
    fn monotonic(&mut self) -> f64 {
        common::monotonic()
    }
    fn work(&mut self, mode: &str, payload: Option<&Value>, timeout: f64) -> Reply {
        match mode {
            "--disks" => (Some(json!({"disks": [], "reason": null})), None),
            "--apfs" => (Some(json!({"volumes": {}, "reason": null})), None),
            _ => {
                let timeout = if mode == "--probe" {
                    timeout.min(0.25)
                } else {
                    timeout
                };
                darwin::interpret(
                    mode,
                    payload,
                    &common::run_worker(&self.argv, mode, payload, timeout, 4096),
                )
            }
        }
    }
}

#[test]
fn real_worker_timeout_leaves_budget_for_healthy_mount() {
    let dir = std::env::temp_dir().join(format!("mm-c6-darwin-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rows = [
        mount_full("/", 1, None, "apfs", false),
        mount_full("/slow", 2, None, "apfs", false),
        mount_full("/z-good", 3, None, "apfs", false),
    ];
    let data = json!({"boot": BOOT, "mounts": rows, "reason": null});
    let reply = |row: &Value| {
        json!({"row": row, "capacity": cap(1000, 300, 200), "reason": null}).to_string()
    };
    let script = format!(
        "if [ \"$1\" = --mounts ]; then printf '%s\\n' '{data}'; exit 0; fi\n\
         case \"$2\" in\n\
         *'\"path\": \"/slow\"'*) sleep 30;;\n\
         *'\"path\": \"/z-good\"'*) printf '%s\\n' '{good}';;\n\
         *) printf '%s\\n' '{root}';;\n\
         esac\n",
        good = reply(&rows[2]),
        root = reply(&rows[0]),
    );
    let path = dir.join("worker.sh");
    std::fs::write(&path, script).unwrap();
    let mut env = ShellWorker {
        argv: vec!["/bin/sh".into(), path.to_str().unwrap().to_string()],
    };
    let started = Instant::now();
    let rec = darwin::collect_with(&mut env, "test-machine", &[], &[], 2.0).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    assert!(started.elapsed().as_secs_f64() < 4.0);
    assert!(model::valid(&rec), "{rec}");
    let by: Map<String, Value> = files(&rec)
        .iter()
        .map(|f| (f["mounts"][0].as_str().unwrap().to_string(), f.clone()))
        .collect();
    assert_eq!(by["/slow"]["capacity_reason"], "timeout");
    assert_eq!(by["/z-good"]["capacity_reason"], Value::Null);
    assert_eq!(by["/"]["capacity_reason"], Value::Null);
}

// ---------------------------------------------------------------- Native (read-only, this Mac)

#[cfg(target_os = "macos")]
#[test]
fn real_mounts_and_root_probe() {
    let data = darwin::mounts().unwrap();
    assert!(darwin::uuid_of(&data["boot"]).is_some());
    let rows = data["mounts"].as_array().unwrap();
    let roots: Vec<Value> = rows.iter().filter(|r| r["mount"] == "/").cloned().collect();
    assert!(!roots.is_empty());
    let result = darwin::probe(&mut darwin::HostProbe::default(), "/", &roots).unwrap();
    assert!(roots.contains(&result["row"]), "{result}");
    assert!(result["capacity"]["total_bytes"].as_u64().unwrap() > 0);
    let (code, line) = darwin::worker_main(&strings(&["--mounts"]));
    assert_eq!(code, 0);
    assert!(line.unwrap().starts_with("{\"boot\":"));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn native_calls_fail_off_macos() {
    assert!(darwin::mounts().is_err());
    let err = darwin::probe(&mut darwin::HostProbe::default(), "/", &[]).unwrap_err();
    assert_eq!(err.reason(), "unsupported");
}
