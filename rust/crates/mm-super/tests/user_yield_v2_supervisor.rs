// SPDX-License-Identifier: Apache-2.0
//! U4 supervisor tests for `[user_yield]` probes v2 (contract 5.1-5.3, tests 5.5.2-5.5.6): `yield_procs` matched
//! against the process list the supervisor already reads (`Host::read_ps`), `manual_flags` checked with
//! `symlink_metadata`, the screen-sleep fact through the probe seam, safe-off (status.json byte-identical with the new
//! keys set but disabled), and `last_active_epoch` through ticks, a restart, a repair and the schemas.
//!
//! Hermetic: a fake host (fixed process list, `None` = list not available), the U1 probe seam
//! (`Supervisor::seams.user_yield_probe`) for DRM/loginctl/ioreg, temp data folders and temp flag paths.
//! The U4 names are guessed in `mod api` below, in one block.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use common::*;
use mm_base::MmError;
use mm_super::deps::{Deps, Host, Obj, Proc, TailFile};
use mm_super::{Options, Supervisor};
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;
const NOW_I: i64 = 1_800_000_000;
const KEY: &str = "last_active_epoch";

/// Single-site adapter for the U4 supervisor API.
mod api {
    use mm_super::Supervisor;
    use mm_super::user_yield::ProbeFacts;

    /// GUESS (alignment switch): whether `ProbeFacts.monitors` holds every connected monitor (true) or only the
    /// awake ones (false). `monitors_asleep` holds the connected monitors whose dpms says asleep in both cases.
    pub const MONITORS_INCLUDES_ASLEEP: bool = true; // ALIGNED (join): the real probe gives every connected monitor

    /// Fixed hardware/command probe output (DRM + loginctl, or ioreg) fed through the U1 seam.
    #[derive(Debug, Clone)]
    pub struct Probe {
        pub awake: Vec<String>,
        pub asleep: Vec<String>,
        pub persons: Vec<String>,
        pub mac_idle_s: Option<f64>,
        pub mac_console_user: bool,
        pub probe_ok: bool,
        pub failed_probe: Option<String>,
        pub error: Option<String>,
    }

    impl Default for Probe {
        fn default() -> Self {
            Self {
                awake: Vec::new(),
                asleep: Vec::new(),
                persons: Vec::new(),
                mac_idle_s: None,
                mac_console_user: false,
                probe_ok: true,
                failed_probe: None,
                error: None,
            }
        }
    }

    /// GUESS: `ProbeFacts` gains `monitors_asleep: Vec<String>`. The seam replaces only the hardware/command probes;
    /// `yield_procs` (from `Host::read_ps`) and `manual_flags` (`symlink_metadata`) are checked by the supervisor
    /// outside the seam, so these tests drive them through the host and real temp files.
    pub fn set_probe(sup: &mut Supervisor, p: Probe) {
        sup.seams.user_yield_probe = Some(Box::new(move || {
            let mut monitors = p.awake.clone();
            if MONITORS_INCLUDES_ASLEEP {
                monitors.extend(p.asleep.iter().cloned());
                monitors.sort();
            }
            ProbeFacts {
                monitors,
                monitors_asleep: p.asleep.clone(),
                persons: p.persons.clone(),
                mac_idle_s: p.mac_idle_s,
                mac_console_user: p.mac_console_user,
                probe_ok: p.probe_ok,
                failed_probe: p.failed_probe.clone(),
                error: p.error.clone(),
                ..ProbeFacts::default()
            }
        }));
    }
}

// ------------------------------------------------------------------------------------------------ fake host

/// `FakeHost` with a chosen platform and a chosen process list (`None` = `read_ps` failed this tick).
#[derive(Clone)]
struct ProcHost {
    inner: FakeHost,
    platform: String,
    procs: Arc<Mutex<Option<Vec<Proc>>>>,
}

impl ProcHost {
    fn new(platform: &str, comms: Option<&[&str]>) -> Self {
        Self {
            inner: FakeHost::default(),
            platform: platform.to_string(),
            procs: Arc::new(Mutex::new(comms.map(procs_of))),
        }
    }
}

fn procs_of(comms: &[&str]) -> Vec<Proc> {
    comms
        .iter()
        .enumerate()
        .map(|(i, c)| {
            obj(json!({"pid": 4000 + i64::try_from(i).unwrap(), "ppid": 1, "rss_mb": 64.0, "cpu": 1.0,
                       "comm": c}))
        })
        .collect()
}

