// SPDX-License-Identifier: Apache-2.0
//! The coder's tests of the macOS I/O sampler and the two-sample collector, after the `Mac` and `Collection`
//! classes of tests/test_storage_io.py.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used
)] // test code

use std::path::PathBuf;
use std::time::Instant;

use mm_storage::num::Num;
use mm_storage_collect::io_collect::{self, IoEnv};
use mm_storage_collect::run::Bounded;
use mm_storage_collect::{Fail, common, io_darwin, model};
use serde_json::{Value, json};

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

fn counters(v: [u64; 4]) -> Value {
    model::counters(v.map(Some))
}

fn row(tick: u64) -> Value {
    json!({"key": "8:0", "generation": "1", "name": "/dev/sda", "scope": "whole_device",
           "time": 1000.0 + tick as f64 / 1e9, "monotonic_ns": tick, "counters": counters([1000, 2000, 10, 20]),
           "reason": null})
}

fn snapshot(rows: Vec<Value>) -> Value {
    json!({"boot": BOOT, "domain": "fixture-v1", "time": 1100, "monotonic_ns": 100_000_000_000u64, "state": "OK",
           "reason": null, "devices": rows})
}

fn driver(entry: u64, name: &str, stats: Option<Value>) -> Value {
    let stats = stats.unwrap_or_else(|| {
        json!({"Bytes (Read)": 1000, "Bytes (Write)": 2000, "Operations (Read)": 10, "Operations (Write)": 20})
    });
    json!({"IORegistryEntryID": entry, "IOObjectClass": "IOBlockStorageDriver", "Statistics": stats,
           "Serial Number": "PRIVATE_SECRET", "IORegistryEntryChildren": [
               {"IORegistryEntryID": entry.saturating_add(1), "IOObjectClass": "IOMedia", "Whole": true, "BSD Name": name,
                "VolumeName": "PRIVATE_LABEL",
                "IORegistryEntryChildren": [{"Whole": false, "BSD Name": format!("{name}s1")}]}]})
}

// ---------------------------------------------------------------- Mac

#[test]
fn driver_counters_map_once_to_whole_media_not_apfs_partitions() {
    let result = io_darwin::parse_ioreg(&json!([driver(100, "disk0", None)])).unwrap();
    let devices = result["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(
        (&devices[0]["name"], &devices[0]["scope"]),
        (&json!("/dev/disk0"), &json!("whole_device"))
    );
    assert_eq!(devices[0]["counters"], counters([1000, 2000, 10, 20]));
    assert!(!result.to_string().contains("PRIVATE"));
    assert!(!result.to_string().contains("disk0s1"));
}

#[test]
fn ambiguous_media_preserves_driver_scope_without_guessing_disk() {
    let mut d = driver(100, "disk0", None);
    d["IORegistryEntryChildren"]
        .as_array_mut()
        .unwrap()
        .push(json!({"IORegistryEntryID": 999, "Whole": true,
                                                                       "BSD Name": "disk2"}));
    let r = &io_darwin::parse_ioreg(&json!([d])).unwrap()["devices"][0];
    assert_eq!(
        (&r["name"], &r["scope"]),
        (&json!("IOBlockStorageDriver"), &json!("driver"))
    );
}

#[test]
fn media_replacement_on_same_driver_changes_counter_identity() {
    let a = driver(100, "disk0", None);
    let mut b = driver(100, "disk0", None);
    b["IORegistryEntryChildren"][0]["IORegistryEntryID"] = json!(201);
    let first = io_darwin::parse_ioreg(&json!([a])).unwrap()["devices"][0].clone();
    let second = io_darwin::parse_ioreg(&json!([b])).unwrap()["devices"][0].clone();
    assert_ne!(first["generation"], second["generation"]);
    assert_eq!(first["name"], second["name"]);
}

#[test]
fn missing_and_invalid_counters_are_unknown_not_zero() {
    for (stats, reason) in [
        (json!({}), "unsupported"),
        (json!({"Bytes (Read)": -1}), "invalid_data"),
        (json!({"Bytes (Read)": true}), "invalid_data"),
    ] {
        let r =
            io_darwin::parse_ioreg(&json!([driver(100, "disk0", Some(stats))])).unwrap()["devices"]
                [0]
            .clone();
        assert_eq!(r["reason"], reason);
        assert!(
            r["counters"]
                .as_object()
                .unwrap()
                .values()
                .all(Value::is_null)
        );
    }
}

