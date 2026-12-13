// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_storage_linux.py: the Linux storage collector (core/mmstorage_linux.py, crate
//! mm-storage-collect, C6). The worker is replaced by a closure, as the Python tests replace `_work`. Tests that
//! patch `os` calls, run the Python worker or the CLI are in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_plat::TempDir;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const FSUUID: &str = "11111111-1111-1111-1111-111111111111";

/// The worker stand-in: `(mode, payload, timeout) -> (doc, error)`, as `mmstorage_linux._work`.
type Work<'a> = &'a mut dyn FnMut(&str, &Value, f64) -> (Option<Value>, Option<String>);

/// The adapter: the only place that names the mm-storage / mm-storage-collect API. Unwired functions panic.
mod api {
    use super::Work;
    use mm_storage_collect::common;
    use mm_storage_collect::linux;
    use mm_storage_collect::run::Bounded;
    use mm_tests_plat::{FakeEnv, fail_text};
    use serde_json::Value;
    use std::path::Path;

    /// `mmstorage.storage_id(kind, basis, value)`.
    pub fn storage_id(kind: &str, basis: &str, value: &str) -> String {
        mm_storage::model::storage_id(kind, basis, value).unwrap()
    }
    /// `mmstorage.valid(record)`.
    pub fn valid(record: &Value) -> bool {
        mm_storage::model::valid(record)
    }
    /// `mmstorage.REASONS`.
    pub fn reasons() -> Vec<&'static str> {
        mm_storage::model::REASONS.to_vec()
    }
    /// `mmstorage_linux.MOUNT_BYTES`, `MOUNT_LINES`, `LINE_BYTES`, `SYS_ENTRIES`.
    pub const MOUNT_BYTES: usize = linux::MOUNT_BYTES;
    pub const MOUNT_LINES: usize = linux::MOUNT_LINES;
    pub const LINE_BYTES: usize = linux::LINE_BYTES;
    pub const SYS_ENTRIES: usize = linux::SYS_ENTRIES;

    /// `mmstorage_linux.parse_mountinfo(text)`; Err("cut") for `Cut`, Err(other) for another ValueError.
    pub fn parse_mountinfo(text: &str) -> Result<Value, String> {
        linux::parse_mountinfo(text)
            .map(|m| serde_json::to_value(m).unwrap())
            .map_err(|e| fail_text(&e))
    }
    /// `mmstorage_linux.category(fs_type)`.
    pub fn category(fs_type: &str) -> String {
        linux::category(fs_type).to_owned()
    }
    /// `mmstorage_linux.collect(machine_id, include, exclude, timeout_s)` on `platform` (Python patches
    /// sys.platform), with the worker replaced and, when given, the monotonic clock replaced.
    pub fn collect_with<'a>(
        machine: &str,
        include: &Value,
        exclude: &Value,
        timeout: &Value,
        platform: &'a str,
        work: Work<'a>,
        clock: Option<&'a mut dyn FnMut() -> f64>,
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
            clock,
        };
        linux::collect_with(
            &mut env,
            machine,
            &words(include),
            &words(exclude),
            timeout.as_f64().unwrap(),
        )
        .map_err(|e| fail_text(&e))
    }
    /// `mmstorage_linux._disks(boot, namespace, sysroot, udev)` -> (rows, reason).
    pub fn disks(
        boot: &str,
        namespace: &str,
        sysroot: &Path,
        udev: &Path,
    ) -> Result<(Vec<Value>, Option<String>), String> {
        linux::disks(boot, namespace, sysroot, udev)
            .map(|(rows, r)| {
                (
                    rows.iter().map(linux::DiskScan::to_value).collect(),
                    r.map(str::to_owned),
                )
            })
            .map_err(|e| fail_text(&e))
    }
    /// `mmstorage_linux._read(path, limit)`: Err("cut") when larger than the limit, Err("os") for an OSError.
    pub fn read(path: &Path, limit: usize) -> Result<String, String> {
        common::read_bounded(path, limit).map_err(|e| fail_text(&e))
    }
    /// `mmstorage_linux._work(mode, payload, timeout)` given the bounded worker's `(rc, raw, error)`.
    pub fn work_from(
        mode: &str,
        rc: Option<i32>,
        raw: &[u8],
        error: Option<&str>,
    ) -> (Option<Value>, Option<String>) {
        let run = Bounded {
            rc,
            out: raw.to_vec(),
            error: error.map(str::to_owned),
        };
        let (doc, reason) = linux::interpret(mode, &run);
        (doc, reason.map(str::to_owned))
    }
    /// `mmstorage_linux.collect(machine_id)` for real (this test binary is the worker: see `worker_argv`).
    #[cfg(target_os = "linux")]
    pub fn collect(machine: &str) -> Result<Value, String> {
        use mm_storage_collect::common::Env;
        let mut env = linux::HostEnv {
            worker: mm_tests_plat::worker_argv("linux"),
        };
        assert_eq!(env.platform(), "linux");
        linux::collect_with(&mut env, machine, &[], &[], linux::TOTAL_TIMEOUT)
            .map_err(|e| fail_text(&e))
    }
    /// The mount id of `/` (the test's `root_id`: an O_PATH descriptor's `mnt_id:` in /proc/self/fdinfo).
    #[cfg(target_os = "linux")]
    pub fn root_mount_id() -> u64 {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open("/", OFlags::PATH | OFlags::CLOEXEC, Mode::empty()).unwrap();
        let fd_no = std::os::fd::AsRawFd::as_raw_fd(&fd);
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd_no}")).unwrap();
        info.lines()
            .find_map(|l| l.strip_prefix("mnt_id:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    /// `model.capacity(total, free, available)`.
    pub fn capacity(total: u64, free: u64, available: u64) -> Value {
        mm_storage_collect::model::capacity(Some(total), Some(free), Some(available)).unwrap()
    }
    /// `probe`'s system calls replaced, as the Python test patches `os.open` (always descriptor 7), `os.close`,
    /// `os.fstatvfs` and `_read` (the file texts by path).
    struct FakeProbe<'a> {
        files: &'a [(&'a str, &'a str)],
        vfs: linux::Vfs,
    }
    impl linux::ProbeOs for FakeProbe<'_> {
        fn open_path(&mut self, _path: &str) -> mm_storage_collect::Res<i32> {
            Ok(7)
        }
        fn close(&mut self, _fd: i32) {}
        fn read(&mut self, path: &Path, _limit: usize) -> mm_storage_collect::Res<Vec<u8>> {
            let text = self
                .files
                .iter()
                .find(|(p, _)| Path::new(p) == path)
                .unwrap()
                .1;
            Ok(text.as_bytes().to_vec())
        }
        fn fstatvfs(&mut self, _fd: i32) -> mm_storage_collect::Res<linux::Vfs> {
            Ok(self.vfs)
        }
    }
    /// `probe(path, mount_ids)` with those system calls; `vfs` = (f_frsize, f_blocks, f_bfree, f_bavail).
    pub fn probe_with_files(
        files: &[(&str, &str)],
        vfs: [u64; 4],
        path: &str,
        mount_ids: &[u64],
    ) -> Result<Value, String> {
        let [frsize, blocks, bfree, bavail] = vfs;
        let mut os = FakeProbe {
            files,
            vfs: linux::Vfs {
                frsize,
                blocks,
                bfree,
                bavail,
            },
        };
        linux::probe(&mut os, &linux::Root::host(), path, mount_ids).map_err(|e| fail_text(&e))
    }
    /// The real probe with `_mount_id` answering `ids` in turn (the Python `side_effect=[mid, mid + 1]`): the
    /// fdinfo reads give those `mnt_id:` lines.
    #[cfg(target_os = "linux")]
    pub fn probe_with_mount_ids(path: &str, mount_ids: &[u64], ids: &[u64]) -> Value {
        struct Changing<'a> {
            host: linux::HostProbe,
            ids: std::slice::Iter<'a, u64>,
        }
        impl linux::ProbeOs for Changing<'_> {
            fn open_path(&mut self, path: &str) -> mm_storage_collect::Res<i32> {
                self.host.open_path(path)
            }
            fn close(&mut self, fd: i32) {
                self.host.close(fd);
            }
            fn read(&mut self, path: &Path, limit: usize) -> mm_storage_collect::Res<Vec<u8>> {
                if path.to_string_lossy().starts_with("/proc/self/fdinfo/") {
                    let id = self.ids.next().unwrap();
                    return Ok(format!("pos:\t0\nmnt_id:\t{id}\n").into_bytes());
                }
                self.host.read(path, limit)
            }
            fn fstatvfs(&mut self, fd: i32) -> mm_storage_collect::Res<linux::Vfs> {
                self.host.fstatvfs(fd)
            }
        }
        let mut os = Changing {
            host: linux::HostProbe::default(),
            ids: ids.iter(),
        };
        linux::probe(&mut os, &linux::Root::host(), path, mount_ids).unwrap()
    }
    /// The `major:minor` of a live mount in /proc/self/mountinfo (the Python `_mount_dev(mid)`).
    #[cfg(target_os = "linux")]
    pub fn mountinfo_dev(mount_id: u64) -> String {
        let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        linux::parse_mountinfo(&text)
            .unwrap()
            .mounts
            .into_iter()
            .find(|r| r.mount_id == mount_id)
            .unwrap()
            .dev
    }
    /// `probe(path, mount_ids)` for real.
    #[cfg(target_os = "linux")]
    pub fn probe(path: &str, mount_ids: &[u64]) -> Value {
        linux::probe(
            &mut linux::HostProbe::default(),
            &linux::Root::host(),
            path,
            mount_ids,
        )
        .unwrap()
    }
}

