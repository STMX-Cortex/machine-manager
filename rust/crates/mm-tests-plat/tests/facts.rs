// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_resources.py, its platform parts (T2 ports the decision parts): the static machine facts
//! (core/mmplat_linux.py, core/mmplat_darwin.py, mm-plat C5) and the CPU and disk readings (core/mmread.py, mm-read
//! C5). The supervisor part of `test_the_supervisor_facts_and_disk_total` is in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_plat::{almost_equal, fixture};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The adapter: the only place that names the mm-plat / mm-read API. Unwired functions panic.
mod api {
    use mm_plat::{Darwin, Linux, Plat, SysctlReader};
    use serde_json::Value;
    use std::path::Path;
    use std::sync::Arc;

    /// `mmplat_linux.parse_meminfo_total_mb(text)` (the `None` input is in NOT-PORTED.md: the Rust input is `&str`).
    pub fn parse_meminfo_total_mb(text: &str) -> Option<i64> {
        mm_plat::parse_meminfo_total_mb(text)
    }
    /// `mmplat_linux.parse_cpuinfo_model(text)` (no `None` input, as above).
    pub fn parse_cpuinfo_model(text: &str) -> Option<String> {
        mm_plat::parse_cpuinfo_model(text)
    }
    /// `mmplat_linux.machine_facts()` on this host's real root ("/").
    pub fn linux_machine_facts_host() -> Value {
        Linux::new().machine_facts().to_value()
    }
    /// `mmplat_darwin.machine_facts()` with `sysctl_int` and `sysctl_raw` replaced by these tables. mm-plat's
    /// seam replaces the raw reads only (`sysctl_int` decodes them as Python does: 4 bytes `<i`, 8 bytes `<q`),
    /// so each int is given as its 8-byte `<q` value.
    pub fn darwin_machine_facts_with(ints: &[(&str, i64)], raws: &[(&str, &[u8])]) -> Value {
        let table: Vec<(String, Vec<u8>)> = ints
            .iter()
            .map(|(n, v)| ((*n).to_owned(), v.to_le_bytes().to_vec()))
            .chain(raws.iter().map(|(n, r)| ((*n).to_owned(), r.to_vec())))
            .collect();
        let reader: SysctlReader = Arc::new(move |name: &str| {
            table
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, r)| r.clone())
        });
        Darwin::with_sysctl(reader).machine_facts().to_value()
    }
    /// `mmplat_linux.parse_proc_stat_cpu(text)`.
    pub fn parse_proc_stat_cpu(text: &str) -> Option<Vec<i64>> {
        mm_plat::parse_proc_stat_cpu(text)
    }
    /// `mmread.cpu_pct(prev, cur)`.
    pub fn cpu_pct(prev: Option<&[i64]>, cur: Option<&[i64]>) -> Option<f64> {
        mm_read::cpu_pct(prev, cur)
    }
    /// `mmread.disk_total_gb(volume)` and `mmread.disk_free_gb(volume)`.
    pub fn disk_total_gb(volume: &Path) -> Option<f64> {
        mm_read::disk_total_gb(mm_read::plat(), Some(volume.to_str().unwrap()))
    }
    pub fn disk_free_gb(volume: &Path) -> Option<f64> {
        mm_read::disk_free_gb(mm_read::plat(), Some(volume.to_str().unwrap()))
    }
}

// from tests/test_resources.py: LinuxFacts.test_meminfo
#[test]
fn meminfo() {
    assert_eq!(
        api::parse_meminfo_total_mb(&fixture("proc-meminfo.txt")),
        Some(16000)
    );
    for bad in [
        "",
        "MemFree: 5 kB\n",
        "MemTotal: x kB\n",
        "MemTotal:\n",
        "MemTotal: 0 kB\n",
    ] {
        assert_eq!(api::parse_meminfo_total_mb(bad), None, "{bad:?}");
    }
}

