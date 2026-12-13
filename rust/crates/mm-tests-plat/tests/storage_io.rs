// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_storage_io.py: the pure I/O model (core/mmstorage_io.py, crate mm-storage, C4) and the
//! collectors (core/mmstorage_io_linux.py, core/mmstorage_io_darwin.py, core/mmstorage_io_collect.py, crate
//! mm-storage-collect, C6). Tests that patch Python internals or run the CLI are in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_plat::{TempDir, assert_py_eq};
use serde_json::{Value, json};

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
const MAX: u64 = u64::MAX;

/// The adapter: the only place that names the mm-storage / mm-storage-collect API. Unwired functions panic.
mod api {
    use mm_storage::io;
    use mm_storage::num::Num;
    use mm_storage_collect::io_collect::IoEnv;
    use mm_tests_plat::{TempDir, fail_text, reason_static};
    use serde_json::{Value, json};
    use std::path::Path;

    /// `mmstorage_io.counters(read_bytes, write_bytes, read_ops, write_ops)` with any JSON values (null = None).
    pub fn counters(values: [&Value; 4]) -> Result<Value, String> {
        let [r, w, ro, wo] = values;
        let doc = json!({"read_bytes": r, "write_bytes": w, "read_ops": ro, "write_ops": wo});
        io::Counters::from_value(&doc)
            .map(|c| c.to_value())
            .ok_or_else(|| "invalid I/O counters".to_owned())
    }
    /// `mmstorage_io.rates(before, after, elapsed_s)`; Err = ValueError.
    pub fn rates(before: &Value, after: &Value, elapsed: &Value) -> Result<Value, String> {
        io::rates_value(before, after, elapsed)
            .map(|r| r.to_value())
            .map_err(|e| e.to_string())
    }
    /// `mmstorage_io.observation(machine_id, before, after, requested_interval_s, baseline_error)`; a whole
    /// `requested` is a Python int, as the tests pass it.
    pub fn observation(
        machine: &str,
        before: &Value,
        after: &Value,
        requested: f64,
        baseline_error: Option<&str>,
    ) -> Result<Value, String> {
        let requested = if requested.fract() == 0.0 {
            Num::Int(requested as i128)
        } else {
            Num::Float(requested)
        };
        let before = (!before.is_null()).then_some(before);
        io::observation(machine, before, after, requested, baseline_error)
            .map_err(|e| e.to_string())
    }
    pub fn valid(record: &Value) -> bool {
        io::valid(record)
    }
    pub fn snapshot_valid(doc: &Value) -> bool {
        io::snapshot_valid(doc)
    }
    /// `mmstorage_io.RATE_KEYS`.
    pub const RATE_KEYS: [&str; 4] = [
        "read_bytes_per_s",
        "write_bytes_per_s",
        "read_ops_per_s",
        "write_ops_per_s",
    ];

