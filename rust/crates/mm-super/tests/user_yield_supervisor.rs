// SPDX-License-Identifier: Apache-2.0
//! U1 supervisor integration tests: defaults (T1), controller state repair & restart (T7),
//! USER_YIELD alert (T8), banner safety & content (T9), and the U2 polish P-tests (contract 2.6: N-A, N-B in T14,
//! N-C, N-E), and U5 `count_own_user` (contract 6.2, tests 6.4.4 and 6.4.5: the fake Host takes the new
//! `count_own_user` argument and records it), and U5b `headless_remote_only` (contract 7.3, tests 7.1 safe-off and
//! 7.5.6: the seam's `remote_persons` reach the decision).
//!
//! Signature assumptions not fixed verbatim in the specification are isolated in `mod api` below, in one block.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::*;
use mm_base::MmError;
use mm_super::deps::{Deps, Host, Obj, Proc, TailFile};
use mm_super::user_yield::ProbeFacts;
use mm_super::{Options, Supervisor};
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;

/// Single-site adapter for every open Rust signature in `mm-super`.
mod api {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use mm_base::MmError;
    use mm_super::Supervisor;
    use mm_super::user_yield::{BannerParams, ProbeFacts, format_banner, write_banner};

    /// Fixed probe output fed through `Supervisor::seams.user_yield_probe` (hermetic; never spawns).
    #[derive(Debug, Clone)]
    pub struct FakeProbeOut {
        pub monitors: Vec<String>,
        pub persons: Vec<String>,
        pub mac_idle_s: Option<f64>,
        pub mac_console_user: bool,
        pub mac_locked: bool,
        pub probe_ok: bool,
        pub failed_probe: Option<String>,
        pub error: Option<String>,
    }

    impl Default for FakeProbeOut {
        fn default() -> Self {
            Self {
                monitors: Vec::new(),
                persons: Vec::new(),
                mac_idle_s: None,
                mac_console_user: false,
                mac_locked: false,
                probe_ok: true,
                failed_probe: None,
                error: None,
            }
        }
    }

    /// Installs a counting `user_yield` probe seam on `sup`.
    pub fn set_probe_seam(
        sup: &mut Supervisor,
        calls: Arc<AtomicUsize>,
        producer: impl FnMut() -> FakeProbeOut + Send + 'static,
    ) {
        let mut prod = producer;
        sup.seams.user_yield_probe = Some(Box::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            let p = prod();
            ProbeFacts {
                monitors: p.monitors,
                persons: p.persons,
                mac_idle_s: p.mac_idle_s,
                mac_console_user: p.mac_console_user,
                mac_locked: p.mac_locked,
                probe_ok: p.probe_ok,
                failed_probe: p.failed_probe,
                error: p.error,
                ..ProbeFacts::default()
            }
        }));
    }

    /// Formats banner text per the U1 banner specification.
    pub fn banner_text(
        state: &str,
        drain_pairs: i64,
        busy: i64,
        ceiling: i64,
        cap: Option<i64>,
        drain_eta_s: Option<i64>,
        failed_probe: Option<&str>,
    ) -> String {
        format_banner(&BannerParams {
            state: state.to_string(),
            drain_pairs,
            busy,
            ceiling,
            cap,
            drain_eta_s,
            failed_probe: failed_probe.map(str::to_string),
        })
    }

    /// Writes banner atomically inside `data_dir`, refusing `/`, `..`, and symlinks (`O_NOFOLLOW`), mode 0644.
    pub fn banner_write(data_dir: &Path, banner_file: &str, text: &str) -> Result<(), MmError> {
        write_banner(data_dir, banner_file, text)
    }
}

/// Wraps `FakeHost` to override platform ("linux" / "darwin") and count `Host::run` and `Host::probe_user_yield`.
/// It also records the `count_own_user` value of each `Host::probe_user_yield` call (U5, contract 6.2).
#[derive(Clone)]
struct CountingHost {
    inner: FakeHost,
    platform: String,
    run_calls: Arc<AtomicUsize>,
    probe_user_yield_calls: Arc<AtomicUsize>,
    count_own_user_seen: Arc<Mutex<Vec<bool>>>,
}

impl CountingHost {
    fn new(platform: &str) -> Self {
        Self {
            inner: FakeHost::default(),
            platform: platform.to_string(),
            run_calls: Arc::new(AtomicUsize::new(0)),
            probe_user_yield_calls: Arc::new(AtomicUsize::new(0)),
            count_own_user_seen: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Host for CountingHost {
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
        self.inner.read_ps()
    }
    fn run(&self, argv: &[String], timeout_s: f64) -> (Option<i64>, String) {
        self.run_calls.fetch_add(1, Ordering::SeqCst);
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
    fn probe_user_yield(
        &self,
        _timeout_s: f64,
        _ignore_users: &str,
        count_own_user: bool,
    ) -> mm_super::user_yield::ProbeFacts {
        self.probe_user_yield_calls.fetch_add(1, Ordering::SeqCst);
        self.count_own_user_seen
            .lock()
            .unwrap()
            .push(count_own_user);
        mm_super::user_yield::ProbeFacts {
            probe_ok: true,
            ..Default::default()
        }
    }
}

fn set_queue_busy(q: &FakeQueue, busy_count: usize, waiting_count: usize) {
    let busy: Vec<Value> = (0..busy_count)
        .map(|i| {
            json!({
                "slot": format!(".slot.{i}"),
                "mode": "S",
                "pid": null,
                "label": format!("S job {i}"),
                "since": NOW - 60.0,
                "kind": null
            })
        })
        .collect();
    let tickets: Vec<Value> = (0..waiting_count)
        .map(|i| {
            json!({
                "name": format!("t{i}"),
                "mode": "S",
                "age_s": 60,
                "label": format!("S waiting {i}"),
                "kind": null
            })
        })
        .collect();
    let mut r = q.read.lock().unwrap();
    r.insert("busy".into(), Value::Array(busy));
    r.insert("tickets".into(), Value::Array(tickets));
}

fn deps_with_host(f: &Fakes, host: CountingHost) -> Deps {
    let mut deps = f.deps();
    deps.host = Arc::new(host);
    deps
}

fn build_sup(f: &Fakes, host: CountingHost, clock: &Arc<Mutex<f64>>, free_pct: f64) -> Supervisor {
    let tc = Arc::clone(clock);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(Box::new(move |now, ticks| {
            let mut d = calm_sample(now);
            d.insert("free_pct".into(), json!(free_pct));
            d.insert("load1".into(), json!(2));
            d.insert("load5".into(), json!(2));
            Ok::<_, MmError>((d, ticks))
        })),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(json!({})), o, deps_with_host(f, host)).unwrap()
}

// ------------------------------------------------------------------------------------------------ T1: Defaults

#[test]
fn t1_defaults_disabled_zero_probes_off_status_and_identical_slots() {
    let d = TempData::new();
    // Default user_yield.enabled is false (not set in settings.toml).
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("slots.green_free_pct", "50"),
        ("slots.raise_green_minutes", "5"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 6);
    set_queue_busy(&q, 10, 3);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let run_calls = Arc::clone(&host.run_calls);
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let t = Arc::new(Mutex::new(NOW));

    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::clone(&probe_calls), || api::FakeProbeOut {
        monitors: vec!["card0-HDMI-A-1".into()],
        persons: vec!["alice".into()],
        ..Default::default()
    });

    // Run 3 ticks spanning schedule.ps_s (30s): probes must NEVER be called.
    for _ in 0..3 {
        s.tick().unwrap();
        *t.lock().unwrap() += 30.0;
    }

    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        0,
        "enabled=false must never invoke user_yield probes"
    );
    assert_eq!(
        run_calls.load(Ordering::SeqCst),
        0,
        "enabled=false must never spawn external commands"
    );

