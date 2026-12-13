// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_recovery.py (its direct-call tests): the self-check and safe mode (R2, R3), no process left
//! stopped (R4), the watchdog's stamp (R5), the reboot report (R6), the dead-man ping (R7), the start grace (C1),
//! the gh read (C4), the sizes interval (C3), the real slot count (C6) and what the tool never does (R8).
//! Code under test: core/mmrecover.py (mm-jobs C8), core/mmsuper.py (mm-super C7), mm-base settings, the launch gate
//! (mm-adapters C9). Every process signalled here is a `sleep` or a fixture queue call this test started;
//! launchctl is a fake (MM_LAUNCHCTL). The `mm` command tests are CLI tests: NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{adapters, alerts, jobs, supervisor};
use mm_tests_jobs::holds::{PYTHON, descendants, flock_held};
use mm_tests_jobs::*;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "macos")]
const SUP: &str = "com.example.machine-manager-test";

#[cfg(target_os = "macos")]
fn wd() -> String {
    format!("{SUP}-watchdog")
}

#[cfg(target_os = "macos")]
fn uid() -> u32 {
    rustix::process::getuid().as_raw()
}

/// `Base` of test_recovery.py: the fixture queue (5 slots), a fake launchctl that records each call, the sleeps.
struct Base {
    td: TempData,
    q: PathBuf,
    calls: PathBuf,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the launchctl cases
    fake: PathBuf,
    kids: Kids,
}

impl Base {
    fn new(name: &str) -> Base {
        let td = TempData::new(name);
        let q = td.queue_dir(5);
        let calls = td.root.join("launchctl.txt");
        let fake = script(
            &td.root.join("launchctl.sh"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nfor last; do :; done\n",
                s(&calls)
            ),
        );
        mm_base::paths::set_env("MM_LAUNCHCTL", &s(&fake));
        Base {
            td,
            q,
            calls,
            fake,
            kids: Kids::default(),
        }
    }

    /// `fail_controls({(verb, label suffix): rc})`.
    #[cfg(target_os = "macos")]
    fn fail_controls(&self, rules: &[(&str, &str, i32)]) {
        let mut text = read(&self.fake);
        for (verb, lab, rc) in rules {
            text += &format!(
                "if [ \"$1\" = '{verb}' ]; then case \"$last\" in *'{lab}') exit {rc};; esac; fi\n"
            );
        }
        fs::write(&self.fake, text).unwrap();
    }

    fn launchctl(&self) -> Vec<Vec<String>> {
        read(&self.calls)
            .lines()
            .map(|l| l.split_whitespace().map(String::from).collect())
            .collect()
    }

    fn names(&self) -> Vec<(String, String)> {
        self.td
            .pushed()
            .into_iter()
            .filter(|r| r["why"] != "cleared")
            .map(|r| {
                (
                    r["name"].as_str().unwrap_or("").into(),
                    r["level"].as_str().unwrap_or("").into(),
                )
            })
            .collect()
    }

    #[cfg(target_os = "macos")]
    fn has_name(&self, name: &str, level: &str) -> bool {
        self.names().iter().any(|(n, l)| n == name && l == level)
    }

    fn recovery_log(&self) -> String {
        read(&self.td.path(&["state", "recovery.log"]))
    }

    fn status(&self) -> Value {
        read_json(&self.td.path(&["status.json"]))
    }

    /// What the pause does: the record first, then SIGSTOP.
    fn stop_and_record(&self, pid: u32) {
        let st = jobs::start_time(pid).map_or(Value::Null, Value::from);
        jobs::add_paused(&[(pid.to_string(), st)]);
        stop(pid);
    }

    /// `sup(sampler=CALM, clock=None, **kw)`: check_readings False, a fixed boot record.
    fn sup_with(
        &self,
        sampler: supervisor::Sampler,
        clock: Option<supervisor::Clock>,
        boot: Option<supervisor::Boot>,
        slow_jobs: bool,
    ) -> supervisor::Supervisor {
        supervisor::Supervisor::new(
            &self.td.profile(),
            supervisor::Opts {
                clock,
                sampler: Some(sampler),
                slow_jobs,
                boot: Some(boot.unwrap_or_else(|| {
                    Box::new(|| json!({"boot_time": 1000.0, "panics": [], "missing_jobs": []}))
                })),
                ..Default::default()
            },
        )
    }

    fn sup(&self) -> supervisor::Supervisor {
        self.sup_with(calm(), None, None, false)
    }

    fn safe_reason(&self) -> String {
        let st = mm_base::settings::safe_state()
            .unwrap()
            .expect("safe mode is on");
        st["reason"].as_str().unwrap_or("").to_string()
    }

    fn install_record(&self) {
        write_json(
            &self.td.root.join("base").join("install.json"),
            &json!({"data": s(&self.td.data)}),
        );
    }
}

fn calm() -> supervisor::Sampler {
    Box::new(|t| sample_of(&[], t))
}