/// The worker child of `mm_tests_plat::worker_argv` (does nothing in a normal run).
#[test]
fn storage_worker_child() {
    mm_tests_plat::worker_child();
}

fn mount(mid: u64, path: &str, dev: &str, fs: &str, ro: bool) -> Value {
    json!({"mount_id": mid, "parent_id": 1, "dev": dev, "mount": path, "fs_type": fs, "category": api::category(fs),
        "read_only": ro})
}

fn root() -> Value {
    mount(10, "/", "8:1", "ext4", false)
}

fn disk(dev: &str, fs_uuid: &str) -> Value {
    json!({"id": api::storage_id("device", "native", &format!("fixture:{dev}")), "dev": dev, "name": "/dev/test",
        "kind": "block", "size_bytes": 1000, "fs_uuid": fs_uuid, "diskseq": "1"})
}

fn discovery(rows: Option<Vec<Value>>, disks: Option<Vec<Value>>, over: &[(&str, Value)]) -> Value {
    let mut d = json!({"boot": BOOT, "namespace": "mnt:[10]", "mounts": rows.unwrap_or_else(|| vec![root()]),
        "disks": disks.unwrap_or_else(|| vec![disk("8:1", FSUUID)]), "reason": null});
    for (k, v) in over {
        d[*k] = v.clone();
    }
    d
}