impl Host for ProcHost {
    fn kernel_log(&self) -> Option<String> {
        self.inner.kernel_log()
    }
    fn pmset(&self) -> Option<String> {
        self.inner.pmset()
    }
    fn service(&self) -> Option<String> {
        self.inner.service()
    }
    fn platform(&self) -> String {
        self.platform.clone()
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        self.inner.evidence_argvs()
    }
    fn parse_kernel_line(&self, line: &str) -> Option<Obj> {
        self.inner.parse_kernel_line(line)
    }
    fn memory_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError> {
        self.inner.memory_sample(now, ticks)
    }
    fn command_sample(
        &self,
        now: f64,
        ticks: Option<Value>,
    ) -> Result<(Obj, Option<Value>), MmError> {
        self.inner.command_sample(now, ticks)
    }
    fn check_readings(&self, now: f64) -> Result<Vec<String>, MmError> {
        self.inner.check_readings(now)
    }
    fn disk_free_gb(&self) -> Option<f64> {
        self.inner.disk_free_gb()
    }
    fn disk_total_gb(&self) -> Result<Option<f64>, MmError> {
        self.inner.disk_total_gb()
    }
    fn machine_facts(&self) -> Result<Value, MmError> {
        self.inner.machine_facts()
    }
    fn read_ps(&self) -> Option<Vec<Proc>> {
        self.procs.lock().unwrap().clone()
    }
    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
        self.inner.run(argv, timeout_s)
    }
    fn parse_pmset(&self, text: &str) -> Option<bool> {
        self.inner.parse_pmset(text)
    }
    fn pid_alive(&self, pid: i64) -> bool {
        self.inner.pid_alive(pid)
    }
    fn live_named(&self, procs: &[Proc], spec: &Obj) -> Result<Vec<Proc>, MmError> {
        self.inner.live_named(procs, spec)
    }
    fn file_writers(&self, query: &str, timeout_s: f64) -> Option<Vec<i64>> {
        self.inner.file_writers(query, timeout_s)
    }
    fn flock_held(&self, path: &Path) -> bool {
        self.inner.flock_held(path)
    }
    fn proc_argv(&self, pid: i64) -> Option<Vec<OsString>> {
        self.inner.proc_argv(pid)
    }
    fn proc_cwd(&self, pid: i64, timeout_s: f64) -> Option<String> {
        self.inner.proc_cwd(pid, timeout_s)
    }
    fn proc_interpreter(&self, pid: i64, launcher: &str) -> bool {
        self.inner.proc_interpreter(pid, launcher)
    }
    fn kill_children(&self) -> usize {
        self.inner.kill_children()
    }
    fn tail(&self, file: &Path, offset: Option<u64>) -> Box<dyn TailFile> {
        self.inner.tail(file, offset)
    }
}

// ------------------------------------------------------------------------------------------------ helpers

fn set_queue_busy(q: &FakeQueue, busy_count: usize, waiting_count: usize) {
    let busy: Vec<Value> = (0..busy_count)
        .map(|i| {
            json!({"slot": format!(".slot.{i}"), "mode": "S", "pid": null,
                   "label": format!("S job {i}"), "since": NOW - 60.0, "kind": null})
        })
        .collect();
    let tickets: Vec<Value> = (0..waiting_count)
        .map(|i| {
            json!({"name": format!("t{i}"), "mode": "S", "age_s": 60,
                   "label": format!("S waiting {i}"), "kind": null})
        })
        .collect();
    let mut r = q.read.lock().unwrap();
    r.insert("busy".into(), Value::Array(busy));
    r.insert("tickets".into(), Value::Array(tickets));
}

fn build_sup(f: &Fakes, host: ProcHost, clock: &Arc<Mutex<f64>>) -> Supervisor {
    let tc = Arc::clone(clock);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(Box::new(move |now, ticks| {
            let mut d = calm_sample(now);
            d.insert("free_pct".into(), json!(80.0));
            d.insert("load1".into(), json!(2));
            d.insert("load5".into(), json!(2));
            Ok::<_, MmError>((d, ticks))
        })),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    let mut deps: Deps = f.deps();
    deps.host = Arc::new(host);
    Supervisor::new(profile(json!({})), o, deps).unwrap()
}

/// A TOML string value.
fn toml_str(s: &str) -> String {
    format!("{s:?}")
}