#[test]
fn duplicate_registry_identity_is_omitted_entirely() {
    let result = io_darwin::parse_ioreg(&json!([
        driver(100, "disk0", None),
        driver(100, "disk0", None)
    ]))
    .unwrap();
    assert_eq!(result, json!({"devices": [], "reason": "invalid_data"}));
}

#[test]
fn record_tree_and_registry_limits() {
    let doc = json!([driver(100, "disk0", None), driver(200, "disk1", None)]);
    let result =
        io_darwin::parse_ioreg_with(&doc, 1, mm_storage_collect::darwin::NODES_MAX).unwrap();
    assert_eq!(
        (
            result["devices"].as_array().unwrap().len(),
            &result["reason"]
        ),
        (1, &json!("truncated"))
    );
    assert!(io_darwin::parse_ioreg_with(&json!([driver(100, "disk0", None)]), 128, 1).is_err());
}

#[test]
fn fixed_query_bounds_children_to_driver_and_media_levels() {
    assert_eq!(
        io_darwin::IOREG,
        [
            "/usr/sbin/ioreg",
            "-a",
            "-l",
            "-r",
            "-c",
            "IOBlockStorageDriver",
            "-d",
            "2"
        ]
    );
}

const PLIST: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><array><dict>\
<key>IORegistryEntryID</key><integer>100</integer>\
<key>IOObjectClass</key><string>IOBlockStorageDriver</string>\
<key>Statistics</key><dict><key>Bytes (Read)</key><integer>1000</integer>\
<key>Bytes (Write)</key><integer>2000</integer><key>Operations (Read)</key><integer>10</integer>\
<key>Operations (Write)</key><integer>20</integer></dict>\
<key>IORegistryEntryChildren</key><array><dict><key>IORegistryEntryID</key><integer>101</integer>\
<key>Whole</key><true/><key>BSD Name</key><string>disk0</string></dict></array>\
</dict></array></plist>\n";

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("mm-c6-iocollect-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn script(&self, name: &str, body: &str) -> String {
        let p = self.0.join(name);
        std::fs::write(&p, body).unwrap();
        p.to_str().unwrap().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn registry_child_has_a_byte_bound_and_a_status_check() {
    let d = Dir::new("registry");
    let ok = d.script("ok.sh", &format!("cat <<'X'\n{PLIST}X\n"));
    let doc = io_darwin::registry_with(&["/bin/sh", &ok]).unwrap();
    assert_eq!(doc[0]["IORegistryEntryID"], 100);
    assert_eq!(
        io_darwin::parse_ioreg(&doc).unwrap()["devices"][0]["name"],
        "/dev/disk0"
    );
    let failed = d.script("fail.sh", &format!("cat <<'X'\n{PLIST}X\nexit 1\n"));
    assert_eq!(
        io_darwin::registry_with(&["/bin/sh", &failed])
            .unwrap_err()
            .reason(),
        "read_failed"
    );
    let big = d.script("big.sh", "head -c 3000000 /dev/zero\nexec sleep 30\n");
    let started = Instant::now();
    assert!(matches!(
        io_darwin::registry_with(&["/bin/sh", &big]),
        Err(Fail::Cut(_))
    ));
    assert!(started.elapsed().as_secs_f64() < 10.0);
    assert!(io_darwin::registry_with(&["/nonexistent/ioreg"]).is_err());
}

#[test]
fn registry_child_gets_the_environment_overrides() {
    // R5 B5: a present override reaches the child; a name that was never set stays absent.
    mm_base::paths::set_env("MM_C6_TEST_OVERRIDE", "from-override");
    let d = Dir::new("env");
    let script = d.script(
        "env.sh",
        "printf '%s' '<?xml version=\"1.0\"?><plist version=\"1.0\"><array><string>'\n\
         printf '%s' \"$MM_C6_TEST_OVERRIDE\"\n\
         printf '%s' '</string><string>'\n\
         printf '%s' \"${MM_C6_TEST_NEVER_SET-absent}\"\n\
         printf '%s\\n' '</string></array></plist>'\n",
    );
    let doc = io_darwin::registry_with(&["/bin/sh", &script]).unwrap();
    assert_eq!(doc, json!(["from-override", "absent"]));
}

#[test]
fn sample_stamps_each_row_and_keeps_the_registry_reason() {
    let mut boot = || Ok(BOOT.to_string());
    let mut reg = || {
        Ok(json!([
            driver(100, "disk0", None),
            driver(100, "disk0", None),
            driver(300, "disk3", None)
        ]))
    };
    let doc = io_darwin::sample_with(&mut boot, &mut reg).unwrap();
    assert_eq!(
        (&doc["domain"], &doc["state"], &doc["reason"]),
        (
            &json!("darwin-iokit-v1"),
            &json!("PARTIAL"),
            &json!("invalid_data")
        )
    );
    let devices = doc["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    assert!(devices[0]["monotonic_ns"].is_u64() && devices[0]["time"].is_f64());
    assert!(mm_storage::io::snapshot_valid(&doc), "{doc}");
    let mut broken = || Err(Fail::Cut("registry output limit"));
    assert_eq!(
        io_darwin::sample_with(&mut boot, &mut broken)
            .unwrap_err()
            .reason(),
        "truncated"
    );
}

// ---------------------------------------------------------------- Collection

struct Fake {
    platform: &'static str,
    snapshots: Vec<(Option<Value>, Option<&'static str>)>,
    slept: Vec<f64>,
    reads: usize,
}

impl Fake {
    fn new(snapshots: Vec<(Option<Value>, Option<&'static str>)>) -> Fake {
        Fake {
            platform: "linux",
            snapshots,
            slept: Vec::new(),
            reads: 0,
        }
    }
}

impl IoEnv for Fake {
    fn platform(&self) -> &str {
        self.platform
    }
    fn time(&mut self) -> f64 {
        1100.0
    }
    fn sleep(&mut self, seconds: f64) {
        self.slept.push(seconds);
    }
    fn snapshot(&mut self) -> (Option<Value>, Option<&'static str>) {
        self.reads = self.reads.saturating_add(1);
        self.snapshots.remove(0)
    }
}

#[test]
fn two_samples_wait_requested_interval_but_use_measured_elapsed() {
    let mut fake = Fake::new(vec![
        (Some(snapshot(vec![row(1_000_000_000)])), None),
        (Some(snapshot(vec![row(3_000_000_000)])), None),
    ]);
    let result = io_collect::collect_with(&mut fake, "test-machine", Num::Float(0.5)).unwrap();
    assert_eq!(fake.slept, [0.5]);
    assert_eq!(result["devices"][0]["interval_s"], json!(2.0));
}

#[test]
fn first_failure_can_recover_but_second_failure_is_unknown_without_old_data() {
    let mut fake = Fake::new(vec![
        (None, Some("timeout")),
        (Some(snapshot(vec![row(1_000_000_000)])), None),
    ]);
    let result = io_collect::collect_with(&mut fake, "test-machine", Num::Float(1.0)).unwrap();
    assert_eq!(result["state"], "PARTIAL");
    let mut fake = Fake::new(vec![
        (Some(snapshot(vec![row(1_000_000_000)])), None),
        (None, Some("timeout")),
    ]);
    let result = io_collect::collect_with(&mut fake, "test-machine", Num::Float(1.0)).unwrap();
    assert_eq!(
        (&result["state"], &result["devices"], &result["removed_ids"]),
        (&json!("UNKNOWN"), &json!([]), &json!([]))
    );
    assert!(mm_storage::io::valid(&result));
}

#[test]
fn argument_and_actual_platform_checks_happen_before_work_or_sleep() {
    let mut fake = Fake::new(Vec::new());
    for interval in [
        Num::Int(-1),
        Num::Int(0),
        Num::Float(0.01),
        Num::Int(31),
        Num::Float(f64::NAN),
        Num::Float(f64::INFINITY),
        Num::Int(10_i128.pow(30)),
    ] {
        assert!(io_collect::collect_with(&mut fake, "test-machine", interval).is_err());
    }
    assert!(io_collect::collect_with(&mut fake, "bad\nmachine", Num::Float(1.0)).is_err());
    fake.platform = "other";
    let result = io_collect::collect_with(&mut fake, "test-machine", Num::Float(1.0)).unwrap();
    assert_eq!(result["reason"], "unsupported");
    assert_eq!((fake.reads, fake.slept.len()), (0, 0));
}

#[test]
fn worker_invalid_json_schema_and_failures_never_echo_raw_output() {
    let deep = format!("{}0{}", "[".repeat(20), "]".repeat(20));
    for raw in [
        &b"not-json"[..],
        b"{\"x\":NaN}",
        b"{\"x\":1,\"x\":2}",
        b"{\"schema_version\":2}",
        deep.as_bytes(),
    ] {
        let run = Bounded {
            rc: Some(0),
            out: raw.to_vec(),
            error: None,
        };
        assert_eq!(io_collect::interpret(&run), (None, Some("invalid_data")));
    }
    for (error, reason) in [
        ("read command timed out", "timeout"),
        ("read command exceeded 2 bytes", "truncated"),
    ] {
        let run = Bounded {
            rc: None,
            out: b"PRIVATE_SECRET".to_vec(),
            error: Some(error.into()),
        };
        assert_eq!(io_collect::interpret(&run), (None, Some(reason)));
    }
    let run = Bounded {
        rc: Some(0),
        out: b"{\"error\":\"unsupported\"}".to_vec(),
        error: None,
    };
    assert_eq!(io_collect::interpret(&run), (None, Some("unsupported")));
}

#[test]
fn real_stuck_worker_times_out_and_next_sample_can_recover() {
    let d = Dir::new("stuck");
    let stuck = d.script("stuck.sh", "sleep 30\n");
    let started = Instant::now();
    let run = common::run_worker(
        &["/bin/sh".into(), stuck],
        "--sample",
        None,
        0.1,
        io_collect::WORK_BYTES,
    );
    assert_eq!(io_collect::interpret(&run), (None, Some("timeout")));
    assert!(started.elapsed().as_secs_f64() < 3.0);
    let good = d.script(
        "good.sh",
        &format!("printf '%s\\n' '{}'\n", snapshot(vec![row(1_000_000_000)])),
    );
    let run = common::run_worker(
        &["/bin/sh".into(), good],
        "--sample",
        None,
        1.0,
        io_collect::WORK_BYTES,
    );
    let (doc, error) = io_collect::interpret(&run);
    assert_eq!(error, None);
    assert!(mm_storage::io::snapshot_valid(&doc.unwrap()));
}

#[test]
fn worker_entries_by_module() {
    use mm_storage_collect::collect::worker_main;
    assert_eq!(worker_main("nope", &[]), None);
    assert_eq!(worker_main("io", &["--bogus".to_string()]), Some((2, None)));
    assert_eq!(worker_main("linux", &["--bogus".to_string()]).unwrap().0, 2);
    assert_eq!(
        worker_main("darwin", &["--bogus".to_string()]).unwrap().0,
        2
    );
}

// ---------------------------------------------------------------- Native (read-only, this Mac)

#[cfg(target_os = "macos")]
struct Native;

#[cfg(target_os = "macos")]
impl IoEnv for Native {
    fn platform(&self) -> &str {
        "darwin"
    }
    fn time(&mut self) -> f64 {
        common::wall_time()
    }
    fn sleep(&mut self, seconds: f64) {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    }
    fn snapshot(&mut self) -> (Option<Value>, Option<&'static str>) {
        // the worker's own steps, in this process
        let (code, line) = io_collect::worker_main(&["--sample".to_string()]);
        assert_eq!(code, 0);
        io_collect::interpret(&Bounded {
            rc: Some(0),
            out: line.unwrap().into_bytes(),
            error: None,
        })
    }
}

#[cfg(target_os = "macos")]
#[test]
fn real_registry_counters_identity_and_two_sample_rates() {
    let doc = io_darwin::sample().unwrap();
    assert!(mm_storage::io::snapshot_valid(&doc), "{doc}");
    let devices = doc["devices"].as_array().unwrap();
    assert!(!devices.is_empty(), "no IOBlockStorageDriver entries");
    assert!(devices.iter().any(|d| d["reason"].is_null()), "{doc}");
    assert!(
        devices.iter().any(|d| d["scope"] == "whole_device"
            && d["name"].as_str().unwrap().starts_with("/dev/disk")),
        "{doc}"
    );
    let rec = io_collect::collect_with(&mut Native, "test-machine", Num::Float(0.1)).unwrap();
    assert!(mm_storage::io::valid(&rec), "{rec}");
    assert!(
        rec["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["rate_reason"].is_null()),
        "{rec}"
    );
    for d in rec["devices"].as_array().unwrap() {
        for v in d["rates"].as_object().unwrap().values() {
            assert!(v.is_null() || v.as_f64().unwrap() >= 0.0);
        }
    }
}