fn sampler(over: Vec<(&'static str, Value)>) -> supervisor::Sampler {
    Box::new(move |t| sample_of(&over, t))
}

/// A shared test clock: (the clock for the supervisor, the handle that moves it).
fn test_clock(t0: f64) -> (supervisor::Clock, Arc<Mutex<f64>>) {
    let c = Arc::new(Mutex::new(t0));
    let c2 = c.clone();
    (Box::new(move || *c2.lock().unwrap()), c)
}

fn first_word(p: &std::path::Path) -> String {
    read(p).split_whitespace().next().unwrap_or("").to_string()
}

// ---------------------------------------------------------------------------------------------- R2SelfCheck

// from tests/test_recovery.py: R2SelfCheck.test_wrong_readings_for_six_ticks_give_safe_mode
#[test]
fn wrong_readings_for_six_ticks_give_safe_mode() {
    let b = Base::new("wrong_readings_six_ticks");
    let (clock, c) = test_clock(now());
    let mut sup = b.sup_with(
        sampler(vec![("free_pct", Value::Null)]),
        Some(clock),
        None,
        false,
    );
    for k in 0..6 {
        sup.tick();
        let r = sup.check_self(0.1, 0);
        *c.lock().unwrap() += 10.0;
        assert_eq!(
            r["action"],
            json!(if k == 5 { "safe" } else { "ok" }),
            "{k} {r}"
        );
    }
    assert!(
        b.safe_reason()
            .contains("readings wrong 6 ticks in a row: free_pct missing"),
        "{}",
        b.safe_reason()
    );
}

// from tests/test_recovery.py: R2SelfCheck.test_slot_count_that_keeps_changing_gives_safe_mode
#[test]
fn slot_count_that_keeps_changing_gives_safe_mode() {
    let b = Base::new("slot_count_keeps_changing");
    let mut sup = b.sup();
    let t = now();
    sup.state_set(
        "slot_changes",
        json!((0..13).map(|k| t - 60.0 * f64::from(k)).collect::<Vec<_>>()),
    );
    assert_eq!(sup.check_self(0.1, 0)["action"], json!("safe"));
}

// ---------------------------------------------------------------------------------------------- R3SafeMode

fn act_settings(b: &Base, slots_file: &std::path::Path) {
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("mode.slot_writes", json!("test")),
        ("mode.slots_file", json!(s(slots_file))),
    ]);
}

// from tests/test_recovery.py: R3SafeMode.test_one_slot_write_down_to_safe_slots_and_no_raise_after
#[test]
fn one_slot_write_down_to_safe_slots_and_no_raise_after() {
    let b = Base::new("one_slot_write_down");
    let f = b.td.root.join("test-slots");
    fs::write(&f, "8\n").unwrap();
    act_settings(&b, &f);
    jobs::enter_safe("test", now());
    let mut sup = b.sup();
    sup.tick();
    assert_eq!(first_word(&f), "5");
    let st = mm_base::settings::safe_state().unwrap().unwrap();
    assert!(
        st["slot_write"]
            .as_str()
            .unwrap_or("")
            .contains("SET 8 -> 5"),
        "{st:?}"
    );
    sup.slot_decide_override(2, "raise");
    sup.tick();
    assert_eq!(first_word(&f), "5", "no raise in safe mode");
    sup.slot_decide_override(-1, "lower");
    sup.tick();
    assert_eq!(first_word(&f), "4", "lowering stays allowed");
}

// from tests/test_recovery.py: R3SafeMode.test_safe_slots_never_raise_a_lower_count
#[test]
fn safe_slots_never_raise_a_lower_count() {
    let b = Base::new("safe_slots_never_raise");
    let f = b.td.root.join("test-slots");
    fs::write(&f, "3\n").unwrap();
    act_settings(&b, &f);
    jobs::enter_safe("test", now());
    b.sup().tick();
    assert_eq!(first_word(&f), "3");
    let st = mm_base::settings::safe_state().unwrap().unwrap();
    assert_eq!(st["slot_write"], json!("SET 3 -> 3"));
}

// from tests/test_recovery.py: R3SafeMode.test_observe_mode_writes_no_slot_in_safe_mode
#[test]
fn observe_mode_writes_no_slot_in_safe_mode() {
    let b = Base::new("observe_no_slot_in_safe");
    jobs::enter_safe("test", now());
    fs::write(b.q.join("slots"), "8\n").unwrap();
    b.sup().tick();
    assert_eq!(first_word(&b.q.join("slots")), "8");
    let st = mm_base::settings::safe_state().unwrap().unwrap();
    assert!(
        st["slot_write"]
            .as_str()
            .unwrap_or("")
            .contains("WOULD 8 -> 5"),
        "{st:?}"
    );
}