const BASE: [(&str, &str); 4] = [
    ("slots.cores", "10"),
    ("slots.floor", "1"),
    ("slots.ceiling", "8"),
    ("schedule.ps_s", "10"),
];

/// BASE + `user_yield.enabled = true` (active_slots 3, drain_pairs 2) + `extra`.
fn enabled(extra: &[(&str, String)]) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = BASE
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    v.push(("user_yield.enabled".into(), "true".into()));
    v.push(("user_yield.active_slots".into(), "3".into()));
    v.push(("user_yield.drain_pairs".into(), "2".into()));
    v.extend(extra.iter().map(|(k, x)| ((*k).to_string(), x.clone())));
    v
}

fn write_settings(d: &TempData, kv: &[(String, String)]) {
    let pairs: Vec<(&str, &str)> = kv.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    d.settings(&pairs);
}

/// One case in the data folder `d` (settings already written): `ticks` ticks 30 s apart, the probe seam always
/// installed (no real probe runs); returns status.json `user_yield`.
fn one_case(
    d: &TempData,
    platform: &str,
    comms: Option<&[&str]>,
    probe: api::Probe,
    busy: usize,
    ticks: usize,
) -> Value {
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, busy, 1);
    let f = Fakes::new(Some(q));
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, ProcHost::new(platform, comms), &t);
    api::set_probe(&mut s, probe);
    for i in 0..ticks {
        if i > 0 {
            *t.lock().unwrap() += 30.0;
        }
        s.tick().unwrap();
    }
    d.json(&["status.json"])["user_yield"].clone()
}

fn reasons(uy: &Value) -> Vec<String> {
    uy["reasons"]
        .as_array()
        .unwrap_or_else(|| panic!("no reasons list: {uy}"))
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect()
}

// ------------------------------------------------------------------------------------------------ 5.5.3 yield_procs

#[test]
fn u4_s1_yield_procs_hit_miss_and_15_byte_truncated_comm_on_linux() {
    let procs = toml_str("steam,game-launcher-long-name");

    // hit: exact name
    let d = TempData::new();
    write_settings(&d, &enabled(&[("user_yield.yield_procs", procs.clone())]));
    let uy = one_case(
        &d,
        "linux",
        Some(&["bash", "steam"]),
        api::Probe::default(),
        2,
        1,
    );
    assert_eq!(
        (uy["state"].clone(), uy["cap"].clone()),
        (json!("USER_ACTIVE"), json!(3)),
        "{uy}"
    );
    assert!(reasons(&uy).iter().any(|r| r == "process steam"), "{uy}");
    drop(d);

    // miss: a longer name that starts with a listed name is not an exact match
    let d = TempData::new();
    write_settings(&d, &enabled(&[("user_yield.yield_procs", procs.clone())]));
    let uy = one_case(
        &d,
        "linux",
        Some(&["steamwebhelper", "bash", "game-launcher-x"]),
        api::Probe::default(),
        2,
        1,
    );
    assert_eq!(
        (uy["state"].clone(), uy["cap"].clone()),
        (json!("IDLE_FULL"), Value::Null),
        "{uy}"
    );
    drop(d);

    // Linux comm is cut to 15 bytes: `game-launcher-l` matches `game-launcher-long-name`
    let d = TempData::new();
    write_settings(&d, &enabled(&[("user_yield.yield_procs", procs.clone())]));
    let uy = one_case(
        &d,
        "linux",
        Some(&["bash", "game-launcher-l"]),
        api::Probe::default(),
        2,
        1,
    );
    assert_eq!(
        uy["state"],
        json!("USER_ACTIVE"),
        "15-byte truncated comm must match on Linux: {uy}"
    );
    assert!(
        reasons(&uy)
            .iter()
            .any(|r| r.starts_with("process game-launcher-l")),
        "reason names the process: {uy}"
    );
    drop(d);

    // a 15-byte comm that differs inside the first 15 bytes does not match
    let d = TempData::new();
    write_settings(&d, &enabled(&[("user_yield.yield_procs", procs)]));
    let uy = one_case(
        &d,
        "linux",
        Some(&["game-launcher-m"]),
        api::Probe::default(),
        2,
        1,
    );
    assert_eq!(uy["state"], json!("IDLE_FULL"), "{uy}");
}