fn cap(t: u64, f: u64, a: u64) -> Value {
    json!({"total_bytes": t, "free_bytes": f, "available_bytes": a, "used_bytes": t - f})
}

fn cap_none() -> Value {
    json!({"total_bytes": null, "free_bytes": null, "available_bytes": null, "used_bytes": null})
}

fn reading(row: &Value, capacity: Option<Value>, reason: Option<&str>) -> Value {
    json!({"mount_id": row["mount_id"], "dev": row["dev"], "capacity": capacity.unwrap_or_else(|| cap(1000, 300, 200)),
        "reason": reason})
}

type Reply = (Option<Value>, Option<String>);

/// `collect_fixture(data, replies=None, include=(), exclude=())` -> (record, probed paths).
fn collect_fixture(
    data: &Value,
    replies: &[(&str, Reply)],
    include: &[&str],
    exclude: &[&str],
) -> (Value, Vec<String>) {
    let mut calls = Vec::new();
    let data2 = data.clone();
    let mut work = |mode: &str, payload: &Value, _timeout: f64| -> Reply {
        if mode == "--discover" {
            return (Some(data2.clone()), None);
        }
        let path = payload["path"].as_str().unwrap().to_owned();
        calls.push(path.clone());
        if let Some((_, reply)) = replies.iter().find(|(p, _)| *p == path) {
            return reply.clone();
        }
        let row = data2["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|r| r["mount"] == json!(path))
            .unwrap();
        (Some(reading(row, None, None)), None)
    };
    let rec = api::collect_with(
        "test-machine",
        &json!(include),
        &json!(exclude),
        &json!(5.0),
        "linux",
        &mut work,
        None,
    )
    .unwrap();
    (rec, calls)
}

/// `assertRecord` (the JSON Schema half is in NOT-PORTED.md).
fn assert_record(rec: &Value) {
    assert!(api::valid(rec), "{rec}");
}

fn fss(rec: &Value) -> &Vec<Value> {
    rec["filesystems"].as_array().unwrap()
}

// ------------------------------------------------------------------------------------------------ Parsers

// from tests/test_storage_linux.py: Parsers.test_mount_escapes_flags_and_sources_are_not_exposed
#[test]
fn mount_escapes_flags_and_sources_are_not_exposed() {
    let text = "10 1 8:1 / / rw,relatime - ext4 /dev/test rw\n\
                11 10 8:1 /sub /data\\040disk ro - ext4 /dev/test rw\n\
                12 10 0:2 / /remote rw - nfs4 PRIVATE_SOURCE rw,password=PRIVATE_OPTION\n\
                13 10 8:1 /sub /literal\\134040 rw - ext4 /dev/test ro\n";
    let parsed = api::parse_mountinfo(text).unwrap();
    assert_eq!(parsed["reason"], Value::Null);
    let mounts: Vec<&Value> = parsed["mounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["mount"])
        .collect();
    assert_eq!(
        mounts,
        [
            &json!("/"),
            &json!("/data disk"),
            &json!("/remote"),
            &json!("/literal\\040")
        ]
    );
    assert_eq!(parsed["mounts"][1]["read_only"], json!(true));
    assert_eq!(parsed["mounts"][3]["read_only"], json!(true));
    assert!(!parsed.to_string().contains("PRIVATE_"));
}

// from tests/test_storage_linux.py: Parsers.test_categories_are_conservative
#[test]
fn categories_are_conservative() {
    for (fs, expected) in [
        ("ext4", "local"),
        ("xfs", "local"),
        ("btrfs", "local"),
        ("zfs", "local"),
        ("overlay", "overlay"),
        ("nfs4", "network"),
        ("cifs", "network"),
        ("fuse.sshfs", "network"),
        ("tmpfs", "memory"),
        ("proc", "pseudo"),
        ("autofs", "pseudo"),
        ("fuse.unrecognized", "unknown"),
    ] {
        assert_eq!(api::category(fs), expected, "{fs}");
    }
}

// from tests/test_storage_linux.py: Parsers.test_bad_rows_are_partial_and_not_silently_repaired
#[test]
fn bad_rows_are_partial_and_not_silently_repaired() {
    let valid = "10 1 8:1 / / rw - ext4 /dev/test rw\n";
    for bad in [
        "garbage",
        "11 1 8:1 / /bad\\012name rw - ext4 x rw",
        "11 1 8:1 / /a/../b rw - ext4 x rw",
        "11 1 8:1 / /bad\\777name rw - ext4 x rw",
        "11 1 8:1 / /a rw,ro - ext4 x rw",
        "11 11 8:1 / /a rw - ext4 x rw",
        "11 1 9999999999:0 / /a rw - ext4 x rw",
    ] {
        let got = api::parse_mountinfo(&format!("{valid}{bad}")).unwrap();
        assert_eq!(got["reason"], json!("invalid_data"), "{bad}");
        assert_eq!(got["mounts"].as_array().unwrap().len(), 1, "{bad}");
    }
}

// from tests/test_storage_linux.py: Parsers.test_duplicate_mount_ids_are_all_removed
#[test]
fn duplicate_mount_ids_are_all_removed() {
    let got = api::parse_mountinfo("10 1 8:1 / / rw - ext4 x rw\n10 1 8:2 / /data rw - xfs y rw\n")
        .unwrap();
    assert_eq!(got, json!({"mounts": [], "reason": "invalid_data"}));
}

// from tests/test_storage_linux.py: Parsers.test_parser_bounds_lines_and_bytes
// (Python patches MOUNT_LINES to 1 and LINE_BYTES to 20; here the real limits are crossed)
#[test]
fn parser_bounds_lines_and_bytes() {
    assert_eq!(
        api::parse_mountinfo(&"x".repeat(api::MOUNT_BYTES + 1)),
        Err("cut".to_owned())
    );
    let lines: String = (0..=api::MOUNT_LINES)
        .map(|i| format!("{} 1 8:1 / /m{i} rw - ext4 x rw\n", i + 10))
        .collect();
    assert!(lines.len() <= api::MOUNT_BYTES);
    let r = api::parse_mountinfo(&lines).unwrap();
    assert_eq!(
        (r["mounts"].as_array().unwrap().len(), &r["reason"]),
        (api::MOUNT_LINES, &json!("truncated"))
    );
    let long = format!("10 1 8:1 / /{} rw - ext4 x rw", "a".repeat(api::LINE_BYTES));
    assert_eq!(
        api::parse_mountinfo(&long).unwrap()["reason"],
        json!("truncated")
    );
}

// ------------------------------------------------------------------------------------------------ Collector

// from tests/test_storage_linux.py: Collector.test_aliases_share_identity_and_first_successful_capacity
#[test]
fn aliases_share_identity_and_first_successful_capacity() {
    let rows = vec![root(), mount(11, "/data", "8:1", "ext4", true)];
    let reply = (
        Some(reading(&rows[1], Some(cap(1000, 250, 150)), None)),
        None,
    );
    let (rec, calls) = collect_fixture(
        &discovery(Some(rows), None, &[]),
        &[("/data", reply)],
        &[],
        &[],
    );
    assert_record(&rec);
    assert_eq!(calls, ["/", "/data"]);
    assert_eq!(fss(&rec).len(), 1);
    let fs = &fss(&rec)[0];
    assert_eq!(fs["mounts"], json!(["/", "/data"]));
    assert_eq!(fs["read_only"], Value::Null);
    assert_eq!(fs["capacity"], cap(1000, 300, 200));
    assert_eq!(
        fs["id"],
        json!(api::storage_id("filesystem", "uuid", FSUUID))
    );
    assert_eq!(fs["capacity_group"], Value::Null);
}

// from tests/test_storage_linux.py: Collector.test_uuid_survives_mount_rename_and_session_changes
#[test]
fn uuid_survives_mount_rename_and_session_changes() {
    let (a, _) = collect_fixture(&discovery(None, None, &[]), &[], &[], &[]);
    let (b, _) = collect_fixture(
        &discovery(
            Some(vec![mount(99, "/renamed", "8:1", "ext4", false)]),
            None,
            &[
                ("boot", json!("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb")),
                ("namespace", json!("mnt:[20]")),
            ],
        ),
        &[],
        &[],
        &[],
    );
    assert_eq!(fss(&a)[0]["id"], fss(&b)[0]["id"]);
    let (a, _) = collect_fixture(&discovery(None, Some(vec![]), &[]), &[], &[], &[]);
    let (b, _) = collect_fixture(
        &discovery(None, Some(vec![]), &[("namespace", json!("mnt:[20]"))]),
        &[],
        &[],
        &[],
    );
    assert_ne!(fss(&a)[0]["id"], fss(&b)[0]["id"]);
    assert!(fss(&a)[0]["id"].as_str().unwrap().contains(":session:"));
}

// from tests/test_storage_linux.py: Collector.test_cloned_filesystem_uuids_do_not_merge
#[test]
fn cloned_filesystem_uuids_do_not_merge() {
    let data = discovery(
        Some(vec![root(), mount(11, "/data", "8:2", "ext4", false)]),
        Some(vec![disk("8:1", FSUUID), disk("8:2", FSUUID)]),
        &[],
    );
    let (rec, _) = collect_fixture(&data, &[], &[], &[]);
    assert_record(&rec);
    assert_eq!(fss(&rec).len(), 2);
    assert!(
        fss(&rec)
            .iter()
            .all(|r| r["id"].as_str().unwrap().contains(":session:"))
    );
    assert_eq!(
        fss(&rec)
            .iter()
            .map(|r| r["id"].to_string())
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
}

// from tests/test_storage_linux.py: Collector.test_non_rfc_fat_uuid_uses_a_namespaced_native_identity
#[test]
fn non_rfc_fat_uuid_uses_a_namespaced_native_identity() {
    let data = discovery(
        Some(vec![mount(10, "/", "8:1", "vfat", false)]),
        Some(vec![disk("8:1", "1234-ABCD")]),
        &[],
    );
    let (rec, _) = collect_fixture(&data, &[], &[], &[]);
    assert_record(&rec);
    assert_eq!(
        fss(&rec)[0]["id"],
        json!(api::storage_id(
            "filesystem",
            "native",
            "linux-fs-uuid:1234-abcd"
        ))
    );
}

// from tests/test_storage_linux.py: Collector.test_default_filtering_happens_before_probing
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
    let (rec, calls) = collect_fixture(&discovery(Some(rows), Some(vec![]), &[]), &[], &[], &[]);
    assert_record(&rec);
    assert_eq!(calls, ["/"]);
    assert_eq!(fss(&rec)[0]["category"], json!("overlay"));
}

// from tests/test_storage_linux.py: Collector.test_secret_shaped_paths_and_names_are_omitted_without_rewriting_identity
#[test]
fn secret_shaped_paths_and_names_are_omitted_without_rewriting_identity() {
    let rows = vec![
        root(),
        mount(11, "/mnt/TOKEN=do-not-print", "8:2", "ext4", false),
    ];
    let mut d = disk("8:2", FSUUID);
    d["name"] = json!("/dev/mapper/TOKEN=do-not-print");
    let (rec, calls) = collect_fixture(
        &discovery(Some(rows), Some(vec![disk("8:1", FSUUID), d]), &[]),
        &[],
        &[],
        &[],
    );
    assert_record(&rec);
    assert_eq!(calls, ["/"]);
    assert_eq!(rec["reason"], json!("invalid_data"));
    assert!(!rec.to_string().contains("do-not-print"));
}

// from tests/test_storage_linux.py: Collector.test_exact_include_exclude_and_read_only_capacity
#[test]
fn exact_include_exclude_and_read_only_capacity() {
    let rows = vec![
        mount(10, "/", "8:1", "ext4", true),
        mount(11, "/remote", "0:2", "nfs4", false),
        mount(12, "/remote/child", "0:3", "nfs4", false),
    ];
    let (rec, calls) =
        collect_fixture(&discovery(Some(rows), None, &[]), &[], &["/remote"], &["/"]);
    assert_record(&rec);
    assert_eq!(calls, ["/remote"]);
    assert_eq!(fss(&rec)[0]["mounts"], json!(["/remote"]));
    let (rec, _) = collect_fixture(
        &discovery(Some(vec![mount(10, "/", "8:1", "ext4", true)]), None, &[]),
        &[],
        &[],
        &[],
    );
    assert_eq!(fss(&rec)[0]["read_only"], json!(true));
}

// from tests/test_storage_linux.py: Collector.test_automounts_and_their_children_are_never_opened
#[test]
fn automounts_and_their_children_are_never_opened() {
    let rows = vec![
        mount(10, "/auto", "0:2", "autofs", false),
        mount(11, "/auto/remote", "0:3", "nfs4", false),
    ];
    let (rec, calls) = collect_fixture(
        &discovery(Some(rows), Some(vec![]), &[]),
        &[],
        &["/auto", "/auto/remote"],
        &[],
    );
    assert_record(&rec);
    assert!(calls.is_empty());
    assert!(
        fss(&rec)
            .iter()
            .all(|f| f["capacity_reason"] == json!("unsupported"))
    );
}

// from tests/test_storage_linux.py: Collector.test_overmount_order_uses_kernel_identity_not_largest_id_or_last_row
#[test]
fn overmount_order_uses_kernel_identity_not_largest_id_or_last_row() {
    let top = mount(12, "/data", "8:2", "xfs", false);
    let hidden = mount(99, "/data", "8:3", "ext4", false);
    for rows in [
        vec![top.clone(), hidden.clone()],
        vec![hidden.clone(), top.clone()],
    ] {
        let reply = (Some(reading(&top, None, None)), None);
        let (rec, _) = collect_fixture(
            &discovery(Some(rows), Some(vec![]), &[]),
            &[("/data", reply)],
            &[],
            &[],
        );
        assert_record(&rec);
        assert_eq!(fss(&rec).len(), 1);
        assert_eq!(fss(&rec)[0]["fs_type"], json!("xfs"));
    }
}

// from tests/test_storage_linux.py: Collector.test_hidden_child_does_not_read_covering_filesystem_capacity
#[test]
fn hidden_child_does_not_read_covering_filesystem_capacity() {
    let (r, hidden) = (root(), mount(11, "/hidden", "8:2", "ext4", false));
    let reply = (Some(reading(&r, None, None)), None);
    let (rec, _) = collect_fixture(
        &discovery(Some(vec![r, hidden]), None, &[]),
        &[("/hidden", reply)],
        &[],
        &[],
    );
    assert_record(&rec);
    assert_eq!(fss(&rec)[0]["mounts"], json!(["/"]));
}

// from tests/test_storage_linux.py: Collector.test_changed_or_recycled_mount_identity_is_not_accepted
#[test]
fn changed_or_recycled_mount_identity_is_not_accepted() {
    for reply in [
        reading(&mount(900, "/", "8:1", "ext4", false), None, None),
        reading(&mount(10, "/", "8:9", "ext4", false), None, None),
    ] {
        let (rec, _) = collect_fixture(
            &discovery(None, None, &[]),
            &[("/", (Some(reply), None))],
            &[],
            &[],
        );
        assert_record(&rec);
        assert_eq!(rec["state"], json!("PARTIAL"));
        assert_eq!(rec["filesystems"], json!([]));
    }
}

// from tests/test_storage_linux.py: Collector.test_capacity_errors_keep_metadata_without_zero_or_stale_values
#[test]
fn capacity_errors_keep_metadata_without_zero_or_stale_values() {
    for reason in ["permission_denied", "read_failed", "invalid_data"] {
        let reply = (Some(reading(&root(), Some(cap_none()), Some(reason))), None);
        let (rec, _) = collect_fixture(&discovery(None, None, &[]), &[("/", reply)], &[], &[]);
        assert_record(&rec);
        assert_eq!(fss(&rec)[0]["capacity"], cap_none());
        assert_eq!(fss(&rec)[0]["capacity_reason"], json!(reason));
    }
    let (rec, _) = collect_fixture(
        &discovery(None, None, &[]),
        &[("/", (None, Some("timeout".to_owned())))],
        &[],
        &[],
    );
    assert_record(&rec);
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("PARTIAL"), &json!("timeout"))
    );
    assert_eq!(fss(&rec)[0]["capacity_reason"], json!("timeout"));
}