    /// `mmstorage_io_linux.parse_stat(text)`.
    pub fn linux_parse_stat(text: &str) -> Result<Value, String> {
        mm_storage_collect::io_linux::parse_stat(text).map_err(|e| fail_text(&e))
    }
    /// `mmstorage_io_linux._row(root, dev)`: Ok(None) for a partition, Err = ValueError/OSError.
    pub fn linux_row(root: &Path, dev: &str) -> Result<Option<Value>, String> {
        mm_storage_collect::io_linux::row(root, dev).map_err(|e| fail_text(&e))
    }
    /// The real read of one sysfs file: Ok(text) or Err(fail_text).
    pub type RealRead<'a> = dyn FnMut() -> Result<String, String> + 'a;
    /// `hook(name, real_read)`: the result that the sampler sees for that file.
    pub type ReadHook<'a> = dyn FnMut(&str, &mut RealRead<'_>) -> Result<String, String> + 'a;
    /// `_row(root, dev)` with the reads going through `hook`: `hook(name, real_read)` gives the read's result
    /// (the Python tests patch `_sequence` and `_read`).
    pub fn linux_row_with(
        root: &Path,
        dev: &str,
        hook: &mut ReadHook<'_>,
    ) -> Result<Option<Value>, String> {
        use mm_storage_collect::io_linux::{HostRead, SysRead};
        struct Hooked<'a, 'b> {
            hook: &'a mut ReadHook<'b>,
            failure: Option<mm_storage_collect::Fail>,
        }
        impl SysRead for Hooked<'_, '_> {
            fn read(
                &mut self,
                dir: std::os::fd::BorrowedFd<'_>,
                name: &str,
                limit: usize,
            ) -> mm_storage_collect::Res<String> {
                let mut failure = None;
                let mut real = || {
                    HostRead.read(dir, name, limit).map_err(|e| {
                        let text = fail_text(&e);
                        failure = Some(e);
                        text
                    })
                };
                let out = (self.hook)(name, &mut real);
                self.failure = failure;
                out.map_err(|_| {
                    self.failure
                        .take()
                        .unwrap_or(mm_storage_collect::Fail::Invalid("hook failure"))
                })
            }
        }
        let mut reader = Hooked {
            hook,
            failure: None,
        };
        mm_storage_collect::io_linux::row_with(&mut reader, root, dev).map_err(|e| fail_text(&e))
    }
    /// `mmstorage_io_linux.sample(sysroot)` with the boot id and mount namespace given (Python patches them).
    /// The Rust sampler reads them under a root folder: the boot id file and the namespace link are written
    /// there, and /sys/dev/block links to `sysroot`.
    pub fn linux_sample(sysroot: &Path, boot: &str, namespace: &str) -> Result<Value, String> {
        let root = TempDir::new().unwrap();
        root.write("proc/sys/kernel/random/boot_id", format!("{boot}\n"))
            .unwrap();
        root.mkdir("proc/self/ns").unwrap();
        std::os::unix::fs::symlink(namespace, root.path().join("proc/self/ns/mnt")).unwrap();
        root.mkdir("sys/dev").unwrap();
        std::os::unix::fs::symlink(sysroot, root.path().join("sys/dev/block")).unwrap();
        mm_storage_collect::io_linux::sample_with(
            &mut mm_storage_collect::io_linux::HostRead,
            &mm_storage_collect::linux::Root(root.path().to_path_buf()),
            mm_storage::model::RECORDS_MAX,
        )
        .map_err(|e| fail_text(&e))
    }

    /// `mmstorage_io_darwin.parse_ioreg(doc)`; Err = ValueError.
    pub fn mac_parse_ioreg(doc: &Value) -> Result<Value, String> {
        mm_storage_collect::io_darwin::parse_ioreg(doc).map_err(|e| fail_text(&e))
    }
    /// `mmstorage_io_darwin.STAT_KEYS`.
    pub const STAT_KEYS: [&str; 4] = mm_storage_collect::io_darwin::STAT_KEYS;
    /// `mmstorage_io_darwin.IOREG`.
    pub fn mac_ioreg_argv() -> Vec<String> {
        mm_storage_collect::io_darwin::IOREG
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    }
    /// `mmstorage_darwin._plist(raw, depth_max)` (None: the default depth 12); Err = ValueError (Cut included).
    pub fn mac_plist(raw: &[u8], depth_max: Option<usize>) -> Result<Value, String> {
        mm_storage_collect::darwin::plist(raw, depth_max.unwrap_or(12)).map_err(|e| fail_text(&e))
    }
    /// `mmstorage_io_darwin.REGISTRY_DEPTH`.
    pub const REGISTRY_DEPTH: usize = mm_storage_collect::io_darwin::REGISTRY_DEPTH;
    /// `mmstorage_io_darwin.sample()` on this Mac.
    #[cfg(target_os = "macos")]
    pub fn mac_sample() -> Result<Value, String> {
        mm_storage_collect::io_darwin::sample().map_err(|e| fail_text(&e))
    }

    /// The host of `collect` with `snapshot`, `time.sleep` and `sys.platform` replaced.
    struct FakeIo<'a> {
        platform: &'a str,
        snapshots: std::vec::IntoIter<(Option<Value>, Option<String>)>,
        slept: &'a mut Vec<f64>,
    }
    impl IoEnv for FakeIo<'_> {
        fn platform(&self) -> &str {
            self.platform
        }
        fn time(&mut self) -> f64 {
            mm_storage_collect::common::wall_time()
        }
        fn sleep(&mut self, seconds: f64) {
            self.slept.push(seconds);
        }
        fn snapshot(&mut self) -> (Option<Value>, Option<&'static str>) {
            let (doc, reason) = self.snapshots.next().unwrap();
            (doc, reason.as_deref().map(reason_static))
        }
    }
    /// `mmstorage_io_collect.collect(machine_id, interval_s)` with the two snapshots and the sleep replaced.
    pub fn collect_with(
        machine: &str,
        interval: &Value,
        platform: &str,
        snapshots: Vec<(Option<Value>, Option<String>)>,
        slept: &mut Vec<f64>,
    ) -> Result<Value, String> {
        let mut env = FakeIo {
            platform,
            snapshots: snapshots.into_iter(),
            slept,
        };
        mm_storage_collect::io_collect::collect_with(
            &mut env,
            machine,
            Num::from_value(interval).unwrap(),
        )
        .map_err(|e| fail_text(&e))
    }
    /// `mmstorage_io_collect.snapshot()` given the bounded worker's `(rc, raw, error)`.
    pub fn snapshot_from(
        rc: Option<i32>,
        raw: &[u8],
        error: Option<&str>,
    ) -> (Option<Value>, Option<String>) {
        let run = mm_storage_collect::run::Bounded {
            rc,
            out: raw.to_vec(),
            error: error.map(str::to_owned),
        };
        let (doc, reason) = mm_storage_collect::io_collect::interpret(&run);
        (doc, reason.map(str::to_owned))
    }
    /// `mmstorage_io_collect.collect(machine_id, interval_s)` for real (this test binary is the worker: see
    /// `mm_tests_plat::worker_argv`).
    pub fn collect(machine: &str, interval: f64) -> Result<Value, String> {
        let mut env = mm_storage_collect::io_collect::HostIo {
            worker: mm_tests_plat::worker_argv("io"),
        };
        mm_storage_collect::io_collect::collect_with(&mut env, machine, Num::Float(interval))
            .map_err(|e| fail_text(&e))
    }
}

/// The worker child of `mm_tests_plat::worker_argv` (does nothing in a normal run).
#[test]
fn storage_worker_child() {
    mm_tests_plat::worker_child();
}

fn counters(r: u64, w: u64, ro: u64, wo: u64) -> Value {
    api::counters([&json!(r), &json!(w), &json!(ro), &json!(wo)]).unwrap()
}

fn counters_none() -> Value {
    api::counters([&Value::Null, &Value::Null, &Value::Null, &Value::Null]).unwrap()
}

fn rates_all(values: [f64; 4]) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in api::RATE_KEYS.iter().zip(values) {
        m.insert((*k).to_owned(), json!(v));
    }
    Value::Object(m)
}

fn rates_none() -> Value {
    let mut m = serde_json::Map::new();
    for k in api::RATE_KEYS {
        m.insert(k.to_owned(), Value::Null);
    }
    Value::Object(m)
}