    // status.json has the exact OFF object.
    let status = d.json(&["status.json"]);
    assert_eq!(
        status["user_yield"],
        json!({
            "state": "OFF",
            "cap": null,
            "reasons": [],
            "drain_eta_s": null,
            "since": null,
            "last_active_epoch": null
        }),
        "status.json user_yield mismatch (U4 5.3 adds last_active_epoch: null): {status}"
    );

    // No USER_YIELD alert raised.
    assert!(
        !d.names().iter().any(|n| n == "USER_YIELD"),
        "USER_YIELD alert must not fire when disabled"
    );
}

#[test]
fn t1_defaults_supervisor_slot_decisions_identical_to_base() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("slots.green_free_pct", "50"),
        ("slots.raise_green_minutes", "5"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 6);
    set_queue_busy(&q, 10, 3);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let k = Arc::new(Mutex::new(0usize));
    let (tc, kc) = (Arc::clone(&t), Arc::clone(&k));
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(Box::new(move |now, ticks| {
            let mut sample = calm_sample(now);
            let step = *kc.lock().unwrap();
            sample.insert(
                "free_pct".into(),
                json!(if step == 0 { 49.0 } else { 56.0 }),
            );
            sample.insert("load1".into(), json!(2));
            sample.insert("load5".into(), json!(2));
            Ok::<_, MmError>((sample, ticks))
        })),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    let mut s = Supervisor::new(profile(json!({})), o, deps_with_host(&f, host)).unwrap();
    for step in 0..20 {
        *k.lock().unwrap() = step;
        s.tick().unwrap();
        *t.lock().unwrap() += 60.0;
    }
    let log = d.decisions();
    let lines: Vec<&str> = log.lines().filter(|l| l.contains("WOULD slots")).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("WOULD slots 6 -> 5: AMBER"), "{lines:?}");
    assert!(lines[1].contains("WOULD slots 5 -> 6: GREEN"), "{lines:?}");
}

// ------------------------------------------------------------------------------------------------ T7: Controller state

#[test]
fn t7_invalid_user_yield_controller_state_repaired_and_named_in_slot_state() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "8"),
        ("user_yield.enabled", "true"),
    ]);
    // Write a controller.json whose controller.user_yield is invalid.
    let ctl = d.file(&["state", "controller.json"]);
    std::fs::write(
        &ctl,
        serde_json::to_string(&json!({
            "controller": {
                "last_change": NOW - 600.0,
                "green_since": NOW - 600.0,
                "demand_since": null,
                "user_yield": "corrupt-not-an-object"
            },
            "virtual_slots": 6
        }))
        .unwrap(),
    )
    .unwrap();

    let q = FakeQueue::new(&d.file(&["queue"]), 6);
    set_queue_busy(&q, 2, 0);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(
        &mut s,
        Arc::new(AtomicUsize::new(0)),
        api::FakeProbeOut::default,
    );

    s.tick().unwrap();

    // Repaired and named in existing SLOT_STATE alert (no new alert key).
    let held_text = s.state["held"]
        .get("SLOT_STATE")
        .and_then(|h| h["text"].as_str())
        .unwrap_or("");
    assert!(
        held_text.contains("slot controller state invalid:") && held_text.contains("user_yield"),
        "expected SLOT_STATE naming user_yield, got {held_text:?}"
    );
    assert!(
        !d.names().iter().any(|n| n == "USER_YIELD"),
        "invalid controller state must use SLOT_STATE, not a new USER_YIELD alert"
    );
}

#[test]
fn t7_restart_preserves_restore_to_and_resumes_ramp_up() {
    let d = TempData::new();
    let slots_file = d.root.join("test-slots");
    std::fs::write(&slots_file, "8\n").unwrap();
    let sf = format!("{:?}", slots_file.to_str().unwrap());
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "10"),
        ("mode.observe", "false"),
        ("mode.slot_writes", "\"test\""),
        ("mode.slots_file", &sf),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
        ("user_yield.ramp_up_step_s", "60"),
    ]);

    let t = Arc::new(Mutex::new(NOW));

    // Supervisor run #1: user is active -> drops slots 8 -> 4, saves restore_to = 8 to controller.json.
    {
        let q = FakeQueue::new(&d.file(&["queue"]), 8);
        set_queue_busy(&q, 8, 0);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let mut s = build_sup(&f, host, &t, 80.0);
        api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), || {
            api::FakeProbeOut {
                persons: vec!["alice".into()],
                ..Default::default()
            }
        });
        s.tick().unwrap();
        assert_eq!(std::fs::read_to_string(&slots_file).unwrap(), "4\n");
    }

    // Supervisor run #2 (simulated restart): user leaves -> restores toward 8 by +1 per 60s in GREEN.
    *t.lock().unwrap() += 60.0;
    {
        let q = FakeQueue::new(&d.file(&["queue"]), 4);
        set_queue_busy(&q, 0, 0);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let mut s = build_sup(&f, host, &t, 80.0);
        api::set_probe_seam(
            &mut s,
            Arc::new(AtomicUsize::new(0)),
            api::FakeProbeOut::default,
        );
        // first tick after the person left: the cap ends now, so no step yet (the first step comes one
        // ramp_up_step_s after the cap ends)
        s.tick().unwrap();
        assert_eq!(
            std::fs::read_to_string(&slots_file).unwrap(),
            "4\n",
            "no jump on the tick the cap ends"
        );
        *t.lock().unwrap() += 60.0;
        s.tick().unwrap();
        // on failure, show the machine state and the user_yield object this tick saw (ramp-up is GREEN only)
        let status = std::fs::read_to_string(d.file(&["status.json"])).unwrap_or_default();
        let st: Value = serde_json::from_str(&status).unwrap_or(Value::Null);
        assert_eq!(
            std::fs::read_to_string(&slots_file).unwrap(),
            "5\n",
            "restarted supervisor must keep restore_to=8 and ramp 4 -> 5; status state={} user_yield={}",
            st["state"],
            st["user_yield"]
        );
    }
}

// ------------------------------------------------------------------------------------------------ T8: USER_YIELD alert

#[test]
fn t8_user_yield_alert_after_three_unknown_ticks_masked_and_cleared_on_recovery() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.ps_s", "10"),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let fail = Arc::new(Mutex::new(true));
    let fail_c = Arc::clone(&fail);

    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), move || {
        if *fail_c.lock().unwrap() {
            api::FakeProbeOut {
                probe_ok: false,
                failed_probe: Some("loginctl".into()),
                error: Some("exit 1: TOKEN=supersecretvalue99".into()),
                ..Default::default()
            }
        } else {
            api::FakeProbeOut::default()
        }
    });

    // Tick 1: UNKNOWN, cap applied, NO USER_YIELD alert yet.
    s.tick().unwrap();
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("UNKNOWN")
    );
    assert_eq!(d.json(&["status.json"])["user_yield"]["cap"], json!(4));
    assert!(
        !d.names().iter().any(|n| n == "USER_YIELD"),
        "tick 1 must not raise USER_YIELD"
    );

    // Tick 2: still UNKNOWN, still NO USER_YIELD alert.
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    assert!(
        !d.names().iter().any(|n| n == "USER_YIELD"),
        "tick 2 must not raise USER_YIELD"
    );

    // Tick 3: 3rd UNKNOWN tick -> USER_YIELD (ATTENTION) raised, names failed probe, secret masked!
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    let pushed = d.pushed();
    let alert = pushed
        .iter()
        .find(|r| r["name"] == json!("USER_YIELD"))
        .unwrap_or_else(|| panic!("tick 3 must raise USER_YIELD; pushed={pushed:?}"));
    assert_eq!(alert["level"], json!("ATTENTION"));
    let text = alert["text"].as_str().unwrap_or("");
    assert!(
        text.contains("loginctl"),
        "alert text must name the failed probe: {text:?}"
    );
    assert!(
        !text.contains("supersecretvalue99"),
        "secret in probe error must be masked by mm_base::text::mask: {text:?}"
    );

    // Tick 4: probe recovers -> IDLE_FULL, USER_YIELD cleared.
    *fail.lock().unwrap() = false;
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("IDLE_FULL")
    );
    let held_uy = s.state["held"].get("USER_YIELD");
    assert!(
        held_uy.is_none() || held_uy == Some(&Value::Null),
        "good tick must clear held USER_YIELD: {held_uy:?}"
    );
}

