// SPDX-License-Identifier: Apache-2.0
//! The coder's tests of the Linux I/O sampler, after the `Linux` class of tests/test_storage_io.py.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used
)] // test code

use std::os::fd::BorrowedFd;
use std::path::PathBuf;

use mm_storage_collect::io_linux::{self, HostRead, SysRead};
use mm_storage_collect::linux::Root;
use mm_storage_collect::{Res, model};
use serde_json::{Value, json};

const BOOT: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";

struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = std::env::temp_dir().join(format!("mm-c6-io-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys/dev/block")).unwrap();
        Fixture(dir)
    }

    fn sysroot(&self) -> PathBuf {
        self.0.join("sys/dev/block")
    }

    fn device(&self, dev: &str, name: &str, seq: Option<&str>, part: bool, stat: &str) -> PathBuf {
        let d = self.sysroot().join(dev);
        std::fs::create_dir(&d).unwrap();
        let kind = if part { "partition" } else { "disk" };
        std::fs::write(
            d.join("uevent"),
            format!("DEVTYPE={kind}\nDEVNAME={name}\n"),
        )
        .unwrap();
        std::fs::write(d.join("dev"), dev).unwrap();
        std::fs::write(d.join("stat"), stat).unwrap();
        if let Some(s) = seq {
            std::fs::write(d.join("diskseq"), s).unwrap();
        }
        d
    }

    fn disk(&self, dev: &str, name: &str) -> PathBuf {
        self.device(dev, name, Some("1"), false, "10 0 2 0 20 0 4 0 0 0 0")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn counters(v: [u64; 4]) -> Value {
    model::counters(v.map(Some))
}

#[test]
fn stat_parser_fixed_sector_units_and_completed_operations() {
    assert_eq!(
        io_linux::parse_stat("10 99 2 8 20 99 4 8 0 100 100").unwrap(),
        counters([1024, 2048, 10, 20])
    );
    assert_eq!(
        io_linux::parse_stat(&"0 ".repeat(17)).unwrap(),
        counters([0, 0, 0, 0])
    );
}

#[test]
fn invalid_short_negative_boolean_and_overflow_stats_are_rejected() {
    let overflow = format!("0 0 {} {}", u64::MAX, "0 ".repeat(8));
    let negative = format!("-1 {}", "0 ".repeat(10));
    let boolean = format!("True {}", "0 ".repeat(10));
    for text in ["1 2", &negative, &boolean, &overflow, &"x".repeat(4097)] {
        assert!(
            io_linux::parse_stat(text).is_err(),
            "{}",
            &text[..text.len().min(80)]
        );
    }
}

#[test]
fn pinned_stat_reads_and_partition_exclusion() {
    let f = Fixture::new("pinned");
    f.disk("8:0", "sda");
    f.device("8:1", "sda1", Some("1"), true, "10 0 2 0 20 0 4 0 0 0 0");
    let r = io_linux::row(&f.sysroot(), "8:0").unwrap().unwrap();
    assert_eq!(r["counters"], counters([1024, 2048, 10, 20]));
    assert_eq!(
        (&r["name"], &r["generation"]),
        (&json!("/dev/sda"), &json!("1"))
    );
    assert_eq!(
        (&r["key"], &r["scope"], &r["reason"]),
        (&json!("8:0"), &json!("whole_device"), &Value::Null)
    );
    assert!(r["monotonic_ns"].is_u64());
    assert_eq!(io_linux::row(&f.sysroot(), "8:1").unwrap(), None);
}

/// `_sequence` answers from a list (the Python test patches it with side_effect=['1', '2']).
struct Sequences(Vec<&'static str>);

impl SysRead for Sequences {
    fn read(&mut self, dir: BorrowedFd<'_>, name: &str, limit: usize) -> Res<String> {
        if name == "diskseq" {
            return Ok(self.0.remove(0).to_string());
        }
        HostRead.read(dir, name, limit)
    }
}

#[test]
fn generation_change_during_read_rejects_counters() {
    let f = Fixture::new("generation");
    f.disk("8:0", "sda");
    let err = io_linux::row_with(&mut Sequences(vec!["1", "2"]), &f.sysroot(), "8:0").unwrap_err();
    assert_eq!(err.reason(), "invalid_data");
}

/// After the stat read, the device directory is moved away and a new one takes its name.
struct Replace<'a>(&'a Fixture, bool);

impl SysRead for Replace<'_> {
    fn read(&mut self, dir: BorrowedFd<'_>, name: &str, limit: usize) -> Res<String> {
        let value = HostRead.read(dir, name, limit);
        if name == "stat" && !self.1 {
            self.1 = true;
            std::fs::rename(self.0.sysroot().join("8:0"), self.0.sysroot().join("old")).unwrap();
            self.0
                .device("8:0", "sda", Some("2"), false, "10 0 2 0 20 0 4 0 0 0 0");
        }
        value
    }
}

#[test]
fn replaced_directory_after_sampling_is_rejected() {
    let f = Fixture::new("replaced");
    f.disk("8:0", "sda");
    let err = io_linux::row_with(&mut Replace(&f, false), &f.sysroot(), "8:0").unwrap_err();
    assert_eq!(err.reason(), "invalid_data");
}