/// `row(key='8:0', generation='1', name='/dev/sda', tick=1_000_000_000, count=None, **over)`.
fn row_with(
    key: &str,
    generation: Option<&str>,
    name: &str,
    tick: u64,
    count: Option<Value>,
    over: &[(&str, Value)],
) -> Value {
    let mut r = json!({"key": key, "generation": generation, "name": name, "scope": "whole_device",
        "time": 1000.0 + tick as f64 / 1e9, "monotonic_ns": tick,
        "counters": count.unwrap_or_else(|| counters(1000, 2000, 10, 20)), "reason": null});
    for (k, v) in over {
        r[*k] = v.clone();
    }
    r
}

fn row() -> Value {
    row_with("8:0", Some("1"), "/dev/sda", 1_000_000_000, None, &[])
}

fn row_tick(tick: u64) -> Value {
    row_with("8:0", Some("1"), "/dev/sda", tick, None, &[])
}

/// `snapshot(rows=None, **over)`.
fn snapshot_with(rows: Option<Vec<Value>>, over: &[(&str, Value)]) -> Value {
    let mut s = json!({"boot": BOOT, "domain": "fixture-v1", "time": 1100, "monotonic_ns": 100_000_000_000_u64,
        "state": "OK", "reason": null, "devices": rows.unwrap_or_else(|| vec![row()])});
    for (k, v) in over {
        s[*k] = v.clone();
    }
    s
}

fn snapshot() -> Value {
    snapshot_with(None, &[])
}

fn observed(before: &Value, after: &Value) -> Value {
    api::observation("test-machine", before, after, 1.0, None).unwrap()
}

fn observed_default() -> Value {
    observed(
        &snapshot(),
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                Some("1"),
                "/dev/sda",
                3_000_000_000,
                Some(counters(3000, 6000, 30, 60)),
                &[],
            )]),
            &[],
        ),
    )
}

// ------------------------------------------------------------------------------------------------ Arithmetic

// from tests/test_storage_io.py: Arithmetic.test_exact_uint64_counters_reject_coercion_and_overflow
// (MAX_COUNTER + 1 = 2**64 is not a JSON integer here: NOT-PORTED.md)
#[test]
fn exact_uint64_counters_reject_coercion_and_overflow() {
    let c = api::counters([&json!(0), &json!(MAX), &json!(0), &Value::Null]).unwrap();
    assert_eq!(c["write_bytes"], json!(MAX));
    for value in [json!(-1), json!(true), json!(1.0), json!("1")] {
        assert!(
            api::counters([&value, &Value::Null, &Value::Null, &Value::Null]).is_err(),
            "{value}"
        );
    }
}

// from tests/test_storage_io.py: Arithmetic.test_rates_use_actual_elapsed_time_and_idle_zero_is_known
#[test]
fn rates_use_actual_elapsed_time_and_idle_zero_is_known() {
    let a = counters(1000, 2000, 10, 20);
    let b = counters(3000, 6000, 30, 60);
    assert_py_eq!(
        api::rates(&a, &b, &json!(2)).unwrap(),
        json!({"rates": rates_all([1000.0, 2000.0, 10.0, 20.0]), "reason": null})
    );
    let idle = api::rates(&a, &a, &json!(1)).unwrap();
    let values: Vec<Value> = idle["rates"]
        .as_object()
        .unwrap()
        .values()
        .cloned()
        .collect();
    assert_py_eq!(Value::from(values), json!([0, 0, 0, 0]));
}

// from tests/test_storage_io.py: Arithmetic.test_any_counter_reset_makes_all_rates_unknown
#[test]
fn any_counter_reset_makes_all_rates_unknown() {
    let (a, b) = (counters(1000, 2000, 10, 20), counters(3000, 1999, 30, 60));
    let result = api::rates(&a, &b, &json!(1)).unwrap();
    assert_eq!(result["reason"], json!("counter_reset"));
    assert!(
        result["rates"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null)
    );
}

// from tests/test_storage_io.py: Arithmetic.test_missing_and_bad_intervals_do_not_create_zero_or_infinite_rates
// (elapsed inf, nan and 10**1000 cannot be JSON values: NOT-PORTED.md)
#[test]
fn missing_and_bad_intervals_do_not_create_zero_or_infinite_rates() {
    let a = counters(1000, 2000, 10, 20);
    assert_eq!(
        api::rates(&Value::Null, &a, &json!(1)).unwrap()["reason"],
        json!("baseline_missing")
    );
    assert_eq!(
        api::rates(&counters_none(), &a, &json!(1)).unwrap()["reason"],
        json!("read_failed")
    );
    for elapsed in [
        Value::Null,
        json!(true),
        json!(0),
        json!(-1),
        json!(0.0001),
        json!(61),
    ] {
        assert_eq!(
            api::rates(&a, &a, &elapsed).unwrap()["reason"],
            json!("interval_invalid"),
            "{elapsed}"
        );
    }
}

// from tests/test_storage_io.py: Arithmetic.test_large_counter_delta_stays_exact_before_division
#[test]
fn large_counter_delta_stays_exact_before_division() {
    let before = counters(MAX - 3, 0, 0, 0);
    let after = counters(MAX, 0, 0, 0);
    assert_py_eq!(
        api::rates(&before, &after, &json!(1)).unwrap()["rates"]["read_bytes_per_s"],
        json!(3)
    );
}

// from tests/test_storage_io.py: Arithmetic.test_full_uint64_delta_at_minimum_interval_stays_within_the_validated_bound
#[test]
fn full_uint64_delta_at_minimum_interval_stays_within_the_validated_bound() {
    let zero = counters(0, 0, 0, 0);
    let full = counters(MAX, MAX, MAX, MAX);
    let result = api::rates(&zero, &full, &json!(0.001)).unwrap();
    assert_eq!(
        result,
        json!({"rates": rates_none(), "reason": "invalid_data"})
    );
    let rec = observed(
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                Some("1"),
                "/dev/sda",
                1_000_000_000,
                Some(zero),
                &[],
            )]),
            &[],
        ),
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                Some("1"),
                "/dev/sda",
                1_001_000_000,
                Some(full),
                &[],
            )]),
            &[],
        ),
    );
    assert!(api::valid(&rec));
    assert_eq!(rec["devices"][0]["rate_reason"], json!("invalid_data"));
}