#[test]
fn t8_user_yield_alert_never_raised_for_non_unknown_states() {
    let states: Vec<api::FakeProbeOut> = vec![
        api::FakeProbeOut::default(), // IDLE_FULL
        api::FakeProbeOut {
            monitors: vec!["card0-HDMI-A-1".into()],
            ..Default::default()
        }, // MONITOR_DRAINING / MONITOR_READY
        api::FakeProbeOut {
            monitors: vec!["card0-HDMI-A-1".into()],
            persons: vec!["alice".into()],
            ..Default::default()
        }, // USER_ACTIVE
    ];

    for probe in states {
        let d = TempData::new();
        d.settings(&[
            ("slots.cores", "10"),
            ("slots.floor", "2"),
            ("slots.ceiling", "8"),
            ("schedule.ps_s", "10"),
            ("user_yield.enabled", "true"),
        ]);
        let q = FakeQueue::new(&d.file(&["queue"]), 8);
        set_queue_busy(&q, 8, 0);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let t = Arc::new(Mutex::new(NOW));
        let mut s = build_sup(&f, host, &t, 80.0);
        let p = probe.clone();
        api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), move || p.clone());
        for _ in 0..5 {
            s.tick().unwrap();
            *t.lock().unwrap() += 30.0;
        }
        assert!(
            !d.names().iter().any(|n| n == "USER_YIELD"),
            "USER_YIELD must never be raised for {probe:?}"
        );
    }
}

// ------------------------------------------------------------------------------------------------ T9: Banner

#[test]
fn t9_banner_off_by_default() {
    let d = TempData::new();
    // enabled = true, banner_file left at default ""
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("user_yield.enabled", "true"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), || {
        api::FakeProbeOut {
            persons: vec!["alice".into()],
            ..Default::default()
        }
    });
    s.tick().unwrap();

    // No banner file created in data folder (only standard mm files).
    for entry in std::fs::read_dir(&d.data).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains("banner"),
            "no banner file should exist when banner_file is empty: found {name}"
        );
    }
}

#[test]
fn t9_banner_refuses_traversal_slashes_and_symlinks() {
    let d = TempData::new();
    let outside = d.root.join("outside-target.txt");
    std::fs::write(&outside, "untouched").unwrap();

    // Path traversal and subdirectory paths must be refused.
    for bad in [
        "../x",
        "../outside-target.txt",
        "a/b",
        "/tmp/mm-banner-bad",
        "..",
        "",
    ] {
        assert!(
            api::banner_write(&d.data, bad, "IDLE: full ceiling 8.\n").is_err(),
            "banner_write must refuse {bad:?}"
        );
    }
    assert!(!d.root.join("x").exists());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");

    // Symlink target inside data folder must be refused (O_NOFOLLOW) and target left untouched.
    let link = d.file(&["banner.txt"]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(
        api::banner_write(
            &d.data,
            "banner.txt",
            "USER_ACTIVE: cap 4 of 8 while you work.\n"
        )
        .is_err(),
        "banner_write must refuse symlink target"
    );
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "untouched",
        "symlink target must never be overwritten"
    );
}

#[test]
fn t9_banner_atomic_mode_0644_and_exact_content_per_state() {
    // 1) Exact text format per state (plain words, no host names).
    assert_eq!(
        api::banner_text("MONITOR_DRAINING", 2, 7, 8, Some(6), Some(150), None).trim(),
        "DRAINING: freeing 4 cores for the desktop. Busy 7/8, cap 6. About 150 s. You can log in now; running timed jobs may then end incomplete."
    );
    assert_eq!(
        api::banner_text("MONITOR_READY", 2, 4, 8, Some(6), None, None).trim(),
        "READY: 4 cores free. You can log in."
    );
    assert_eq!(
        api::banner_text("USER_ACTIVE", 2, 4, 8, Some(4), None, None).trim(),
        "USER_ACTIVE: cap 4 of 8 while you work."
    );
    assert_eq!(
        api::banner_text("IDLE_FULL", 2, 0, 8, None, None, None).trim(),
        "IDLE: full ceiling 8."
    );
    assert_eq!(
        api::banner_text("UNKNOWN", 2, 0, 8, Some(4), None, Some("loginctl")).trim(),
        "UNKNOWN: probe failed (loginctl); cap 4."
    );

    // 2) Atomic write inside data folder with mode 0644 and no leftover temp files.
    let d = TempData::new();
    let body = "USER_ACTIVE: cap 4 of 8 while you work.\n";
    api::banner_write(&d.data, "user-yield.txt", body).unwrap();
    let target = d.file(&["user-yield.txt"]);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::symlink_metadata(&target)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644, "banner file mode must be 0644, got {mode:#o}");
    }
    for entry in std::fs::read_dir(&d.data).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".tmp"), "leftover temp file {name}");
    }

    // 3) End-to-end supervisor updates the banner file on state changes.
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.ps_s", "10"),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
        ("user_yield.drain_pairs", "2"),
        ("user_yield.drain_eta_default_s", "180"),
        ("user_yield.banner_file", "\"yield-banner.txt\""),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 7, 0);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let mode = Arc::new(Mutex::new(0usize));
    let mode_c = Arc::clone(&mode);

    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), move || {
        match *mode_c.lock().unwrap() {
            0 => api::FakeProbeOut {
                monitors: vec!["card0-HDMI-A-1".into()],
                ..Default::default()
            }, // MONITOR_DRAINING
            1 => api::FakeProbeOut {
                monitors: vec!["card0-HDMI-A-1".into()],
                persons: vec!["alice".into()],
                ..Default::default()
            }, // USER_ACTIVE
            _ => api::FakeProbeOut::default(), // IDLE_FULL
        }
    });

    // Tick 1: MONITOR_DRAINING
    s.tick().unwrap();
    let b1 = std::fs::read_to_string(d.file(&["yield-banner.txt"])).unwrap();
    assert!(
        b1.contains("DRAINING: freeing 4 cores for the desktop."),
        "{b1:?}"
    );

    // Tick 2: USER_ACTIVE
    *mode.lock().unwrap() = 1;
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    let b2 = std::fs::read_to_string(d.file(&["yield-banner.txt"])).unwrap();
    assert_eq!(b2.trim(), "USER_ACTIVE: cap 4 of 8 while you work.");

    // Tick 3: IDLE_FULL
    *mode.lock().unwrap() = 2;
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    let b3 = std::fs::read_to_string(d.file(&["yield-banner.txt"])).unwrap();
    assert_eq!(b3.trim(), "IDLE: full ceiling 8.");
}

// ------------------------------------------------------------------------------------------------ T14: Non-object controller & invalid user_yield

