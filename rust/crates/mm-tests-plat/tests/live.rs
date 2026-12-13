// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_live.py, its readings parts: on this machine, now, the fast readings agree with the macOS
//! commands (core/mmread.py, core/mmplat_darwin.py; mm-read and mm-plat, C5). Read only. They check shapes and
//! ranges, and compare two live readings of one fact; they never hold a machine value. The kernel stream
//! (mmsuper) and the live queue (an adapter) are in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

/// The adapter: the only place that names the mm-plat / mm-read API. Unwired functions panic.
mod api {
    use serde_json::{Value, json};

    /// `mmread.check_readings()`: (problems, fast, cmd).
    #[cfg(target_os = "macos")]
    pub fn check_readings() -> (Vec<String>, Value, Value) {
        let (bad, fast, cmd) =
            mm_read::check_readings(mm_read::plat(), &mm_read::SystemRunner, json!(super::now()));
        (bad, Value::Object(fast), Value::Object(cmd))
    }
    /// `mmread.plat.memory_readings()` of this process's backend.
    #[cfg(target_os = "macos")]
    pub fn memory_readings() -> Value {
        Value::Object(mm_read::plat().memory_readings())
    }
    /// `mmread.run(argv, timeout)`.
    pub fn run(argv: &[&str], timeout: f64) -> (Option<i32>, String) {
        let argv: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        mm_read::run(&argv, timeout, None)
    }
    /// `mmread.plat.DATA_VOLUME`, `mmread.disk_free_gb()`, `mmread.parse_df_free_gb(text)`.
    pub fn data_volume() -> String {
        mm_read::plat().data_volume().to_owned()
    }
    pub fn disk_free_gb() -> Option<f64> {
        mm_read::disk_free_gb(mm_read::plat(), None)
    }
    pub fn parse_df_free_gb(text: &str) -> Option<f64> {
        mm_read::parse_df_free_gb(text)
    }
    /// `mmread.memory_sample(t, prev_ticks)`: (sample, ticks).
    pub fn memory_sample(t: f64, prev: Option<&[i64]>) -> (Value, Option<Vec<i64>>) {
        let (s, ticks) = mm_read::memory_sample(mm_read::plat(), json!(t), prev);
        (Value::Object(s), ticks)
    }
    /// `mmread.parse_pmset(text)`.
    #[cfg(target_os = "macos")]
    pub fn parse_pmset(text: &str) -> Option<bool> {
        mm_read::parse_pmset(text)
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

// from tests/test_live.py: Live.test_fast_readings_match_the_commands
#[cfg(target_os = "macos")]
#[test]
fn fast_readings_match_the_commands() {
    let mut last = None;
    for _ in 0..3 {
        // the two reads are a moment apart; a busy machine can move between them
        let (bad, fast, cmd) = api::check_readings();
        let done = bad.is_empty();
        last = Some((bad, fast, cmd));
        if done {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    let (bad, fast, cmd) = last.unwrap();
    assert!(bad.is_empty(), "{bad:?} {fast} {cmd}");
    for k in [
        "free_pct",
        "swap_total_mb",
        "swap_used_mb",
        "comp_mb",
        "pressure",
        "load1",
        "load5",
    ] {
        assert!(!fast[k].is_null(), "{k}");
    }
}

// from tests/test_live.py: Live.test_compressor_segments_when_exposed_by_kernel
#[cfg(target_os = "macos")]
#[test]
fn compressor_segments_when_exposed_by_kernel() {
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["vm.compressor.segment.total", "vm.compressor.segment.limit"])
        .output()
        .unwrap();
    let reading = api::memory_readings()["seg_pct"].clone();
    if !out.status.success()
        && String::from_utf8_lossy(&out.stderr)
            .to_lowercase()
            .contains("unknown oid")
    {
        assert!(
            reading.is_null(),
            "an unavailable kernel metric must remain unknown"
        );
        eprintln!("skipped: kernel does not expose compressor segment sysctls");
        return;
    }
    assert!(out.status.success());
    assert!(reading.as_f64().unwrap() >= 0.0, "{reading}");
}

// from tests/test_live.py: Live.test_disk_matches_df
#[test]
fn disk_matches_df() {
    let volume = api::data_volume();
    let (rc, out) = api::run(&["/bin/df", "-k", &volume], 10.0);
    assert_eq!(rc, Some(0));
    assert!((api::disk_free_gb().unwrap() - api::parse_df_free_gb(&out).unwrap()).abs() <= 1.0);
}

// from tests/test_live.py: Live.test_interval_sys_pct (needs the process layer: macOS, or /proc)
#[test]
fn interval_sys_pct() {
    if !cfg!(target_os = "macos") && !std::path::Path::new("/proc").is_dir() {
        eprintln!("skipped: needs the process layer (/proc)");
        return;
    }
    let (_, ticks) = api::memory_sample(now(), None);
    std::thread::sleep(std::time::Duration::from_secs(1));
    let (s2, _) = api::memory_sample(now(), ticks.as_deref());
    let sys = s2["sys_pct"].as_f64().unwrap();
    assert!((0.0..=100.0).contains(&sys), "{sys}");
}

// from tests/test_live.py: Live.test_power
#[cfg(target_os = "macos")]
#[test]
fn power() {
    let (_, out) = api::run(&["/usr/bin/pmset", "-g", "ps"], 10.0);
    assert!(api::parse_pmset(&out).is_some(), "{out}");
}