// ------------------------------------------------------------------------------------------------ Records

// from tests/test_storage_io.py: Records.test_independent_versioned_schema_and_source_timestamps
// (the JSON Schema check is in NOT-PORTED.md)
#[test]
fn independent_versioned_schema_and_source_timestamps() {
    let rec = observed_default();
    assert!(api::valid(&rec));
    assert_py_eq!(rec["requested_interval_s"], json!(1));
    let d = &rec["devices"][0];
    assert_py_eq!(
        d["interval_s"],
        json!(2),
        "not the requested sleep interval"
    );
    assert_py_eq!(d["rates"]["read_bytes_per_s"], json!(1000));
    assert_py_eq!(d["time"], json!(1003));
    assert!(rec.get("filesystems").is_none());
}

// from tests/test_storage_io.py: Records.test_replacement_same_name_and_reboot_never_reuse_a_baseline
#[test]
fn replacement_same_name_and_reboot_never_reuse_a_baseline() {
    let pairs = [
        (
            snapshot(),
            snapshot_with(
                Some(vec![row_with(
                    "8:0",
                    Some("2"),
                    "/dev/sda",
                    2_000_000_000,
                    None,
                    &[],
                )]),
                &[],
            ),
        ),
        (
            snapshot(),
            snapshot_with(
                Some(vec![row_tick(2_000_000_000)]),
                &[("boot", json!("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"))],
            ),
        ),
    ];
    for (before, after) in pairs {
        let rec = observed(&before, &after);
        assert!(api::valid(&rec));
        assert_eq!(rec["devices"][0]["rate_reason"], json!("identity_changed"));
        assert_eq!(rec["removed_ids"].as_array().unwrap().len(), 1);
    }
}

// from tests/test_storage_io.py: Records.test_rename_with_proven_same_generation_keeps_identity_and_rates
#[test]
fn rename_with_proven_same_generation_keeps_identity_and_rates() {
    let rec = observed(
        &snapshot(),
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                Some("1"),
                "/dev/renamed",
                2_000_000_000,
                None,
                &[],
            )]),
            &[],
        ),
    );
    assert_eq!(rec["devices"][0]["rate_reason"], Value::Null);
    assert_eq!(rec["removed_ids"], json!([]));
}

// from tests/test_storage_io.py: Records.test_new_and_removed_devices_are_not_zero_activity
#[test]
fn new_and_removed_devices_are_not_zero_activity() {
    let rec = observed(
        &snapshot_with(Some(vec![row()]), &[]),
        &snapshot_with(
            Some(vec![row_with(
                "8:16",
                Some("2"),
                "/dev/sdb",
                1_000_000_000,
                None,
                &[],
            )]),
            &[],
        ),
    );
    assert_eq!(rec["devices"][0]["rate_reason"], json!("baseline_missing"));
    assert_eq!(rec["removed_ids"].as_array().unwrap().len(), 1);
    let rec = observed(&snapshot(), &snapshot_with(Some(vec![]), &[]));
    assert_eq!(rec["devices"], json!([]));
    assert_eq!(rec["removed_ids"].as_array().unwrap().len(), 1);
}

// from tests/test_storage_io.py: Records.test_missing_generation_does_not_claim_an_old_id_disappeared
#[test]
fn missing_generation_does_not_claim_an_old_id_disappeared() {
    let rec = observed(
        &snapshot(),
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                None,
                "/dev/sda",
                2_000_000_000,
                None,
                &[],
            )]),
            &[],
        ),
    );
    assert_eq!(rec["removed_ids"], json!([]));
    assert_eq!(rec["devices"][0]["rate_reason"], json!("unsupported"));
}

// from tests/test_storage_io.py: Records.test_incomplete_scan_does_not_claim_disappearance
#[test]
fn incomplete_scan_does_not_claim_disappearance() {
    let rec = observed(
        &snapshot(),
        &snapshot_with(
            Some(vec![]),
            &[("state", json!("PARTIAL")), ("reason", json!("truncated"))],
        ),
    );
    assert_eq!(rec["removed_ids"], json!([]));
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("PARTIAL"), &json!("truncated"))
    );
}

// from tests/test_storage_io.py: Records.test_missing_generation_and_counters_are_explicit
#[test]
fn missing_generation_and_counters_are_explicit() {
    let rec = observed(
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                None,
                "/dev/sda",
                1_000_000_000,
                None,
                &[],
            )]),
            &[],
        ),
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                None,
                "/dev/sda",
                2_000_000_000,
                None,
                &[],
            )]),
            &[],
        ),
    );
    assert_eq!(rec["devices"][0]["rate_reason"], json!("unsupported"));
    let rec = observed(
        &snapshot(),
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                Some("1"),
                "/dev/sda",
                2_000_000_000,
                Some(counters_none()),
                &[("reason", json!("permission_denied"))],
            )]),
            &[],
        ),
    );
    assert_eq!(
        rec["devices"][0]["counter_reason"],
        json!("permission_denied")
    );
    assert_eq!(rec["devices"][0]["rate_reason"], json!("permission_denied"));
    assert!(api::valid(&rec));
}

