// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_linux.py: Linux memory, cgroup limits and process identity (core/mmplat_linux.py,
//! mm-plat C5; core/mmread.py, mm-read C5). The backend reads /proc and /sys through a root folder that the test
//! fills, where Python replaces `_read` with a dict. The decision, supervisor and systemd tests are in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_plat::{TempDir, assert_py_eq};
use serde_json::{Value, json};

const MEM: &str =
    "MemTotal: 1024000 kB\nMemAvailable: 819200 kB\nSwapTotal: 204800 kB\nSwapFree: 102400 kB\n";
const PSI: &str = "some avg10=0.50 avg60=0.20 avg300=0.10 total=10\nfull avg10=0.10 avg60=0.05 avg300=0.01 total=1\n";
const MIB: f64 = 1_048_576.0;

/// The adapter: the only place that names the mm-plat / mm-read API. Unwired functions panic.
mod api {
    use mm_plat::{Linux, Plat, Platform};
    use mm_read::{LiveSpec, Proc};
    use mm_tests_plat::{FakePlat, FakeRunner};
    use serde_json::{Map, Value};
    use std::path::{Path, PathBuf};

    /// `mmplat_linux.parse_memory(meminfo, psi, psi_supported)` as the sample dict.
    pub fn parse_memory(meminfo: &str, psi: &str, psi_supported: bool) -> Value {
        Value::Object(mm_plat::parse_memory(meminfo, psi, psi_supported))
    }
    /// `mmplat_linux.parse_psi(text)` as a dict: Rust gives (some, full); a `None` is a key the dict lacks.
    pub fn parse_psi(text: &str) -> Value {
        let (some, full) = mm_plat::parse_psi(text);
        let mut m = Map::new();
        for (k, v) in [("some", some), ("full", full)] {
            if let Some(v) = v {
                m.insert(k.into(), Value::from(v));
            }
        }
        Value::Object(m)
    }
    /// `mmplat_linux.cgroup_memory()` with /proc and /sys under `root`: (limit MiB, room MiB).
    pub fn cgroup_memory(root: &Path) -> (Option<f64>, Option<f64>) {
        Linux::with_root(root.to_path_buf()).cgroup_memory()
    }
    /// `mmplat_linux.memory_readings()` and `machine_facts()` with /proc and /sys under `root`.
    pub fn memory_readings(root: &Path) -> Value {
        Value::Object(Linux::with_root(root.to_path_buf()).memory_readings())
    }
    pub fn machine_facts(root: &Path) -> Value {
        Linux::with_root(root.to_path_buf())
            .machine_facts()
            .to_value()
    }
    /// `mmplat_linux.parse_proc_start(text)` (the `None` input is in NOT-PORTED.md: the Rust input is `&str`).
    pub fn parse_proc_start(text: &str) -> Option<String> {
        mm_plat::parse_proc_start(text)
    }
    /// `mmplat_linux.proc_start(pid)` on this host's /proc.
    #[cfg(target_os = "linux")]
    pub fn proc_start(pid: u64) -> Option<String> {
        Linux::new().proc_start(i64::try_from(pid).unwrap())
    }
    /// A process dict as mm-read's `Proc`: a key the dict lacks is the field's "absent" (numbers 0).
    fn proc_from(v: &Value) -> Proc {
        let num = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let int = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let flag = |k: &str| v.get(k).and_then(Value::as_bool);
        Proc {
            pid: int("pid"),
            ppid: int("ppid"),
            rss_mb: num("rss_mb"),
            cpu: num("cpu"),
            comm: text("comm").unwrap(),
            start_time: v.get("start_time").map(|s| s.as_str().map(str::to_owned)),
            name_alias: text("name_alias"),
            alias_truncated: flag("alias_truncated"),
            name_truncated: flag("name_truncated"),
        }
    }
    /// `mmread.live_named(procs, spec)`: the given dicts that match, in order, with the `comm` that matched.
    pub fn live_named(procs: &Value, spec: &Value) -> Value {
        let given = procs.as_array().unwrap();
        let rows: Vec<Proc> = given.iter().map(proc_from).collect();
        let words = |k: &str| -> Vec<String> {
            spec.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().map(|w| w.as_str().unwrap().to_owned()).collect())
                .unwrap_or_default()
        };
        let spec = LiveSpec {
            names: words("names"),
            suffixes: words("suffixes"),
            path_regexes: words("path_regexes")
                .iter()
                .map(|r| regex::Regex::new(r).unwrap())
                .collect(),
        };
        let hits = mm_read::live_named(&rows, &spec);
        // A hit is a row, its `comm` maybe replaced by the alias (Python's `dict(p, comm=alias)`).
        Value::Array(
            hits.iter()
                .map(|h| {
                    let i = rows
                        .iter()
                        .position(|r| {
                            *r == Proc {
                                comm: r.comm.clone(),
                                ..h.clone()
                            }
                        })
                        .unwrap();
                    let mut d = given[i].clone();
                    d["comm"] = Value::from(h.comm.clone());
                    d
                })
                .collect(),
        )
    }
    /// `mmread.read_ps()` on the Linux backend, with `run` answering `(0, ps_out)` and `proc_start`,
    /// `proc_parent`, `proc_exe` patched.
    pub fn read_ps_linux_with(ps_out: &str, start: &str, parent: i64, exe: &str) -> Value {
        let mut p = FakePlat::new(mm_plat::backend_for(Platform::Linux));
        p.proc_start = Some(Some(start.to_owned()));
        p.proc_parent = Some(Some(parent));
        p.proc_exe = Some(Some(PathBuf::from(exe)));
        let runner = FakeRunner {
            answer: (Some(0), ps_out.to_owned()),
            ..FakeRunner::default()
        };
        let procs = mm_read::read_ps(&p, &runner).unwrap();
        Value::Array(procs.iter().map(Proc::to_value).collect())
    }
}