// from tests/test_recovery.py: R3SafeMode.test_no_delete_and_an_open_gate_in_safe_mode
#[test]
fn no_delete_and_an_open_gate_in_safe_mode() {
    let b = Base::new("no_delete_open_gate_safe");
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("deletes.enabled", json!(true)),
        ("launch_gate.enabled", json!(true)),
    ]);
    let got = Arc::new(Mutex::new(Vec::new()));
    for safe in [false, true] {
        if safe {
            jobs::enter_safe("test", now());
        }
        let mut sup = b.sup_with(calm(), None, None, true);
        sup.no_gh();
        let g = got.clone();
        sup.on_deletes_kick(Box::new(move |enabled| {
            g.lock().unwrap().push(enabled);
            false
        }));
        sup.tick();
    }
    assert_eq!(
        *got.lock().unwrap(),
        [true, false],
        "deletes on, then off in safe mode"
    );
    let t = now();
    write_json(
        &b.td.path(&["status.json"]),
        &json!({"time": t, "state": "RED", "red_since": t - 10.0, "reasons": ["free 30%"]}),
    );
    let st = b.td.s();
    let cfg = json!({"launch_tools": ["Agent"]});
    assert_eq!(
        adapters::gate_decision(&json!({"tool_name": "Agent"}), &st, t, &cfg),
        None,
        "safe mode: gate open"
    );
    jobs::clear_safe("test");
    let denied = adapters::gate_decision(&json!({"tool_name": "Agent"}), &st, t, &cfg).unwrap();
    assert!(denied.starts_with("E_GATE_RED"), "{denied}");
}

// from tests/test_recovery.py: R3SafeMode.test_no_pause_in_safe_mode_and_a_held_pause_is_continued
#[test]
fn no_pause_in_safe_mode_and_a_held_pause_is_continued() {
    let mut b = Base::new("no_pause_in_safe_mode");
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("pause_newest_call.enabled", json!(true)),
    ]);
    let (p, other) = (b.kids.sleeper(), b.kids.sleeper());
    b.stop_and_record(p);
    let safe = jobs::enter_safe("test", now());
    let mut sup = b.sup();
    sup.cache_set(
        "queue",
        json!({"busy": [{"slot": ".slot.1", "pid": other, "since": now(), "label": "x"}], "tickets": [], "slots": 5}),
    );
    sup.cache_set(
        "procs",
        json!([{"pid": other, "ppid": 1, "rss_mb": 1, "cpu": 0, "comm": "sleep"}]),
    );
    let st = b.td.s();
    sup.gate_and_pause(
        now(),
        &st,
        "RED",
        &["kernel pressure 4"],
        false,
        Some(&safe),
    );
    assert!(!stopped(other), "no pause in safe mode");
    assert!(!stopped(p), "the paused process was continued");
    assert!(jobs::read_paused().is_empty());
}

// ---------------------------------------------------------------------------------------------- R4Paused

// from tests/test_recovery.py: R4Paused.test_the_record_is_written_before_the_sigstop
// (the order "record, then SIGSTOP" needs the Python spy on signal_process: NOT-PORTED.md; here the result: every
// pid of the call is recorded and stopped, and nothing else)
#[test]
fn the_record_holds_every_paused_pid() {
    let mut b = Base::new("record_before_sigstop");
    let l = s(&b.q.join("launcher.py"));
    let p = b.kids.spawn(&[PYTHON, "-I", &l, "--", "/bin/sleep", "300"]);
    let slot = b.q.join(".slot.1");
    wait_until(
        || descendants(p).len() >= 2 && flock_held(&slot),
        Duration::from_secs(10),
        "the launcher's sleep",
    );
    let tree = descendants(p);
    assert_eq!(tree.len(), 2, "the launcher runs its sleep");
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("pause_newest_call.enabled", json!(true)),
    ]);
    let mut sup = b.sup_with(
        sampler(vec![("free_pct", json!(70)), ("pressure", json!(4))]),
        None,
        None,
        false,
    );
    sup.tick();
    let mut paused: Vec<u32> = jobs::read_paused()
        .keys()
        .map(|k| k.parse().unwrap())
        .collect();
    paused.sort_unstable();
    let mut want = tree.clone();
    want.sort_unstable();
    assert_eq!(paused, want);
    assert!(tree.iter().all(|pid| stopped(*pid)));
}

// from tests/test_recovery.py: R4Paused.test_a_reused_pid_gets_no_signal
#[test]
fn a_reused_pid_gets_no_signal() {
    let mut b = Base::new("reused_pid_no_signal");
    let p = b.kids.sleeper();
    stop(p); // stopped by someone else: the record names an older process with this pid
    jobs::add_paused(&[(p.to_string(), json!("Thu Jan  1 00:00:01 2026"))]);
    assert_eq!(jobs::resume_paused("test", None, None), Vec::<u32>::new());
    assert!(stopped(p), "not ours: left as it is");
    assert!(
        jobs::read_paused().is_empty(),
        "the stale record is forgotten"
    );
}