// from tests/test_storage_linux.py: Collector.test_a_later_alias_can_supply_capacity_after_an_unreadable_alias
#[test]
fn a_later_alias_can_supply_capacity_after_an_unreadable_alias() {
    let rows = vec![root(), mount(11, "/data", "8:1", "ext4", false)];
    let reply = (
        Some(reading(
            &rows[0],
            Some(cap_none()),
            Some("permission_denied"),
        )),
        None,
    );
    let (rec, _) = collect_fixture(&discovery(Some(rows), None, &[]), &[("/", reply)], &[], &[]);
    assert_record(&rec);
    assert_eq!(fss(&rec)[0]["capacity_reason"], Value::Null);
}

// from tests/test_storage_linux.py: Collector.test_limits_and_deadline_preserve_partial_unknown_records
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
    let (rec, _) = collect_fixture(&discovery(Some(rows), Some(vec![]), &[]), &[], &[], &[]);
    assert_record(&rec);
    assert_eq!(fss(&rec).len(), 128);
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("PARTIAL"), &json!("truncated"))
    );
    let rows: Vec<Value> = (0..33)
        .map(|i| mount(i + 10, &format!("/data/{i}"), "8:1", "ext4", false))
        .collect();
    let (rec, _) = collect_fixture(&discovery(Some(rows), None, &[]), &[], &[], &[]);
    assert_record(&rec);
    assert_eq!(fss(&rec)[0]["mounts"].as_array().unwrap().len(), 32);
    assert_eq!(rec["reason"], json!("truncated"));
    // the clock reads 0 at the start and 10 at the first probe: the deadline (5 s) has passed
    let data = discovery(None, None, &[]);
    let mut work = |_m: &str, _p: &Value, _t: f64| -> Reply { (Some(data.clone()), None) };
    let mut ticks = [0.0, 10.0].into_iter();
    let mut clock = move || ticks.next().unwrap_or(10.0);
    let rec = api::collect_with(
        "test-machine",
        &json!([]),
        &json!([]),
        &json!(5.0),
        "linux",
        &mut work,
        Some(&mut clock),
    )
    .unwrap();
    assert_record(&rec);
    assert_eq!(fss(&rec)[0]["capacity_reason"], json!("timeout"));
}