#[test]
fn t14_non_object_controller_with_user_yield_enabled_holds_slot_state_and_no_raise() {
    for bad_ctl in [Value::Null, json!([]), json!(0), json!("")] {
        let d = TempData::new();
        let slots_file = d.root.join("test-slots");
        std::fs::write(&slots_file, "6\n").unwrap();
        let sf = format!("{:?}", slots_file.to_str().unwrap());
        d.settings(&[
            ("slots.cores", "10"),
            ("slots.floor", "2"),
            ("slots.ceiling", "10"),
            ("slots.raise_green_minutes", "5"),
            ("slots.raise_hold_after_down_minutes", "15"),
            ("mode.observe", "false"),
            ("mode.slot_writes", "\"test\""),
            ("mode.slots_file", &sf),
            ("user_yield.enabled", "true"),
        ]);
        std::fs::write(
            d.file(&["state", "controller.json"]),
            serde_json::to_string(&json!({
                "controller": bad_ctl,
                "virtual_slots": 6
            }))
            .unwrap(),
        )
        .unwrap();

        let q = FakeQueue::new(&d.file(&["queue"]), 6);
        set_queue_busy(&q, 6, 3);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let t = Arc::new(Mutex::new(NOW));
        let mut s = build_sup(&f, host, &t, 80.0);
        api::set_probe_seam(
            &mut s,
            Arc::new(AtomicUsize::new(0)),
            api::FakeProbeOut::default,
        );

        s.tick().unwrap();

        let held_text = s.state["held"]
            .get("SLOT_STATE")
            .and_then(|h| h["text"].as_str())
            .unwrap_or("");
        assert!(
            held_text.contains("slot controller state invalid: state"),
            "bad controller {bad_ctl}: expected SLOT_STATE for invalid state, got {held_text:?}"
        );
        let ctl = s.state["controller"].as_object().unwrap_or_else(|| {
            panic!("bad controller {bad_ctl}: controller must be repaired to object")
        });
        assert!(
            ctl.get("raise_hold_since").is_some_and(Value::is_number),
            "bad controller {bad_ctl}: raise_hold_since must be set: {ctl:?}"
        );
        assert!(
            ctl.get("user_yield").is_some_and(Value::is_object),
            "bad controller {bad_ctl}: user_yield state must be merged into repaired controller: {ctl:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&slots_file).unwrap(),
            "6\n",
            "bad controller {bad_ctl}: must not raise slots on repair tick"
        );

        // 6 minutes later (still within 15 min hold): still no slot raise.
        *t.lock().unwrap() += 360.0;
        s.tick().unwrap();
        assert_eq!(
            std::fs::read_to_string(&slots_file).unwrap(),
            "6\n",
            "bad controller {bad_ctl}: raise must remain held after 6 min"
        );
    }
}

#[test]
fn t14_invalid_user_yield_entry_causes_no_jump_up_in_supervisor() {
    let bad_entries = [
        json!("corrupt"),
        json!({"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": "bad"}),
        json!({"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": NOW + 10_000.0}),
        json!({"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": null}),
    ];

    for entry in bad_entries {
        let d = TempData::new();
        let slots_file = d.root.join("test-slots");
        std::fs::write(&slots_file, "4\n").unwrap();
        let sf = format!("{:?}", slots_file.to_str().unwrap());
        d.settings(&[
            ("slots.cores", "10"),
            ("slots.floor", "2"),
            ("slots.ceiling", "10"),
            ("slots.raise_green_minutes", "5"),
            ("mode.observe", "false"),
            ("mode.slot_writes", "\"test\""),
            ("mode.slots_file", &sf),
            ("user_yield.enabled", "true"),
            ("user_yield.ramp_up_step_s", "60"),
        ]);
        std::fs::write(
            d.file(&["state", "controller.json"]),
            serde_json::to_string(&json!({
                "controller": {
                    "last_change": NOW - 3600.0,
                    "green_since": NOW - 3600.0,
                    "demand_since": NOW - 3600.0,
                    "user_yield": entry
                },
                "virtual_slots": 4
            }))
            .unwrap(),
        )
        .unwrap();

        let q = FakeQueue::new(&d.file(&["queue"]), 4);
        set_queue_busy(&q, 4, 3);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let t = Arc::new(Mutex::new(NOW));
        let mut s = build_sup(&f, host, &t, 80.0);
        api::set_probe_seam(
            &mut s,
            Arc::new(AtomicUsize::new(0)),
            api::FakeProbeOut::default,
        );

        s.tick().unwrap();

        let held_text = s.state["held"]
            .get("SLOT_STATE")
            .and_then(|h| h["text"].as_str())
            .unwrap_or("");
        assert!(
            held_text.contains("slot controller state invalid:")
                && held_text.contains("user_yield"),
            "entry {entry}: expected SLOT_STATE naming user_yield, got {held_text:?}"
        );
        assert!(
            s.state["controller"]["raise_hold_since"].is_number(),
            "entry {entry}: raise_hold_since must be set"
        );
        assert_eq!(
            std::fs::read_to_string(&slots_file).unwrap(),
            "4\n",
            "entry {entry}: invalid user_yield must not jump slot count up"
        );
    }
}

#[test]
fn t14_merge_keeps_restore_to_and_last_ramp_at_after_non_object_controller() {
    let d = TempData::new();
    let slots_file = d.root.join("test-slots");
    std::fs::write(&slots_file, "8\n").unwrap();
    let sf = format!("{:?}", slots_file.to_str().unwrap());
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "10"),
        ("schedule.ps_s", "10"),
        ("mode.observe", "false"),
        ("mode.slot_writes", "\"test\""),
        ("mode.slots_file", &sf),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
        ("user_yield.ramp_up_step_s", "60"),
    ]);
    std::fs::write(
        d.file(&["state", "controller.json"]),
        serde_json::to_string(&json!({
            "controller": null,
            "virtual_slots": 8
        }))
        .unwrap(),
    )
    .unwrap();

    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 8, 0);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let active = Arc::new(Mutex::new(true));
    let active_c = Arc::clone(&active);

    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), move || {
        if *active_c.lock().unwrap() {
            api::FakeProbeOut {
                persons: vec!["alice".into()],
                ..Default::default()
            }
        } else {
            api::FakeProbeOut::default()
        }
    });

    // Tick 1: non-object controller repaired + cap applied (8 -> 4); merged user_yield must keep restore_to=8.
    s.tick().unwrap();
    assert_eq!(std::fs::read_to_string(&slots_file).unwrap(), "4\n");
    assert_eq!(
        s.state["controller"]["user_yield"]["restore_to"].as_i64(),
        Some(8),
        "merged controller.user_yield must keep restore_to=8: {:?}",
        s.state["controller"]
    );
    assert!(
        s.state["controller"]["user_yield"]["last_ramp_at"].is_number(),
        "merged controller.user_yield must keep last_ramp_at: {:?}",
        s.state["controller"]
    );

    // Tick 2: user leaves -> cap ends, grace tick (still 4), last_ramp_at stays valid.
    *active.lock().unwrap() = false;
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    assert_eq!(std::fs::read_to_string(&slots_file).unwrap(), "4\n");

    // Tick 3 (contract 2.6 N-B): +90 s is inside the 15 min repair hold that tick 1 set (SLOT_STATE): no ramp step,
    // restore_to kept.
    *t.lock().unwrap() += 60.0;
    s.tick().unwrap();
    assert_eq!(
        std::fs::read_to_string(&slots_file).unwrap(),
        "4\n",
        "N-B: no ramp step inside the repair hold (+90 s)"
    );
    assert_eq!(
        s.state["controller"]["user_yield"]["restore_to"].as_i64(),
        Some(8),
        "N-B: restore_to stays during the hold: {:?}",
        s.state["controller"]
    );

    // Ticks every 60 s: still 4 while the hold lasts (until NOW + 900 s), then the ramp resumes 4 -> 5 using the
    // kept restore_to, one slot per step.
    let mut prev = 4_i64;
    let mut now_t = NOW + 90.0;
    while now_t < NOW + 900.0 + 180.0 {
        now_t += 60.0;
        *t.lock().unwrap() = now_t;
        s.tick().unwrap();
        let cur: i64 = std::fs::read_to_string(&slots_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        if now_t < NOW + 900.0 {
            assert_eq!(
                cur,
                4,
                "N-B: no ramp step at +{} s inside the repair hold",
                now_t - NOW
            );
        }
        assert!(
            cur == prev || cur == prev + 1,
            "one slot per step: {prev} -> {cur}"
        );
        assert!(cur <= 8, "never above restore_to");
        prev = cur;
    }
    assert!(
        prev >= 5,
        "the ramp must resume after the repair hold using the kept restore_to; still at {prev}"
    );
}