/// Writes `files` (path relative to the root -> content) into a new root folder.
fn root_with(files: &[(&str, &[u8])]) -> TempDir {
    let root = TempDir::new().unwrap();
    for (path, content) in files {
        root.write(path, content).unwrap();
    }
    root
}

fn cgroup(files: &[(&str, &[u8])]) -> (Option<f64>, Option<f64>) {
    let root = root_with(files);
    api::cgroup_memory(root.path())
}

// ------------------------------------------------------------------------------------------------ Memory

// from tests/test_linux.py: Memory.test_available_memory_swap_and_inapplicable_compressor
#[test]
fn available_memory_swap_and_inapplicable_compressor() {
    let got = api::parse_memory(MEM, PSI, true);
    assert_py_eq!(got["free_pct"], json!(80));
    assert_py_eq!(
        json!([got["swap_total_mb"], got["swap_used_mb"]]),
        json!([200, 100])
    );
    assert_eq!(got["comp_mb"], Value::Null);
    assert_eq!(got["seg_pct"], Value::Null);
}

// from tests/test_linux.py: Memory.test_bad_memory_never_becomes_healthy
#[test]
fn bad_memory_never_becomes_healthy() {
    for text in [
        String::new(),
        MEM.replace("819200", "9999999"),
        MEM.replace("819200", "-1"),
        MEM.replace(" kB", " MB"),
    ] {
        assert_eq!(
            api::parse_memory(&text, PSI, true)["free_pct"],
            Value::Null,
            "{text}"
        );
    }
    assert_eq!(
        api::parse_memory(&MEM.replace("102400 kB", "999999 kB"), PSI, true)["swap_used_mb"],
        Value::Null
    );
}

// from tests/test_linux.py: Memory.test_swap_disabled_is_valid
#[test]
fn swap_disabled_is_valid() {
    let s = api::parse_memory(
        &MEM.replace("204800", "0").replace("102400 kB", "0 kB"),
        PSI,
        true,
    );
    assert_py_eq!(
        json!([s["swap_total_mb"], s["swap_used_mb"]]),
        json!([0, 0])
    );
}

// from tests/test_linux.py: Memory.test_psi_normal_warning_critical_and_invalid (the parser part; the
// classification is mm-decide's, NOT-PORTED.md)
#[test]
fn psi_invalid_values_stay_unknown() {
    for bad in ["nan", "inf", "-1", "101", "oops"] {
        assert!(
            api::parse_psi(&format!("some avg10={bad}"))
                .get("some")
                .is_none(),
            "{bad}"
        );
    }
    assert_py_eq!(api::parse_psi(PSI), json!({"some": 0.5, "full": 0.1}));
}