// from tests/test_storage_linux.py: Collector.test_bad_arguments_and_unsupported_platform_do_not_spawn
// (timeout inf, nan and 10**1000 cannot be JSON values; True is not an f64: NOT-PORTED.md)
#[test]
fn bad_arguments_and_unsupported_platform_do_not_spawn() {
    let mut work = |_m: &str, _p: &Value, _t: f64| -> Reply { panic!("worker started") };
    for (include, exclude, timeout) in [
        (json!(["relative"]), json!([]), json!(5.0)),
        (json!([]), json!(["/a/../b"]), json!(5.0)),
        (json!([]), json!([]), json!(0)),
        (json!([]), json!([]), json!(31)),
    ] {
        assert!(
            api::collect_with(
                "test-machine",
                &include,
                &exclude,
                &timeout,
                "linux",
                &mut work,
                None
            )
            .is_err(),
            "{include} {exclude} {timeout}"
        );
    }
    let rec = api::collect_with(
        "test-machine",
        &json!([]),
        &json!([]),
        &json!(5.0),
        "darwin",
        &mut work,
        None,
    )
    .unwrap();
    assert_record(&rec);
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("UNKNOWN"), &json!("unsupported"))
    );
}

// from tests/test_storage_linux.py: Collector.test_discovery_failure_is_not_a_successful_empty_inventory
#[test]
fn discovery_failure_is_not_a_successful_empty_inventory() {
    for reason in api::reasons() {
        let mut work = |_m: &str, _p: &Value, _t: f64| -> Reply { (None, Some(reason.to_owned())) };
        let rec = api::collect_with(
            "test-machine",
            &json!([]),
            &json!([]),
            &json!(5.0),
            "linux",
            &mut work,
            None,
        )
        .unwrap();
        assert_record(&rec);
        assert_eq!(
            (&rec["state"], &rec["reason"]),
            (&json!("UNKNOWN"), &json!(reason))
        );
    }
    for value in [
        json!({}),
        json!({"mounts": []}),
        discovery(None, None, &[("boot", Value::Null)]),
        discovery(None, None, &[("reason", json!("unexpected"))]),
    ] {
        let mut work = |_m: &str, _p: &Value, _t: f64| -> Reply { (Some(value.clone()), None) };
        let rec = api::collect_with(
            "test-machine",
            &json!([]),
            &json!([]),
            &json!(5.0),
            "linux",
            &mut work,
            None,
        )
        .unwrap();
        assert_record(&rec);
        assert_eq!(rec["state"], json!("UNKNOWN"), "{value}");
    }
}