// from tests/test_storage_io.py: Records.test_bad_baseline_is_not_relabelled_as_current_data
#[test]
fn bad_baseline_is_not_relabelled_as_current_data() {
    let rec = api::observation(
        "test-machine",
        &Value::Null,
        &snapshot(),
        1.0,
        Some("timeout"),
    )
    .unwrap();
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("PARTIAL"), &json!("timeout"))
    );
    assert_eq!(rec["devices"][0]["rate_reason"], json!("baseline_missing"));
    let rec = observed(
        &snapshot_with(
            Some(vec![row_with(
                "8:0",
                Some("1"),
                "/dev/sda",
                1_000_000_000,
                Some(counters_none()),
                &[("reason", json!("read_failed"))],
            )]),
            &[],
        ),
        &snapshot(),
    );
    assert_eq!(rec["devices"][0]["rate_reason"], json!("baseline_missing"));
}

// from tests/test_storage_io.py: Records.test_shared_devices_are_not_repeated_per_filesystem_or_summed
#[test]
fn shared_devices_are_not_repeated_per_filesystem_or_summed() {
    let dm = |tick| row_with("253:0", Some("2"), "/dev/dm-0", tick, None, &[]);
    let rec = observed(
        &snapshot_with(Some(vec![row(), dm(1_000_000_000)]), &[]),
        &snapshot_with(Some(vec![row_tick(2_000_000_000), dm(2_000_000_000)]), &[]),
    );
    assert_eq!(rec["devices"].as_array().unwrap().len(), 2);
    assert!(rec.get("total").is_none());
    assert!(rec["devices"][0].get("filesystem_id").is_none());
}

// from tests/test_storage_io.py: Records.test_semantic_validation_rejects_extra_keys_unknown_versions_bad_relations_and_sorting
// (time=nan cannot be a JSON value: NOT-PORTED.md)
#[test]
fn semantic_validation_rejects_extra_keys_unknown_versions_bad_relations_and_sorting() {
    let good = observed_default();
    let mut variants = Vec::new();
    for (key, value) in [
        ("schema_version", json!(2)),
        ("requested_interval_s", json!(true)),
        ("extra", json!(1)),
    ] {
        let mut d = good.clone();
        d[key] = value;
        variants.push(d);
    }
    let mut d = good.clone();
    let first = d["devices"][0].clone();
    d["devices"].as_array_mut().unwrap().push(first);
    variants.push(d);
    let mut d = good.clone();
    d["removed_ids"] = json!([d["devices"][0]["id"].clone()]);
    variants.push(d);
    let mut d = good.clone();
    d["devices"][0]["rates"]["read_bytes_per_s"] = Value::Null;
    variants.push(d);
    let mut d = good.clone();
    d["devices"][0]["interval_s"] = Value::Null;
    variants.push(d);
    let mut d = good;
    d["devices"][0]["counters"]["read_bytes"] = json!(true);
    variants.push(d);
    for variant in variants {
        assert!(!api::valid(&variant), "{variant}");
    }
}

// from tests/test_storage_io.py: Records.test_snapshot_validation_rejects_duplicate_native_identity_and_untrusted_text
#[test]
fn snapshot_validation_rejects_duplicate_native_identity_and_untrusted_text() {
    let bad = snapshot_with(Some(vec![row(), row()]), &[]);
    assert!(!api::snapshot_valid(&bad));
    let mut gen_bool = row();
    gen_bool["generation"] = json!(true);
    let mut tick_bool = row();
    tick_bool["monotonic_ns"] = json!(true);
    // Python's row(tick=True) also sets time = 1000 + True/1e9; the bad monotonic_ns alone makes it invalid
    tick_bool["time"] = json!(1_000.000_000_001);
    for r in [
        row_with(
            "8:0",
            Some("1"),
            "/dev/TOKEN=do-not-print",
            1_000_000_000,
            None,
            &[],
        ),
        gen_bool,
        row_with(
            "8:0",
            Some("1"),
            "/dev/sda",
            1_000_000_000,
            Some(json!({"read_bytes": 0})),
            &[],
        ),
        tick_bool,
    ] {
        assert!(
            !api::snapshot_valid(&snapshot_with(Some(vec![r.clone()]), &[])),
            "{r}"
        );
    }
    assert!(api::observation("test-machine", &snapshot(), &bad, 1.0, None).is_err());
}

// ------------------------------------------------------------------------------------------------ Linux

/// `Linux.make_device(dev='8:0', name='sda', seq='1', part=False, stat=...)` under `root`.
fn make_device(root: &TempDir, dev: &str, name: &str, seq: Option<&str>, part: bool, stat: &str) {
    let devtype = if part { "partition" } else { "disk" };
    root.write(
        &format!("{dev}/uevent"),
        format!("DEVTYPE={devtype}\nDEVNAME={name}\n"),
    )
    .unwrap();
    root.write(&format!("{dev}/dev"), dev).unwrap();
    root.write(&format!("{dev}/stat"), stat).unwrap();
    if let Some(seq) = seq {
        root.write(&format!("{dev}/diskseq"), seq).unwrap();
    }
}

const STAT: &str = "10 0 2 0 20 0 4 0 0 0 0";

// from tests/test_storage_io.py: Linux.test_stat_parser_fixed_sector_units_and_completed_operations
#[test]
fn stat_parser_fixed_sector_units_and_completed_operations() {
    assert_eq!(
        api::linux_parse_stat("10 99 2 8 20 99 4 8 0 100 100").unwrap(),
        counters(1024, 2048, 10, 20)
    );
    assert_eq!(
        api::linux_parse_stat(&"0 ".repeat(17)).unwrap(),
        counters(0, 0, 0, 0)
    );
}

// from tests/test_storage_io.py: Linux.test_invalid_short_negative_boolean_and_overflow_stats_are_rejected
#[test]
fn invalid_short_negative_boolean_and_overflow_stats_are_rejected() {
    let texts = [
        "1 2".to_owned(),
        format!("-1 {}", "0 ".repeat(10)),
        format!("True {}", "0 ".repeat(10)),
        format!("0 0 {MAX} {}", "0 ".repeat(8)),
        "x".repeat(4097),
    ];
    for text in texts {
        assert!(
            api::linux_parse_stat(&text).is_err(),
            "{}",
            &text[..text.len().min(80)]
        );
    }
}