#[test]
fn u4_s2_yield_procs_on_macos_exact_match_without_the_linux_cut() {
    let procs = toml_str("steam,game-launcher-long-name");
    let away = api::Probe {
        mac_idle_s: Some(900.0),
        mac_console_user: false,
        ..Default::default()
    };

    let d = TempData::new();
    write_settings(&d, &enabled(&[("user_yield.yield_procs", procs.clone())]));
    let uy = one_case(&d, "darwin", Some(&["steam"]), away.clone(), 2, 1);
    assert_eq!(
        uy["state"],
        json!("USER_ACTIVE"),
        "process hit counts on macOS too: {uy}"
    );
    assert!(reasons(&uy).iter().any(|r| r == "process steam"), "{uy}");
    drop(d);

    // the 15-byte cut is a Linux rule (comm truncation); on macOS the name must match exactly
    let d = TempData::new();
    write_settings(&d, &enabled(&[("user_yield.yield_procs", procs)]));
    let uy = one_case(&d, "darwin", Some(&["game-launcher-l"]), away, 2, 1);
    assert_eq!(uy["state"], json!("IDLE_FULL"), "{uy}");
}

#[test]
fn u4_s3_empty_yield_procs_is_no_probe_and_a_missing_list_is_unknown_procs() {
    // "" = off: a running `steam` does nothing, and a failed process list is not a probe failure
    for comms in [Some(&["steam"][..]), None] {
        let d = TempData::new();
        write_settings(&d, &enabled(&[]));
        let uy = one_case(&d, "linux", comms, api::Probe::default(), 2, 1);
        assert_eq!(
            (uy["state"].clone(), uy["cap"].clone()),
            (json!("IDLE_FULL"), Value::Null),
            "{comms:?}: {uy}"
        );
    }

    // yield_procs set and the process list not available this tick: UNKNOWN, failed probe `procs`
    let d = TempData::new();
    write_settings(
        &d,
        &enabled(&[("user_yield.yield_procs", toml_str("steam"))]),
    );
    let uy = one_case(&d, "linux", None, api::Probe::default(), 2, 1);
    assert_eq!(uy["state"], json!("UNKNOWN"), "{uy}");
    assert_eq!(
        uy["cap"],
        json!(3),
        "UNKNOWN keeps the USER_ACTIVE cap: {uy}"
    );
    assert!(
        reasons(&uy).iter().any(|r| r.contains("procs")),
        "the reason names the probe `procs`: {uy}"
    );
    drop(d); // the data folder lock is held until the TempData drops

    // an empty (but read) list is not a failure
    let d = TempData::new();
    write_settings(
        &d,
        &enabled(&[("user_yield.yield_procs", toml_str("steam"))]),
    );
    let uy = one_case(&d, "linux", Some(&[]), api::Probe::default(), 2, 1);
    assert_eq!(uy["state"], json!("IDLE_FULL"), "{uy}");
}

// ------------------------------------------------------------------------------------------------ 5.5.4 manual_flags

#[test]
fn u4_s4_manual_flag_file_dir_and_dangling_symlink_count_absent_does_not() {
    let kinds = ["file", "dir", "dangling-symlink"];
    for kind in kinds {
        let d = TempData::new();
        let flags = d.root.join("flags");
        std::fs::create_dir_all(&flags).unwrap();
        let present = flags.join(format!("on-{kind}"));
        let absent = flags.join("never-made");
        match kind {
            "file" => std::fs::write(&present, "").unwrap(),
            "dir" => std::fs::create_dir(&present).unwrap(),
            _ => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(flags.join("no-such-target"), &present).unwrap();
            }
        }
        let list = format!("{},{}", absent.display(), present.display());
        write_settings(
            &d,
            &enabled(&[("user_yield.manual_flags", toml_str(&list))]),
        );
        let uy = one_case(&d, "linux", Some(&["bash"]), api::Probe::default(), 2, 1);
        assert_eq!(
            (uy["state"].clone(), uy["cap"].clone()),
            (json!("USER_ACTIVE"), json!(3)),
            "{kind}: {uy}"
        );
        let want = format!("manual flag {}", present.display());
        assert!(
            reasons(&uy).contains(&want),
            "{kind}: reason {want:?}: {uy}"
        );
        assert!(
            !reasons(&uy).iter().any(|r| r.contains("never-made")),
            "an absent flag is no reason: {uy}"
        );
    }

    // only absent flags: no effect
    let d = TempData::new();
    let a = d.root.join("flags").join("a");
    let b = d.root.join("flags").join("b");
    write_settings(
        &d,
        &enabled(&[(
            "user_yield.manual_flags",
            toml_str(&format!("{},{}", a.display(), b.display())),
        )]),
    );
    let uy = one_case(&d, "linux", Some(&["bash"]), api::Probe::default(), 2, 1);
    assert_eq!(
        (uy["state"].clone(), uy["cap"].clone()),
        (json!("IDLE_FULL"), Value::Null),
        "{uy}"
    );
}