// ------------------------------------------------------------------------------------------------ T15: Host::probe_user_yield

#[test]
fn t15_disabled_never_calls_host_probe_user_yield() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.ps_s", "10"),
        ("user_yield.enabled", "false"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 6);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let host_probe_calls = Arc::clone(&host.probe_user_yield_calls);
    let host_run_calls = Arc::clone(&host.run_calls);
    let t = Arc::new(Mutex::new(NOW));

    // Deliberately leave `s.seams.user_yield_probe` as None so any probe goes directly to `Host::probe_user_yield`.
    let mut s = build_sup(&f, host, &t, 80.0);
    for _ in 0..5 {
        s.tick().unwrap();
        *t.lock().unwrap() += 30.0;
    }

    assert_eq!(
        host_probe_calls.load(Ordering::SeqCst),
        0,
        "Host::probe_user_yield must never be called when user_yield.enabled is false"
    );
    assert_eq!(
        host_run_calls.load(Ordering::SeqCst),
        0,
        "Host::run must never be called when user_yield.enabled is false"
    );
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("OFF")
    );

    // Sanity check: enabling user_yield invokes Host::probe_user_yield when no seam is set.
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.ps_s", "10"),
        ("user_yield.enabled", "true"),
    ]);
    *t.lock().unwrap() += 30.0;
    s.tick().unwrap();
    assert!(
        host_probe_calls.load(Ordering::SeqCst) >= 1,
        "Host::probe_user_yield must be invoked once user_yield.enabled becomes true"
    );
}

// ------------------------------------------------------------------------------------------------ T18: Failed probe runs vs ticks

#[test]
fn t18_tick_10_ps_30_one_failed_probe_run_no_alert_three_failed_runs_alert() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.tick_s", "10"),
        ("schedule.ps_s", "30"),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let fail = Arc::new(Mutex::new(true));
    let fail_c = Arc::clone(&fail);

    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::clone(&probe_calls), move || {
        if *fail_c.lock().unwrap() {
            api::FakeProbeOut {
                probe_ok: false,
                failed_probe: Some("loginctl".into()),
                error: Some("loginctl exit 1".into()),
                ..Default::default()
            }
        } else {
            api::FakeProbeOut::default()
        }
    });

    // Ticks 0, 1, 2 (t = 0, 10, 20): only 1 fresh probe run (at t = 0).
    // Even after 3 ticks of UNKNOWN, 1 failed probe run must NOT raise USER_YIELD.
    for tick in 0..3 {
        s.tick().unwrap();
        assert_eq!(
            probe_calls.load(Ordering::SeqCst),
            1,
            "tick {tick}: ps_s=30 must reuse cached probe"
        );
        assert_eq!(
            d.json(&["status.json"])["user_yield"]["state"],
            json!("UNKNOWN")
        );
        assert!(
            !d.names().iter().any(|n| n == "USER_YIELD"),
            "tick {tick}: 1 failed probe run must not raise USER_YIELD"
        );
        *t.lock().unwrap() += 10.0;
    }

    // Ticks 3, 4, 5 (t = 30, 40, 50): fresh probe run #2 at t = 30 -> still only 2 failed runs -> NO alert.
    for tick in 3..6 {
        s.tick().unwrap();
        assert_eq!(
            probe_calls.load(Ordering::SeqCst),
            2,
            "tick {tick}: expected 2 fresh probe runs"
        );
        assert!(
            !d.names().iter().any(|n| n == "USER_YIELD"),
            "tick {tick}: 2 failed probe runs must not raise USER_YIELD"
        );
        *t.lock().unwrap() += 10.0;
    }

    // Tick 6 (t = 60): fresh probe run #3 fails -> 3 failed probe runs -> USER_YIELD alert raised!
    s.tick().unwrap();
    assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
    assert!(
        d.names().iter().any(|n| n == "USER_YIELD"),
        "3rd failed probe run must raise USER_YIELD"
    );

    // Probe recovers: cached ticks (t = 70, 80) do not run a fresh probe; fresh run #4 at t = 90 clears alert.
    *fail.lock().unwrap() = false;
    *t.lock().unwrap() += 10.0;
    s.tick().unwrap(); // t = 70
    assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
    *t.lock().unwrap() += 10.0;
    s.tick().unwrap(); // t = 80
    assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
    *t.lock().unwrap() += 10.0;
    s.tick().unwrap(); // t = 90: fresh probe run #4 succeeds
    assert_eq!(probe_calls.load(Ordering::SeqCst), 4);
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("IDLE_FULL")
    );
    let held_uy = s.state["held"].get("USER_YIELD");
    assert!(
        held_uy.is_none() || held_uy == Some(&Value::Null),
        "good fresh probe run must clear USER_YIELD: {held_uy:?}"
    );
}

// ------------------------------------------------------------------------------------------------ P-tests 2.6

#[test]
fn p_na_non_object_controller_unchanged_when_control_writes_nothing() {
    for bad_ctl in [json!([]), json!(0), json!("")] {
        let d = TempData::new();
        d.settings(&[
            ("slots.cores", "10"),
            ("slots.floor", "2"),
            ("slots.ceiling", "8"),
            ("user_yield.enabled", "true"),
            ("user_yield.active_slots", "4"),
        ]);
        std::fs::write(
            d.file(&["state", "controller.json"]),
            serde_json::to_string(&json!({"controller": bad_ctl, "virtual_slots": 6})).unwrap(),
        )
        .unwrap();
        let q = FakeQueue::new(&d.file(&["queue"]), 6);
        set_queue_busy(&q, 2, 0);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let t = Arc::new(Mutex::new(NOW));
        let mut s = build_sup(&f, host, &t, 80.0);
        // the slot controller does nothing this run (`control()` writes nothing)
        s.seams.no_control = true;
        api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), || {
            api::FakeProbeOut {
                persons: vec!["person-1".into()],
                ..Default::default()
            }
        });

        s.tick().unwrap();

        assert_eq!(
            s.state["controller"], bad_ctl,
            "N-A: with no control() write the non-object controller stays as it was (no user_yield merge)"
        );
        // the yield itself still runs and reports
        assert_eq!(
            d.json(&["status.json"])["user_yield"]["state"],
            json!("USER_ACTIVE")
        );
    }
}

/// Raw probe error with a token that looks masked after one mask and changes again under a second mask:
/// mask("exit 1: <R>=/<R>") = "exit 1: ***/<R>" (the path after `=` is kept), and a second mask gives "***/***".
const RANDOM_WORD: &str = "Zq8xT4mN9pL2vR7kW3sY6hJ1cF5gD0bQ";