// from tests/test_recovery.py: R4Paused.test_a_crash_during_a_pause_is_undone_by_the_next_start
// (the direct half: the start's resume_paused("start") continues the pid and writes the recovery line)
#[test]
fn a_crash_during_a_pause_is_undone_by_the_next_start() {
    let mut b = Base::new("crash_during_pause");
    let p = b.kids.sleeper();
    b.stop_and_record(p);
    assert_eq!(jobs::resume_paused("start", None, None), [p]);
    assert!(!stopped(p));
    assert!(
        b.recovery_log()
            .contains(&format!("RESUME pids [{p}] skipped [] (start)")),
        "{}",
        b.recovery_log()
    );
    assert!(jobs::read_paused().is_empty());
}

// ---------------------------------------------------------------------------------------------- R5Watchdog

// from tests/test_recovery.py: R5Watchdog.test_stale_watchdog_alert_and_one_kickstart_per_10_minutes
#[cfg(target_os = "macos")]
#[test]
fn stale_watchdog_alert_and_one_kickstart_per_10_minutes() {
    let b = Base::new("stale_watchdog_kickstart");
    b.install_record();
    let (clock, c) = test_clock(now());
    jobs::stamp_watchdog(*c.lock().unwrap() - 400.0);
    let mut sup = b.sup_with(calm(), Some(clock), None, false);
    sup.tick();
    *c.lock().unwrap() += 10.0;
    sup.tick();
    assert!(b.has_name("WATCHDOG_STALE", "ATTENTION"), "{:?}", b.names());
    let target = format!("gui/{}/{}", uid(), wd());
    assert_eq!(
        b.launchctl(),
        [
            vec!["print".to_string(), target.clone()],
            vec!["kickstart".into(), "-k".into(), target]
        ]
    );
    jobs::stamp_watchdog(*c.lock().unwrap());
    *c.lock().unwrap() += 10.0;
    sup.tick();
    assert_eq!(b.launchctl().len(), 2);
}

// from tests/test_recovery.py: R5Watchdog.test_not_installed_or_fresh_is_quiet
#[test]
fn not_installed_or_fresh_is_quiet() {
    let b = Base::new("watchdog_quiet");
    jobs::stamp_watchdog(now() - 400.0);
    b.sup().tick(); // no install record: a run by hand
    b.install_record();
    jobs::stamp_watchdog(now() - 30.0);
    b.sup().tick();
    assert!(!b.names().iter().any(|(n, _)| n == "WATCHDOG_STALE"));
    assert_eq!(b.launchctl(), Vec::<Vec<String>>::new());
}

// ---------------------------------------------------------------------------------------------- R6Reboot

// from tests/test_recovery.py: R6Reboot.test_reboot_report_once_with_down_time_panics_and_missing_jobs
#[test]
fn reboot_report_once_with_down_time_panics_and_missing_jobs() {
    let b = Base::new("reboot_report_once");
    let t = now();
    jobs::save_boot(&json!({"boot_time": t - 86400.0, "panics": ["panic-old.panic"]}));
    write_json(
        &b.td.path(&["status.json"]),
        &json!({"time": t - 1200.0, "state": "AMBER", "slots": 4}),
    );
    let cur = json!({"boot_time": t - 300.0, "panics": ["panic-old.panic", "panic-full-new.panic"],
                     "missing_jobs": ["load sampler"]});
    let c1 = cur.clone();
    b.sup_with(calm(), None, Some(Box::new(move || c1.clone())), false)
        .tick();
    let recs: Vec<Value> =
        b.td.pushed()
            .into_iter()
            .filter(|r| r["name"] == "MAC_REBOOTED")
            .collect();
    assert_eq!(recs.len(), 1, "{recs:?}");
    assert_eq!(recs[0]["level"], json!("ACTION"));
    assert!(
        recs[0]["text"].as_str().unwrap().contains(
            "Mac rebooted: up 5 min; tool down 20 min; before: AMBER slots 4; 1 new panic report; not running: load sampler"
        ),
        "{}",
        recs[0]["text"]
    );
    let reboots = || -> Vec<String> {
        names(&b.td.path(&["state"]))
            .into_iter()
            .filter(|f| f.starts_with("reboot-"))
            .collect()
    };
    let files = reboots();
    assert_eq!(files.len(), 1);
    assert_eq!(
        read_json(&b.td.path(&["state", &files[0]]))["new_panics"],
        json!(["panic-full-new.panic"])
    );
    let c2 = cur.clone();
    b.sup_with(calm(), None, Some(Box::new(move || c2.clone())), false)
        .tick(); // the same boot again
    assert_eq!(reboots().len(), 1);
}

// from tests/test_recovery.py: R6Reboot.test_first_start_has_no_reboot_report
#[test]
fn first_start_has_no_reboot_report() {
    let b = Base::new("first_start_no_reboot");
    let t = now();
    b.sup_with(
        calm(),
        None,
        Some(Box::new(
            move || json!({"boot_time": t - 300.0, "panics": [], "missing_jobs": []}),
        )),
        false,
    )
    .tick();
    assert!(!b.names().iter().any(|(n, _)| n == "MAC_REBOOTED"));
}