#[test]
fn u4_s5_manual_flag_and_process_hit_count_on_macos() {
    let d = TempData::new();
    let flag = d.root.join("mac-flag");
    std::fs::write(&flag, "").unwrap();
    write_settings(
        &d,
        &enabled(&[("user_yield.manual_flags", toml_str(flag.to_str().unwrap()))]),
    );
    let uy = one_case(
        &d,
        "darwin",
        Some(&["bash"]),
        api::Probe {
            mac_idle_s: Some(900.0),
            mac_console_user: true,
            ..Default::default()
        },
        2,
        1,
    );
    assert_eq!(uy["state"], json!("USER_ACTIVE"), "{uy}");
    assert!(
        reasons(&uy)
            .iter()
            .any(|r| *r == format!("manual flag {}", flag.display())),
        "{uy}"
    );
}

#[cfg(unix)]
#[test]
fn u4_s6_manual_flag_permission_error_is_unknown_manual_flags() {
    use std::os::unix::fs::PermissionsExt;
    let d = TempData::new();
    let locked = d.root.join("locked");
    std::fs::create_dir(&locked).unwrap();
    let flag = locked.join("flag");
    std::fs::write(&flag, "").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // put the mode back even when an assertion below panics, so the temp folder can be removed
    struct RestoreMode<'a>(&'a std::path::Path);
    impl Drop for RestoreMode<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    let _restore = RestoreMode(&locked);
    // root passes the permission check: then this case cannot be made, so it is skipped (said on stderr)
    let enforced = std::fs::symlink_metadata(&flag).is_err();
    if enforced {
        write_settings(
            &d,
            &enabled(&[("user_yield.manual_flags", toml_str(flag.to_str().unwrap()))]),
        );
        let uy = one_case(&d, "linux", Some(&["bash"]), api::Probe::default(), 2, 1);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            uy["state"],
            json!("UNKNOWN"),
            "an error other than not-found is a probe failure: {uy}"
        );
        assert_eq!(uy["cap"], json!(3), "{uy}");
        assert!(
            reasons(&uy).iter().any(|r| r.contains("manual_flags")),
            "the reason names the probe `manual_flags`: {uy}"
        );
    } else {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("u4_s6: skipped, the permission check is not enforced for this user");
    }
}

/// A flag path under a regular file gives ENOTDIR: a probe failure for every user, root included (review u4 N1).
#[cfg(unix)]
#[test]
fn u4_s6b_manual_flag_under_a_regular_file_is_unknown_manual_flags() {
    let d = TempData::new();
    let plain = d.root.join("plain-file");
    std::fs::write(&plain, "").unwrap();
    let flag = plain.join("flag");
    write_settings(
        &d,
        &enabled(&[("user_yield.manual_flags", toml_str(flag.to_str().unwrap()))]),
    );
    let uy = one_case(&d, "linux", Some(&["bash"]), api::Probe::default(), 2, 1);
    assert_eq!(
        uy["state"],
        json!("UNKNOWN"),
        "ENOTDIR is a probe failure: {uy}"
    );
    assert_eq!(uy["cap"], json!(3), "{uy}");
    assert!(
        reasons(&uy).iter().any(|r| r.contains("manual_flags")),
        "the reason names the probe `manual_flags`: {uy}"
    );
}

// ------------------------------------------------------------------------------------------------ 5.5.2 screen sleep