#[test]
fn p_ne_probe_error_masked_exactly_once_in_status_reasons() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.ps_s", "10"),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let raw = format!("exit 1: {RANDOM_WORD}=/{RANDOM_WORD}");
    let once = mm_base::text::mask(&raw);
    let twice = mm_base::text::mask(&once);
    // the fixture itself: masking twice must differ from once, or this test proves nothing
    assert_eq!(once, format!("exit 1: ***/{RANDOM_WORD}"));
    assert_ne!(once, twice, "fixture: a second mask must change the text");

    let mut s = build_sup(&f, host, &t, 80.0);
    let raw_c = raw;
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), move || {
        api::FakeProbeOut {
            probe_ok: false,
            failed_probe: Some("loginctl".into()),
            error: Some(raw_c.clone()),
            ..Default::default()
        }
    });
    s.tick().unwrap();

    let st = d.json(&["status.json"]);
    assert_eq!(st["user_yield"]["state"], json!("UNKNOWN"));
    let reasons: Vec<String> = st["user_yield"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect();
    assert!(
        reasons.iter().any(|r| r.contains(&once)),
        "N-E: the reason holds the error masked once ({once:?}): {reasons:?}"
    );
    assert!(
        !reasons.iter().any(|r| r.contains("***/***")),
        "N-E: the error must not be masked twice: {reasons:?}"
    );
    assert!(
        !reasons
            .iter()
            .any(|r| r.contains(&format!("{RANDOM_WORD}=/"))),
        "N-E: the error must be masked: {reasons:?}"
    );
}

#[test]
fn p_nc_failed_banner_write_retried_at_most_once_per_60_s() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.tick_s", "10"),
        ("schedule.ps_s", "10"),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
        ("user_yield.banner_file", "\"yield-banner.txt\""),
    ]);
    // a directory with the banner's name: the write fails
    let target = d.file(&["yield-banner.txt"]);
    std::fs::create_dir_all(target.join("inside")).unwrap();
    std::fs::write(target.join("inside").join("x"), "x").unwrap();

    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), || {
        api::FakeProbeOut {
            persons: vec!["person-1".into()],
            ..Default::default()
        }
    });

    // tick at NOW: USER_ACTIVE, the banner write fails
    s.tick().unwrap();
    assert!(target.is_dir(), "the failed write leaves the directory");
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("USER_ACTIVE")
    );

    // the cause goes away; ticks inside 60 s of the failed try must not try again
    std::fs::remove_dir_all(&target).unwrap();
    for dt in [10.0, 30.0, 50.0] {
        *t.lock().unwrap() = NOW + dt;
        s.tick().unwrap();
        assert!(
            !target.exists(),
            "N-C: a failed banner write is tried at most once per 60 s (retried at +{dt} s)"
        );
    }

    // 70 s after the failed try: one new try, and it works
    *t.lock().unwrap() = NOW + 70.0;
    s.tick().unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap_or_default().trim(),
        "USER_ACTIVE: cap 4 of 8 while you work.",
        "the banner is written on the next try after 60 s"
    );
}

#[test]
fn p_nc_idle_line_once_on_the_first_disabled_tick_when_the_file_exists() {
    let settings = [
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("user_yield.enabled", "false"),
        ("user_yield.banner_file", "\"yield-banner.txt\""),
    ];

    // a banner left from an earlier run: the first disabled tick after a start writes the IDLE line, once
    {
        let d = TempData::new();
        d.settings(&settings);
        let target = d.file(&["yield-banner.txt"]);
        std::fs::write(&target, "USER_ACTIVE: cap 4 of 8 while you work.\n").unwrap();
        let q = FakeQueue::new(&d.file(&["queue"]), 8);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let t = Arc::new(Mutex::new(NOW));
        let mut s = build_sup(&f, host, &t, 80.0);
        s.tick().unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap().trim(),
            "IDLE: full ceiling 8.",
            "N-C: the first disabled tick after a start writes the IDLE line"
        );
        // once: a later disabled tick does not write it again
        std::fs::write(&target, "kept\n").unwrap();
        *t.lock().unwrap() += 120.0;
        s.tick().unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "kept\n",
            "N-C: the IDLE line is written once"
        );
    }

    // no banner file: nothing is created
    {
        let d = TempData::new();
        d.settings(&settings);
        let target = d.file(&["yield-banner.txt"]);
        let q = FakeQueue::new(&d.file(&["queue"]), 8);
        let f = Fakes::new(Some(q));
        let host = CountingHost::new("linux");
        let t = Arc::new(Mutex::new(NOW));
        let mut s = build_sup(&f, host, &t, 80.0);
        s.tick().unwrap();
        assert!(
            !target.exists(),
            "N-C: with no banner file the disabled tick creates none"
        );
    }
}

#[test]
fn p_nc_failed_idle_banner_write_on_disabled_ticks_retried_at_most_once_per_60_s() {
    let d = TempData::new();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("schedule.tick_s", "10"),
        ("user_yield.enabled", "false"),
        ("user_yield.banner_file", "\"yield-banner.txt\""),
    ]);
    // a banner left from an earlier run, as a directory with a file inside: the IDLE write fails
    let target = d.file(&["yield-banner.txt"]);
    std::fs::create_dir_all(target.join("inside")).unwrap();
    std::fs::write(target.join("inside").join("x"), "x").unwrap();

    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);

    // first disabled tick at NOW: the IDLE write is tried and fails
    s.tick().unwrap();
    assert!(target.is_dir(), "the failed write leaves the directory");
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("OFF")
    );

    // the cause goes away; disabled ticks inside 60 s of the failed try must not try again
    std::fs::remove_dir_all(&target).unwrap();
    for dt in [10.0, 30.0, 50.0] {
        *t.lock().unwrap() = NOW + dt;
        s.tick().unwrap();
        assert!(
            !target.exists(),
            "N-C: a failed IDLE write is tried at most once per 60 s (retried at +{dt} s)"
        );
    }

    // 70 s after the failed try: one new try, and it works
    *t.lock().unwrap() = NOW + 70.0;
    s.tick().unwrap();
    assert_eq!(
        std::fs::read_to_string(&target).unwrap_or_default().trim(),
        "IDLE: full ceiling 8.",
        "the IDLE line is written on the next try after 60 s"
    );

    // written once: a later disabled tick does not write it again
    std::fs::write(&target, "kept\n").unwrap();
    *t.lock().unwrap() = NOW + 200.0;
    s.tick().unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept\n");
}

// ------------------------------------------------------------------------------------------------ S1 N-B end to end

/// [`build_sup`] whose sampled free memory is read from `free` on every tick (GREEN at 80 %, RED at 30 %).
fn build_sup_free(
    f: &Fakes,
    host: CountingHost,
    clock: &Arc<Mutex<f64>>,
    free: Arc<Mutex<f64>>,
) -> Supervisor {
    let tc = Arc::clone(clock);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(Box::new(move |now, ticks| {
            let mut d = calm_sample(now);
            let fp = *free.lock().unwrap();
            d.insert("free_pct".into(), json!(fp));
            d.insert("load1".into(), json!(2));
            d.insert("load5".into(), json!(2));
            Ok::<_, MmError>((d, ticks))
        })),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(json!({})), o, deps_with_host(f, host)).unwrap()
}