// from tests/test_storage_io.py: Linux.test_pinned_stat_reads_and_partition_exclusion
#[test]
fn pinned_stat_reads_and_partition_exclusion() {
    let root = TempDir::new().unwrap();
    make_device(&root, "8:0", "sda", Some("1"), false, STAT);
    make_device(&root, "8:1", "sda1", Some("1"), true, STAT);
    let result = api::linux_row(root.path(), "8:0").unwrap().unwrap();
    assert_eq!(result["counters"], counters(1024, 2048, 10, 20));
    assert_eq!(
        (&result["name"], &result["generation"]),
        (&json!("/dev/sda"), &json!("1"))
    );
    assert_eq!(api::linux_row(root.path(), "8:1").unwrap(), None);
}

// from tests/test_storage_io.py: Linux.test_generation_change_during_read_rejects_counters
#[test]
fn generation_change_during_read_rejects_counters() {
    let root = TempDir::new().unwrap();
    make_device(&root, "8:0", "sda", Some("1"), false, STAT);
    let mut seqs = ["1", "2"].into_iter();
    let result = api::linux_row_with(root.path(), "8:0", &mut |name, real| {
        if name == "diskseq" {
            Ok(seqs.next().unwrap().to_owned())
        } else {
            real()
        }
    });
    let err = result.unwrap_err();
    assert_ne!(err, "os", "a ValueError, not an OSError");
}

// from tests/test_storage_io.py: Linux.test_replaced_directory_after_sampling_is_rejected
#[test]
fn replaced_directory_after_sampling_is_rejected() {
    let root = TempDir::new().unwrap();
    make_device(&root, "8:0", "sda", Some("1"), false, STAT);
    let result = api::linux_row_with(root.path(), "8:0", &mut |name, real| {
        let value = real();
        if name == "stat" {
            std::fs::rename(root.path().join("8:0"), root.path().join("old")).unwrap();
            make_device(&root, "8:0", "sda", Some("2"), false, STAT);
        }
        value
    });
    let err = result.unwrap_err();
    assert_ne!(err, "os", "a ValueError, not an OSError");
}

// from tests/test_storage_io.py: Linux.test_missing_sequence_exposes_counters_without_continuity_claim
#[test]
fn missing_sequence_exposes_counters_without_continuity_claim() {
    let root = TempDir::new().unwrap();
    make_device(&root, "8:0", "sda", None, false, STAT);
    let r = api::linux_row(root.path(), "8:0").unwrap().unwrap();
    assert_eq!(r["generation"], Value::Null);
    assert_eq!(r["reason"], Value::Null);
}

// from tests/test_storage_io.py: Linux.test_bad_stat_retains_device_with_null_counters
#[test]
fn bad_stat_retains_device_with_null_counters() {
    let root = TempDir::new().unwrap();
    make_device(&root, "8:0", "sda", Some("1"), false, "broken");
    let r = api::linux_row(root.path(), "8:0").unwrap().unwrap();
    assert_eq!(r["counters"], counters_none());
    assert_eq!(r["reason"], json!("invalid_data"));
}

// from tests/test_storage_io.py: Linux.test_symlinked_stat_and_secret_name_are_not_followed_or_echoed
#[test]
fn symlinked_stat_and_secret_name_are_not_followed_or_echoed() {
    let root = TempDir::new().unwrap();
    make_device(&root, "8:0", "sda", Some("1"), false, STAT);
    let stat = root.path().join("8:0/stat");
    std::fs::remove_file(&stat).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", &stat).unwrap();
    let r = api::linux_row(root.path(), "8:0").unwrap().unwrap();
    assert_eq!(r["counters"], counters_none());
    make_device(&root, "8:16", "TOKEN=do-not-print", Some("1"), false, STAT);
    assert!(api::linux_row(root.path(), "8:16").is_err());
}

// from tests/test_storage_io.py: Linux.test_enumeration_is_bounded_and_sorted
// (Python patches RECORDS_MAX to 1 and uses 2 devices; here the real limit 128 with 129 devices)
#[test]
fn enumeration_is_bounded_and_sorted() {
    let root = TempDir::new().unwrap();
    for minor in (0..129).rev() {
        make_device(
            &root,
            &format!("8:{minor}"),
            &format!("sd{minor}"),
            Some("1"),
            false,
            STAT,
        );
    }
    let result = api::linux_sample(root.path(), BOOT, "mnt:[10]").unwrap();
    assert_eq!(result["reason"], json!("truncated"));
    assert_eq!(result["devices"][0]["key"], json!("8:0"));
    assert_eq!(result["devices"].as_array().unwrap().len(), 128);
    assert!(api::snapshot_valid(&result));
}

// ------------------------------------------------------------------------------------------------ Mac

/// `driver(entry=100, name='disk0', stats=None)`.
fn driver(entry: u64, name: &str, stats: Option<Value>) -> Value {
    let stats = stats.unwrap_or_else(|| {
        let mut m = serde_json::Map::new();
        for (k, v) in api::STAT_KEYS.iter().zip([1000, 2000, 10, 20]) {
            m.insert((*k).to_owned(), json!(v));
        }
        Value::Object(m)
    });
    json!({"IORegistryEntryID": entry, "IOObjectClass": "IOBlockStorageDriver", "Statistics": stats,
        "Serial Number": "PRIVATE_SECRET", "IORegistryEntryChildren": [
            {"IORegistryEntryID": entry + 1, "IOObjectClass": "IOMedia", "Whole": true, "BSD Name": name,
             "VolumeName": "PRIVATE_LABEL", "IORegistryEntryChildren": [{"Whole": false, "BSD Name": format!("{name}s1")}]}]})
}