#[test]
fn u4_s7_all_monitors_asleep_ignores_the_session_but_not_a_process() {
    let asleep = vec!["card0-HDMI-A-1".to_string()];

    let d = TempData::new();
    write_settings(
        &d,
        &enabled(&[("user_yield.yield_procs", toml_str("steam"))]),
    );
    let uy = one_case(
        &d,
        "linux",
        Some(&["bash"]),
        api::Probe {
            asleep: asleep.clone(),
            persons: vec!["alice".into()],
            ..Default::default()
        },
        6,
        1,
    );
    assert_eq!(
        (uy["state"].clone(), uy["cap"].clone()),
        (json!("IDLE_FULL"), Value::Null),
        "{uy}"
    );
    drop(d);

    let d = TempData::new();
    write_settings(
        &d,
        &enabled(&[("user_yield.yield_procs", toml_str("steam"))]),
    );
    let uy = one_case(
        &d,
        "linux",
        Some(&["steam"]),
        api::Probe {
            asleep,
            persons: vec!["alice".into()],
            ..Default::default()
        },
        6,
        1,
    );
    assert_eq!(uy["state"], json!("USER_ACTIVE"), "{uy}");
    drop(d);

    // one awake, one asleep, busy above the target: the drain runs on the awake one
    let d = TempData::new();
    write_settings(&d, &enabled(&[]));
    let uy = one_case(
        &d,
        "linux",
        Some(&["bash"]),
        api::Probe {
            awake: vec!["card0-DP-1".into()],
            asleep: vec!["card0-HDMI-A-1".into()],
            ..Default::default()
        },
        8,
        1,
    );
    assert_eq!(uy["state"], json!("MONITOR_DRAINING"), "{uy}");
}

// ------------------------------------------------------------------------------------------------ 5.5.5 safe-off

/// The top-level status.json keys of the U3 base for this fake machine (as in capacity_supervisor.rs).
const BASE_STATUS_KEYS: [&str; 21] = [
    "alerts",
    "busy",
    "calls",
    "disk_gb",
    "facts",
    "heartbeat",
    "idle_minutes",
    "kind",
    "machine_id",
    "mode",
    "readings",
    "reasons",
    "red_since",
    "sampler",
    "schema_version",
    "slots",
    "slots_would",
    "state",
    "time",
    "user_yield",
    "waiting",
];

/// status.json text and the decisions log after 3 ticks; `new_keys` sets the U4 keys (with a present flag file and
/// a running listed process) but leaves the feature disabled.
fn safe_off_run(new_keys: bool) -> (String, String) {
    let d = TempData::new();
    let mut kv: Vec<(String, String)> = BASE
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    if new_keys {
        let flag = d.root.join("present-flag");
        std::fs::write(&flag, "").unwrap();
        kv.push(("user_yield.enabled".into(), "false".into()));
        kv.push(("user_yield.yield_procs".into(), toml_str("steam,gamescope")));
        kv.push((
            "user_yield.manual_flags".into(),
            toml_str(flag.to_str().unwrap()),
        ));
    }
    write_settings(&d, &kv);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 6, 1);
    let f = Fakes::new(Some(q));
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(
        &f,
        // the macOS fake host, as in capacity_supervisor.rs (BASE_STATUS_KEYS); names match exactly there
        ProcHost::new("darwin", Some(&["steam", "gamescope", "bash"])),
        &t,
    );
    let calls = Arc::new(Mutex::new(0usize));
    let c = Arc::clone(&calls);
    s.seams.user_yield_probe = Some(Box::new(move || {
        *c.lock().unwrap() += 1;
        mm_super::user_yield::ProbeFacts {
            probe_ok: true,
            ..Default::default()
        }
    }));
    for i in 0..3 {
        if i > 0 {
            *t.lock().unwrap() += 30.0;
        }
        s.tick().unwrap();
    }
    assert_eq!(*calls.lock().unwrap(), 0, "disabled: the probe never runs");
    (d.read(&["status.json"]), d.decisions())
}

#[test]
fn u4_s8_safe_off_status_json_identical_with_the_new_keys_set_and_only_the_null_key_added() {
    let (a, a_log) = safe_off_run(false);
    let (b, b_log) = safe_off_run(true);
    assert!(!a.is_empty(), "status.json written");
    assert_eq!(
        a, b,
        "disabled: yield_procs / manual_flags change no byte of status.json"
    );
    assert_eq!(a_log, b_log, "disabled: the decisions log is the same");

    let st = mm_base::pyjson::loads(&a).unwrap();
    let keys: Vec<&str> = st.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys, BASE_STATUS_KEYS,
        "the U3 base key set, nothing new at the top level"
    );
    assert_eq!(
        st["user_yield"],
        json!({"state": "OFF", "cap": null, "reasons": [], "drain_eta_s": null, "since": null, KEY: null}),
        "the U3 OFF object plus only `last_active_epoch: null`"
    );
}