#[test]
fn s1_red_step_down_holds_the_ramp_for_raise_hold_then_one_slot_per_step() {
    const HOLD_S: f64 = 15.0 * 60.0;
    const STEP_S: f64 = 120.0;
    let d = TempData::new();
    let slots_file = d.root.join("test-slots");
    std::fs::write(&slots_file, "8\n").unwrap();
    let sf = format!("{:?}", slots_file.to_str().unwrap());
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "2"),
        ("slots.ceiling", "8"),
        ("slots.raise_hold_after_down_minutes", "15"),
        ("schedule.ps_s", "10"),
        ("mode.observe", "false"),
        ("mode.slot_writes", "\"test\""),
        ("mode.slots_file", &sf),
        ("user_yield.enabled", "true"),
        ("user_yield.active_slots", "4"),
        ("user_yield.ramp_up_step_s", "120"),
    ]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 8, 0);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let t = Arc::new(Mutex::new(NOW));
    let free = Arc::new(Mutex::new(80.0));
    let active = Arc::new(Mutex::new(true));
    let active_c = Arc::clone(&active);
    let mut s = build_sup_free(&f, host, &t, Arc::clone(&free));
    api::set_probe_seam(&mut s, Arc::new(AtomicUsize::new(0)), move || {
        if *active_c.lock().unwrap() {
            api::FakeProbeOut {
                persons: vec!["person-1".into()],
                ..Default::default()
            }
        } else {
            api::FakeProbeOut::default()
        }
    });
    let slots_now = || -> i64 {
        std::fs::read_to_string(&slots_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    let restore_to = |s: &Supervisor| s.state["controller"]["user_yield"]["restore_to"].as_i64();

    // 1) a person works: USER_ACTIVE caps 8 -> 4 and keeps restore_to 8
    s.tick().unwrap();
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("USER_ACTIVE")
    );
    assert_eq!(slots_now(), 4);
    assert_eq!(restore_to(&s), Some(8), "{:?}", s.state["controller"]);

    // 2) the person leaves: IDLE_FULL, no step on the tick the cap ends
    *active.lock().unwrap() = false;
    *t.lock().unwrap() = NOW + 60.0;
    s.tick().unwrap();
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("IDLE_FULL")
    );
    assert_eq!(slots_now(), 4);

    // 3) RED samples (free 30 %) every 30 s: the controller steps 4 -> floor 2
    *free.lock().unwrap() = 30.0;
    let mut t_down = None;
    for k in 1..=6_i32 {
        let now = NOW + 60.0 + 30.0 * f64::from(k);
        *t.lock().unwrap() = now;
        s.tick().unwrap();
        let cur = slots_now();
        assert!(
            cur == 4 || cur == 2,
            "RED goes straight to the floor: {cur}"
        );
        if cur == 2 {
            t_down = Some(now);
            break;
        }
    }
    let t_down = t_down
        .unwrap_or_else(|| panic!("RED must step 4 -> 2; status {}", d.read(&["status.json"])));
    assert_eq!(d.json(&["status.json"])["state"], json!("RED"));
    assert_eq!(
        restore_to(&s),
        Some(8),
        "RED keeps restore_to: {:?}",
        s.state["controller"]
    );

    // 4) GREEN ticks every 60 s: at the floor while the hold lasts, restore_to kept; then one slot per STEP_S
    *free.lock().unwrap() = 80.0;
    let mut now = t_down;
    let mut prev = 2_i64;
    let mut last_raise: Option<f64> = None;
    let mut green_seen = false;
    while now < t_down + HOLD_S + 600.0 {
        now += 60.0;
        *t.lock().unwrap() = now;
        s.tick().unwrap();
        green_seen |= d.json(&["status.json"])["state"].as_str() == Some("GREEN");
        let cur = slots_now();
        if now - t_down < HOLD_S {
            assert_eq!(
                cur,
                2,
                "S1: no ramp step {} s after the RED step down (hold {HOLD_S} s)",
                now - t_down
            );
            assert_eq!(
                restore_to(&s),
                Some(8),
                "S1: restore_to stays during the hold ({} s): {:?}",
                now - t_down,
                s.state["controller"]
            );
            continue;
        }
        assert!(
            cur == prev || cur == prev + 1,
            "one slot per step: {prev} -> {cur} at +{} s",
            now - t_down
        );
        assert!(cur <= 8, "never above restore_to 8: {cur}");
        if cur == prev + 1 {
            if let Some(lr) = last_raise {
                assert!(
                    now - lr >= STEP_S,
                    "at most one slot per ramp_up_step_s: raises at {lr} and {now}"
                );
            }
            last_raise = Some(now);
        }
        prev = cur;
    }
    assert!(green_seen, "fixture: the machine must be GREEN again");
    assert!(
        prev >= 3,
        "S1: the ramp must resume after the hold with the kept restore_to; still at {prev}; status {}",
        d.read(&["status.json"])
    );
}

// ------------------------------------------------------------------------------------------------ U5: count_own_user

/// The settings of the U5 supervisor cases: a Linux machine, 8 slots, a probe each 10 s, plus `extra`.
fn u5_settings(d: &TempData, extra: &[(&str, &str)]) {
    let mut kv: Vec<(&str, &str)> = vec![
        ("slots.cores", "10"),
        ("slots.floor", "1"),
        ("slots.ceiling", "8"),
        ("schedule.ps_s", "10"),
    ];
    kv.extend_from_slice(extra);
    d.settings(&kv);
}

/// Ticks `n` times, 30 s apart (each tick is a probe tick at `schedule.ps_s` = 10).
fn u5_ticks(s: &mut Supervisor, t: &Arc<Mutex<f64>>, n: usize) {
    for _ in 0..n {
        *t.lock().unwrap() += 30.0;
        s.tick().unwrap();
    }
}

/// Contract 6.2 / test 6.4.4: `run_user_yield_probe` reads `user_yield.count_own_user` and passes it to
/// `Host::probe_user_yield`: `false` with the defaults, `true` when set, `false` again when set back.
#[test]
fn u5_sup1_host_receives_count_own_user_false_by_default_and_true_when_set() {
    let d = TempData::new();
    u5_settings(&d, &[("user_yield.enabled", "true")]);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let calls = Arc::clone(&host.probe_user_yield_calls);
    let seen = Arc::clone(&host.count_own_user_seen);
    let t = Arc::new(Mutex::new(NOW));
    // no seam: every probe goes to Host::probe_user_yield
    let mut s = build_sup(&f, host, &t, 80.0);

    s.tick().unwrap();
    u5_ticks(&mut s, &t, 2);
    let got = std::mem::take(&mut *seen.lock().unwrap());
    assert!(
        !got.is_empty() && calls.load(Ordering::SeqCst) == got.len(),
        "the Host probe runs when enabled: {got:?}"
    );
    assert!(
        got.iter().all(|v| !v),
        "defaults (no count_own_user line): the Host receives false: {got:?}"
    );

    for (value, want) in [("true", true), ("false", false), ("true", true)] {
        u5_settings(
            &d,
            &[
                ("user_yield.enabled", "true"),
                ("user_yield.count_own_user", value),
            ],
        );
        u5_ticks(&mut s, &t, 2);
        let got = std::mem::take(&mut *seen.lock().unwrap());
        assert!(!got.is_empty(), "count_own_user = {value}: the probe runs");
        assert!(
            got.iter().all(|v| *v == want),
            "count_own_user = {value}: the Host receives {want} on every probe: {got:?}"
        );
    }
}

/// Contract 6.2: the `seams.user_yield_probe` seam path is unchanged: with a seam, `count_own_user = true` still
/// never reaches `Host::probe_user_yield`.
#[test]
fn u5_sup2_the_seam_path_is_unchanged_and_never_calls_the_host_probe() {
    let d = TempData::new();
    u5_settings(
        &d,
        &[
            ("user_yield.enabled", "true"),
            ("user_yield.count_own_user", "true"),
        ],
    );
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let host_calls = Arc::clone(&host.probe_user_yield_calls);
    let seen = Arc::clone(&host.count_own_user_seen);
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);
    let seam_calls = Arc::new(AtomicUsize::new(0));
    api::set_probe_seam(&mut s, Arc::clone(&seam_calls), || api::FakeProbeOut {
        persons: vec!["person1".into()],
        ..Default::default()
    });

    s.tick().unwrap();
    u5_ticks(&mut s, &t, 2);
    assert!(seam_calls.load(Ordering::SeqCst) >= 1, "the seam runs");
    assert_eq!(
        host_calls.load(Ordering::SeqCst),
        0,
        "no Host probe with a seam"
    );
    assert_eq!(*seen.lock().unwrap(), Vec::<bool>::new());
    assert_eq!(
        d.json(&["status.json"])["user_yield"]["state"],
        json!("USER_ACTIVE"),
        "the seam's person counts as before"
    );
}