// ------------------------------------------------------------------------------------------------ DiskMetadata

/// `DiskMetadata.fixture_disk(dev, name, props="", size="20", **attrs)` under `<root>/sys` and `<root>/udev`.
fn fixture_disk(
    root: &TempDir,
    dev: &str,
    name: &str,
    props: &str,
    size: Option<&str>,
    attrs: &[(&str, &str)],
) {
    root.write(&format!("sys/{dev}/uevent"), format!("DEVNAME={name}\n"))
        .unwrap();
    if let Some(size) = size {
        root.write(&format!("sys/{dev}/size"), size).unwrap();
    }
    for (k, v) in attrs {
        root.write(&format!("sys/{dev}/{k}"), v).unwrap();
    }
    root.write(&format!("udev/b{dev}"), props).unwrap();
}

fn scan(root: &TempDir) -> (Vec<Value>, Option<String>) {
    api::disks(
        BOOT,
        "mnt:[10]",
        &root.path().join("sys"),
        &root.path().join("udev"),
    )
    .unwrap()
}

// from tests/test_storage_linux.py: DiskMetadata.test_device_sizes_use_512_byte_sectors_and_stable_wwns
#[test]
fn device_sizes_use_512_byte_sectors_and_stable_wwns() {
    let root = TempDir::new().unwrap();
    fixture_disk(&root, "8:0", "test-a", "E:ID_WWN=0xaaa\n", Some("20"), &[]);
    fixture_disk(
        &root,
        "8:1",
        "test-a1",
        &format!("E:ID_WWN=0xaaa\nE:ID_PART_ENTRY_UUID={FSUUID}\n"),
        Some("20"),
        &[("partition", "1"), ("start", "2048")],
    );
    let (rows, reason) = scan(&root);
    assert_eq!(reason, None);
    assert_eq!(rows[0]["size_bytes"], json!(10240));
    assert_eq!(
        rows[0]["id"],
        json!(api::storage_id("device", "wwn", "0xaaa"))
    );
    assert_eq!(
        rows[1]["id"],
        json!(api::storage_id("device", "uuid", FSUUID))
    );
}