// from tests/test_recovery.py: R6Reboot.test_real_facts
#[test]
fn real_facts() {
    let mut b = Base::new("real_facts");
    let bt = jobs::boot_time().unwrap();
    assert!(bt > 1.0e9 && bt < now(), "{bt}");
    let d = b.td.root.join("reports");
    fs::create_dir_all(&d).unwrap();
    for n in [
        ".contents.panic",
        "panic-full-2026-10-14.panic",
        "Kernel-2026.panic",
        "app_2026.diag",
    ] {
        write(&d.join(n), "");
    }
    assert_eq!(
        jobs::panic_names(Some(&d)),
        Some(vec![
            "Kernel-2026.panic".to_string(),
            "panic-full-2026-10-14.panic".to_string()
        ])
    );
    assert_eq!(jobs::panic_names(Some(&b.td.root.join("none"))), None);
    b.kids.spawn(&["/bin/sleep", "301"]);
    assert_eq!(
        jobs::missing_jobs(&json!([{"name": "sleeper", "match": "^/bin/sleep 301$"},
                                   {"name": "gone", "match": "no-such-job-[0-9]{9}"}])),
        ["gone"]
    );
}

// ---------------------------------------------------------------------------------------------- R7Heartbeat

/// A loopback HTTP server that answers 200 and records each request path (Python http.server in a thread).
struct Server {
    port: u16,
    hits: Arc<Mutex<Vec<String>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Server {
    fn start() -> Server {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (h, st) = (hits.clone(), stop.clone());
        std::thread::spawn(move || {
            for conn in l.incoming() {
                if st.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let Ok(mut c) = conn else { continue };
                let mut line = String::new();
                let _ = BufReader::new(&c).read_line(&mut line);
                if let Some(path) = line.split_whitespace().nth(1) {
                    h.lock().unwrap().push(path.to_string());
                }
                let _ = c.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n");
            }
        });
        Server { port, hits, stop }
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
    }
}

// from tests/test_recovery.py: R7Heartbeat.test_off_by_default_no_network
#[test]
fn off_by_default_no_network() {
    let b = Base::new("heartbeat_off_by_default");
    let srv = Server::start();
    let mut sup = b.sup();
    for _ in 0..3 {
        sup.tick();
    }
    assert_eq!(srv.hits(), Vec::<String>::new());
    assert!(!b.td.path(&["state", "heartbeat.log"]).exists());
}

// from tests/test_recovery.py: R7Heartbeat.test_ping_when_set_and_the_log_names_only_the_host
#[test]
fn ping_when_set_and_the_log_names_only_the_host() {
    let b = Base::new("heartbeat_ping");
    let srv = Server::start();
    let token = "4f1c2d3e-4f1c-2d3e-4f1c-2d3e4f1c2d3e";
    b.td.write_settings(&[(
        "heartbeat.url",
        json!(format!("http://127.0.0.1:{}/ping/{token}", srv.port)),
    )]);
    let mut sup = b.sup();
    let log = b.td.path(&["state", "heartbeat.log"]);
    for _ in 0..50 {
        sup.tick();
        if log.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(srv.hits(), [format!("/ping/{token}")]);
    assert!(
        read(&log).contains("ping host=127.0.0.1 status=200"),
        "{}",
        read(&log)
    );
    fn walk(d: &std::path::Path, token: &str) {
        for e in fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, token);
            } else {
                let name = e.file_name().to_string_lossy().into_owned();
                if name != "settings.toml" && name != "settings.lastgood.json" {
                    let text = String::from_utf8_lossy(&fs::read(&p).unwrap()).into_owned();
                    assert!(!text.contains(token), "{}", p.display());
                }
            }
        }
    }
    walk(&b.td.data, token);
}

// from tests/test_recovery.py: R7Heartbeat.test_url_must_be_http
#[test]
fn url_must_be_http() {
    let b = Base::new("heartbeat_url_must_be_http");
    b.td.write_settings(&[("heartbeat.url", json!("file:///etc/hosts"))]);
    let mut st = mm_base::settings::SettingsFile::new(None, None).unwrap();
    st.load(true);
    let problem = st.problem.clone().unwrap_or_default();
    assert!(
        problem.contains("heartbeat.url must be empty or an http(s) URL"),
        "{problem}"
    );
}

// ---------------------------------------------------------------------------------------------- C1StartGrace

// from tests/test_recovery.py: C1StartGrace (the start reference the watchdog's grace counts from: mmrecover.start_ref)
// (the watchdog runs are `mm watchdog` CLI tests; this is the direct half of
// test_the_grace_counts_from_the_supervisors_own_start_too)
#[test]
fn the_grace_counts_from_the_supervisors_own_start_too() {
    let b = Base::new("grace_counts_from_start");
    let t = now();
    jobs::note_loaded(t - 3600.0);
    write_json(
        &b.td.path(&["state", "run.json"]),
        &json!({"pid": 1, "started": t - 20.0, "clean": false}),
    );
    assert_eq!(jobs::start_ref(t), Some(t - 20.0));
}