// from tests/test_linux.py: Memory.test_cgroup_limit_uses_tightest_ancestor_and_room
#[test]
fn cgroup_limit_uses_tightest_ancestor_and_room() {
    let mut files: Vec<(&str, &[u8])> = vec![
        ("proc/self/cgroup", b"0::/a/b\n"),
        (
            "proc/self/mountinfo",
            b"1 0 0:1 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n",
        ),
        ("sys/fs/cgroup/memory.max", b"max"),
        ("sys/fs/cgroup/a/b/memory.max", b"104857600"),
        ("sys/fs/cgroup/a/b/memory.current", b"10485760"),
        ("sys/fs/cgroup/a/memory.max", b"209715200"),
        ("sys/fs/cgroup/a/memory.current", b"199229440"),
    ];
    assert_eq!(cgroup(&files), (Some(100.0), Some(10.0)));
    files.retain(|(p, _)| *p != "sys/fs/cgroup/a/memory.current");
    assert_eq!(cgroup(&files), (Some(100.0), None));
}

// from tests/test_linux.py: Memory.test_cgroup_availability_and_facts_agree
// (Python replaces cgroup_memory by (100, 5); here the cgroup files give the same bound: 100 MiB, 95 MiB used)
#[test]
fn cgroup_availability_and_facts_agree() {
    let root = root_with(&[
        ("proc/meminfo", MEM.as_bytes()),
        ("proc/pressure/memory", PSI.as_bytes()),
        ("proc/self/cgroup", b"0::/job\n"),
        (
            "proc/self/mountinfo",
            b"1 0 0:1 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n",
        ),
        ("sys/fs/cgroup/memory.max", b"max"),
        ("sys/fs/cgroup/job/memory.max", b"104857600"),
        ("sys/fs/cgroup/job/memory.current", b"99614720"),
    ]);
    assert_eq!(api::cgroup_memory(root.path()), (Some(100.0), Some(5.0)));
    assert_py_eq!(api::memory_readings(root.path())["free_pct"], json!(5));
    assert_py_eq!(api::machine_facts(root.path())["ram_mb"], json!(100));
}

// from tests/test_linux.py: Memory.test_cgroup_delegated_mount_and_zero_or_bad_bounds
// (the case "memory.max missing": Python's real os.path.isdir sees no child folder, so the child folder is absent)
#[test]
fn cgroup_delegated_mount_and_zero_or_bad_bounds() {
    let base: [(&str, &[u8]); 3] = [
        ("proc/self/cgroup", b"0::/delegated/child\n"),
        (
            "proc/self/mountinfo",
            b"1 0 0:1 /delegated /sys/fs/cgroup rw - cgroup2 cgroup rw\n",
        ),
        ("sys/fs/cgroup/memory.max", b"max"),
    ];
    let current: (&str, &[u8]) = ("sys/fs/cgroup/child/memory.current", b"10");
    for (value, expected) in [
        (
            &b"104857600"[..],
            (Some(100.0), Some((104_857_600.0 - 10.0) / MIB)),
        ),
        (b"0", (Some(0.0), Some(0.0))),
        (b"broken", (Some(0.0), None)),
    ] {
        let mut files = base.to_vec();
        files.push(current);
        files.push(("sys/fs/cgroup/child/memory.max", value));
        assert_eq!(
            cgroup(&files),
            expected,
            "{}",
            String::from_utf8_lossy(value)
        );
    }
    assert_eq!(cgroup(&base), (Some(0.0), None));
}

// from tests/test_linux.py: Memory.test_cgroup_v1_memory_limit
#[test]
fn cgroup_v1_memory_limit() {
    let unlimited = (1_u64 << 62).to_string();
    let files: Vec<(&str, &[u8])> = vec![
        ("proc/self/cgroup", b"5:memory:/job\n"),
        (
            "proc/self/mountinfo",
            b"1 0 0:1 / /sys/fs/cgroup/memory rw - cgroup cgroup rw,memory\n",
        ),
        (
            "sys/fs/cgroup/memory/memory.limit_in_bytes",
            unlimited.as_bytes(),
        ),
        (
            "sys/fs/cgroup/memory/job/memory.limit_in_bytes",
            b"104857600",
        ),
        (
            "sys/fs/cgroup/memory/job/memory.usage_in_bytes",
            b"94371840",
        ),
    ];
    assert_eq!(cgroup(&files), (Some(100.0), Some(10.0)));
}