// from tests/test_storage_linux.py: DiskMetadata.test_wwn_partitions_and_clones_do_not_alias
#[test]
fn wwn_partitions_and_clones_do_not_alias() {
    let root = TempDir::new().unwrap();
    fixture_disk(&root, "8:0", "test-a", "E:ID_WWN=0xaaa\n", Some("20"), &[]);
    fixture_disk(&root, "8:1", "test-b", "E:ID_WWN=0xaaa\n", Some("20"), &[]);
    let (rows, _) = scan(&root);
    assert_eq!(
        rows.iter()
            .map(|r| r["id"].to_string())
            .collect::<BTreeSet<_>>()
            .len(),
        2
    );
    assert!(
        rows.iter()
            .all(|r| r["id"].as_str().unwrap().contains(":session:"))
    );
    for (dev, start) in [("8:2", "2048"), ("8:3", "4096")] {
        fixture_disk(
            &root,
            dev,
            &format!("part-{start}"),
            "E:ID_WWN=0xaaa\n",
            Some("20"),
            &[("partition", "1"), ("start", start)],
        );
    }
    let (rows, _) = scan(&root);
    assert_eq!(
        rows.iter()
            .map(|r| r["id"].to_string())
            .collect::<BTreeSet<_>>()
            .len(),
        4
    );
}

// from tests/test_storage_linux.py: DiskMetadata.test_absent_udev_falls_back_to_session_and_missing_size_stays_unknown
#[test]
fn absent_udev_falls_back_to_session_and_missing_size_stays_unknown() {
    let root = TempDir::new().unwrap();
    fixture_disk(&root, "8:0", "test-a", "", None, &[("diskseq", "99")]);
    let (rows, reason) = scan(&root);
    assert_eq!(reason.as_deref(), Some("read_failed"));
    assert_eq!(rows[0]["size_bytes"], Value::Null);
    assert!(rows[0]["id"].as_str().unwrap().contains(":session:"));
    assert_eq!(rows[0]["diskseq"], json!("99"));
}

// from tests/test_storage_linux.py: DiskMetadata.test_scan_limits_and_unsafe_device_names
// (Python patches SYS_ENTRIES to 1; here the real limit 1024 is crossed with 1025 entries)
#[test]
fn scan_limits_and_unsafe_device_names() {
    let root = TempDir::new().unwrap();
    fixture_disk(&root, "8:0", "test-a", "", Some("20"), &[]);
    fixture_disk(&root, "8:1", "../bad", "", Some("20"), &[]);
    let (rows, reason) = scan(&root);
    assert_eq!((rows.len(), reason.as_deref()), (1, Some("invalid_data")));
    for minor in 2..=api::SYS_ENTRIES {
        root.mkdir(&format!("sys/9:{minor}")).unwrap();
    }
    let (rows, reason) = scan(&root);
    assert_eq!(reason.as_deref(), Some("truncated"));
    assert!(rows.len() <= 1);
}

// from tests/test_storage_linux.py: DiskMetadata.test_metadata_reads_refuse_symlinks_and_oversized_files
#[test]
fn metadata_reads_refuse_symlinks_and_oversized_files() {
    let root = TempDir::new().unwrap();
    let large = root.write("large", "12345").unwrap();
    assert_eq!(api::read(&large, 4), Err("cut".to_owned()));
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&large, &link).unwrap();
    assert_eq!(api::read(&link, 16384), Err("os".to_owned()));
}