// ---------------------------------------------------------------------------------------------- C4Loads

// from tests/test_recovery.py: C4Loads.test_supervisor_loads_an_unloaded_watchdog
#[cfg(target_os = "macos")]
#[test]
fn supervisor_loads_an_unloaded_watchdog() {
    let b = Base::new("supervisor_loads_watchdog");
    b.install_record();
    b.fail_controls(&[("print", &wd(), 113)]);
    jobs::stamp_watchdog(now() - 400.0);
    b.sup().tick();
    let verbs: Vec<String> = b.launchctl().iter().map(|c| c[0].clone()).collect();
    assert_eq!(verbs, ["print", "bootstrap"]);
    assert!(b.has_name("SELF_UNLOADED", "ACTION"), "{:?}", b.names());
    let active = read_json(&b.td.path(&["alerts-state.json"]))["active"].clone();
    assert!(active.get("SELF_UNLOADED:watchdog").is_some(), "{active}");
}

// from tests/test_recovery.py: C4Loads.test_a_good_gh_read_clears_its_source_stale_at_once
#[test]
fn a_good_gh_read_clears_its_source_stale_at_once() {
    let b = Base::new("good_gh_read_clears");
    let st = b.td.s();
    alerts::raise_many(
        &st,
        &[
            (
                "SOURCE_STALE:gh-billing",
                "SOURCE_STALE",
                "ATTENTION",
                "GitHub billing read failed: rc=None",
            ),
            (
                "SOURCE_STALE:gh-runs",
                "SOURCE_STALE",
                "ATTENTION",
                "GitHub runs read failed: rc=None",
            ),
        ],
    );
    let mut sup = b.sup_with(calm(), None, None, true);
    sup.on_deletes_kick(Box::new(|_| false));
    sup.gh_one_read(
        json!({"time": now(), "errors": {"runs": "rc=1"}, "pool_id": "ci:example/project"}),
    );
    sup.tick();
    let active = read_json(&b.td.path(&["alerts-state.json"]))["active"].clone();
    assert!(
        active.get("SOURCE_STALE:gh-billing").is_none(),
        "billing read fine: cleared at once"
    );
    assert!(
        active.get("SOURCE_STALE:gh-runs").is_some(),
        "runs still fails"
    );
    let cleared: Vec<Value> =
        b.td.pushed()
            .into_iter()
            .filter(|r| r["why"] == "cleared")
            .map(|r| r["key"].clone())
            .collect();
    assert_eq!(cleared, [json!("SOURCE_STALE:gh-billing")]);
}

// ---------------------------------------------------------------------------------------------- C3SizesInterval

// from tests/test_recovery.py: C3SizesInterval.test_sizes_interval_is_a_setting
#[test]
fn sizes_interval_is_a_setting() {
    let b = Base::new("sizes_interval_setting");
    b.td.write_settings(&[("disk.sizes_interval_minutes", json!(5))]);
    let (clock, c) = test_clock(now());
    let mut sup = supervisor::Supervisor::new(
        &b.td.profile(),
        supervisor::Opts {
            clock: Some(clock),
            sampler: Some(calm()),
            sizes: true,
            boot: Some(Box::new(
                || json!({"boot_time": 1000.0, "panics": [], "missing_jobs": []}),
            )),
            ..Default::default()
        },
    );
    let kicks = Arc::new(Mutex::new(Vec::new()));
    let (seen, c2) = (kicks.clone(), c.clone());
    sup.on_sizes_kick(Box::new(move || {
        seen.lock().unwrap().push(*c2.lock().unwrap());
        true
    }));
    for _ in 0..31 {
        // 0 .. 300 s, every 10 s
        sup.tick();
        *c.lock().unwrap() += 10.0;
    }
    assert_eq!(
        kicks.lock().unwrap().len(),
        2,
        "at the start and after 5 min"
    );
}

// ---------------------------------------------------------------------------------------------- C5CleanStop (direct half)

// from tests/test_recovery.py: C5CleanStop.test_sigterm_in_the_wait_between_ticks_ends_clean_at_once (its last step:
// after a clean end, the next start is not unclean and counts no start)
#[test]
fn after_a_clean_end_the_next_start_is_not_unclean() {
    let _b = Base::new("clean_end_next_start");
    let st = base_settings(&[]);
    let (_, unclean, _) = jobs::note_start(now(), &st);
    assert!(!unclean, "the first start");
    jobs::note_clean_exit();
    let (lp, unclean, prev) = jobs::note_start(now(), &st);
    assert!(!unclean, "the next start is not unclean");
    assert_eq!(lp["starts"], json!([]));
    assert_eq!(prev["clean"], json!(true));
}

// ---------------------------------------------------------------------------------------------- C6RealSlots