/// status.json of the U5 safe-off case (Linux CountingHost, 3 ticks) as main d586153 wrote it; `{PID}` stands for
/// this test process's id (the heartbeat).
const U5_MAIN_STATUS: &str = r#"{"alerts": {"ACTION": 0, "ATTENTION": 1, "INFO": 0}, "busy": 6, "calls": 0, "disk_gb": 500.0, "facts": {"cores": 10, "cpu_model": "Fake?CPU", "disk_gb_total": 994.7, "e_cores": 2, "p_cores": 8, "ram_mb": 65536}, "heartbeat": {"note": "ok", "pid": {PID}, "tick": 3}, "idle_minutes": null, "kind": "machine", "machine_id": "test-machine", "mode": "observe", "readings": {"comp_mb": 300, "cpu_pct": null, "free_pct": 80.0, "load5": 2, "pressure": 1, "psi_full_pct": null, "psi_some_pct": null, "seg_pct": 1, "swap_total_mb": 2048, "swap_used_mb": 100, "sys_pct": 10}, "reasons": ["all readings in the green band"], "red_since": null, "sampler": "fast", "schema_version": 1, "slots": 8, "slots_would": 8, "state": "GREEN", "time": 1800000060.0, "user_yield": {"cap": null, "drain_eta_s": null, "last_active_epoch": null, "reasons": [], "since": null, "state": "OFF"}, "waiting": 1}"#;

/// status.json text, the decisions log, Host probe calls and Host run calls after 3 ticks with `extra` settings.
fn u5_safe_off_run(extra: &[(&str, &str)]) -> (String, String, usize, usize) {
    let d = TempData::new();
    u5_settings(&d, extra);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 6, 1);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let probe = Arc::clone(&host.probe_user_yield_calls);
    let run = Arc::clone(&host.run_calls);
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);
    s.tick().unwrap();
    u5_ticks(&mut s, &t, 2);
    (
        d.read(&["status.json"]),
        d.decisions(),
        probe.load(Ordering::SeqCst),
        run.load(Ordering::SeqCst),
    )
}

/// Tests 6.4.5 and 7.1 (status part): with the defaults status.json is byte-for-byte main d586153's, and setting
/// `count_own_user` and/or `headless_remote_only` (true or false) with the feature off changes no byte and runs no
/// probe or command.
#[test]
fn u5_sup3_safe_off_status_json_equals_main_with_and_without_the_keys() {
    let want = U5_MAIN_STATUS.replace("{PID}", &std::process::id().to_string());
    for extra in [
        vec![],
        vec![("user_yield.count_own_user", "false")],
        vec![("user_yield.count_own_user", "true")],
        vec![
            ("user_yield.enabled", "false"),
            ("user_yield.count_own_user", "true"),
        ],
        vec![("user_yield.headless_remote_only", "false")],
        vec![("user_yield.headless_remote_only", "true")],
        vec![
            ("user_yield.count_own_user", "false"),
            ("user_yield.headless_remote_only", "false"),
        ],
        vec![
            ("user_yield.enabled", "false"),
            ("user_yield.count_own_user", "true"),
            ("user_yield.headless_remote_only", "true"),
        ],
    ] {
        let (status, decisions, probes, runs) = u5_safe_off_run(&extra);
        assert_eq!(status, want, "{extra:?}: status.json as on main d586153");
        assert_eq!(decisions, "", "{extra:?}: no decision line (as on main)");
        assert_eq!(probes, 0, "{extra:?}: disabled, no Host probe");
        assert_eq!(runs, 0, "{extra:?}: disabled, no command");
    }
}

// ------------------------------------------------------------------------------------------------ U5b: headless_remote_only

/// status.json `user_yield`, the status.json text and the decisions log after 3 ticks on a Linux host with
/// `user_yield.enabled = true` + `extra`, the probe seam returning `facts` (no Host probe).
fn u5b_seam_run(extra: &[(&str, &str)], facts: &ProbeFacts) -> (Value, String, String) {
    let d = TempData::new();
    let mut kv = vec![("user_yield.enabled", "true")];
    kv.extend_from_slice(extra);
    u5_settings(&d, &kv);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 2, 0);
    let f = Fakes::new(Some(q));
    let host = CountingHost::new("linux");
    let host_calls = Arc::clone(&host.probe_user_yield_calls);
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, host, &t, 80.0);
    let facts = facts.clone();
    s.seams.user_yield_probe = Some(Box::new(move || facts.clone()));
    s.tick().unwrap();
    u5_ticks(&mut s, &t, 2);
    assert_eq!(host_calls.load(Ordering::SeqCst), 0, "the seam path only");
    let text = d.read(&["status.json"]);
    let uy = d.json(&["status.json"])["user_yield"].clone();
    (uy, text, d.decisions())
}

/// Contract 7.3 / test 7.5.6: the seam's `ProbeFacts.remote_persons` reach the decision. No monitor connected,
/// two active sessions (person1 remote, person2 local): with `headless_remote_only = true` only the remote one counts;
/// with no remote session the host is IDLE_FULL; with `false` (and with the key absent) today's rule counts both, and
/// the key set to false changes no byte of status.json or the decisions log.
#[test]
fn u5b_sup4_seam_remote_persons_reach_the_decision() {
    let both = ProbeFacts {
        persons: vec!["person1".into(), "person2".into()],
        remote_persons: vec!["person1".into()],
        probe_ok: true,
        ..ProbeFacts::default()
    };
    let local_only = ProbeFacts {
        persons: vec!["person2".into()],
        remote_persons: Vec::new(),
        probe_ok: true,
        ..ProbeFacts::default()
    };

    let (uy, _, _) = u5b_seam_run(&[("user_yield.headless_remote_only", "true")], &both);
    assert_eq!(uy["state"], json!("USER_ACTIVE"), "{uy}");
    assert_eq!(
        uy["cap"],
        json!(6),
        "the normal cap (8 - drain_pairs 2): {uy}"
    );
    assert_eq!(uy["reasons"], json!(["1 remote session(s)"]), "{uy}");

    let (uy, _, _) = u5b_seam_run(&[("user_yield.headless_remote_only", "true")], &local_only);
    assert_eq!(
        (uy["state"].clone(), uy["cap"].clone()),
        (json!("IDLE_FULL"), Value::Null),
        "headless, local session only: not a person: {uy}"
    );

    let (uy_false, text_false, log_false) =
        u5b_seam_run(&[("user_yield.headless_remote_only", "false")], &both);
    assert_eq!(uy_false["state"], json!("USER_ACTIVE"), "{uy_false}");
    assert_eq!(
        uy_false["reasons"],
        json!(["2 active session(s)"]),
        "false: today's rule counts every person: {uy_false}"
    );
    let (_, text_absent, log_absent) = u5b_seam_run(&[], &both);
    assert_eq!(
        text_false, text_absent,
        "false = absent: status.json identical"
    );
    assert_eq!(
        log_false, log_absent,
        "false = absent: decisions log identical"
    );

    let (uy, _, _) = u5b_seam_run(&[("user_yield.headless_remote_only", "false")], &local_only);
    assert_eq!(
        (uy["state"].clone(), uy["reasons"].clone()),
        (json!("USER_ACTIVE"), json!(["1 active session(s)"])),
        "false: no monitor + a local session = USER_ACTIVE as on main: {uy}"
    );
}
