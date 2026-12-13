// SPDX-License-Identifier: Apache-2.0
//! The coder's tests of the Linux collector, after tests/test_storage_linux.py (T3 ports that file 1:1).
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used
)] // test code

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use mm_storage_collect::common::{self, Env};
use mm_storage_collect::linux::{self, ProbeOs, Root, Vfs};
use mm_storage_collect::{Fail, Res, model};
use serde_json::{Value, json};

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const FSUUID: &str = "11111111-1111-1111-1111-111111111111";

fn mount(mid: u64, path: &str, dev: &str, fs: &str, ro: bool) -> Value {
    json!({"mount_id": mid, "parent_id": 1, "dev": dev, "mount": path, "fs_type": fs,
           "category": linux::category(fs), "read_only": ro})
}

fn root_mount() -> Value {
    mount(10, "/", "8:1", "ext4", false)
}

fn disk(dev: &str, fs_uuid: Option<&str>) -> Value {
    json!({"id": model::storage_id("device", "native", &format!("fixture:{dev}")).unwrap(), "dev": dev,
           "name": "/dev/test", "kind": "block", "size_bytes": 1000, "fs_uuid": fs_uuid, "diskseq": "1"})
}

fn discovery(rows: Vec<Value>, disks: Vec<Value>) -> Value {
    json!({"boot": BOOT, "namespace": "mnt:[10]", "mounts": rows, "disks": disks, "reason": null})
}

fn cap(total: u64, free: u64, avail: u64) -> Value {
    model::capacity(Some(total), Some(free), Some(avail)).unwrap()
}

fn reading(row: &Value, capacity: Option<Value>, reason: Option<&str>) -> Value {
    json!({"mount_id": row["mount_id"], "dev": row["dev"], "capacity": capacity.unwrap_or_else(|| cap(1000, 300, 200)),
           "reason": reason})
}