// from tests/test_recovery.py: C6RealSlots.test_observe_mode_shows_the_real_count_and_the_decision
// (the `mm status` line and the JSON Schema half: NOT-PORTED.md)
#[test]
fn observe_mode_shows_the_real_count_and_the_decision() {
    let b = Base::new("observe_real_count");
    let mut sup = supervisor::Supervisor::new(&b.td.profile(), supervisor::Opts::default());
    sup.state_set("virtual_slots", json!(3));
    sup.no_control(); // the controller's count stays 3 (observe: it writes nothing)
    sup.tick();
    let st = b.status();
    assert_eq!(
        (st["slots"].clone(), st["slots_would"].clone()),
        (json!(5), json!(3))
    );
    assert_eq!(
        first_word(&b.q.join("slots")),
        "5",
        "observe mode writes no slots"
    );
}

// ---------------------------------------------------------------------------------------------- R8Never

/// Every `.rs` file of the program crates (not the test crates).
fn program_sources() -> Vec<(PathBuf, String)> {
    let crates = code_dir().join("rust").join("crates");
    let mut out = Vec::new();
    fn walk(d: &std::path::Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(rd) = fs::read_dir(d) else { return };
        let mut es: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        es.sort();
        for p in es {
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs")
                && !p.file_name().is_some_and(|n| n == "tests.rs")
            {
                out.push((p.clone(), without_test_module(&read(&p))));
            }
        }
    }
    for c in names(&crates) {
        if c.starts_with("mm-tests-") || c == "mm-conformance" || c.starts_with('.') {
            continue;
        }
        walk(&crates.join(&c).join("src"), &mut out);
    }
    out
}

/// The file without its trailing `#[cfg(test)] mod NAME { ... }` (the Python scan reads only the program, never its
/// tests). Removed only when the module's closing brace ends the file; any other shape stays in the scan.
fn without_test_module(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().position(|l| l.trim() == "#[cfg(test)]") else {
        return text.to_string();
    };
    let Some(_) = lines
        .get(at + 1)
        .filter(|l| l.starts_with("mod ") && l.trim_end().ends_with('{'))
    else {
        return text.to_string();
    };
    let mut depth = 0i64;
    for (i, l) in lines.iter().enumerate().skip(at + 1) {
        depth += l.matches('{').count() as i64 - l.matches('}').count() as i64;
        if depth == 0 {
            let rest_empty = lines[i + 1..].iter().all(|r| r.trim().is_empty());
            return if rest_empty && l.trim() == "}" {
                lines[..at].join("\n")
            } else {
                text.to_string()
            };
        }
    }
    text.to_string()
}

fn rel(p: &std::path::Path) -> String {
    s(p.strip_prefix(code_dir().join("rust").join("crates"))
        .unwrap_or(p))
}

/// The file's signal type is `enum Sig { Stop, Cont }` and its `rustix()` maps to nothing but Signal::STOP and
/// Signal::CONT: a `kill_process(p, sg.rustix())` there can send no other signal.
fn only_stop_cont_sig(text: &str) -> bool {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mentions: Vec<&str> = flat
        .match_indices("rustix::process::Signal::")
        .map(|(i, m)| {
            let rest = &flat[i + m.len()..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            &rest[..end]
        })
        .collect();
    flat.contains("pub enum Sig { Stop, Cont, }")
        && flat.contains("Sig::Stop => rustix::process::Signal::STOP, Sig::Cont => rustix::process::Signal::CONT,")
        && !mentions.is_empty()
        && mentions.iter().all(|m| *m == "STOP" || *m == "CONT")
}

/// Python `self.proc.terminate()` of the kernel stream (mmsuper.KernelStream.stop): a Popen method, which the
/// Python scan allows (it forbids raw os.kill). Rust's `Child` has no terminate, so mm-super sends SIGTERM to the
/// pid of its own `Child`. Allowed in exactly that place: kernel.rs, `fn terminate(c: &mut Option<Child>)`, the pid
/// from `ch.id()`, SIGTERM.
fn own_child_terminate(file: &str, code: &str, text: &str) -> bool {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    file == "mm-super/src/kernel.rs"
        && code.contains("kill_process(pid, rustix::process::Signal::TERM)")
        && flat.contains("fn terminate(c: &mut Option<Child>) {")
        && flat.contains("i32::try_from(ch.id())")
        && text.matches("Signal::TERM").count() == 1
}

// from tests/test_recovery.py: R8Never.test_no_reboot_shutdown_or_other_signal (over the Rust sources)
// No reboot, shutdown or halt command; SIGKILL only to the run helper's own process group (mm-read run.rs); every
// signal the program sends itself is SIGSTOP or SIGCONT, or 0 (is it alive?). `Child::kill` of a child the code
// started itself is the Python `p.kill()`, which the Python test also allows.
#[test]
fn no_reboot_shutdown_or_other_signal() {
    let srcs = program_sources();
    assert!(!srcs.is_empty());
    let mut bad: Vec<String> = Vec::new();
    for (p, text) in &srcs {
        let file = rel(p);
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let at = format!("{file}:{}: {}", n + 1, line.trim());
            for q in ['"', '\''] {
                for cmd in ["reboot", "shutdown", "halt"] {
                    for pre in ["", "/sbin/", "/usr/sbin/"] {
                        for end in ['"', '\'', ' '] {
                            if code.contains(&format!("{q}{pre}{cmd}{end}")) {
                                bad.push(format!("{at} (a reboot, shutdown or halt command)"));
                            }
                        }
                    }
                }
            }
            if (code.contains("Signal::KILL") || code.contains("kill_process_group("))
                && !(file == "mm-read/src/run.rs"
                    && code.contains("kill_process_group(pid, rustix::process::Signal::KILL)"))
            {
                bad.push(format!(
                    "{at} (SIGKILL or a group signal outside the run helper)"
                ));
            }
            if code.contains("kill_process(")
                && !code.contains("test_kill_process(")
                && !(code.contains("Signal::STOP")
                    || code.contains("Signal::CONT")
                    || (code.contains(".rustix()") && only_stop_cont_sig(text))
                    || own_child_terminate(&file, code, text))
            {
                bad.push(format!("{at} (only SIGSTOP and SIGCONT)"));
            }
            if code.contains("pidfd_send_signal(") && file != "mm-plat/src/linux.rs" {
                bad.push(format!(
                    "{at} (pidfd_send_signal outside the Linux transport)"
                ));
            }
            for raw in ["libc::kill(", "libc::killpg(", "libc::reboot("] {
                if code.contains(raw) {
                    bad.push(format!("{at} ({raw})"));
                }
            }
        }
    }
    assert_eq!(bad, Vec::<String>::new());
}