// ------------------------------------------------------------------------------------------------ Workers

// from tests/test_storage_linux.py: Workers.test_worker_output_errors_are_bounded_and_never_echoed
#[test]
fn worker_output_errors_are_bounded_and_never_echoed() {
    let deep = format!("{}0{}", "[".repeat(20), "]".repeat(20));
    for raw in [
        &b"not-json"[..],
        b"{\"x\":NaN}",
        b"{\"x\":1,\"x\":2}",
        deep.as_bytes(),
    ] {
        assert_eq!(
            api::work_from("--discover", Some(0), raw, None),
            (None, Some("invalid_data".to_owned())),
            "{raw:?}"
        );
    }
    for (error, expected) in [
        ("read command timed out", "timeout"),
        ("read command exceeded 10 bytes", "truncated"),
        ("read command output unavailable", "read_failed"),
    ] {
        assert_eq!(
            api::work_from("--discover", None, b"PRIVATE_ERROR", Some(error)),
            (None, Some(expected.to_owned()))
        );
    }
}

// from tests/test_storage_linux.py: Collector.test_probe_device_uses_the_mountinfo_row_and_rejects_a_vanished_mount
// (Python also patches `os.fstat` with another st_dev: the Rust probe never calls fstat, the device comes from
// mountinfo only)
#[test]
fn probe_device_uses_the_mountinfo_row_and_rejects_a_vanished_mount() {
    let fdinfo = "pos:\t0\nflags:\t010000000\nmnt_id:\t10\n";
    let vfs = [4096, 100, 30, 20];
    let mut files = [
        ("/proc/self/fdinfo/7", fdinfo),
        (
            "/proc/self/mountinfo",
            "10 1 0:31 / / rw - btrfs /dev/test rw\n",
        ),
    ];
    let result = api::probe_with_files(&files, vfs, "/", &[10]).unwrap();
    assert_eq!(
        (&result["mount_id"], &result["dev"], &result["reason"]),
        (&json!(10), &json!("0:31"), &Value::Null)
    );
    assert_eq!(result["capacity"], api::capacity(409_600, 122_880, 81_920));
    files[1].1 = "11 1 0:31 / / rw - btrfs /dev/test rw\n";
    let result = api::probe_with_files(&files, vfs, "/", &[10]).unwrap();
    assert_eq!(
        (&result["mount_id"], &result["dev"], &result["reason"]),
        (&Value::Null, &Value::Null, &json!("read_failed"))
    );
    assert_eq!(result["capacity"], cap_none());
}

// ------------------------------------------------------------------------------------------------ Native (Linux)

// from tests/test_storage_linux.py: Native.test_real_root_capacity_matches_native_statvfs (ranges, not exact values)
#[cfg(target_os = "linux")]
#[test]
fn real_root_capacity_is_sane() {
    let mid = api::root_mount_id();
    let result = api::probe("/", &[mid]);
    assert_eq!(result["reason"], Value::Null);
    assert_eq!(result["mount_id"], json!(mid));
    let c = &result["capacity"];
    assert!(c["total_bytes"].as_u64().unwrap() > 0);
    assert!(c["free_bytes"].as_u64() >= c["available_bytes"].as_u64());
}

// from tests/test_storage_linux.py: Native.test_unselected_mount_is_identified_without_a_capacity_syscall
#[cfg(target_os = "linux")]
#[test]
fn unselected_mount_is_identified_without_capacity() {
    let result = api::probe("/", &[]);
    assert_eq!(result["reason"], json!("unsupported"));
    assert_eq!(result["capacity"], cap_none());
}

// from tests/test_storage_linux.py: Native.test_real_collector_returns_a_valid_fresh_observation
#[cfg(target_os = "linux")]
#[test]
fn real_collector_returns_a_valid_fresh_observation() {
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
            .any(|fs| fs["mounts"].as_array().unwrap().contains(&json!("/")))
    );
}

// from tests/test_storage_linux.py: Native.test_device_comes_from_mountinfo_not_a_btrfs_style_subvolume_st_dev
// (Python patches `os.fstat` to give another st_dev; the Rust probe never calls fstat, so the real probe must
// give the mountinfo device)
#[cfg(target_os = "linux")]
#[test]
fn device_comes_from_mountinfo_not_st_dev() {
    let mid = api::root_mount_id();
    let expected = api::mountinfo_dev(mid);
    let (major, minor) = expected.split_once(':').unwrap();
    assert!(
        major.parse::<u64>().is_ok() && minor.parse::<u64>().is_ok(),
        "{expected}"
    );
    let result = api::probe("/", &[mid]);
    assert_eq!(
        (&result["mount_id"], &result["dev"], &result["reason"]),
        (&json!(mid), &json!(expected), &Value::Null)
    );
}

// from tests/test_storage_linux.py: Native.test_mount_change_during_probe_discards_capacity
#[cfg(target_os = "linux")]
#[test]
fn mount_change_during_probe_discards_capacity() {
    let mid = api::root_mount_id();
    let result = api::probe_with_mount_ids("/", &[mid], &[mid, mid + 1]);
    assert_eq!(result["mount_id"], Value::Null);
    assert_eq!(result["capacity"], cap_none());
}