#[test]
fn missing_sequence_exposes_counters_without_continuity_claim() {
    let f = Fixture::new("noseq");
    f.device("8:0", "sda", None, false, "10 0 2 0 20 0 4 0 0 0 0");
    let r = io_linux::row(&f.sysroot(), "8:0").unwrap().unwrap();
    assert_eq!(r["generation"], Value::Null);
    assert_eq!(r["reason"], Value::Null);
}

#[test]
fn bad_stat_retains_device_with_null_counters() {
    let f = Fixture::new("badstat");
    f.device("8:0", "sda", Some("1"), false, "broken");
    let r = io_linux::row(&f.sysroot(), "8:0").unwrap().unwrap();
    assert_eq!(r["counters"], model::counters([None; 4]));
    assert_eq!(r["reason"], "invalid_data");
}

#[test]
fn bad_sequences_are_rejected() {
    for seq in ["0", "x", "123456789012345678901", "18446744073709551616"] {
        let f = Fixture::new(&format!("seq{}", seq.len()));
        f.device("8:0", "sda", Some(seq), false, "10 0 2 0 20 0 4 0 0 0 0");
        assert!(io_linux::row(&f.sysroot(), "8:0").is_err(), "{seq}");
    }
    let f = Fixture::new("seqzeros");
    f.device(
        "8:0",
        "sda",
        Some("007\n"),
        false,
        "10 0 2 0 20 0 4 0 0 0 0",
    );
    assert_eq!(
        io_linux::row(&f.sysroot(), "8:0").unwrap().unwrap()["generation"],
        "7"
    );
}

#[test]
fn symlinked_stat_and_secret_name_are_not_followed_or_echoed() {
    let f = Fixture::new("symlink");
    let d = f.disk("8:0", "sda");
    std::fs::remove_file(d.join("stat")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", d.join("stat")).unwrap();
    let r = io_linux::row(&f.sysroot(), "8:0").unwrap().unwrap();
    assert_eq!(r["counters"], model::counters([None; 4]));
    f.disk("8:16", "TOKEN=do-not-print");
    let err = io_linux::row(&f.sysroot(), "8:16").unwrap_err();
    assert!(!err.to_string().contains("do-not-print"));
}

fn host_files(f: &Fixture) {
    let random = f.0.join("proc/sys/kernel/random");
    std::fs::create_dir_all(&random).unwrap();
    std::fs::write(random.join("boot_id"), format!("{BOOT}\n")).unwrap();
    let ns = f.0.join("proc/self/ns");
    std::fs::create_dir_all(&ns).unwrap();
    std::os::unix::fs::symlink("mnt:[10]", ns.join("mnt")).unwrap();
}

#[test]
fn enumeration_is_bounded_and_sorted() {
    let f = Fixture::new("enum");
    host_files(&f);
    f.disk("8:16", "sdb");
    f.disk("8:0", "sda");
    std::fs::create_dir(f.sysroot().join("not-a-device")).unwrap();
    let rec = io_linux::sample_with(&mut HostRead, &Root(f.0.clone()), 1).unwrap();
    assert_eq!(rec["reason"], "truncated");
    assert_eq!(rec["state"], "PARTIAL");
    assert_eq!(rec["devices"][0]["key"], "8:0");
    assert_eq!(rec["domain"], "linux-sysfs-v1:mnt:[10]");
    assert!(mm_storage::io::snapshot_valid(&rec), "{rec}");
    let rec = io_linux::sample_with(&mut HostRead, &Root(f.0.clone()), 128).unwrap();
    assert_eq!(
        (&rec["state"], &rec["reason"]),
        (&json!("OK"), &Value::Null)
    );
    let keys: Vec<&Value> = rec["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| &d["key"])
        .collect();
    assert_eq!(keys, [&json!("8:0"), &json!("8:16")]);
    assert!(mm_storage::io::snapshot_valid(&rec), "{rec}");
}

#[test]
fn a_bad_namespace_or_boot_fails_the_sample() {
    let f = Fixture::new("badns");
    let random = f.0.join("proc/sys/kernel/random");
    std::fs::create_dir_all(&random).unwrap();
    std::fs::write(random.join("boot_id"), "not-a-uuid\n").unwrap();
    assert_eq!(
        io_linux::sample_with(&mut HostRead, &Root(f.0.clone()), 128)
            .unwrap_err()
            .reason(),
        "invalid_data"
    );
    std::fs::write(random.join("boot_id"), format!("{BOOT}\n")).unwrap();
    let ns = f.0.join("proc/self/ns");
    std::fs::create_dir_all(&ns).unwrap();
    std::os::unix::fs::symlink("net:[10]", ns.join("mnt")).unwrap();
    assert_eq!(
        io_linux::sample_with(&mut HostRead, &Root(f.0.clone()), 128)
            .unwrap_err()
            .reason(),
        "invalid_data"
    );
}

#[test]
fn monotonic_ns_is_system_wide() {
    // Two worker processes compare their monotonic_ns: it is the system clock, not a per-process offset.
    let a = mm_storage_collect::common::monotonic_ns().unwrap();
    let b = mm_storage_collect::common::monotonic_ns().unwrap();
    assert!(b >= a);
    // the clock counts from boot, not from this process's start
    let since_start = std::time::Instant::now();
    assert!(u128::from(a) > since_start.elapsed().as_nanos());
}