/// Each free-function `signal_process(...)` call of the program sources (not the plat method, not the definition)
/// with the `Sig::` value it passes: (file below rust/crates, "Sig::Stop" or "Sig::Cont" or the argument text).
fn guarded_calls() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (p, text) in program_sources() {
        if p.file_name().is_some_and(|n| n == "tests.rs") {
            continue; // a #[cfg(test)] module of the source tree
        }
        let code: String = text
            .lines()
            .map(|l| l.split("//").next().unwrap_or(""))
            .collect::<Vec<_>>()
            .join(" ");
        let flat: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
        for (i, m) in flat.match_indices("signal_process(") {
            let before = &flat[..i];
            if before.ends_with('.') || before.ends_with("fn ") || before.ends_with('_') {
                continue;
            }
            let rest = &flat[i + m.len()..];
            let mut depth = 1;
            let mut end = rest.len();
            for (j, c) in rest.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = j;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let args = &rest[..end];
            let sig = ["Sig::Stop", "Sig::Cont"]
                .into_iter()
                .find(|v| args.contains(v))
                .map_or_else(|| args.to_string(), String::from);
            let file = rel(&p);
            let who = if file.starts_with("mm-super/") {
                "mm-super".to_string()
            } else {
                file
            };
            out.push((who, sig));
        }
    }
    out.sort();
    out.dedup();
    out
}

// from tests/test_recovery.py: R8Never.test_only_the_pause_stops_and_only_the_record_continues (over the Rust sources)
// The transport (`kill_process` with `sg.rustix()`, Stop or Cont only) is checked by no_reboot_shutdown_or_other_signal;
// here: the guarded `signal_process` is called with SIGCONT only by the paused record (mm-jobs recover.rs) and with
// SIGSTOP only by the pause (mm-super).
#[test]
fn only_the_pause_stops_and_only_the_record_continues() {
    assert_eq!(
        guarded_calls(),
        [
            (
                "mm-jobs/src/recover.rs".to_string(),
                "Sig::Cont".to_string()
            ),
            ("mm-super".to_string(), "Sig::Stop".to_string()),
        ]
    );
}

// from tests/test_recovery.py: R8Never.test_signal_transports_reject_every_other_signal_before_any_process_access
// (the Python mocks show no process access; here the target is this test's own sleep, and it stays running)
#[test]
fn signal_process_rejects_every_other_signal() {
    let mut kids = Kids::default();
    let pid = kids.sleeper();
    for sig in [0, 15, 2, 9, -1, 123_456] {
        let e = jobs::signal_process(pid, "birth", sig).unwrap_err();
        assert!(e.starts_with("ValueError"), "{sig}: {e}");
    }
    assert!(
        !stopped(pid) && !proc_stat(pid).is_empty(),
        "the process was not touched"
    );
}

// from tests/test_recovery.py: R8Never.test_signal_transports_reject_every_other_signal_before_any_process_access
// (the Linux backend's transport, mm-plat)
#[test]
fn linux_signal_transport_rejects_every_other_signal() {
    let mut kids = Kids::default();
    let pid = kids.sleeper();
    for sig in [0, 15, 2, 9, -1, 123_456] {
        let e = jobs::signal_process_linux(pid, "birth", sig).unwrap_err();
        assert_eq!(
            e, "ValueError: only pause and resume signals are permitted",
            "{sig}"
        );
    }
    assert!(
        !stopped(pid) && !proc_stat(pid).is_empty(),
        "the process was not touched"
    );
}