type Reply = (Option<Value>, Option<&'static str>);

struct Fake {
    platform: &'static str,
    data: Value,
    replies: HashMap<String, Reply>,
    calls: Vec<String>,
    clock: Vec<f64>,
}

impl Fake {
    fn new(data: Value) -> Fake {
        Fake {
            platform: "linux",
            data,
            replies: HashMap::new(),
            calls: Vec::new(),
            clock: Vec::new(),
        }
    }
}

impl Env for Fake {
    fn platform(&self) -> &str {
        self.platform
    }

    fn time(&mut self) -> f64 {
        1_800_000_000.0
    }

    fn monotonic(&mut self) -> f64 {
        if self.clock.is_empty() {
            0.0
        } else {
            self.clock.remove(0)
        }
    }

    fn work(&mut self, mode: &str, payload: Option<&Value>, _timeout: f64) -> Reply {
        if mode == "--discover" {
            return (Some(self.data.clone()), None);
        }
        let path = payload.unwrap()["path"].as_str().unwrap().to_string();
        self.calls.push(path.clone());
        if let Some(r) = self.replies.get(&path) {
            return r.clone();
        }
        let row = self.data["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["mount"] == path.as_str())
            .unwrap()
            .clone();
        (Some(reading(&row, None, None)), None)
    }
}

fn run(fake: &mut Fake, include: &[&str], exclude: &[&str]) -> Value {
    let inc: Vec<String> = include.iter().map(|s| s.to_string()).collect();
    let exc: Vec<String> = exclude.iter().map(|s| s.to_string()).collect();
    let rec = linux::collect_with(fake, "test-machine", &inc, &exc, 5.0).unwrap();
    assert!(model::valid(&rec), "{rec}");
    rec
}

fn collect_fixture(data: Value, replies: Vec<(&str, Reply)>) -> (Value, Vec<String>) {
    let mut fake = Fake::new(data);
    fake.replies = replies
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let rec = run(&mut fake, &[], &[]);
    (rec, fake.calls)
}

#[test]
fn aliases_share_identity_and_first_successful_capacity() {
    let rows = vec![root_mount(), mount(11, "/data", "8:1", "ext4", true)];
    let reply = reading(&rows[1], Some(cap(1000, 250, 150)), None);
    let (rec, calls) = collect_fixture(
        discovery(rows, vec![disk("8:1", Some(FSUUID))]),
        vec![("/data", (Some(reply), None))],
    );
    assert_eq!(calls, ["/", "/data"]);
    let fss = rec["filesystems"].as_array().unwrap();
    assert_eq!(fss.len(), 1);
    assert_eq!(fss[0]["mounts"], json!(["/", "/data"]));
    assert_eq!(fss[0]["read_only"], Value::Null);
    assert_eq!(fss[0]["capacity"], cap(1000, 300, 200));
    assert_eq!(
        fss[0]["id"],
        json!(model::storage_id("filesystem", "uuid", FSUUID).unwrap())
    );
    assert_eq!(fss[0]["capacity_group"], Value::Null);
}

#[test]
fn uuid_survives_rename_and_session_changes() {
    let (a, _) = collect_fixture(
        discovery(vec![root_mount()], vec![disk("8:1", Some(FSUUID))]),
        vec![],
    );
    let mut other = discovery(
        vec![mount(99, "/renamed", "8:1", "ext4", false)],
        vec![disk("8:1", Some(FSUUID))],
    );
    other["boot"] = json!("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb");
    other["namespace"] = json!("mnt:[20]");
    let (b, _) = collect_fixture(other, vec![]);
    assert_eq!(a["filesystems"][0]["id"], b["filesystems"][0]["id"]);
    let (a, _) = collect_fixture(discovery(vec![root_mount()], vec![]), vec![]);
    let mut other = discovery(vec![root_mount()], vec![]);
    other["namespace"] = json!("mnt:[20]");
    let (b, _) = collect_fixture(other, vec![]);
    assert_ne!(a["filesystems"][0]["id"], b["filesystems"][0]["id"]);
    assert!(
        a["filesystems"][0]["id"]
            .as_str()
            .unwrap()
            .contains(":session:")
    );
}

#[test]
fn cloned_filesystem_uuids_do_not_merge() {
    let rows = vec![root_mount(), mount(11, "/data", "8:2", "ext4", false)];
    let (rec, _) = collect_fixture(
        discovery(
            rows,
            vec![disk("8:1", Some(FSUUID)), disk("8:2", Some(FSUUID))],
        ),
        vec![],
    );
    let fss = rec["filesystems"].as_array().unwrap();
    assert_eq!(fss.len(), 2);
    assert!(
        fss.iter()
            .all(|f| f["id"].as_str().unwrap().contains(":session:"))
    );
    assert_ne!(fss[0]["id"], fss[1]["id"]);
}

#[test]
fn non_rfc_fat_uuid_uses_a_namespaced_native_identity() {
    let (rec, _) = collect_fixture(
        discovery(
            vec![mount(10, "/", "8:1", "vfat", false)],
            vec![disk("8:1", Some("1234-ABCD"))],
        ),
        vec![],
    );
    assert_eq!(
        rec["filesystems"][0]["id"],
        json!(model::storage_id("filesystem", "native", "linux-fs-uuid:1234-abcd").unwrap())
    );
}

#[test]
fn default_filtering_happens_before_probing() {
    let rows = vec![
        mount(10, "/", "0:1", "overlay", false),
        mount(11, "/remote", "0:2", "nfs4", false),
        mount(12, "/tmp", "0:3", "tmpfs", false),
        mount(13, "/proc", "0:4", "proc", false),
        mount(14, "/container", "0:5", "overlay", false),
        mount(15, "/unknown", "0:6", "fuse.example", false),
    ];
    let (rec, calls) = collect_fixture(discovery(rows, vec![]), vec![]);
    assert_eq!(calls, ["/"]);
    assert_eq!(rec["filesystems"][0]["category"], "overlay");
}

#[test]
fn secret_shaped_paths_and_names_are_omitted_without_rewriting_identity() {
    let rows = vec![
        root_mount(),
        mount(11, "/mnt/TOKEN=do-not-print", "8:2", "ext4", false),
    ];
    let mut d = disk("8:2", Some(FSUUID));
    d["name"] = json!("/dev/mapper/TOKEN=do-not-print");
    let (rec, calls) = collect_fixture(discovery(rows, vec![disk("8:1", Some(FSUUID)), d]), vec![]);
    assert_eq!(calls, ["/"]);
    assert_eq!(rec["reason"], "invalid_data");
    assert!(!rec.to_string().contains("do-not-print"));
}

#[test]
fn exact_include_exclude_and_read_only_capacity() {
    let rows = vec![
        mount(10, "/", "8:1", "ext4", true),
        mount(11, "/remote", "0:2", "nfs4", false),
        mount(12, "/remote/child", "0:3", "nfs4", false),
    ];
    let mut fake = Fake::new(discovery(rows, vec![disk("8:1", Some(FSUUID))]));
    let rec = run(&mut fake, &["/remote"], &["/"]);
    assert_eq!(fake.calls, ["/remote"]);
    assert_eq!(rec["filesystems"][0]["mounts"], json!(["/remote"]));
    let (rec, _) = collect_fixture(
        discovery(
            vec![mount(10, "/", "8:1", "ext4", true)],
            vec![disk("8:1", Some(FSUUID))],
        ),
        vec![],
    );
    assert_eq!(rec["filesystems"][0]["read_only"], true);
}

#[test]
fn automounts_and_their_children_are_never_opened() {
    let rows = vec![
        mount(10, "/auto", "0:2", "autofs", false),
        mount(11, "/auto/remote", "0:3", "nfs4", false),
    ];
    let mut fake = Fake::new(discovery(rows, vec![]));
    let rec = run(&mut fake, &["/auto", "/auto/remote"], &[]);
    assert!(fake.calls.is_empty());
    assert!(
        rec["filesystems"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["capacity_reason"] == "unsupported")
    );
}

#[test]
fn overmount_order_uses_kernel_identity_not_largest_id_or_last_row() {
    let top = mount(12, "/data", "8:2", "xfs", false);
    let hidden = mount(99, "/data", "8:3", "ext4", false);
    for rows in [
        vec![top.clone(), hidden.clone()],
        vec![hidden.clone(), top.clone()],
    ] {
        let (rec, _) = collect_fixture(
            discovery(rows, vec![]),
            vec![("/data", (Some(reading(&top, None, None)), None))],
        );
        let fss = rec["filesystems"].as_array().unwrap();
        assert_eq!(fss.len(), 1);
        assert_eq!(fss[0]["fs_type"], "xfs");
    }
}

#[test]
fn hidden_child_does_not_read_covering_filesystem_capacity() {
    let (root, hidden) = (root_mount(), mount(11, "/hidden", "8:2", "ext4", false));
    let (rec, _) = collect_fixture(
        discovery(vec![root.clone(), hidden], vec![disk("8:1", Some(FSUUID))]),
        vec![("/hidden", (Some(reading(&root, None, None)), None))],
    );
    assert_eq!(rec["filesystems"][0]["mounts"], json!(["/"]));
}

#[test]
fn changed_or_recycled_mount_identity_is_not_accepted() {
    for reply in [
        reading(&mount(900, "/", "8:1", "ext4", false), None, None),
        reading(&mount(10, "/", "8:9", "ext4", false), None, None),
    ] {
        let (rec, _) = collect_fixture(
            discovery(vec![root_mount()], vec![disk("8:1", Some(FSUUID))]),
            vec![("/", (Some(reply), None))],
        );
        assert_eq!(rec["state"], "PARTIAL");
        assert_eq!(rec["filesystems"], json!([]));
    }
}

#[test]
fn capacity_errors_keep_metadata_without_zero_or_stale_values() {
    for reason in ["permission_denied", "read_failed", "invalid_data"] {
        let reply = reading(&root_mount(), Some(model::capacity_none()), Some(reason));
        let (rec, _) = collect_fixture(
            discovery(vec![root_mount()], vec![disk("8:1", Some(FSUUID))]),
            vec![("/", (Some(reply), None))],
        );
        assert_eq!(rec["filesystems"][0]["capacity"], model::capacity_none());
        assert_eq!(rec["filesystems"][0]["capacity_reason"], reason);
    }
    let (rec, _) = collect_fixture(
        discovery(vec![root_mount()], vec![disk("8:1", Some(FSUUID))]),
        vec![("/", (None, Some("timeout")))],
    );
    assert_eq!(
        (rec["state"].clone(), rec["reason"].clone()),
        (json!("PARTIAL"), json!("timeout"))
    );
    assert_eq!(rec["filesystems"][0]["capacity_reason"], "timeout");
}

#[test]
fn a_later_alias_can_supply_capacity_after_an_unreadable_alias() {
    let rows = vec![root_mount(), mount(11, "/data", "8:1", "ext4", false)];
    let reply = reading(
        &rows[0],
        Some(model::capacity_none()),
        Some("permission_denied"),
    );
    let (rec, _) = collect_fixture(
        discovery(rows, vec![disk("8:1", Some(FSUUID))]),
        vec![("/", (Some(reply), None))],
    );
    assert_eq!(rec["filesystems"][0]["capacity_reason"], Value::Null);
}

#[test]
fn limits_and_deadline_preserve_partial_unknown_records() {
    let rows: Vec<Value> = (0..129)
        .map(|i| {
            mount(
                i + 10,
                &format!("/data/{i}"),
                &format!("8:{i}"),
                "ext4",
                false,
            )
        })
        .collect();
    let (rec, _) = collect_fixture(discovery(rows, vec![]), vec![]);
    assert_eq!(rec["filesystems"].as_array().unwrap().len(), 128);
    assert_eq!(
        (rec["state"].clone(), rec["reason"].clone()),
        (json!("PARTIAL"), json!("truncated"))
    );
    let rows: Vec<Value> = (0..33)
        .map(|i| mount(i + 10, &format!("/data/{i}"), "8:1", "ext4", false))
        .collect();
    let (rec, _) = collect_fixture(discovery(rows, vec![disk("8:1", Some(FSUUID))]), vec![]);
    assert_eq!(
        rec["filesystems"][0]["mounts"].as_array().unwrap().len(),
        32
    );
    assert_eq!(rec["reason"], "truncated");
    let mut fake = Fake::new(discovery(
        vec![root_mount()],
        vec![disk("8:1", Some(FSUUID))],
    ));
    fake.clock = vec![0.0, 10.0];
    let rec = run(&mut fake, &[], &[]);
    assert_eq!(rec["filesystems"][0]["capacity_reason"], "timeout");
}

#[test]
fn bad_arguments_and_unsupported_platform_do_not_spawn() {
    struct NoWork;
    impl Env for NoWork {
        fn platform(&self) -> &str {
            "darwin"
        }
        fn time(&mut self) -> f64 {
            1.0
        }
        fn monotonic(&mut self) -> f64 {
            0.0
        }
        fn work(&mut self, _: &str, _: Option<&Value>, _: f64) -> Reply {
            panic!("worker started")
        }
    }
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    for (inc, exc, t) in [
        (s(&["relative"]), s(&[]), 5.0),
        (s(&[]), s(&["/a/../b"]), 5.0),
    ] {
        assert!(linux::collect_with(&mut NoWork, "test-machine", &inc, &exc, t).is_err());
    }
    for t in [0.0, f64::INFINITY, f64::NAN, 31.0] {
        assert!(linux::collect_with(&mut NoWork, "test-machine", &[], &[], t).is_err());
    }
    let rec = linux::collect_with(&mut NoWork, "test-machine", &[], &[], 5.0).unwrap();
    assert!(model::valid(&rec));
    assert_eq!(
        (rec["state"].clone(), rec["reason"].clone()),
        (json!("UNKNOWN"), json!("unsupported"))
    );
}

#[test]
fn discovery_failure_is_not_a_successful_empty_inventory() {
    struct Fixed(Reply);
    impl Env for Fixed {
        fn platform(&self) -> &str {
            "linux"
        }
        fn time(&mut self) -> f64 {
            1.0
        }
        fn monotonic(&mut self) -> f64 {
            0.0
        }
        fn work(&mut self, _: &str, _: Option<&Value>, _: f64) -> Reply {
            self.0.clone()
        }
    }
    for reason in model::REASONS {
        let rec = linux::collect_with(
            &mut Fixed((None, Some(reason))),
            "test-machine",
            &[],
            &[],
            5.0,
        )
        .unwrap();
        assert!(model::valid(&rec));
        assert_eq!(
            (rec["state"].clone(), rec["reason"].clone()),
            (json!("UNKNOWN"), json!(reason))
        );
    }
    let base = discovery(vec![root_mount()], vec![disk("8:1", Some(FSUUID))]);
    let mut no_boot = base.clone();
    no_boot["boot"] = Value::Null;
    let mut odd = base.clone();
    odd["reason"] = json!("unexpected");
    for value in [json!({}), json!({"mounts": []}), no_boot, odd] {
        let rec = linux::collect_with(
            &mut Fixed((Some(value), None)),
            "test-machine",
            &[],
            &[],
            5.0,
        )
        .unwrap();
        assert!(model::valid(&rec));
        assert_eq!(rec["state"], "UNKNOWN");
    }
}

// ---------------------------------------------------------------- the probe

struct FakeOs {
    files: HashMap<PathBuf, String>,
    vfs: Vfs,
}

impl ProbeOs for FakeOs {
    fn open_path(&mut self, _path: &str) -> Res<i32> {
        Ok(7)
    }
    fn close(&mut self, _fd: i32) {}
    fn read(&mut self, path: &Path, _limit: usize) -> Res<Vec<u8>> {
        self.files
            .get(path)
            .map(|s| s.as_bytes().to_vec())
            .ok_or(Fail::Invalid("missing fixture"))
    }
    fn fstatvfs(&mut self, _fd: i32) -> Res<Vfs> {
        Ok(self.vfs)
    }
}

#[test]
fn probe_device_uses_the_mountinfo_row_and_rejects_a_vanished_mount() {
    let mut os = FakeOs {
        files: HashMap::from([
            (
                PathBuf::from("/proc/self/fdinfo/7"),
                "pos:\t0\nflags:\t010000000\nmnt_id:\t10\n".to_string(),
            ),
            (
                PathBuf::from("/proc/self/mountinfo"),
                "10 1 0:31 / / rw - btrfs /dev/test rw\n".to_string(),
            ),
        ]),
        vfs: Vfs {
            frsize: 4096,
            blocks: 100,
            bfree: 30,
            bavail: 20,
        },
    };
    let root = Root::host();
    let got = linux::probe(&mut os, &root, "/", &[10]).unwrap();
    assert_eq!(
        (
            got["mount_id"].clone(),
            got["dev"].clone(),
            got["reason"].clone()
        ),
        (json!(10), json!("0:31"), Value::Null)
    );
    assert_eq!(got["capacity"], cap(409_600, 122_880, 81_920));
    let unselected = linux::probe(&mut os, &root, "/", &[]).unwrap();
    assert_eq!(
        (unselected["reason"].clone(), unselected["capacity"].clone()),
        (json!("unsupported"), model::capacity_none())
    );
    os.files.insert(
        PathBuf::from("/proc/self/mountinfo"),
        "11 1 0:31 / / rw - btrfs /dev/test rw\n".to_string(),
    );
    let got = linux::probe(&mut os, &root, "/", &[10]).unwrap();
    assert_eq!(
        (
            got["mount_id"].clone(),
            got["dev"].clone(),
            got["reason"].clone()
        ),
        (Value::Null, Value::Null, json!("read_failed"))
    );
    assert_eq!(got["capacity"], model::capacity_none());
}

#[test]
fn probe_results_are_checked_exactly() {
    let good =
        json!({"mount_id": 10, "dev": "8:1", "capacity": cap(1000, 300, 200), "reason": null});
    assert!(linux::valid_probe(&good));
    let mut bad = good.clone();
    bad["capacity"]["used_bytes"] = json!(1);
    assert!(!linux::valid_probe(&bad));
    let mut bad = good.clone();
    bad["reason"] = json!("read_failed");
    assert!(!linux::valid_probe(&bad));
    let mut bad = good.clone();
    bad["mount_id"] = Value::Null;
    bad["reason"] = Value::Null;
    assert!(!linux::valid_probe(&bad));
    let unknown = json!({"mount_id": null, "dev": null, "capacity": model::capacity_none(), "reason": "read_failed"});
    assert!(linux::valid_probe(&unknown));
    let inconsistent = json!({"mount_id": 10, "dev": "8:1",
        "capacity": {"total_bytes": 1, "free_bytes": 2, "available_bytes": 0, "used_bytes": 0}, "reason": null});
    assert!(!linux::valid_probe(&inconsistent));
}

// ---------------------------------------------------------------- disk metadata

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("mm-c6-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys")).unwrap();
        std::fs::create_dir_all(dir.join("udev")).unwrap();
        Fixture(dir)
    }

    fn disk(&self, dev: &str, name: &str, props: &str, size: Option<&str>, attrs: &[(&str, &str)]) {
        let root = self.0.join("sys").join(dev);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("uevent"), format!("DEVNAME={name}\n")).unwrap();
        if let Some(size) = size {
            std::fs::write(root.join("size"), size).unwrap();
        }
        for (k, v) in attrs {
            std::fs::write(root.join(k), v).unwrap();
        }
        std::fs::write(self.0.join("udev").join(format!("b{dev}")), props).unwrap();
    }

    fn scan(&self, limits: &linux::DiskLimits) -> (Vec<linux::DiskScan>, Option<&'static str>) {
        linux::disks_with(
            BOOT,
            "mnt:[10]",
            &self.0.join("sys"),
            &self.0.join("udev"),
            limits,
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn device_sizes_use_512_byte_sectors_and_stable_wwns() {
    let f = Fixture::new("sizes");
    f.disk("8:0", "test-a", "E:ID_WWN=0xaaa\n", Some("20"), &[]);
    f.disk(
        "8:1",
        "test-a1",
        &format!("E:ID_WWN=0xaaa\nE:ID_PART_ENTRY_UUID={FSUUID}\n"),
        Some("20"),
        &[("partition", "1"), ("start", "2048")],
    );
    let (rows, reason) = f.scan(&linux::DiskLimits::default());
    assert_eq!(reason, None);
    assert_eq!(rows[0].size_bytes, Some(10240));
    assert_eq!(
        rows[0].id,
        model::storage_id("device", "wwn", "0xaaa").unwrap()
    );
    assert_eq!(
        rows[1].id,
        model::storage_id("device", "uuid", FSUUID).unwrap()
    );
}

#[test]
fn wwn_partitions_and_clones_do_not_alias() {
    let f = Fixture::new("clones");
    f.disk("8:0", "test-a", "E:ID_WWN=0xaaa\n", Some("20"), &[]);
    f.disk("8:1", "test-b", "E:ID_WWN=0xaaa\n", Some("20"), &[]);
    let (rows, _) = f.scan(&linux::DiskLimits::default());
    assert_eq!(
        rows.iter()
            .map(|r| &r.id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2
    );
    assert!(rows.iter().all(|r| r.id.contains(":session:")));
    for (dev, start) in [("8:2", "2048"), ("8:3", "4096")] {
        f.disk(
            dev,
            &format!("part-{start}"),
            "E:ID_WWN=0xaaa\n",
            Some("20"),
            &[("partition", "1"), ("start", start)],
        );
    }
    let (rows, _) = f.scan(&linux::DiskLimits::default());
    assert_eq!(
        rows.iter()
            .map(|r| &r.id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
}

#[test]
fn absent_udev_falls_back_to_session_and_missing_size_stays_unknown() {
    let f = Fixture::new("udev");
    f.disk("8:0", "test-a", "", None, &[("diskseq", "99")]);
    let (rows, reason) = f.scan(&linux::DiskLimits::default());
    assert_eq!(reason, Some("read_failed"));
    assert_eq!(rows[0].size_bytes, None);
    assert!(rows[0].id.contains(":session:"));
    assert_eq!(rows[0].diskseq.as_deref(), Some("99"));
}

#[test]
fn scan_limits_and_unsafe_device_names() {
    let f = Fixture::new("limits");
    f.disk("8:0", "test-a", "", Some("20"), &[]);
    f.disk("8:1", "../bad", "", Some("20"), &[]);
    let (rows, reason) = f.scan(&linux::DiskLimits::default());
    assert_eq!((rows.len(), reason), (1, Some("invalid_data")));
    let (rows, reason) = f.scan(&linux::DiskLimits {
        entries: 1,
        ..linux::DiskLimits::default()
    });
    assert_eq!(reason, Some("truncated"));
    assert!(rows.len() <= 1);
}

#[test]
fn discovery_reads_the_replaced_root() {
    let f = Fixture::new("discover");
    let root = Root(f.0.clone());
    std::fs::create_dir_all(root.path("/proc/sys/kernel/random")).unwrap();
    std::fs::create_dir_all(root.path("/proc/self/ns")).unwrap();
    std::fs::create_dir_all(root.path("/sys/dev/block")).unwrap();
    std::fs::write(
        root.path("/proc/sys/kernel/random/boot_id"),
        "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("mnt:[4026531841]", root.path("/proc/self/ns/mnt")).unwrap();
    std::fs::write(
        root.path("/proc/self/mountinfo"),
        "10 1 8:1 / / rw - ext4 /dev/test rw\n",
    )
    .unwrap();
    let got = linux::discover(&root).unwrap();
    assert_eq!(got["boot"], BOOT);
    assert_eq!(got["namespace"], "mnt:[4026531841]");
    assert_eq!(got["mounts"][0]["mount"], "/");
    assert_eq!(got["disks"], json!([]));
    assert_eq!(got["reason"], Value::Null);
    std::fs::write(
        root.path("/proc/self/mountinfo"),
        "10 1 8:1 / /data rw - ext4 /dev/test rw\n",
    )
    .unwrap();
    assert!(linux::discover(&root).is_err());
}

// ---------------------------------------------------------------- workers

#[test]
fn worker_output_errors_are_bounded_and_never_echoed() {
    use mm_storage_collect::run::Bounded;
    let ok = |raw: &[u8]| Bounded {
        rc: Some(0),
        out: raw.to_vec(),
        error: None,
    };
    for raw in [
        &b"not-json"[..],
        b"{\"x\":NaN}",
        b"{\"x\":1,\"x\":2}",
        &[b'['; 20],
        b"{\"error\":\"PRIVATE\"}x",
    ] {
        assert_eq!(
            linux::interpret("--discover", &ok(raw)),
            (None, Some("invalid_data"))
        );
    }
    for (error, expected) in [
        ("read command timed out", "timeout"),
        ("read command exceeded 10 bytes", "truncated"),
        ("read command output unavailable", "read_failed"),
    ] {
        let run = Bounded {
            rc: None,
            out: b"PRIVATE_ERROR".to_vec(),
            error: Some(error.to_string()),
        };
        assert_eq!(linux::interpret("--discover", &run), (None, Some(expected)));
    }
    assert_eq!(
        linux::interpret(
            "--discover",
            &Bounded {
                rc: Some(1),
                out: Vec::new(),
                error: None
            }
        ),
        (None, Some("read_failed"))
    );
    assert_eq!(
        linux::interpret("--discover", &ok(b"{\"error\":\"timeout\"}")),
        (None, Some("timeout"))
    );
    assert_eq!(
        linux::interpret("--probe", &ok(b"{}")),
        (None, Some("invalid_data"))
    );
}

struct ShellWorker {
    argv: Vec<String>,
    probe_timeout: f64,
}

impl Env for ShellWorker {
    fn platform(&self) -> &str {
        "linux"
    }
    fn time(&mut self) -> f64 {
        common::wall_time()
    }
    fn monotonic(&mut self) -> f64 {
        common::monotonic()
    }
    fn work(&mut self, mode: &str, payload: Option<&Value>, timeout: f64) -> Reply {
        let max = if mode == "--discover" {
            linux::WORK_BYTES
        } else {
            4096
        };
        let timeout = if mode == "--probe" {
            timeout.min(self.probe_timeout)
        } else {
            timeout
        };
        linux::interpret(
            mode,
            &common::run_worker(&self.argv, mode, payload, timeout, max),
        )
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn a_real_stuck_worker_times_out_and_a_healthy_filesystem_still_reads() {
    let f = Fixture::new("stuck");
    let rows = vec![
        root_mount(),
        mount(11, "/slow", "8:2", "ext4", false),
        mount(12, "/z-healthy", "8:3", "ext4", false),
    ];
    let data = discovery(rows.clone(), vec![]);
    let reply = |i: usize| common::worker_line(&reading(&rows[i], None, None));
    let script = format!(
        "case \"$1\" in\n--discover) printf '%s\\n' {};;\n*) case \"$2\" in\n*'\"/slow\"'*) sleep 30;;\n*'\"/z-healthy\"'*) printf '%s\\n' {};;\n*) printf '%s\\n' {};;\nesac;;\nesac\n",
        shell_quote(&common::worker_line(&data)),
        shell_quote(&reply(2)),
        shell_quote(&reply(0)),
    );
    let path = f.0.join("worker.sh");
    std::fs::write(&path, script).unwrap();
    let mut env = ShellWorker {
        argv: vec!["/bin/sh".into(), path.to_str().unwrap().to_string()],
        probe_timeout: 0.25,
    };
    let started = Instant::now();
    let rec = linux::collect_with(&mut env, "test-machine", &[], &[], 2.0).unwrap();
    assert!(started.elapsed().as_secs_f64() < 4.0);
    assert!(model::valid(&rec), "{rec}");
    let by: HashMap<String, Value> = rec["filesystems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["mounts"][0].as_str().unwrap().to_string(), f.clone()))
        .collect();
    assert_eq!(by["/slow"]["capacity_reason"], "timeout");
    assert_eq!(by["/z-healthy"]["capacity_reason"], Value::Null);
    assert_eq!(by["/"]["capacity_reason"], Value::Null);
}

#[test]
fn discovery_worker_has_an_overall_deadline() {
    let f = Fixture::new("deadline");
    let path = f.0.join("worker.sh");
    std::fs::write(&path, "sleep 30\n").unwrap();
    let mut env = ShellWorker {
        argv: vec!["/bin/sh".into(), path.to_str().unwrap().to_string()],
        probe_timeout: 0.35,
    };
    let started = Instant::now();
    let rec = linux::collect_with(&mut env, "test-machine", &[], &[], 0.2).unwrap();
    assert!(started.elapsed().as_secs_f64() < 3.0);
    assert_eq!(
        (rec["state"].clone(), rec["reason"].clone()),
        (json!("UNKNOWN"), json!("timeout"))
    );
}

#[test]
fn worker_main_refuses_bad_arguments_and_reports_errors_as_reasons() {
    assert_eq!(linux::worker_main(&[]), (2, None));
    assert_eq!(linux::worker_main(&["--other".to_string()]), (2, None));
    let (rc, line) = linux::worker_main(&[
        "--probe".to_string(),
        "{\"path\":\"relative\",\"mount_ids\":[1]}".to_string(),
    ]);
    assert_eq!(
        (rc, line.as_deref()),
        (0, Some("{\"error\":\"invalid_data\"}"))
    );
    let (rc, line) = linux::worker_main(&[
        "--probe".to_string(),
        "{\"path\":\"/\",\"mount_ids\":[]}".to_string(),
    ]);
    assert_eq!(
        (rc, line.as_deref()),
        (0, Some("{\"error\":\"invalid_data\"}"))
    );
    let (rc, line) = linux::worker_main(&[
        "--probe".to_string(),
        "{\"path\":\"/\",\"mount_ids\":[true]}".to_string(),
    ]);
    assert_eq!(
        (rc, line.as_deref()),
        (0, Some("{\"error\":\"invalid_data\"}"))
    );
}

#[test]
fn mount_line_bounds_count_original_bytes() {
    let raw = b"10 1 8:1 / / rw - ext4 x\xff rw";
    let limits = linux::MountLimits {
        line_bytes: raw.len(),
        ..linux::MountLimits::default()
    };
    let got = linux::parse_mountinfo_raw(raw, &limits).unwrap();
    assert_eq!((got.mounts.len(), got.reason), (1, None));
    let limits = linux::MountLimits {
        line_bytes: raw.len() - 1,
        ..linux::MountLimits::default()
    };
    assert_eq!(
        linux::parse_mountinfo_raw(raw, &limits).unwrap().reason,
        Some("truncated")
    );
}
