// SPDX-License-Identifier: Apache-2.0
//! Recovery, safe mode, systemd units and the cache trim against tests/data/jobs_cases.json (made by
//! tests/gen/gen_jobs.py on the Python reference). Recovery runs in a temporary MM_DATA with fake process
//! identities and a fake kill: no real process is signalled.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::sync::Mutex;

use common::{Fake, Tmp, norm};
use mm_base::Settings;
use mm_jobs::outside::Sig;
use mm_jobs::{cachetrim, recover, systemd};
use serde_json::{Map, Value, json};

const CASES: &str = include_str!("data/jobs_cases.json");

/// MM_DATA is one value for the whole test process: the tests that use the data folder take this lock.
static DATA: Mutex<()> = Mutex::new(());

fn cases() -> Value {
    serde_json::from_str(CASES).unwrap()
}

fn state_lines(t: &Tmp, name: &str) -> Vec<String> {
    std::fs::read_to_string(t.path.join("data/state").join(name))
        .unwrap_or_default()
        .lines()
        .map(|l| mm_base::py::slice(l, Some(20), None).to_string())
        .collect()
}

fn read(t: &Tmp, rel: &str) -> String {
    std::fs::read_to_string(t.path.join("data").join(rel)).unwrap()
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// One recovery case of jobs_cases.json: add the record, resume it (with a legacy pid 700), drop one pid, resume
/// an empty record; the record file, the pids continued, the signals and recovery.log as Python's.
fn recovery_case(t: &Tmp, fake: &Fake, r: &Value) {
    for (pid, st) in obj(&r["starts"]) {
        fake.starts
            .lock()
            .unwrap()
            .push((pid.parse().unwrap(), st.as_str().unwrap().into()));
    }
    for (pid, n) in obj(&r["kill_errors"]) {
        fake.kill_errors
            .lock()
            .unwrap()
            .push((pid.parse().unwrap(), n.as_i64().unwrap() as i32));
    }
    recover::add_paused(&obj(&r["record"])).unwrap();
    assert_eq!(read(t, "state/paused.json"), r["added"].as_str().unwrap());
    let mut legacy = Map::new();
    legacy.insert("700".into(), json!("G"));
    let done = recover::resume_paused(fake, "test why", Some(1000.0), Some(&legacy)).unwrap();
    assert_eq!(json!(done), r["done"]);
    assert_eq!(read(t, "state/paused.json"), r["after"].as_str().unwrap());
    assert_eq!(json!(state_lines(t, "recovery.log")), r["log"]);
    let sigs: Vec<Value> = fake
        .signals
        .lock()
        .unwrap()
        .iter()
        .map(|(p, s)| match s {
            Some(Sig::Cont) => json!([p, "SIGCONT"]),
            Some(Sig::Stop) => json!([p, "SIGSTOP"]),
            None => json!([p, 0]),
        })
        .collect();
    assert_eq!(Value::Array(sigs), r["signals"]);
    recover::drop_paused(&["300".into()]).unwrap();
    assert_eq!(read(t, "state/paused.json"), r["dropped"].as_str().unwrap());
    std::fs::remove_file(recover::paused_file().unwrap()).unwrap();
    assert_eq!(
        json!(recover::resume_paused(fake, "again", Some(1000.0), None).unwrap()),
        r["empty"]
    );
    assert_eq!(json!(state_lines(t, "recovery.log")), r["log2"]);
}

/// R6 fix 2 (S3): a VALID pause record covers each resume path (a matching pid, a reused identity, an unreadable
/// identity, a failed signal, a vanished pid, a legacy pid), as Python d0fe3fe.
#[test]
fn recovery_of_a_valid_record_matches_python() {
    let _g = DATA.lock().unwrap();
    let c = cases();
    let t = Tmp::new("recvalid");
    std::fs::create_dir_all(t.path.join("data/state")).unwrap();
    mm_base::paths::set_env("MM_DATA", &t.join("data"));
    recovery_case(&t, &Fake::default(), &c["recovery_valid"]);
}

#[test]
fn recovery_and_safe_mode_match_python() {
    let _g = DATA.lock().unwrap();
    let c = cases();
    let t = Tmp::new("rec");
    std::fs::create_dir_all(t.path.join("data/state")).unwrap();
    mm_base::paths::set_env("MM_DATA", &t.join("data"));

    // ---- the paused record and resume_paused
    let fake = Fake::default();
    recovery_case(&t, &fake, &c["recovery"]);
    // ---- unclean starts, safe mode, the watchdog stamp, the boot record
    let e = &c["starts"];
    let s = Settings::defaults();
    let a = recover::note_start(&fake, 5000.0, &s).unwrap();
    assert_eq!(
        json!([a.crash_loop.to_value(), a.unclean, a.prev]),
        e["first"]
    );
    let b = recover::note_start(&fake, 5010.5, &s).unwrap();
    let mut prev = obj(b.prev.as_ref().unwrap());
    prev.shift_remove("pid");
    assert_eq!(
        json!([b.crash_loop.to_value(), b.unclean, prev]),
        e["second"]
    );
    assert_eq!(
        read(&t, "state/starts.json"),
        e["starts_file"].as_str().unwrap()
    );
    let safe = recover::enter_safe(&"x".repeat(310), 6000.0, Some("m1")).unwrap();
    assert_eq!(Value::Object(safe), e["safe"]);
    let again = recover::enter_safe("other", 6001.0, Some("m1")).unwrap();
    assert_eq!(Value::Object(again), e["safe_again"]);
    recover::mark_safe_slot_write("WOULD 4 -> 3").unwrap();
    assert_eq!(read(&t, "safe.json"), e["safe_file"].as_str().unwrap());
    let cleared = recover::clear_safe("mm on").unwrap().map(Value::Object);
    assert_eq!(cleared.unwrap_or(Value::Null), e["cleared"]);
    assert_eq!(
        recover::clear_safe("mm on")
            .unwrap()
            .map(Value::Object)
            .unwrap_or(Value::Null),
        e["cleared_again"]
    );
    assert_eq!(
        t.path.join("data/state/starts.json").exists(),
        e["starts_left"].as_bool().unwrap()
    );
    recover::stamp_watchdog(1234.5678).unwrap();
    assert_eq!(
        read(&t, "state/watchdog.stamp"),
        e["stamp"].as_str().unwrap()
    );
    assert_eq!(json!(recover::watchdog_age(1300.0).unwrap()), e["age"]);
    recover::note_loaded(7000.0).unwrap();
    assert_eq!(json!(recover::start_ref(7000.0).unwrap()), e["start_ref"]);
    assert_eq!(
        json!(recover::start_ref(4000.0).unwrap()),
        e["start_ref_early"]
    );
    recover::save_boot(&obj(&json!({"boot_time": 1.5, "panics": [], "seen": 2}))).unwrap();
    assert_eq!(
        read(&t, "state/boot.json"),
        e["boot_file"].as_str().unwrap()
    );
    assert_eq!(json!(state_lines(&t, "recovery.log")), e["log"]);

    // ---- a broken record is PausedBroken, never "no record": no pause, no signal, the file kept byte for byte
    let f = recover::paused_file().unwrap();
    let n = fake.signals.lock().unwrap().len();
    for (text, problem) in [
        (
            "{\"1\": ",
            "state/paused.json: cannot be read (JSONDecodeError)",
        ),
        ("[1]", "state/paused.json: not a JSON object"),
        (
            "{\"x1\": \"A\"}",
            "state/paused.json: an entry is not pid -> start time",
        ),
        (
            "{\"2147483648\": \"A\"}",
            "state/paused.json: an entry is not pid -> start time",
        ),
        (
            "{\"7\": \"\"}",
            "state/paused.json: an entry is not pid -> start time",
        ),
    ] {
        std::fs::write(&f, text).unwrap();
        let e = recover::read_paused().unwrap_err();
        assert_eq!(
            (e.class.as_str(), e.msg.as_str()),
            (recover::PAUSED_BROKEN, problem),
            "{text}"
        );
        assert_eq!(
            recover::resume_paused(&fake, "x", None, None).unwrap(),
            Vec::<i64>::new(),
            "{text}"
        );
        assert_eq!(
            recover::add_paused(&obj(&json!({"9": "Z"})))
                .unwrap_err()
                .class,
            recover::PAUSED_BROKEN
        );
        recover::drop_paused(&["1".into()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&f).unwrap(),
            text,
            "{text}: never written over"
        );
    }
    assert_eq!(
        fake.signals.lock().unwrap().len(),
        n,
        "nothing signalled from a broken record"
    );
}

#[test]
fn signals_check_the_identity_first() {
    let fake = Fake::default();
    fake.starts.lock().unwrap().push((10, "A".into()));
    // a changed identity: no signal at all
    let e = recover::signal_process(&fake, 10, &json!("B"), Sig::Stop).unwrap_err();
    assert_eq!(
        (e.class.as_str(), e.msg.as_str()),
        ("ProcessLookupError", "process identity changed")
    );
    assert!(fake.signals.lock().unwrap().is_empty());
    recover::signal_process(&fake, 10, &json!("A"), Sig::Stop).unwrap();
    assert_eq!(
        fake.signals.lock().unwrap().as_slice(),
        &[(10, Some(Sig::Stop))]
    );
    // systemd: the pidfd path with the same check; a record that is no text never matches
    let sd = common::fake_systemd();
    sd.starts.lock().unwrap().push((11, "linux:b:1".into()));
    assert!(recover::signal_process(&sd, 11, &json!(5), Sig::Cont).is_err());
    recover::signal_process(&sd, 11, &json!("linux:b:1"), Sig::Cont).unwrap();
    assert_eq!(
        sd.signals.lock().unwrap().as_slice(),
        &[(11, Some(Sig::Cont))]
    );
}

#[test]
fn systemd_units_match_python() {
    let c = cases();
    let u = &c["systemd"];
    let env = vec![
        ("MM_DATA".to_string(), "/d a/t\"a".to_string()),
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
    ];
    let argv = vec!["/opt/m m/bin/mm".to_string(), "--x=%h$y".to_string()];
    let got = systemd::units(
        "com.example.mm",
        "com.example.mm-watchdog",
        &argv,
        &env,
        60,
        30,
    )
    .unwrap();
    let want = u["units"].as_object().unwrap();
    assert_eq!(got.len(), want.len());
    for ((name, text), (wn, wt)) in got.iter().zip(want.iter()) {
        assert_eq!(name, wn);
        assert_eq!(text, wt.as_str().unwrap(), "{name}");
    }
    for q in u["quoted"].as_array().unwrap() {
        assert_eq!(
            systemd::quoted(q[0].as_str().unwrap(), q[1].as_bool().unwrap()),
            q[2].as_str().unwrap()
        );
    }
    assert!(systemd::units("bad label", "w", &argv, &env, 60, 30).is_err());
}

#[test]
fn systemd_and_launchctl_commands() {
    let _g = DATA.lock().unwrap();
    let t = Tmp::new("sysd");
    // the fixture systemctl: it records its argv
    let fake_ctl = t.join("systemctl");
    let rec = t.join("calls");
    std::fs::write(
        &fake_ctl,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{rec}'\ncase \"$2\" in is-active) exit 3;; esac\nexit 0\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &fake_ctl,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    mm_base::paths::set_env("MM_SYSTEMCTL", &fake_ctl);
    mm_base::paths::set_env("XDG_CONFIG_HOME", &t.join("cfg"));
    std::fs::create_dir_all(t.path.join("cfg/systemd/user")).unwrap();
    std::fs::write(t.path.join("cfg/systemd/user/wd.timer"), "").unwrap();
    let fake = common::fake_systemd();
    assert_eq!(systemd::directory(), t.path.join("cfg/systemd/user"));
    assert_eq!(systemd::unit("wd").unwrap(), "wd.timer");
    assert!(!systemd::loaded(&fake, "sup").unwrap());
    assert_eq!(systemd::start(&fake, "sup").unwrap(), Some(0));
    assert_eq!(systemd::stop(&fake, "wd").unwrap(), Some(0));
    assert_eq!(systemd::restart(&fake, "wd"), Some(0));
    let calls = std::fs::read_to_string(&rec).unwrap();
    assert_eq!(
        calls,
        "--user is-active --quiet sup.service\n--user enable --now sup.service\n--user disable --now wd.timer\n\
         --user stop wd.service\n--user restart wd.service\n"
    );
    // launchctl only where the platform has launchd
    assert_eq!(
        systemd::launchctl(&fake, &["print", "x"]),
        (None, String::new())
    );
    mm_base::paths::set_env("MM_LAUNCHCTL", &fake_ctl);
    let mac = Fake::default();
    assert_eq!(
        systemd::launchctl(&mac, &["kickstart", "-k", "gui/1/x"]).0,
        Some(0)
    );
    assert!(
        std::fs::read_to_string(&rec)
            .unwrap()
            .ends_with("kickstart -k gui/1/x\n")
    );
    mm_base::paths::set_env("MM_SYSTEMCTL", "/nonexistent/systemctl");
    mm_base::paths::set_env("MM_LAUNCHCTL", "/nonexistent/launchctl");
}

#[test]
fn trims_match_python() {
    let c = cases();
    for case in c["trims"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let t = Tmp::new("trim");
        let cache = t.path.join(format!("cache-{name}"));
        for d in ["ab", "cd", "xyz"] {
            std::fs::create_dir_all(cache.join(d)).unwrap();
        }
        let now = mm_base::time::now();
        for f in case["files"].as_array().unwrap() {
            let rel = f[0].as_str().unwrap();
            let p = cache.join(rel);
            let body = if rel == "MARK" {
                case["marker"].as_str().unwrap().to_string()
            } else {
                "x".repeat(f[1].as_u64().unwrap() as usize)
            };
            std::fs::write(&p, body).unwrap();
            common::set_mtime(&p, now - f[2].as_f64().unwrap());
        }
        let log = t.path.join(format!("trim-{name}.log"));
        let mut argv: Vec<String> = [
            "--cache",
            &cache.to_string_lossy(),
            "--wait",
            "0",
            "--log",
            &log.to_string_lossy(),
            "--live",
            r#"{"names": ["no-such-tool-c8"]}"#,
            "--machine",
            "m1",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        argv.extend(
            case["argv_tail"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string()),
        );
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut sleep = |_: f64| {};
        let mut clock = mm_base::time::now;
        let mut io = cachetrim::TrimIo {
            stdout: &mut out,
            stderr: &mut err,
            sleep: &mut sleep,
            now: &mut clock,
        };
        let fake = Fake::default();
        let rc = cachetrim::main(&argv, &fake, &mut io);
        assert_eq!(
            i64::from(rc),
            case["rc"].as_i64().unwrap(),
            "{name}: {}",
            String::from_utf8_lossy(&err)
        );
        assert_eq!(
            norm(&String::from_utf8(out).unwrap(), &t.path),
            case["stdout"].as_str().unwrap(),
            "{name}"
        );
        let lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| norm(mm_base::py::slice(l, Some(20), None), &t.path))
            .collect();
        assert_eq!(json!(lines), case["lines"], "{name}");
        let mut left: Vec<String> = Vec::new();
        for d in ["", "ab", "cd", "xyz"] {
            for e in std::fs::read_dir(cache.join(d)).unwrap() {
                let e = e.unwrap();
                if e.file_type().unwrap().is_file() {
                    left.push(if d.is_empty() {
                        e.file_name().to_string_lossy().into_owned()
                    } else {
                        format!("{d}/{}", e.file_name().to_string_lossy())
                    });
                }
            }
        }
        left.sort();
        assert_eq!(json!(left), case["left"], "{name}");
    }
}

#[test]
fn trim_refuses_while_a_tool_runs() {
    // the fake process list holds a live `go`: refused (exit 3) after --wait, nothing deleted
    #[derive(Debug)]
    struct Busy(Fake);
    impl mm_jobs::Outside for Busy {
        fn run(&self, a: &[String], t: f64, e: &[(String, String)]) -> (Option<i32>, String) {
            self.0.run(a, t, e)
        }
        fn run_full(&self, a: &[String], t: f64) -> mm_jobs::outside::Ran {
            self.0.run_full(a, t)
        }
        fn read_ps(&self) -> Option<Vec<mm_jobs::Proc>> {
            Some(vec![mm_jobs::outside::proc_named(
                4321,
                "/usr/local/go/bin/go",
            )])
        }
        fn live_named(
            &self,
            p: &[mm_jobs::Proc],
            s: &Map<String, Value>,
        ) -> Result<Vec<mm_jobs::Proc>, mm_jobs::JobError> {
            self.0.live_named(p, s)
        }
        fn read_regular(&self, p: &std::path::Path, l: usize) -> Option<Vec<u8>> {
            self.0.read_regular(p, l)
        }
        fn lsof(&self) -> Option<String> {
            None
        }
        fn user_temp_argv(&self) -> Option<Vec<String>> {
            None
        }
        fn service(&self) -> &'static str {
            "launchd"
        }
        fn panic_dir(&self) -> Option<String> {
            None
        }
        fn ps_args_argv(&self) -> Option<Vec<String>> {
            None
        }
        fn ps_lstart_argv(&self, _: i64) -> Option<Vec<String>> {
            None
        }
        fn proc_start(&self, _: i64) -> Option<String> {
            None
        }
        fn pidfd_signal(&self, _: i64, _: Option<&str>, _: Sig) -> Result<(), mm_jobs::JobError> {
            Ok(())
        }
        fn kill(&self, _: i64, _: Option<Sig>) -> Result<(), mm_jobs::JobError> {
            Ok(())
        }
        fn boot_time(&self) -> Option<f64> {
            None
        }
        fn total_mb(&self) -> f64 {
            0.0
        }
        fn memory_sample(&self, _: f64) -> Map<String, Value> {
            Map::new()
        }
    }
    let t = Tmp::new("busy");
    std::fs::create_dir_all(t.path.join("c/ab")).unwrap();
    std::fs::write(t.path.join("c/ab/old"), "x").unwrap();
    common::set_mtime(&t.path.join("c/ab/old"), 1000.0);
    let log = t.join("log");
    let argv: Vec<String> = [
        "--cache",
        &t.join("c"),
        "--wait",
        "0.8", // a margin for slow CI hosts: at least two polls before the deadline
        "--poll",
        "0.05",
        "--log",
        &log,
        "--live",
        r#"{"names": ["go"]}"#,
        "--machine",
        "m1",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut slept = 0;
    let mut sleep = |s: f64| {
        slept += 1;
        std::thread::sleep(std::time::Duration::from_secs_f64(s));
    };
    let mut clock = mm_base::time::now;
    let mut io = cachetrim::TrimIo {
        stdout: &mut out,
        stderr: &mut err,
        sleep: &mut sleep,
        now: &mut clock,
    };
    assert_eq!(cachetrim::main(&argv, &Busy(Fake::default()), &mut io), 3);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "refused live_tools=4321:go after_s=0.8\n"
    );
    assert!(slept >= 2);
    assert!(t.path.join("c/ab/old").exists());
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains(" KEEP rule=trim path=")
    );
}