// ------------------------------------------------------------------------------------------------ 5.5.6 last_active_epoch

fn ctl_epoch(d: &TempData) -> Value {
    d.json(&["state", "controller.json"])["controller"]["user_yield"]
        .get(KEY)
        .cloned()
        .unwrap_or(Value::Null)
}

#[test]
fn u4_s9_last_active_epoch_set_kept_through_idle_and_a_restart_set_on_unknown_null_when_disabled() {
    let d = TempData::new();
    write_settings(&d, &enabled(&[]));
    let t = Arc::new(Mutex::new(NOW));
    let probe = Arc::new(Mutex::new(api::Probe {
        persons: vec!["alice".into()],
        ..Default::default()
    }));

    let make = |d: &TempData| {
        let q = FakeQueue::new(&d.file(&["queue"]), 8);
        set_queue_busy(&q, 2, 0);
        let f = Fakes::new(Some(q));
        let mut s = build_sup(&f, ProcHost::new("linux", Some(&["bash"])), &t);
        let p = Arc::clone(&probe);
        s.seams.user_yield_probe = Some(Box::new(move || {
            let p = p.lock().unwrap().clone();
            mm_super::user_yield::ProbeFacts {
                monitors: p.awake,
                persons: p.persons,
                probe_ok: p.probe_ok,
                failed_probe: p.failed_probe,
                error: p.error,
                ..Default::default()
            }
        }));
        (s, f)
    };

    // run 1: a person -> USER_ACTIVE, last_active_epoch = this tick, in status.json and controller.json
    {
        let (mut s, _f) = make(&d);
        s.tick().unwrap();
        let uy = d.json(&["status.json"])["user_yield"].clone();
        assert_eq!(uy["state"], json!("USER_ACTIVE"), "{uy}");
        assert_eq!(uy[KEY], json!(NOW_I), "set on USER_ACTIVE: {uy}");
        assert_eq!(ctl_epoch(&d), json!(NOW_I), "kept in controller.json");

        // the person leaves (with ps_s 10 the probe runs on the next tick): IDLE_FULL keeps the time
        *probe.lock().unwrap() = api::Probe::default();
        *t.lock().unwrap() += 30.0;
        s.tick().unwrap();
        let uy = d.json(&["status.json"])["user_yield"].clone();
        assert_eq!(uy["state"], json!("IDLE_FULL"), "{uy}");
        assert_eq!(
            uy[KEY],
            json!(NOW_I),
            "not cleared when the person leaves: {uy}"
        );
    }

    // run 2 (a restart): still IDLE_FULL, the time survives through controller.json
    *t.lock().unwrap() += 30.0;
    {
        let (mut s, _f) = make(&d);
        s.tick().unwrap();
        let uy = d.json(&["status.json"])["user_yield"].clone();
        assert_eq!(uy["state"], json!("IDLE_FULL"), "{uy}");
        assert_eq!(uy[KEY], json!(NOW_I), "survives a supervisor restart: {uy}");

        // a failed probe run: UNKNOWN sets the time (fails toward the person)
        *probe.lock().unwrap() = api::Probe {
            probe_ok: false,
            failed_probe: Some("loginctl".into()),
            error: Some("exit 1".into()),
            ..Default::default()
        };
        *t.lock().unwrap() += 30.0;
        s.tick().unwrap();
        let uy = d.json(&["status.json"])["user_yield"].clone();
        assert_eq!(uy["state"], json!("UNKNOWN"), "{uy}");
        assert_eq!(uy[KEY], json!(NOW_I + 90), "set on UNKNOWN: {uy}");

        // the feature turned off: null in status.json
        write_settings(&d, &{
            let mut v = enabled(&[]);
            v.retain(|(k, _)| k != "user_yield.enabled");
            v.push(("user_yield.enabled".into(), "false".into()));
            v
        });
        *t.lock().unwrap() += 30.0;
        s.tick().unwrap();
        let uy = d.json(&["status.json"])["user_yield"].clone();
        assert_eq!(uy["state"], json!("OFF"), "{uy}");
        assert_eq!(uy[KEY], Value::Null, "null with enabled = false: {uy}");
    }
}

fn write_controller(d: &TempData, text: &str) {
    std::fs::write(d.file(&["state", "controller.json"]), text).unwrap();
}