// from tests/test_resources.py: LinuxFacts.test_cpuinfo
#[test]
fn cpuinfo() {
    assert_eq!(
        api::parse_cpuinfo_model(&fixture("proc-cpuinfo-x86.txt")).as_deref(),
        Some("Example CPU E-2000 @ 3.00GHz")
    );
    assert_eq!(
        api::parse_cpuinfo_model(&fixture("proc-cpuinfo-arm.txt")).as_deref(),
        Some("Example Board Rev 2"),
        "Hardware before Processor"
    );
    assert_eq!(
        api::parse_cpuinfo_model("Processor\t: ARMv7 Processor rev 4 (v7l)\nprocessor\t: 0\n")
            .as_deref(),
        Some("ARMv7 Processor rev 4 (v7l)")
    );
    assert_eq!(
        api::parse_cpuinfo_model(&fixture("proc-cpuinfo-arm64.txt")),
        None,
        "no name: none"
    );
    for bad in ["", "model name\t:\n", "processor\t: 0\n"] {
        assert_eq!(api::parse_cpuinfo_model(bad), None, "{bad:?}");
    }
}

// from tests/test_resources.py: LinuxFacts.test_machine_facts_here
#[test]
fn machine_facts_here() {
    let f = api::linux_machine_facts_host();
    let keys: BTreeSet<&str> = f.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from(["cores", "p_cores", "e_cores", "cpu_model", "ram_mb"])
    );
    assert_eq!((&f["p_cores"], &f["e_cores"]), (&Value::Null, &Value::Null));
    assert_eq!(f["cores"].as_u64(), mm_sys::cpu_count(), "os.cpu_count()");
}

// from tests/test_resources.py: LinuxFacts.test_the_supervisor_facts_and_disk_total (the mm-read part)
#[test]
fn disk_total() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let total = api::disk_total_gb(here).unwrap();
    assert!(total > 0.0);
    assert!(total >= api::disk_free_gb(here).unwrap());
    assert_eq!(
        api::disk_total_gb(std::path::Path::new("/nonexistent/folder")),
        None
    );
}

// from tests/test_resources.py: DarwinFacts.test_apple_silicon
#[test]
fn apple_silicon() {
    let ints = [
        ("hw.ncpu", 12),
        ("hw.perflevel0.logicalcpu", 8),
        ("hw.perflevel1.logicalcpu", 4),
        ("hw.memsize", 32_i64 << 30),
    ];
    let raws: [(&str, &[u8]); 1] = [("machdep.cpu.brand_string", b"Example M1 Pro\x00\x00")];
    assert_eq!(
        api::darwin_machine_facts_with(&ints, &raws),
        json!({"cores": 12, "p_cores": 8, "e_cores": 4, "cpu_model": "Example M1 Pro", "ram_mb": 32768})
    );
}

// from tests/test_resources.py: DarwinFacts.test_intel_or_older
#[test]
fn intel_or_older() {
    let ints = [("hw.ncpu", 8), ("hw.memsize", 16_i64 << 30)];
    assert_eq!(
        api::darwin_machine_facts_with(&ints, &[]),
        json!({"cores": 8, "p_cores": null, "e_cores": null, "cpu_model": null, "ram_mb": 16384})
    );
}

// from tests/test_resources.py: CpuPct.test_all_cpu_busy
#[test]
fn all_cpu_busy() {
    assert!(
        almost_equal(
            api::cpu_pct(Some(&[100, 50, 800, 0]), Some(&[200, 100, 850, 0])).unwrap(),
            75.0
        ),
        "macOS ticks"
    );
    let a = api::parse_proc_stat_cpu("cpu  100 0 100 800 0 0 0 0\n").unwrap();
    let b = api::parse_proc_stat_cpu("cpu  150 0 150 850 50 0 0 0\n").unwrap();
    assert!(
        almost_equal(api::cpu_pct(Some(&a), Some(&b)).unwrap(), 75.0),
        "Linux ticks: 100 minus the idle share"
    );
    let t: &[i64] = &[1, 2, 3, 4];
    for (prev, cur) in [(None, Some(t)), (Some(t), None), (Some(t), Some(t))] {
        assert_eq!(api::cpu_pct(prev, cur), None);
    }
}