// from tests/test_linux.py: Memory.test_hybrid_cgroup_uses_the_v1_memory_controller
#[test]
fn hybrid_cgroup_uses_the_v1_memory_controller() {
    let unlimited = (1_u64 << 62).to_string();
    let files: Vec<(&str, &[u8])> = vec![
        ("proc/self/cgroup", b"0::/unified\n5:memory:/limited\n"),
        (
            "proc/self/mountinfo",
            b"1 0 0:1 / /sys/fs/cgroup/unified rw - cgroup2 cgroup rw\n\
            2 0 0:2 / /sys/fs/cgroup/memory rw - cgroup cgroup rw,memory\n",
        ),
        (
            "sys/fs/cgroup/memory/memory.limit_in_bytes",
            unlimited.as_bytes(),
        ),
        (
            "sys/fs/cgroup/memory/limited/memory.limit_in_bytes",
            b"104857600",
        ),
        (
            "sys/fs/cgroup/memory/limited/memory.usage_in_bytes",
            b"94371840",
        ),
    ];
    assert_eq!(cgroup(&files), (Some(100.0), Some(10.0)));
}

// from tests/test_linux.py: Memory.test_full_mount_keeps_parent_limit_when_subtree_is_also_mounted
#[test]
fn full_mount_keeps_parent_limit_when_subtree_is_also_mounted() {
    let files: Vec<(&str, &[u8])> = vec![
        ("proc/self/cgroup", b"0::/parent/job\n"),
        (
            "proc/self/mountinfo",
            b"1 0 0:1 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n\
            2 0 0:1 /parent/job /view rw - cgroup2 cgroup rw\n",
        ),
        ("sys/fs/cgroup/memory.max", b"max"),
        ("sys/fs/cgroup/parent/job/memory.max", b"max"),
        ("sys/fs/cgroup/parent/memory.max", b"104857600"),
        ("sys/fs/cgroup/parent/memory.current", b"94371840"),
        ("view/memory.max", b"max"),
    ];
    assert_eq!(cgroup(&files), (Some(100.0), Some(10.0)));
}

// ------------------------------------------------------------------------------------------------ Processes

// from tests/test_linux.py: Processes.test_start_ticks_ignore_spaces_and_parentheses_in_comm
#[test]
fn start_ticks_ignore_spaces_and_parentheses_in_comm() {
    let text = format!(
        "123 (long ) name) S {}",
        [vec!["0"; 18], vec!["987654", "0"]].concat().join(" ")
    );
    assert_eq!(api::parse_proc_start(&text).as_deref(), Some("987654"));
    for bad in ["", "123 (x) S"] {
        assert_eq!(api::parse_proc_start(bad), None, "{bad:?}");
    }
}

// from tests/test_linux.py: Processes.test_current_process_identity_is_stable
#[cfg(target_os = "linux")]
#[test]
fn current_process_identity_is_stable() {
    let pid = u64::from(std::process::id());
    let first = api::proc_start(pid).unwrap();
    assert!(first.starts_with("linux:"), "{first}");
    assert_eq!(Some(first), api::proc_start(pid));
    assert_eq!(api::proc_start(1 << 30), None);
}

// from tests/test_linux.py: Processes.test_truncated_name_cannot_hide_live_tool
#[test]
fn truncated_name_cannot_hide_live_tool() {
    let p = json!({"pid": 1, "comm": "very-long-build", "name_truncated": true});
    assert_eq!(
        api::live_named(&json!([p]), &json!({"names": ["very-long-build-tool"]})),
        json!([p])
    );
}

// from tests/test_linux.py: Processes.test_readable_executable_does_not_hide_a_truncated_test_alias
#[test]
fn readable_executable_does_not_hide_a_truncated_test_alias() {
    let procs = api::read_ps_linux_with(
        "123 1 1024 0.0 very-long-build\n",
        "birth",
        1,
        "/usr/bin/sleep",
    );
    assert_eq!(procs[0]["alias_truncated"], json!(true));
    for spec in [
        json!({"suffixes": [".test"]}),
        json!({"path_regexes": ["/build/.+\\.test$"]}),
    ] {
        let pids: Vec<Value> = api::live_named(&procs, &spec)
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["pid"].clone())
            .collect();
        assert_eq!(pids, [json!(123)], "{spec}");
    }
}