#[test]
fn u4_s10_invalid_stored_last_active_epoch_repaired_to_null() {
    for bad in ["\"1800000000\"", "-5", "1.5", "true"] {
        let d = TempData::new();
        write_settings(&d, &enabled(&[]));
        write_controller(
            &d,
            &format!(
                "{{\"controller\": {{\"last_change\": {lc}, \"green_since\": {lc}, \"demand_since\": null, \
                 \"user_yield\": {{\"state\": \"IDLE_FULL\", \"since\": {lc}, \"drain_since\": null, \
                 \"restore_to\": null, \"last_ramp_at\": null, \"unknown_ticks\": 0, \"{KEY}\": {bad}}}}}, \
                 \"virtual_slots\": 6}}",
                lc = NOW - 600.0
            ),
        );
        let uy = one_case(&d, "linux", Some(&["bash"]), api::Probe::default(), 2, 1);
        assert_eq!(uy["state"], json!("IDLE_FULL"), "{bad}: {uy}");
        assert_eq!(
            uy[KEY],
            Value::Null,
            "stored {bad} is repaired to null in status.json: {uy}"
        );
        assert!(
            ctl_epoch(&d).is_null(),
            "stored {bad} is repaired to null in controller.json: {}",
            ctl_epoch(&d)
        );
    }
}

#[test]
fn u4_s11_nan_stored_last_active_epoch_ends_as_null() {
    // A `Value` cannot hold NaN: controller.json with NaN does not read (the existing unreadable-controller path).
    // The tick still works and the status value is null.
    let d = TempData::new();
    write_settings(&d, &enabled(&[]));
    write_controller(
        &d,
        &format!(
            "{{\"controller\": {{\"user_yield\": {{\"state\": \"USER_ACTIVE\", \"{KEY}\": NaN}}}}, \"virtual_slots\": 6}}"
        ),
    );
    let uy = one_case(&d, "linux", Some(&["bash"]), api::Probe::default(), 2, 1);
    assert_eq!(uy["state"], json!("IDLE_FULL"), "{uy}");
    assert_eq!(uy[KEY], Value::Null, "{uy}");
}

// ------------------------------------------------------------------------------------------------ schemas

fn schema(name: &str) -> Value {
    let dir: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas");
    mm_alerts::schema::load_from(&dir, name).unwrap()
}

#[test]
fn u4_s12_status_and_resources_schemas_accept_int_and_null_only() {
    // a real status.json from an active tick passes the status schema
    let d = TempData::new();
    write_settings(
        &d,
        &enabled(&[("user_yield.yield_procs", toml_str("steam"))]),
    );
    let _ = one_case(&d, "linux", Some(&["steam"]), api::Probe::default(), 2, 1);
    let st = d.json(&["status.json"]);
    assert_eq!(st["user_yield"][KEY], json!(NOW_I), "{st}");
    let status_schema = schema("status");
    let p = mm_alerts::schema::validate(&st, &status_schema).unwrap();
    assert!(p.is_empty(), "status.json with an int {KEY} passes: {p:?}");

    let resources_schema = schema("resource");
    let resources_doc = |v: Value| {
        json!({"kind": "resources", "time": NOW, "machine_id": "test-machine", "schema_version": 1,
               "resources": [],
               "user_yield": {"state": "USER_ACTIVE", "cap": 3, "reasons": ["process steam"],
                              "drain_eta_s": null, "since": NOW, KEY: v}})
    };

    for ok in [json!(NOW_I), Value::Null] {
        let mut s2 = st.clone();
        s2["user_yield"][KEY] = ok.clone();
        let p = mm_alerts::schema::validate(&s2, &status_schema).unwrap();
        assert!(p.is_empty(), "status schema accepts {KEY}={ok}: {p:?}");
        let p = mm_alerts::schema::validate(&resources_doc(ok.clone()), &resources_schema).unwrap();
        assert!(p.is_empty(), "resources schema accepts {KEY}={ok}: {p:?}");
    }
    for bad in [json!("1800000000"), json!(1.5), json!(true), json!([1])] {
        let mut s2 = st.clone();
        s2["user_yield"][KEY] = bad.clone();
        let p = mm_alerts::schema::validate(&s2, &status_schema).unwrap();
        assert!(!p.is_empty(), "status schema refuses {KEY}={bad}");
        let p =
            mm_alerts::schema::validate(&resources_doc(bad.clone()), &resources_schema).unwrap();
        assert!(!p.is_empty(), "resources schema refuses {KEY}={bad}");
    }
}