fn driver0() -> Value {
    driver(100, "disk0", None)
}

// from tests/test_storage_io.py: Mac.test_driver_counters_map_once_to_whole_media_not_apfs_partitions
#[test]
fn driver_counters_map_once_to_whole_media_not_apfs_partitions() {
    let result = api::mac_parse_ioreg(&json!([driver0()])).unwrap();
    assert_eq!(result["devices"].as_array().unwrap().len(), 1);
    let r = &result["devices"][0];
    assert_eq!(r["name"], json!("/dev/disk0"));
    assert_eq!(r["scope"], json!("whole_device"));
    assert_eq!(r["counters"], counters(1000, 2000, 10, 20));
    let text = result.to_string();
    assert!(!text.contains("PRIVATE"));
    assert!(!text.contains("disk0s1"));
}

// from tests/test_storage_io.py: Mac.test_ambiguous_media_preserves_driver_scope_without_guessing_disk
#[test]
fn ambiguous_media_preserves_driver_scope_without_guessing_disk() {
    let mut d = driver0();
    d["IORegistryEntryChildren"]
        .as_array_mut()
        .unwrap()
        .push(json!({"IORegistryEntryID": 999, "Whole": true, "BSD Name": "disk2"}));
    let result = api::mac_parse_ioreg(&json!([d])).unwrap();
    let r = &result["devices"][0];
    assert_eq!(
        (&r["name"], &r["scope"]),
        (&json!("IOBlockStorageDriver"), &json!("driver"))
    );
}

// from tests/test_storage_io.py: Mac.test_media_replacement_on_same_driver_changes_counter_identity
#[test]
fn media_replacement_on_same_driver_changes_counter_identity() {
    let a = driver0();
    let mut b = driver0();
    b["IORegistryEntryChildren"][0]["IORegistryEntryID"] = json!(201);
    let first = api::mac_parse_ioreg(&json!([a])).unwrap()["devices"][0].clone();
    let second = api::mac_parse_ioreg(&json!([b])).unwrap()["devices"][0].clone();
    assert_ne!(first["generation"], second["generation"]);
    assert_eq!(first["name"], second["name"]);
}

// from tests/test_storage_io.py: Mac.test_missing_and_invalid_counters_are_unknown_not_zero
#[test]
fn missing_and_invalid_counters_are_unknown_not_zero() {
    let k = api::STAT_KEYS[0];
    for (stats, reason) in [
        (json!({}), "unsupported"),
        (json!({k: -1}), "invalid_data"),
        (json!({k: true}), "invalid_data"),
    ] {
        let result =
            api::mac_parse_ioreg(&json!([driver(100, "disk0", Some(stats.clone()))])).unwrap();
        let r = &result["devices"][0];
        assert_eq!(r["reason"], json!(reason), "{stats}");
        assert!(
            r["counters"]
                .as_object()
                .unwrap()
                .values()
                .all(Value::is_null),
            "{stats}"
        );
    }
}

// from tests/test_storage_io.py: Mac.test_duplicate_registry_identity_is_omitted_entirely
#[test]
fn duplicate_registry_identity_is_omitted_entirely() {
    let result = api::mac_parse_ioreg(&json!([driver0(), driver0()])).unwrap();
    assert_eq!(result, json!({"devices": [], "reason": "invalid_data"}));
}

// from tests/test_storage_io.py: Mac.test_record_tree_and_registry_limits
// (Python patches RECORDS_MAX to 1 and NODES_MAX to 1; here the real limits: 129 drivers, and 16384 extra nodes)
#[test]
fn record_tree_and_registry_limits() {
    let drivers: Vec<Value> = (0..129)
        .map(|n| driver(100 + 10 * n, &format!("disk{n}"), None))
        .collect();
    let result = api::mac_parse_ioreg(&Value::from(drivers)).unwrap();
    assert_eq!(
        (
            result["devices"].as_array().unwrap().len(),
            &result["reason"]
        ),
        (128, &json!("truncated"))
    );
    let mut big = driver0();
    big["extra"] = Value::from(vec![0; 16384]);
    assert!(
        api::mac_parse_ioreg(&json!([big])).is_err(),
        "more than NODES_MAX nodes"
    );
}

/// A JSON value as an XML property list (what `plistlib.dumps` writes for these shapes).
fn plist_xml(value: &Value) -> Vec<u8> {
    fn node(v: &Value, out: &mut String) {
        match v {
            Value::Null => out.push_str("<string></string>"),
            Value::Bool(true) => out.push_str("<true/>"),
            Value::Bool(false) => out.push_str("<false/>"),
            Value::Number(n) if n.is_f64() => out.push_str(&format!("<real>{n}</real>")),
            Value::Number(n) => out.push_str(&format!("<integer>{n}</integer>")),
            Value::String(s) => {
                let s = s
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                out.push_str(&format!("<string>{s}</string>"));
            }
            Value::Array(a) => {
                out.push_str("<array>");
                a.iter().for_each(|x| node(x, out));
                out.push_str("</array>");
            }
            Value::Object(m) => {
                out.push_str("<dict>");
                for (k, x) in m {
                    out.push_str(&format!("<key>{k}</key>"));
                    node(x, out);
                }
                out.push_str("</dict>");
            }
        }
    }
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n",
    );
    node(value, &mut out);
    out.push_str("\n</plist>\n");
    out.into_bytes()
}

fn nested(mut deep: Value, levels: usize) -> Value {
    for _ in 0..levels {
        deep = json!({"nested": deep});
    }
    deep
}