/// R3b B3: a record the port rejects (a lone surrogate, NaN) is never "missing": note_start fails before it
/// writes anything, and both records stay as they were.
#[test]
fn rejected_start_records_stop_note_start() {
    let _g = DATA.lock().unwrap();
    let t = Tmp::new("b3");
    std::fs::create_dir_all(t.path.join("data/state")).unwrap();
    mm_base::paths::set_env("MM_DATA", &t.join("data"));
    let mut s = Settings::defaults();
    s.set("self.crash_loop_starts", json!(3));
    let fake = Fake::default();
    let run = t.path.join("data/state/run.json");
    let starts = t.path.join("data/state/starts.json");
    let run_text = "{\"clean\":false,\"started\":1000,\"extra\":\"\\ud800\"}";
    let starts_text = "[4990.0, 4995.0]";
    std::fs::write(&run, run_text).unwrap();
    std::fs::write(&starts, starts_text).unwrap();
    let e = recover::note_start(&fake, 5000.0, &s).unwrap_err();
    assert!(e.msg.contains("E_JSON_UNICODE"), "{e:?}");
    assert_eq!(std::fs::read_to_string(&run).unwrap(), run_text);
    assert_eq!(std::fs::read_to_string(&starts).unwrap(), starts_text);
    // a rejected value in starts.json: the history is not erased
    std::fs::write(&run, "{\"clean\":false,\"started\":1000}").unwrap();
    std::fs::write(&starts, "[4990.0, NaN]").unwrap();
    let e = recover::note_start(&fake, 5000.0, &s).unwrap_err();
    assert!(e.msg.contains("E_JSON_NUMBER"), "{e:?}");
    assert_eq!(std::fs::read_to_string(&starts).unwrap(), "[4990.0, NaN]");
    assert_eq!(
        std::fs::read_to_string(&run).unwrap(),
        "{\"clean\":false,\"started\":1000}"
    );
    // the other readers whose answer changes a guard fail the same way
    std::fs::write(&run, run_text).unwrap();
    assert!(recover::start_ref(5000.0).is_err());
    assert!(recover::note_clean_exit(&fake).is_err());
    assert_eq!(std::fs::read_to_string(&run).unwrap(), run_text);
    std::fs::write(t.path.join("data/state/boot.json"), "{\"t\": Infinity}").unwrap();
    assert!(recover::boot_record().is_err());
    // the sane sequence still counts the third unclean start
    std::fs::write(&run, "{\"clean\":false,\"started\":1000}").unwrap();
    std::fs::write(&starts, starts_text).unwrap();
    let a = recover::note_start(&fake, 5000.0, &s).unwrap();
    assert!(a.unclean);
    assert_eq!(a.crash_loop.starts.len(), 3);
}

/// R3b S4: the birth check matched process A earlier; A exits and its pid goes to B before the signal. The
/// re-check inside signal_process (the last step before the signal) sees B and sends nothing. (The window from
/// that re-check to the signal stays: an exception inherited from the Python, on macOS only.)
#[test]
fn a_reused_pid_gets_no_signal() {
    let fake = Fake::default();
    fake.starts
        .lock()
        .unwrap()
        .push((12, "Fri Nov  6 10:00:00 2026".into()));
    let seen = recover::start_time(&fake, 12).unwrap();
    fake.starts.lock().unwrap()[0].1 = "Fri Nov  6 10:00:07 2026".into();
    let e = recover::signal_process(&fake, 12, &json!(seen), Sig::Stop).unwrap_err();
    assert_eq!(e.class, "ProcessLookupError");
    assert!(fake.signals.lock().unwrap().is_empty());
}
