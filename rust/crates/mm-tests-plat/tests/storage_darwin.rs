// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_storage_darwin.py: the macOS storage collector (core/mmstorage_darwin.py, crate
//! mm-storage-collect, C6). The worker is replaced by a closure, as the Python tests replace `_work`. Tests that
//! replace ctypes, run the Python worker or the CLI are in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeSet;

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const VOL: &str = "11111111-1111-1111-1111-111111111111";
const OTHER: &str = "22222222-2222-2222-2222-222222222222";
const POOL: &str = "33333333-3333-3333-3333-333333333333";
const POOL4: &str = "44444444-4444-4444-4444-444444444444"; // POOL.replace('3', '4')

/// The worker stand-in: `(mode, payload, timeout) -> (doc, error)`, as `mmstorage_darwin._work`.
type Work<'a> = &'a mut dyn FnMut(&str, &Value, f64) -> (Option<Value>, Option<String>);

/// The adapter: the only place that names the mm-storage / mm-storage-collect API. Unwired functions panic.
mod api {
    use super::Work;
    use mm_storage_collect::darwin;
    use mm_storage_collect::run::Bounded;
    use mm_tests_plat::{FakeEnv, fail_text};
    use serde_json::Value;

    pub fn storage_id(kind: &str, basis: &str, value: &str) -> String {
        mm_storage::model::storage_id(kind, basis, value).unwrap()
    }
    pub fn valid(record: &Value) -> bool {
        mm_storage::model::valid(record)
    }
    /// `mmstorage_darwin.category(fs_type)`.
    pub fn category(fs_type: &str) -> String {
        darwin::category(fs_type).to_owned()
    }
    /// `mmstorage_darwin.parse_disks(doc)`; Err = ValueError (Cut included).
    pub fn parse_disks(doc: &Value) -> Result<Value, String> {
        darwin::parse_disks(doc)
            .map(|d| d.to_value())
            .map_err(|e| fail_text(&e))
    }
    /// `mmstorage_darwin.parse_apfs(doc)`; Err = ValueError.
    pub fn parse_apfs(doc: &Value) -> Result<Value, String> {
        darwin::parse_apfs(doc)
            .map(|a| a.to_value())
            .map_err(|e| fail_text(&e))
    }
    /// `mmstorage_darwin._plist(raw)` (default depth 12); Err("cut") for `Cut`, Err(other) for another ValueError.
    pub fn plist(raw: &[u8]) -> Result<Value, String> {
        darwin::plist(raw, 12).map_err(|e| fail_text(&e))
    }
    /// `mmstorage_darwin.PLIST_BYTES`, `NODES_MAX`.
    pub const PLIST_BYTES: usize = darwin::PLIST_BYTES;
    pub const NODES_MAX: usize = darwin::NODES_MAX;
    /// `mmstorage_darwin.collect(machine_id, include, exclude, timeout_s)` on `platform`, with the worker replaced.
    pub fn collect_with(
        machine: &str,
        include: &Value,
        exclude: &Value,
        timeout: &Value,
        platform: &str,
        work: Work<'_>,
    ) -> Result<Value, String> {
        let words = |v: &Value| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|w| w.as_str().unwrap().to_owned())
                .collect()
        };
        let mut env = FakeEnv {
            platform,
            work,
            clock: None,
        };
        darwin::collect_with(
            &mut env,
            machine,
            &words(include),
            &words(exclude),
            timeout.as_f64().unwrap(),
        )
        .map_err(|e| fail_text(&e))
    }
    /// The fixed argv of `_work(mode, payload)` for the diskutil modes.
    pub fn work_argv(mode: &str, payload: &Value) -> Vec<String> {
        darwin::diskutil_argv(mode, (!payload.is_null()).then_some(payload)).unwrap()
    }
    /// `mmstorage_darwin._work(mode, payload, timeout)` given the bounded command's `(rc, raw, error)`.
    pub fn work_from(
        mode: &str,
        payload: &Value,
        rc: Option<i32>,
        raw: &[u8],
        error: Option<&str>,
    ) -> (Option<Value>, Option<String>) {
        let run = Bounded {
            rc,
            out: raw.to_vec(),
            error: error.map(str::to_owned),
        };
        let (doc, reason) = darwin::interpret(mode, (!payload.is_null()).then_some(payload), &run);
        (doc, reason.map(str::to_owned))
    }
    /// `model.capacity(total, free, available)`.
    pub fn capacity(total: u64, free: u64, available: u64) -> Value {
        mm_storage_collect::model::capacity(Some(total), Some(free), Some(available)).unwrap()
    }
    /// The Python `run_probe(changed, hidden, invalid)`: `fstatfs64` gives bsize 10, blocks 100, bfree 30,
    /// bavail 20 (40 when `invalid`), mount `/`, apfs, source `/dev/disk3s1`, flags 0 and fsid `[n, 0]` with n
    /// from (9 if hidden else 1, 9 if changed else 1); `os.open` gives 10, then 11. Returns the probe result and
    /// the descriptors closed, in order.
    pub fn run_probe(
        candidates: &[Value],
        changed: bool,
        hidden: bool,
        invalid: bool,
    ) -> (Result<Value, String>, Vec<i32>) {
        struct Fake {
            samples: std::vec::IntoIter<i32>,
            opens: std::vec::IntoIter<i32>,
            bavail: u64,
            closed: Vec<i32>,
        }
        impl darwin::ProbeOs for Fake {
            fn open_evtonly(&mut self, _path: &str) -> mm_storage_collect::Res<i32> {
                Ok(self.opens.next().unwrap())
            }
            fn close(&mut self, fd: i32) {
                self.closed.push(fd);
            }
            fn fstatfs(&mut self, _fd: i32) -> mm_storage_collect::Res<mm_sys::StatFs> {
                Ok(mm_sys::StatFs {
                    bsize: 10,
                    iosize: 0,
                    blocks: 100,
                    bfree: 30,
                    bavail: self.bavail,
                    files: 0,
                    ffree: 0,
                    fsid: [self.samples.next().unwrap(), 0],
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
        let mut os = Fake {
            samples: vec![if hidden { 9 } else { 1 }, if changed { 9 } else { 1 }].into_iter(),
            opens: vec![10, 11].into_iter(),
            bavail: if invalid { 40 } else { 20 },
            closed: Vec::new(),
        };
        let result = darwin::probe(&mut os, "/", candidates).map_err(|e| fail_text(&e));
        (result, os.closed)
    }
    /// For real, on this Mac: `_work(mode, None, timeout)`, `mounts()`, `probe(path, candidates)`, `collect`
    /// (this test binary is the worker: see `mm_tests_plat::worker_argv`).
    #[cfg(target_os = "macos")]
    pub fn work(mode: &str, timeout: f64) -> (Option<Value>, Option<String>) {
        use mm_storage_collect::common::Env;
        let mut env = darwin::HostEnv {
            worker: mm_tests_plat::worker_argv("darwin"),
        };
        let (doc, reason) = env.work(mode, None, timeout);
        (doc, reason.map(str::to_owned))
    }
    #[cfg(target_os = "macos")]
    pub fn mounts() -> Result<Value, String> {
        darwin::mounts().map_err(|e| fail_text(&e))
    }
    #[cfg(target_os = "macos")]
    pub fn probe(path: &str, candidates: &Value) -> Result<Value, String> {
        darwin::probe(
            &mut darwin::HostProbe::default(),
            path,
            candidates.as_array().unwrap(),
        )
        .map_err(|e| fail_text(&e))
    }
    #[cfg(target_os = "macos")]
    pub fn collect(machine: &str) -> Result<Value, String> {
        let mut env = darwin::HostEnv {
            worker: mm_tests_plat::worker_argv("darwin"),
        };
        darwin::collect_with(&mut env, machine, &[], &[], darwin::TOTAL_TIMEOUT)
            .map_err(|e| fail_text(&e))
    }
}

/// The worker child of `mm_tests_plat::worker_argv` (does nothing in a normal run).
#[test]
fn storage_worker_child() {
    mm_tests_plat::worker_child();
}

fn mount(path: &str, fsid: i64, dev: Option<&str>, fs: &str, ro: bool) -> Value {
    json!({"mount": path, "fs_type": fs, "category": api::category(fs), "fsid": [fsid, 0], "dev": dev, "read_only": ro})
}

fn root() -> Value {
    mount("/", 1, Some("disk3s1"), "apfs", false)
}

fn disk(dev: &str, vol: &str) -> Value {
    json!({"dev": dev, "uuid": null, "volume_uuid": vol, "size_bytes": 1000})
}

fn volume(vol: &str, reference: &str, pool: &str) -> Value {
    json!({"volume_uuid": vol, "container": reference, "container_uuid": pool})
}

fn cap(t: u64, f: u64, a: u64) -> Value {
    json!({"total_bytes": t, "free_bytes": f, "available_bytes": a, "used_bytes": t - f})
}

fn cap_none() -> Value {
    json!({"total_bytes": null, "free_bytes": null, "available_bytes": null, "used_bytes": null})
}

type Reply = (Option<Value>, Option<String>);

/// The arguments of the Python `fixture(...)`.
#[derive(Default)]
struct Fx {
    rows: Option<Vec<Value>>,
    disks: Option<Vec<Value>>,
    volumes: Option<Value>,
    replies: Vec<(&'static str, Reply)>,
    info: Vec<(&'static str, Reply)>,
    metadata_failures: Vec<(&'static str, &'static str)>,
    include: Vec<&'static str>,
    exclude: Vec<&'static str>,
}

/// `fixture(rows=None, disks=None, volumes=None, replies=None, info=None, metadata_failures=None, **options)`
/// -> (record, calls); the record must be valid.
fn fixture(fx: Fx) -> (Value, Vec<(String, Value)>) {
    let rows = fx.rows.unwrap_or_else(|| vec![root()]);
    let disks = fx.disks.unwrap_or_else(|| vec![disk("disk3s1", VOL)]);
    let volumes = fx
        .volumes
        .unwrap_or_else(|| json!({"disk3s1": volume(VOL, "disk3", POOL)}));
    let calls = RefCell::new(Vec::new());
    let mut work = |mode: &str, payload: &Value, _timeout: f64| -> Reply {
        calls.borrow_mut().push((mode.to_owned(), payload.clone()));
        if let Some((_, reason)) = fx.metadata_failures.iter().find(|(m, _)| *m == mode) {
            return (None, Some((*reason).to_owned()));
        }
        match mode {
            "--mounts" => (Some(json!({"boot": BOOT, "mounts": rows, "reason": null})), None),
            "--disks" => (Some(json!({"disks": disks, "reason": null})), None),
            "--apfs" => (Some(json!({"volumes": volumes, "reason": null})), None),
            "--info" => fx.info.iter().find(|(d, _)| json!(d) == *payload).map_or_else(
                || (Some(json!({"volume_uuid": null, "snapshot_uuid": null, "snapshot": false, "container": null})), None),
                |(_, r)| r.clone()),
            _ => {
                let path = payload["path"].as_str().unwrap();
                fx.replies.iter().find(|(p, _)| *p == path).map_or_else(|| {
                    let row = rows.iter().rev().find(|r| r["mount"] == json!(path)).unwrap();
                    (Some(json!({"row": row, "capacity": cap(1000, 300, 200), "reason": null})), None)
                }, |(_, r)| r.clone())
            }
        }
    };
    let rec = api::collect_with(
        "test-machine",
        &json!(fx.include),
        &json!(fx.exclude),
        &json!(5.0),
        "darwin",
        &mut work,
    )
    .unwrap();
    assert!(api::valid(&rec), "{rec}");
    (rec, calls.into_inner())
}

fn fss(rec: &Value) -> &Vec<Value> {
    rec["filesystems"].as_array().unwrap()
}

fn distinct<'a>(rows: impl IntoIterator<Item = &'a Value>, key: &str) -> usize {
    rows.into_iter()
        .map(|r| r[key].to_string())
        .collect::<BTreeSet<_>>()
        .len()
}

fn probed(calls: &[(String, Value)]) -> Vec<String> {
    calls
        .iter()
        .filter(|(m, _)| m == "--probe")
        .map(|(_, v)| v["path"].as_str().unwrap().to_owned())
        .collect()
}

fn reply(row: &Value, c: Value) -> Reply {
    (
        Some(json!({"row": row, "capacity": c, "reason": null})),
        None,
    )
}

fn failed(reason: &str) -> Reply {
    (None, Some(reason.to_owned()))
}

// ------------------------------------------------------------------------------------------------ Metadata

// from tests/test_storage_darwin.py: Metadata.test_disk_inventory_is_bounded_sorted_and_strips_labels
// (Python patches RECORDS_MAX to 1; here the real limit 128 is crossed with 129 disks)
#[test]
fn disk_inventory_is_bounded_sorted_and_strips_labels() {
    let raw = json!({"AllDisksAndPartitions": [{"DeviceIdentifier": "disk10", "Size": 1000, "MediaName": "PRIVATE",
        "Partitions": [{"DeviceIdentifier": "disk10s1", "Size": 900, "VolumeUUID": VOL}]},
        {"DeviceIdentifier": "disk2", "Size": 500}]});
    let result = api::parse_disks(&raw).unwrap();
    assert_eq!(result["reason"], Value::Null);
    let devs: Vec<&Value> = result["disks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| &d["dev"])
        .collect();
    assert_eq!(
        devs,
        [&json!("disk2"), &json!("disk10"), &json!("disk10s1")]
    );
    assert!(!result.to_string().contains("PRIVATE"));
    let many: Vec<Value> = (0..129)
        .map(|n| json!({"DeviceIdentifier": format!("disk{n}"), "Size": 1}))
        .collect();
    let result = api::parse_disks(&json!({"AllDisksAndPartitions": many})).unwrap();
    assert_eq!(
        (result["disks"].as_array().unwrap().len(), &result["reason"]),
        (128, &json!("truncated"))
    );
}

// from tests/test_storage_darwin.py: Metadata.test_bad_or_duplicate_devices_are_not_invented
#[test]
fn bad_or_duplicate_devices_are_not_invented() {
    let result = api::parse_disks(&json!({"AllDisksAndPartitions": [{"DeviceIdentifier": "disk1", "Size": true},
        {"DeviceIdentifier": "../secret"}, {"DeviceIdentifier": "disk2"}, {"DeviceIdentifier": "disk2"}]})).unwrap();
    assert_eq!(result["reason"], json!("invalid_data"));
    let devs: Vec<&Value> = result["disks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| &d["dev"])
        .collect();
    assert_eq!(devs, [&json!("disk1")]);
    assert_eq!(result["disks"][0]["size_bytes"], Value::Null);
}

// from tests/test_storage_darwin.py: Metadata.test_apfs_membership_never_converts_container_totals_to_volume_capacity
#[test]
fn apfs_membership_never_converts_container_totals_to_volume_capacity() {
    let doc = json!({"Containers": [{"ContainerReference": "disk3", "APFSContainerUUID": POOL, "CapacityCeiling": 2000,
        "CapacityFree": 500, "Volumes": [{"DeviceIdentifier": "disk3s1", "APFSVolumeUUID": VOL, "Name": "PRIVATE"},
        {"DeviceIdentifier": "disk3s2", "APFSVolumeUUID": OTHER}]}]});
    let result = api::parse_apfs(&doc).unwrap();
    assert_eq!(
        result,
        json!({"volumes": {"disk3s1": volume(VOL, "disk3", POOL), "disk3s2": volume(OTHER, "disk3", POOL)},
        "reason": null})
    );
    assert!(!result.to_string().contains("PRIVATE"));
}

// from tests/test_storage_darwin.py: Metadata.test_duplicate_container_or_volume_is_rejected
#[test]
fn duplicate_container_or_volume_is_rejected() {
    let mut row = json!({"ContainerReference": "disk3", "APFSContainerUUID": POOL, "Volumes": []});
    assert!(api::parse_apfs(&json!({"Containers": [row, row]})).is_err());
    row["Volumes"] = json!([{"DeviceIdentifier": "disk3s1"}, {"DeviceIdentifier": "disk3s1"}]);
    assert!(api::parse_apfs(&json!({"Containers": [row]})).is_err());
}

const EMPTY_CONTAINERS_PLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Containers</key>\n\t<array/>\n</dict>\n</plist>\n";

// from tests/test_storage_darwin.py: Metadata.test_plist_byte_depth_entity_and_node_bounds_before_decoding
// (Python patches PLIST_BYTES to 3 and NODES_MAX to 1; here the real limits are crossed)
#[test]
fn plist_byte_depth_entity_and_node_bounds_before_decoding() {
    assert_eq!(
        api::plist(EMPTY_CONTAINERS_PLIST.as_bytes()).unwrap(),
        json!({"Containers": []})
    );
    let deep = format!("<?xml?>{}{}", "<array>".repeat(20), "</array>".repeat(20));
    for raw in [
        &b"<?xml version=\"1.0\"?><!ENTITY x \"secret\"><plist/>"[..],
        b"bplist00garbage",
        deep.as_bytes(),
    ] {
        assert!(api::plist(raw).is_err(), "{}", String::from_utf8_lossy(raw));
    }
    let mut big = EMPTY_CONTAINERS_PLIST.as_bytes().to_vec();
    big.extend(std::iter::repeat_n(b' ', api::PLIST_BYTES));
    assert_eq!(api::plist(&big), Err("cut".to_owned()));
    let nodes: Vec<Value> = (0..=api::NODES_MAX).map(|_| json!(0)).collect();
    assert!(
        api::parse_disks(
            &json!({"AllDisksAndPartitions": [{"DeviceIdentifier": "disk1"}], "extra": nodes})
        )
        .is_err()
    );
}

// from tests/test_storage_darwin.py: Metadata.test_categories_are_conservative
#[test]
fn darwin_categories_are_conservative() {
    for (fs, expected) in [
        ("apfs", "local"),
        ("hfs", "local"),
        ("exfat", "local"),
        ("smbfs", "network"),
        ("afpfs", "network"),
        ("nfs", "network"),
        ("autofs", "pseudo"),
        ("devfs", "pseudo"),
        ("tmpfs", "memory"),
        ("osxfuse", "unknown"),
    ] {
        assert_eq!(api::category(fs), expected, "{fs}");
    }
}

// ------------------------------------------------------------------------------------------------ Collector

// from tests/test_storage_darwin.py: Collector.test_apfs_volumes_keep_individual_capacity_and_share_only_a_group
#[test]
fn apfs_volumes_keep_individual_capacity_and_share_only_a_group() {
    let data = mount("/System/Volumes/Data", 2, Some("disk3s2"), "apfs", false);
    let (rec, _) = fixture(Fx {
        rows: Some(vec![root(), data.clone()]),
        disks: Some(vec![disk("disk3s1", VOL), disk("disk3s2", OTHER)]),
        volumes: Some(
            json!({"disk3s1": volume(VOL, "disk3", POOL), "disk3s2": volume(OTHER, "disk3", POOL)}),
        ),
        replies: vec![("/System/Volumes/Data", reply(&data, cap(900, 250, 100)))],
        ..Fx::default()
    });
    assert_eq!(rec["state"], json!("OK"));
    let files = fss(&rec);
    assert_eq!(files.len(), 2);
    assert_eq!(distinct(files, "capacity_group"), 1);
    assert_eq!(
        files[0]["capacity_group"],
        json!(api::storage_id("capacity", "uuid", POOL))
    );
    let totals: BTreeSet<u64> = files
        .iter()
        .map(|f| f["capacity"]["total_bytes"].as_u64().unwrap())
        .collect();
    assert_eq!(totals, BTreeSet::from([900, 1000]));
    assert!(
        rec.get("total_bytes").is_none(),
        "no misleading host/container sum"
    );
}

// from tests/test_storage_darwin.py: Collector.test_aliases_are_one_record_with_first_capacity_and_mixed_ro
#[test]
fn aliases_are_one_record_with_first_capacity_and_mixed_ro() {
    let alias = mount("/alias", 1, Some("disk3s1"), "apfs", true);
    let (rec, _) = fixture(Fx {
        rows: Some(vec![root(), alias.clone()]),
        replies: vec![("/alias", reply(&alias, cap(1000, 200, 100)))],
        ..Fx::default()
    });
    assert_eq!(fss(&rec).len(), 1);
    let fs = &fss(&rec)[0];
    assert_eq!(fs["mounts"], json!(["/", "/alias"]));
    assert_eq!(fs["read_only"], Value::Null);
    assert_eq!(fs["capacity"], cap(1000, 300, 200));
}

// from tests/test_storage_darwin.py: Collector.test_uuid_identity_survives_rename_and_snapshot_does_not_merge_with_live_volume
#[test]
fn uuid_identity_survives_rename_and_snapshot_does_not_merge_with_live_volume() {
    let (first, _) = fixture(Fx::default());
    let (renamed, _) = fixture(Fx {
        rows: Some(vec![mount("/new", 1, Some("disk3s1"), "apfs", false)]),
        ..Fx::default()
    });
    assert_eq!(fss(&first)[0]["id"], fss(&renamed)[0]["id"]);
    let snap =
        json!({"volume_uuid": VOL, "snapshot_uuid": OTHER, "snapshot": true, "container": "disk3"});
    let (rec, _) = fixture(Fx {
        rows: Some(vec![
            mount("/", 1, Some("disk3s1s1"), "apfs", false),
            mount("/live", 2, Some("disk3s1"), "apfs", false),
        ]),
        info: vec![("disk3s1s1", (Some(snap), None))],
        ..Fx::default()
    });
    assert_eq!(fss(&rec).len(), 2);
    assert_eq!(distinct(fss(&rec), "id"), 2);
    assert_eq!(distinct(fss(&rec), "capacity_group"), 1);
}

// from tests/test_storage_darwin.py: Collector.test_root_snapshot_listed_by_diskutil_keeps_its_uuid_and_container_group
#[test]
fn root_snapshot_listed_by_diskutil_keeps_its_uuid_and_container_group() {
    let rows = || {
        vec![
            mount("/", 1, Some("disk3s1s1"), "apfs", true),
            mount("/System/Volumes/Data", 2, Some("disk3s5"), "apfs", false),
        ]
    };
    let disks = || {
        vec![
            disk("disk3s1", VOL),
            disk("disk3s1s1", OTHER),
            disk("disk3s5", POOL4),
        ]
    };
    let volumes =
        || json!({"disk3s1": volume(VOL, "disk3", POOL), "disk3s5": volume(POOL4, "disk3", POOL)});
    let snap = json!({"volume_uuid": OTHER, "snapshot_uuid": OTHER, "snapshot": true, "container": "disk3"});
    let fx = |info: Reply| Fx {
        rows: Some(rows()),
        disks: Some(disks()),
        volumes: Some(volumes()),
        info: vec![("disk3s1s1", info)],
        ..Fx::default()
    };
    let (first, calls) = fixture(fx((Some(snap.clone()), None)));
    let (second, _) = fixture(fx((Some(snap), None)));
    let infos: Vec<&Value> = calls
        .iter()
        .filter(|(m, _)| m == "--info")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(infos, [&json!("disk3s1s1")]);
    assert_eq!(first["state"], json!("OK"));
    let root_fs = fss(&first)
        .iter()
        .find(|f| f["mounts"] == json!(["/"]))
        .unwrap();
    assert_eq!(
        root_fs["id"],
        json!(api::storage_id("filesystem", "uuid", OTHER))
    );
    assert_eq!(
        root_fs["capacity_group"],
        json!(api::storage_id("capacity", "uuid", POOL))
    );
    let groups: BTreeSet<String> = fss(&first)
        .iter()
        .map(|f| f["capacity_group"].to_string())
        .collect();
    assert_eq!(
        groups,
        BTreeSet::from([root_fs["capacity_group"].to_string()])
    );
    let ids = |r: &Value| fss(r).iter().map(|f| f["id"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&first), ids(&second));
    let (failed_rec, _) = fixture(fx(failed("timeout")));
    let root_fs = fss(&failed_rec)
        .iter()
        .find(|f| f["mounts"] == json!(["/"]))
        .unwrap();
    assert_eq!(
        (&failed_rec["state"], &failed_rec["reason"]),
        (&json!("PARTIAL"), &json!("timeout"))
    );
    assert!(root_fs["id"].as_str().unwrap().contains(":session:"));
    assert_eq!(root_fs["capacity_group"], Value::Null);
}

// from tests/test_storage_darwin.py: Collector.test_cloned_volume_and_container_uuids_do_not_merge_native_objects
#[test]
fn cloned_volume_and_container_uuids_do_not_merge_native_objects() {
    let (rec, _) = fixture(Fx {
        rows: Some(vec![
            root(),
            mount("/clone", 2, Some("disk4s1"), "apfs", false),
        ]),
        disks: Some(vec![disk("disk3s1", VOL), disk("disk4s1", VOL)]),
        volumes: Some(
            json!({"disk3s1": volume(VOL, "disk3", POOL), "disk4s1": volume(VOL, "disk4", POOL)}),
        ),
        ..Fx::default()
    });
    assert_eq!(fss(&rec).len(), 2);
    assert!(
        fss(&rec)
            .iter()
            .all(|f| f["id"].as_str().unwrap().contains(":session:"))
    );
    assert_eq!(distinct(fss(&rec), "capacity_group"), 2);
}

// from tests/test_storage_darwin.py: Collector.test_duplicate_device_uuid_falls_back_and_missing_topology_remains_unknown
#[test]
fn duplicate_device_uuid_falls_back_and_missing_topology_remains_unknown() {
    let (mut a, mut b) = (disk("disk3s1", VOL), disk("disk4s1", OTHER));
    a["uuid"] = json!(POOL);
    b["uuid"] = json!(POOL);
    let (rec, _) = fixture(Fx {
        rows: Some(vec![
            root(),
            mount("/other", 2, Some("disk4s1"), "hfs", false),
        ]),
        disks: Some(vec![a, b]),
        volumes: Some(json!({})),
        ..Fx::default()
    });
    let devices = rec["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    assert!(
        devices
            .iter()
            .all(|d| d["id"].as_str().unwrap().contains(":session:"))
    );
    assert!(fss(&rec).iter().all(|f| f["capacity_group"].is_null()));
}

// from tests/test_storage_darwin.py: Collector.test_session_fallback_changes_between_observations_instead_of_claiming_stability
#[test]
fn session_fallback_changes_between_observations_instead_of_claiming_stability() {
    let (a, _) = fixture(Fx {
        disks: Some(vec![]),
        volumes: Some(json!({})),
        ..Fx::default()
    });
    let (b, _) = fixture(Fx {
        disks: Some(vec![]),
        volumes: Some(json!({})),
        ..Fx::default()
    });
    assert_ne!(fss(&a)[0]["id"], fss(&b)[0]["id"]);
    assert!(fss(&a)[0]["id"].as_str().unwrap().contains(":session:"));
    assert_eq!(fss(&a)[0]["device_ids"], json!([]));
}

// from tests/test_storage_darwin.py: Collector.test_default_filtering_and_exact_include_exclude_precede_path_access
#[test]
fn default_filtering_and_exact_include_exclude_precede_path_access() {
    let rows = || {
        vec![
            root(),
            mount("/remote", 2, None, "smbfs", false),
            mount("/dev", 3, None, "devfs", false),
            mount("/unknown", 4, None, "osxfuse", false),
        ]
    };
    let (_, calls) = fixture(Fx {
        rows: Some(rows()),
        ..Fx::default()
    });
    assert_eq!(probed(&calls), ["/"]);
    let (rec, calls) = fixture(Fx {
        rows: Some(rows()),
        include: vec!["/remote"],
        exclude: vec!["/"],
        ..Fx::default()
    });
    assert_eq!(probed(&calls), ["/remote"]);
    assert_eq!(fss(&rec)[0]["category"], json!("network"));
}

// from tests/test_storage_darwin.py: Collector.test_autofs_and_children_remain_metadata_only
#[test]
fn autofs_and_children_remain_metadata_only() {
    let (rec, calls) = fixture(Fx {
        rows: Some(vec![
            mount("/auto", 2, None, "autofs", false),
            mount("/auto/remote", 3, None, "nfs", false),
        ]),
        disks: Some(vec![]),
        volumes: Some(json!({})),
        include: vec!["/auto", "/auto/remote"],
        ..Fx::default()
    });
    assert!(probed(&calls).is_empty());
    assert!(
        fss(&rec)
            .iter()
            .all(|f| f["capacity_reason"] == json!("unsupported"))
    );
}

// from tests/test_storage_darwin.py: Collector.test_secret_shaped_paths_are_omitted_not_rewritten
#[test]
fn secret_shaped_paths_are_omitted_not_rewritten() {
    let (rec, calls) = fixture(Fx {
        rows: Some(vec![
            root(),
            mount("/TOKEN=secret-data", 2, Some("disk4s1"), "apfs", false),
        ]),
        ..Fx::default()
    });
    assert_eq!(rec["reason"], json!("invalid_data"));
    assert!(!rec.to_string().contains("secret-data"));
    assert!(!probed(&calls).contains(&"/TOKEN=secret-data".to_owned()));
}

// from tests/test_storage_darwin.py: Collector.test_changed_mount_is_not_attributed_to_discovered_filesystem
#[test]
fn changed_mount_is_not_attributed_to_discovered_filesystem() {
    for r in [
        json!({"row": mount("/", 99, Some("disk3s1"), "apfs", false), "capacity": cap(1000, 300, 200), "reason": null}),
        json!({"row": null, "capacity": cap_none(), "reason": "read_failed"}),
    ] {
        let (rec, _) = fixture(Fx {
            replies: vec![("/", (Some(r), None))],
            ..Fx::default()
        });
        assert_eq!(rec["state"], json!("PARTIAL"));
        assert_eq!(rec["filesystems"], json!([]));
    }
}

// from tests/test_storage_darwin.py: Collector.test_capacity_failure_keeps_metadata_with_null_bytes
#[test]
fn capacity_failure_keeps_metadata_with_null_bytes() {
    for reason in ["timeout", "permission_denied", "invalid_data"] {
        let (rec, _) = fixture(Fx {
            replies: vec![("/", failed(reason))],
            ..Fx::default()
        });
        assert_eq!(fss(&rec)[0]["capacity"], cap_none());
        assert_eq!(fss(&rec)[0]["capacity_reason"], json!(reason));
    }
}

// from tests/test_storage_darwin.py: Collector.test_a_later_healthy_alias_supplies_capacity
#[test]
fn a_later_healthy_alias_supplies_capacity() {
    let (rec, _) = fixture(Fx {
        rows: Some(vec![
            root(),
            mount("/alias", 1, Some("disk3s1"), "apfs", false),
        ]),
        replies: vec![("/", failed("permission_denied"))],
        ..Fx::default()
    });
    assert_eq!(fss(&rec)[0]["capacity_reason"], Value::Null);
    assert_eq!(fss(&rec)[0]["capacity"], cap(1000, 300, 200));
}

// from tests/test_storage_darwin.py: Collector.test_record_and_alias_limits_are_partial
// (Python patches RECORDS_MAX and MOUNTS_MAX to 2; here the real limits 128 and 32 are crossed)
#[test]
fn record_and_alias_limits_are_partial() {
    let rows: Vec<Value> = (0..129)
        .map(|n| {
            mount(
                &format!("/v{n}"),
                n + 1,
                Some(&format!("disk{n}s1")),
                "apfs",
                false,
            )
        })
        .collect();
    let (rec, _) = fixture(Fx {
        rows: Some(rows),
        disks: Some(vec![]),
        volumes: Some(json!({})),
        ..Fx::default()
    });
    assert_eq!(
        (fss(&rec).len(), &rec["reason"]),
        (128, &json!("truncated"))
    );
    let rows: Vec<Value> = (0..33)
        .map(|n| mount(&format!("/v{n}"), 1, Some("disk3s1"), "apfs", false))
        .collect();
    let (rec, _) = fixture(Fx {
        rows: Some(rows),
        ..Fx::default()
    });
    assert_eq!(
        (
            fss(&rec)[0]["mounts"].as_array().unwrap().len(),
            &rec["reason"]
        ),
        (32, &json!("truncated"))
    );
}

// from tests/test_storage_darwin.py: Collector.test_missing_diskutil_preserves_capacity_with_explicit_partial_inventory
#[test]
fn missing_diskutil_preserves_capacity_with_explicit_partial_inventory() {
    let (rec, _) = fixture(Fx {
        metadata_failures: vec![("--disks", "read_failed"), ("--apfs", "timeout")],
        ..Fx::default()
    });
    assert_eq!(rec["state"], json!("PARTIAL"));
    assert_eq!(rec["devices"], json!([]));
    assert_eq!(fss(&rec)[0]["capacity"], cap(1000, 300, 200));
    assert_eq!(fss(&rec)[0]["capacity_group"], Value::Null);
}

// from tests/test_storage_darwin.py: Collector.test_duplicate_snapshot_uuid_across_fsids_is_disambiguated
#[test]
fn duplicate_snapshot_uuid_across_fsids_is_disambiguated() {
    let extra =
        json!({"volume_uuid": VOL, "snapshot_uuid": OTHER, "snapshot": true, "container": null});
    let (rec, _) = fixture(Fx {
        rows: Some(vec![
            mount("/", 1, Some("disk3s1s1"), "apfs", false),
            mount("/clone", 2, Some("disk4s1s1"), "apfs", false),
        ]),
        disks: Some(vec![]),
        volumes: Some(json!({})),
        info: vec![
            ("disk3s1s1", (Some(extra.clone()), None)),
            ("disk4s1s1", (Some(extra), None)),
        ],
        ..Fx::default()
    });
    assert_eq!(rec["state"], json!("PARTIAL"));
    assert_eq!(distinct(fss(&rec), "id"), 2);
    assert!(
        fss(&rec)
            .iter()
            .all(|f| f["id"].as_str().unwrap().contains(":session:"))
    );
}

// from tests/test_storage_darwin.py: Collector.test_bad_arguments_and_wrong_platform_do_not_start_workers
// (timeout inf, nan and 10**1000 cannot be JSON values: NOT-PORTED.md)
#[test]
fn bad_arguments_and_wrong_platform_do_not_start_workers() {
    let mut work = |_m: &str, _p: &Value, _t: f64| -> Reply { panic!("worker started") };
    for timeout in [json!(0), json!(31)] {
        assert!(
            api::collect_with(
                "test-machine",
                &json!([]),
                &json!([]),
                &timeout,
                "darwin",
                &mut work
            )
            .is_err(),
            "{timeout}"
        );
    }
    assert!(
        api::collect_with(
            "test-machine",
            &json!(["relative"]),
            &json!([]),
            &json!(5.0),
            "darwin",
            &mut work
        )
        .is_err()
    );
    let rec = api::collect_with(
        "test-machine",
        &json!([]),
        &json!([]),
        &json!(5.0),
        "linux",
        &mut work,
    )
    .unwrap();
    assert!(api::valid(&rec));
    assert_eq!(rec["reason"], json!("unsupported"));
}

// ------------------------------------------------------------------------------------------------ Workers

// from tests/test_storage_darwin.py: Workers.test_fixed_diskutil_commands_and_sanitized_info
#[test]
fn fixed_diskutil_commands_and_sanitized_info() {
    let raw = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\
        <key>APFSContainerReference</key><string>disk3</string><key>APFSSnapshot</key><true/>\
        <key>APFSSnapshotUUID</key><string>{OTHER}</string><key>DeviceIdentifier</key><string>disk3s1</string>\
        <key>VolumeName</key><string>PRIVATE</string><key>VolumeUUID</key><string>{VOL}</string></dict>\n</plist>\n"
    );
    let (info, error) = api::work_from("--info", &json!("disk3s1"), Some(0), raw.as_bytes(), None);
    assert_eq!(error, None);
    assert_eq!(
        api::work_argv("--info", &json!("disk3s1")),
        ["/usr/sbin/diskutil", "info", "-plist", "disk3s1"]
    );
    assert!(!info.unwrap().to_string().contains("PRIVATE"));
}

// from tests/test_storage_darwin.py: Workers.test_worker_failure_does_not_echo_stderr_or_accept_nonfinite_json
#[test]
fn worker_failure_does_not_echo_stderr_or_accept_nonfinite_json() {
    let invalid = (None, Some("invalid_data".to_owned()));
    for raw in [&b"{\"x\":NaN}"[..], b"{\"x\":1,\"x\":2}", b"not-json"] {
        assert_eq!(
            api::work_from("--mounts", &Value::Null, Some(0), raw, None),
            invalid,
            "{raw:?}"
        );
    }
    assert_eq!(
        api::work_from("--disks", &Value::Null, Some(0), b"<?xml?>bad", None),
        invalid
    );
    assert_eq!(
        api::work_from(
            "--mounts",
            &Value::Null,
            None,
            b"PRIVATE",
            Some("read command timed out")
        ),
        (None, Some("timeout".to_owned()))
    );
}

// from tests/test_storage_darwin.py: Workers.test_discovery_deadline_and_metadata_failure_are_explicit
#[test]
fn discovery_deadline_and_metadata_failure_are_explicit() {
    let mut work = |_m: &str, _p: &Value, _t: f64| -> Reply { failed("timeout") };
    let rec = api::collect_with(
        "test-machine",
        &json!([]),
        &json!([]),
        &json!(0.1),
        "darwin",
        &mut work,
    )
    .unwrap();
    assert!(api::valid(&rec));
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("UNKNOWN"), &json!("timeout"))
    );
}

// ------------------------------------------------------------------------------------------------ Native (this Mac)

// from tests/test_storage_darwin.py: Native.test_real_mount_abi_and_root_capacity_matches_statvfs (shapes and ranges)
#[cfg(target_os = "macos")]
#[test]
fn real_mount_abi_and_root_capacity() {
    let data = api::mounts().unwrap();
    let r = data["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == json!("/"))
        .unwrap()
        .clone();
    let result = api::probe("/", &json!([r])).unwrap();
    assert_eq!(result["reason"], Value::Null);
    assert_eq!(result["row"], r);
    let c = &result["capacity"];
    assert!(c["total_bytes"].as_u64().unwrap() > 0);
    assert!(c["free_bytes"].as_u64().unwrap() <= c["total_bytes"].as_u64().unwrap());
}

// from tests/test_storage_darwin.py: Native.test_real_diskutil_and_apfs_container_membership
#[cfg(target_os = "macos")]
#[test]
fn real_diskutil_and_apfs_container_membership() {
    let (disks, reason) = api::work("--disks", 5.0);
    assert_eq!(reason, None);
    assert!(!disks.unwrap()["disks"].as_array().unwrap().is_empty());
    let data = api::mounts().unwrap();
    if data["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["fs_type"] == json!("apfs"))
    {
        let (apfs, reason) = api::work("--apfs", 5.0);
        assert_eq!(reason, None);
        let volumes = apfs.unwrap()["volumes"].as_object().unwrap().clone();
        assert!(!volumes.is_empty());
        assert!(volumes.values().any(|v| v["container_uuid"].is_string()));
    }
}

// from tests/test_storage_darwin.py: Native.test_real_collection_is_valid_fresh_and_includes_root
#[cfg(target_os = "macos")]
#[test]
fn real_collection_is_valid_fresh_and_includes_root() {
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let rec = api::collect("test-machine").unwrap();
    assert!(api::valid(&rec));
    assert!(rec["time"].as_f64().unwrap() >= started);
    assert!(["OK", "PARTIAL"].contains(&rec["state"].as_str().unwrap()));
    assert!(
        fss(&rec)
            .iter()
            .any(|f| f["mounts"].as_array().unwrap().contains(&json!("/"))),
        "{rec}"
    );
    let apfs: Vec<&Value> = fss(&rec)
        .iter()
        .filter(|f| f["fs_type"] == json!("apfs"))
        .collect();
    assert!(
        apfs.iter().any(|f| f["capacity_group"].is_string()),
        "{rec}"
    );
}

// from tests/test_storage_darwin.py: Native.test_real_sealed_root_snapshot_has_stable_uuid_identity_and_container_group
#[cfg(target_os = "macos")]
#[test]
fn real_sealed_root_snapshot_has_stable_uuid_identity_and_container_group() {
    let data = api::mounts().unwrap();
    let r = data["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["mount"] == json!("/"))
        .unwrap()
        .clone();
    let dev = r["dev"].as_str().unwrap_or("");
    let parts: Vec<&str> = dev.strip_prefix("disk").unwrap_or("x").split('s').collect();
    let snapshot_dev = parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if r["fs_type"] != json!("apfs") || !snapshot_dev {
        eprintln!("skipped: root is not a mounted APFS snapshot on this host");
        return;
    }
    let (first, second) = (
        api::collect("test-machine").unwrap(),
        api::collect("test-machine").unwrap(),
    );
    let root_of = |rec: &Value| {
        fss(rec)
            .iter()
            .find(|f| f["mounts"].as_array().unwrap().contains(&json!("/")))
            .unwrap()
            .clone()
    };
    let (a, b) = (root_of(&first), root_of(&second));
    assert!(
        a["id"].as_str().unwrap().starts_with("filesystem:uuid:"),
        "{first}"
    );
    assert_eq!(a["id"], b["id"]);
    assert!(!a["capacity_group"].is_null(), "{first}");
}

// ------------------------------------------------------------------------------------------------ Probe

// from tests/test_storage_darwin.py: Probe.test_descriptor_capacity_and_both_descriptors_closed
#[test]
fn descriptor_capacity_and_both_descriptors_closed() {
    let (result, closed) = api::run_probe(&[root()], false, false, false);
    let result = result.unwrap();
    assert_eq!(result["capacity"], api::capacity(1000, 300, 200));
    assert_eq!(result["reason"], Value::Null);
    assert_eq!(closed, [11, 10]);
}

// from tests/test_storage_darwin.py: Probe.test_hidden_or_changed_mount_does_not_supply_capacity
#[test]
fn hidden_or_changed_mount_does_not_supply_capacity() {
    for (changed, hidden) in [(true, false), (false, true)] {
        let (result, closed) = api::run_probe(&[root()], changed, hidden, false);
        let result = result.unwrap();
        assert_eq!(
            result["row"],
            Value::Null,
            "changed={changed} hidden={hidden}"
        );
        assert_eq!(
            result["capacity"],
            json!({"total_bytes": null, "free_bytes": null, "available_bytes": null, "used_bytes": null})
        );
        assert!(closed.contains(&10), "{closed:?}");
    }
}

// from tests/test_storage_darwin.py: Probe.test_inconsistent_capacity_is_rejected
#[test]
fn inconsistent_capacity_is_rejected() {
    let (result, _) = api::run_probe(&[root()], false, false, true);
    let err = result.unwrap_err();
    assert_ne!(err, "os", "a ValueError, not an OSError");
}