// from tests/test_storage_io.py: Mac.test_registry_metadata_has_its_own_bounded_depth_without_changing_capacity_default
#[test]
fn registry_metadata_has_its_own_bounded_depth_without_changing_capacity_default() {
    let deep = nested(json!(1), 15);
    let mut data = json!([driver0()]);
    data[0]["extra_driver_properties"] = deep.clone();
    let raw = plist_xml(&data);
    assert!(
        api::mac_plist(&raw, None).is_err(),
        "capacity metadata retains its original depth limit"
    );
    assert_eq!(
        api::mac_plist(&raw, Some(api::REGISTRY_DEPTH)).unwrap(),
        data
    );
    assert_eq!(
        api::mac_parse_ioreg(&data).unwrap()["devices"][0]["name"],
        json!("/dev/disk0")
    );
    data[0]["extra_driver_properties"] = nested(deep, 33);
    assert!(api::mac_plist(&plist_xml(&data), Some(api::REGISTRY_DEPTH)).is_err());
    assert!(api::mac_parse_ioreg(&data).is_err());
}

// from tests/test_storage_io.py: Mac.test_fixed_query_bounds_children_to_driver_and_media_levels
#[test]
fn fixed_query_bounds_children_to_driver_and_media_levels() {
    assert_eq!(
        api::mac_ioreg_argv(),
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

// ------------------------------------------------------------------------------------------------ Collection

// from tests/test_storage_io.py: Collection.test_two_samples_wait_requested_interval_but_use_measured_elapsed
#[test]
fn two_samples_wait_requested_interval_but_use_measured_elapsed() {
    let mut slept = Vec::new();
    let result = api::collect_with(
        "test-machine",
        &json!(0.5),
        "linux",
        vec![
            (Some(snapshot()), None),
            (
                Some(snapshot_with(Some(vec![row_tick(3_000_000_000)]), &[])),
                None,
            ),
        ],
        &mut slept,
    )
    .unwrap();
    assert_eq!(slept, [0.5]);
    assert_py_eq!(result["devices"][0]["interval_s"], json!(2));
}

// from tests/test_storage_io.py: Collection.test_first_failure_can_recover_but_second_failure_is_unknown_without_old_data
#[test]
fn first_failure_can_recover_but_second_failure_is_unknown_without_old_data() {
    let mut slept = Vec::new();
    let result = api::collect_with(
        "test-machine",
        &json!(1.0),
        "linux",
        vec![(None, Some("timeout".to_owned())), (Some(snapshot()), None)],
        &mut slept,
    )
    .unwrap();
    assert_eq!(result["state"], json!("PARTIAL"));
    let result = api::collect_with(
        "test-machine",
        &json!(1.0),
        "linux",
        vec![(Some(snapshot()), None), (None, Some("timeout".to_owned()))],
        &mut slept,
    )
    .unwrap();
    assert_eq!(result["state"], json!("UNKNOWN"));
    assert_eq!(result["devices"], json!([]));
    assert_eq!(result["removed_ids"], json!([]));
    assert!(api::valid(&result));
}

// from tests/test_storage_io.py: Collection.test_argument_and_actual_platform_checks_happen_before_work_or_sleep
// (intervals nan, inf and 10**1000 cannot be JSON values; True is not a number: NOT-PORTED.md)
#[test]
fn argument_and_actual_platform_checks_happen_before_work_or_sleep() {
    let mut slept = Vec::new();
    for interval in [json!(-1), json!(0), json!(0.01), json!(31)] {
        assert!(
            api::collect_with("test-machine", &interval, "linux", vec![], &mut slept).is_err(),
            "{interval}"
        );
    }
    let result =
        api::collect_with("test-machine", &json!(1.0), "other", vec![], &mut slept).unwrap();
    assert_eq!(result["reason"], json!("unsupported"));
    assert!(slept.is_empty());
}

// from tests/test_storage_io.py: Collection.test_worker_invalid_json_schema_and_failures_never_echo_raw_output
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
        assert_eq!(
            api::snapshot_from(Some(0), raw, None),
            (None, Some("invalid_data".to_owned())),
            "{raw:?}"
        );
    }
    for (error, reason) in [
        ("read command timed out", "timeout"),
        ("read command exceeded 2 bytes", "truncated"),
    ] {
        assert_eq!(
            api::snapshot_from(None, b"PRIVATE_SECRET", Some(error)),
            (None, Some(reason.to_owned()))
        );
    }
}

// ------------------------------------------------------------------------------------------------ native

// from tests/test_storage_io.py: NativeMac.test_real_registry_counters_and_identity_are_valid (shapes only)
#[cfg(target_os = "macos")]
#[test]
fn real_registry_counters_and_identity_are_valid() {
    let doc = api::mac_sample().unwrap();
    assert!(api::snapshot_valid(&doc));
    let devices = doc["devices"].as_array().unwrap();
    assert!(!devices.is_empty(), "no IOBlockStorageDriver entries");
    assert!(devices.iter().any(|d| d["reason"].is_null()), "{doc}");
    assert!(
        devices.iter().any(|d| d["scope"] == json!("whole_device")
            && d["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("/dev/disk"))),
        "{doc}"
    );
}

// from tests/test_storage_io.py: NativeMac.test_real_two_sample_driver_rates_are_finite_and_nonnegative and
// NativeLinux.test_real_two_sample_device_rates_are_finite_and_nonnegative (shapes and ranges only)
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn real_two_sample_rates_are_finite_and_nonnegative() {
    let rec = api::collect("test-machine", 0.1).unwrap();
    assert!(api::valid(&rec));
    let devices = rec["devices"].as_array().unwrap();
    assert!(devices.iter().any(|d| d["rate_reason"].is_null()), "{rec}");
    for d in devices {
        for v in d["rates"].as_object().unwrap().values() {
            if let Some(x) = v.as_f64() {
                assert!(x >= 0.0 && x.is_finite(), "{d}");
            }
        }
    }
}
