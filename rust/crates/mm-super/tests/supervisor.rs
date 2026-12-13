// SPDX-License-Identifier: Apache-2.0
//! The supervisor on a fake queue (tests/test_supervisor.py, test_pause_*): slot writes by mode, observe mode and
//! the off switch, status.json, bad settings, the pause on fake processes, the readings check, masking.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use mm_base::MmError;
use mm_super::{Options, Sampler, Supervisor};
use serde_json::{Value, json};

const SECRET: &str = "GH_TOKEN=ghp_PLANTEDPLANTEDPLANTEDPLANTED1234";

fn sampler_of(over: Value) -> Sampler {
    Box::new(move |now, ticks| {
        let mut d = calm_sample(now);
        for (k, v) in obj(over.clone()) {
            d.insert(k, v);
        }
        Ok::<_, MmError>((d, ticks))
    })
}

fn red() -> Sampler {
    sampler_of(json!({"free_pct": 30}))
}

type T = Arc<Mutex<f64>>;

fn clock() -> T {
    Arc::new(Mutex::new(mm_base::time::now()))
}

fn sup(f: &Fakes, sampler: Sampler, t: &T, mut o: Options) -> Supervisor {
    let tc = Arc::clone(t);
    o.kernel = false;
    o.sizes = false;
    o.slow_jobs = false;
    o.check_readings = false;
    o.sampler = Some(sampler);
    o.clock = Some(Arc::new(move || *tc.lock().unwrap()));
    Supervisor::new(profile(json!({})), o, f.deps()).unwrap()
}

fn ticks(s: &mut Supervisor, n: usize, t: &T) {
    for _ in 0..n {
        s.tick().unwrap();
        *t.lock().unwrap() += 10.0;
    }
}

fn base_settings(d: &TempData, extra: &[(&str, &str)]) {
    let mut kv = vec![
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
    ];
    kv.extend_from_slice(extra);
    d.settings(&kv);
}

fn run_mode(d: &TempData, f: &Fakes, mode: &str, observe: bool) -> std::path::PathBuf {
    let test_slots = d.root.join("test-slots");
    std::fs::write(&test_slots, "6\n").unwrap();
    let p = format!("{:?}", test_slots.to_str().unwrap());
    let m = format!("{mode:?}");
    let o = if observe { "true" } else { "false" };
    base_settings(
        d,
        &[
            ("mode.observe", o),
            ("mode.slot_writes", &m),
            ("mode.slots_file", &p),
        ],
    );
    let t = clock();
    let mut s = sup(f, red(), &t, Options::default());
    ticks(&mut s, 2, &t);
    test_slots
}

fn queue_fakes(d: &TempData) -> Fakes {
    Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 5)))
}

#[test]
fn test_mode_writes_only_the_test_file() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    let file = run_mode(&d, &f, "test", false);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "3\n");
    assert_eq!(
        d.read(&["queue", "slots"]),
        "5\n",
        "the queue's slots file is untouched"
    );
    assert!(
        d.decisions().contains("SET slots 6 -> 3: RED"),
        "{}",
        d.decisions()
    );
    let st = d.json(&["status.json"]);
    assert_eq!(
        (
            st["state"].clone(),
            st["mode"].clone(),
            st["machine_id"].clone()
        ),
        (json!("RED"), json!("act"), json!("test-machine"))
    );
    assert!(d.names().contains(&"MEM_RED".to_string()));
}

#[test]
fn observe_mode_only_records_would() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    let file = run_mode(&d, &f, "test", true);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "6\n");
    assert!(
        d.decisions().contains("WOULD slots 5 -> 3"),
        "{}",
        d.decisions()
    );
    assert_eq!(d.json(&["status.json"])["mode"], json!("observe"));
}

#[test]
fn off_switch_turns_actions_off_and_alerts() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    std::fs::write(
        d.file(&["off.json"]),
        r#"{"off": true, "since": "x", "reason": "test"}"#,
    )
    .unwrap();
    let file = run_mode(&d, &f, "test", false);
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "6\n",
        "off: no write"
    );
    assert!(d.decisions().contains("WOULD slots"));
    assert_eq!(d.json(&["status.json"])["mode"], json!("off"));
    assert!(d.names().contains(&"OFF".to_string()), "{:?}", d.names());
}

#[test]
fn live_mode_needs_the_flag() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    run_mode(&d, &f, "live", false);
    assert_eq!(d.read(&["queue", "slots"]), "5\n");
    assert!(d.decisions().contains("WOULD slots 5 -> 3"));
    assert!(
        d.decisions()
            .contains("(live writes refused: this run lacks --allow-live-slots)")
    );
}

#[test]
fn live_mode_with_flag_writes_the_queue() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    base_settings(
        &d,
        &[("mode.observe", "false"), ("mode.slot_writes", "\"live\"")],
    );
    let t = clock();
    let o = Options {
        allow_live_slots: true,
        ..Options::default()
    };
    let mut s = sup(&f, red(), &t, o);
    ticks(&mut s, 1, &t);
    assert_eq!(d.read(&["queue", "slots"]), "3\n");
}

#[test]
fn a_hand_change_is_kept_and_decisions_step_from_it() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    base_settings(
        &d,
        &[("mode.observe", "false"), ("mode.slot_writes", "\"live\"")],
    );
    let t = clock();
    let o = Options {
        allow_live_slots: true,
        ..Options::default()
    };
    let mut s = sup(&f, sampler_of(json!({})), &t, o);
    ticks(&mut s, 2, &t);
    std::fs::write(d.file(&["queue", "slots"]), "7\n").unwrap();
    ticks(&mut s, 3, &t);
    assert_eq!(
        d.read(&["queue", "slots"]),
        "7\n",
        "GREEN: the hand value stays"
    );
    s.sampler = Some(sampler_of(json!({"free_pct": 45})));
    ticks(&mut s, 1, &t);
    assert_eq!(d.read(&["queue", "slots"]), "6\n");
    assert!(
        d.decisions().contains("SET slots 7 -> 6: AMBER"),
        "{}",
        d.decisions()
    );
}

#[test]
fn an_unreadable_file_gets_no_decision_and_no_write() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    base_settings(
        &d,
        &[("mode.observe", "false"), ("mode.slot_writes", "\"live\"")],
    );
    std::fs::write(d.file(&["queue", "slots"]), "garbage\n").unwrap();
    let t = clock();
    let o = Options {
        allow_live_slots: true,
        ..Options::default()
    };
    let mut s = sup(&f, red(), &t, o);
    s.state.insert("virtual_slots".into(), json!(5));
    ticks(&mut s, 3, &t);
    assert_eq!(
        d.read(&["queue", "slots"]),
        "garbage\n",
        "no guess written over a file it cannot read"
    );
    assert_eq!(
        d.decisions().matches(" SKIP slots: ").count(),
        1,
        "logged once per 10 min"
    );
    assert!(
        d.decisions().contains("unreadable (ValueError)"),
        "{}",
        d.decisions()
    );
    assert_eq!(d.json(&["status.json"])["slots_would"], Value::Null);
}

#[test]
fn status_record_matches_its_schema() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    let t = clock();
    let mut s = sup(&f, sampler_of(json!({})), &t, Options::default());
    ticks(&mut s, 2, &t);
    let st = d.json(&["status.json"]);
    let schema = mm_alerts::schema::load("status").unwrap();
    assert_eq!(
        mm_alerts::schema::validate(&st, &schema).unwrap(),
        Vec::<String>::new(),
        "{st}"
    );
    assert_eq!(
        (
            st["kind"].clone(),
            st["schema_version"].clone(),
            st["heartbeat"]["tick"].clone()
        ),
        (json!("machine"), json!(1), json!(2))
    );
    assert_eq!(
        st["facts"]["cpu_model"],
        json!("Fake?CPU"),
        "the CPU name is cleaned"
    );
    assert_eq!(st["facts"]["disk_gb_total"], json!(994.7));
    let res = d.json(&["resources.json"]);
    let rs = mm_alerts::schema::load("resource").unwrap();
    assert_eq!(
        mm_alerts::schema::validate(&res, &rs).unwrap(),
        Vec::<String>::new(),
        "{res}"
    );
    assert!(
        d.read(&["metrics.csv"])
            .starts_with("time,machine_id,state")
    );
    let ctl = d.json(&["state", "controller.json"]);
    assert!(ctl["offsets"].is_object(), "{ctl}");
}

#[test]
fn raises_and_clears_settings_bad() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    d.settings(&[("slots.floor", "3")]);
    let t = clock();
    let mut s = sup(&f, sampler_of(json!({})), &t, Options::default());
    s.tick().unwrap();
    let good = d.read(&["settings.toml"]);
    std::fs::write(d.file(&["settings.toml"]), "[slots\n").unwrap();
    let fh = std::fs::File::options()
        .append(true)
        .open(d.file(&["settings.toml"]))
        .unwrap();
    fh.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(50))
        .unwrap();
    *t.lock().unwrap() += 10.0;
    s.tick().unwrap();
    let bad: Vec<(Value, Value)> = d
        .pushed()
        .iter()
        .filter(|r| r["name"] == json!("SETTINGS_BAD"))
        .map(|r| (r["level"].clone(), r["command"].clone()))
        .collect();
    assert_eq!(bad, vec![(json!("ACTION"), json!("mm check"))]);
    std::fs::write(d.file(&["settings.toml"]), good).unwrap();
    let fh = std::fs::File::options()
        .append(true)
        .open(d.file(&["settings.toml"]))
        .unwrap();
    fh.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(100))
        .unwrap();
    for _ in 0..2 {
        *t.lock().unwrap() += 400.0;
        s.tick().unwrap();
    }
    let why: Vec<Value> = d
        .pushed()
        .iter()
        .filter(|r| r["name"] == json!("SETTINGS_BAD"))
        .map(|r| r["why"].clone())
        .collect();
    assert_eq!(why, vec![json!("new"), json!("cleared")]);
}

#[test]
fn no_settings_at_all_still_alerts() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    std::fs::write(d.file(&["settings.toml"]), "[broken\n").unwrap();
    let t = clock();
    let mut s = sup(&f, sampler_of(json!({})), &t, Options::default());
    s.tick().unwrap();
    let got: Vec<(Value, Value)> = d
        .pushed()
        .iter()
        .map(|r| (r["name"].clone(), r["level"].clone()))
        .collect();
    assert_eq!(got, vec![(json!("SETTINGS_BAD"), json!("ACTION"))]);
    assert_eq!(
        d.json(&["status.json"])["heartbeat"]["note"],
        json!("no valid settings")
    );
}

fn busy_call(f: &Fakes, d: &TempData, label: &str) {
    let q = f.queue.as_ref().unwrap();
    std::fs::write(d.file(&["queue", ".slot.1"]), format!("S 4100 {label}\n")).unwrap();
    *q.read.lock().unwrap() = obj(json!({"slots": 5, "tickets": [],
        "busy": [{"slot": ".slot.1", "pid": 4100, "since": 1000.0, "label": label, "mode": "S"}]}));
    let mut h = f.host.st();
    h.writers = Some(vec![4100, 4200]);
    h.argv.insert(
        4100,
        vec!["/usr/bin/python3".into(), "-I".into(), "launcher.py".into()],
    );
    h.argv.insert(4200, vec!["/bin/cat".into()]);
    h.procs = Some(vec![
        obj(json!({"pid": 4100, "ppid": 1, "rss_mb": 10.0, "cpu": 1.0, "comm": "python3"})),
        obj(json!({"pid": 4101, "ppid": 4100, "rss_mb": 10.0, "cpu": 1.0, "comm": "sleep"})),
        obj(json!({"pid": 4200, "ppid": 1, "rss_mb": 10.0, "cpu": 1.0, "comm": "cat"})),
    ]);
    let mut r = f.rec.st();
    for (p, b) in [
        (4100, "Thu Nov  6 10:00:00 2026"),
        (4101, "Thu Nov  6 10:00:01 2026"),
        (4200, "x"),
    ] {
        r.births.insert(p, b.into());
    }
}

#[test]
fn pause_and_resume_fake_tree_only() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    busy_call(&f, &d, "go test");
    base_settings(
        &d,
        &[
            ("mode.observe", "false"),
            ("pause_newest_call.enabled", "true"),
        ],
    );
    let t = clock();
    let mut s = sup(
        &f,
        sampler_of(json!({"free_pct": 70, "pressure": 4})),
        &t,
        Options::default(),
    );
    ticks(&mut s, 2, &t);
    let mut stopped = f.rec.st().stopped.clone();
    stopped.sort_unstable();
    assert_eq!(
        stopped,
        vec![4100, 4101],
        "the launcher and its child, never the other opener"
    );
    assert!(
        d.decisions()
            .contains("PAUSE \"go test\" pids [4100, 4101]"),
        "{}",
        d.decisions()
    );
    assert!(
        d.decisions().contains("PAUSE-REFUSED pause refused at"),
        "{}",
        d.decisions()
    );
    assert!(
        d.names().contains(&"PAUSE_REFUSED".to_string()),
        "{:?}",
        d.names()
    );
    // calm for resume_after_green_s (default) continues it
    s.sampler = Some(sampler_of(json!({})));
    for _ in 0..40 {
        s.tick().unwrap();
        *t.lock().unwrap() += 10.0;
        if f.rec.st().paused.is_empty() {
            break;
        }
    }
    let resumed = f.rec.st().resumed.clone();
    assert!(
        resumed
            .iter()
            .any(|(why, p)| why == "green" && p == &vec![4100, 4101]),
        "{resumed:?}"
    );
    assert!(d.decisions().contains("RESUME pids [4100, 4101]"));
}

#[test]
fn observe_mode_logs_would_pause_masked() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    busy_call(&f, &d, &format!("go test {SECRET}"));
    base_settings(&d, &[("pause_newest_call.enabled", "true")]);
    let t = clock();
    let mut s = sup(
        &f,
        sampler_of(json!({"free_pct": 70, "pressure": 4})),
        &t,
        Options::default(),
    );
    ticks(&mut s, 2, &t);
    let log = d.decisions();
    assert!(log.contains("WOULD-PAUSE"), "{log}");
    assert!(!log.contains("ghp_PLANTED"), "{log}");
    assert!(
        f.rec.st().stopped.is_empty(),
        "nothing stopped in observe mode"
    );
}

#[test]
fn turning_pausing_off_releases_the_pause() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    f.rec.st().paused.insert("4100".into(), json!("t"));
    let t = clock();
    let mut s = sup(&f, sampler_of(json!({})), &t, Options::default());
    // a pause left by an earlier run is continued at start
    assert!(
        d.decisions().contains("RESUME pids [4100] (start)"),
        "{}",
        d.decisions()
    );
    f.rec.st().paused.insert("4101".into(), json!("t"));
    base_settings(&d, &[("pause_newest_call.enabled", "false")]);
    ticks(&mut s, 1, &t);
    assert!(
        d.decisions()
            .contains("RESUME pids [4101] (pausing disabled)"),
        "{}",
        d.decisions()
    );
}

#[test]
fn mismatch_raises_action_and_falls_back() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    f.host.st().check = vec!["free_pct fast=80.0 command=60.0".into()];
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        ..Options::default()
    };
    let mut s = Supervisor::new(profile(json!({})), o, f.deps()).unwrap();
    s.tick().unwrap();
    assert!(f.host.st().command_samples > 0, "the fallback sampler ran");
    assert!(
        d.pushed()
            .iter()
            .any(|r| r["name"] == json!("READINGS_MISMATCH") && r["level"] == json!("ACTION"))
    );
    assert_eq!(d.json(&["status.json"])["sampler"], json!("commands"));
}

#[test]
fn queue_label_secret_never_reaches_written_files() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    busy_call(&f, &d, &format!("go test {SECRET}"));
    base_settings(&d, &[]);
    let t = clock();
    let mut s = sup(&f, red(), &t, Options::default());
    ticks(&mut s, 2, &t);
    assert!(d.names().contains(&"MEM_RED".to_string()));
    for e in walk(&d.data) {
        if e.components().any(|c| c.as_os_str() == "queue") {
            continue; // the fake queue itself holds the planted label
        }
        let text = String::from_utf8_lossy(&std::fs::read(&e).unwrap()).into_owned();
        assert!(!text.contains("ghp_PLANTED"), "{}", e.display());
    }
    assert!(
        std::fs::read_dir(d.file(&["evidence"])).is_ok_and(|mut r| r.next().is_some()),
        "MEM_RED made an evidence bundle"
    );
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn slot_cpu_is_per_call_and_sustained() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    busy_call(&f, &d, "wide");
    let t = clock();
    let mut s = sup(&f, sampler_of(json!({})), &t, Options::default());
    s.cache.procs = Some(f.host.read_procs());
    s.cache.queue = Some(obj(json!({"slots": 5, "tickets": [],
        "busy": [{"slot": ".slot.1", "pid": 4100, "since": 1000.0, "label": "x", "mode": "S"}]})));
    s.proc_facts(0.0).unwrap();
    let first = s.cache.slot_cpu.clone();
    s.proc_facts(60.0).unwrap();
    assert_eq!(first, json!({".slot.1": 0.0}), "the first reading counts 0");
    assert_eq!(s.cache.slot_cpu, json!({".slot.1": 0.02}));
    assert_eq!(
        s.cache.top_outside,
        json!([["cat", 10.0]]),
        "the call's tree is not outside"
    );
}

trait ReadProcs {
    fn read_procs(&self) -> Option<Vec<mm_super::Proc>>;
}

impl ReadProcs for FakeHost {
    fn read_procs(&self) -> Option<Vec<mm_super::Proc>> {
        self.st().procs.clone()
    }
}

#[test]
fn an_unreadable_pause_record_fails_the_tick_and_pauses_nothing() {
    let d = TempData::new();
    let f = queue_fakes(&d);
    busy_call(&f, &d, "go test");
    base_settings(
        &d,
        &[
            ("mode.observe", "false"),
            ("pause_newest_call.enabled", "true"),
        ],
    );
    let t = clock();
    let mut s = sup(
        &f,
        sampler_of(json!({"free_pct": 70, "pressure": 4})),
        &t,
        Options::default(),
    );
    f.rec.st().paused_error = Some("bad record".into());
    let mut errs = 0;
    for _ in 0..2 {
        if s.tick().is_err() {
            errs += 1;
        }
        *t.lock().unwrap() += 10.0;
    }
    assert!(errs >= 1, "the Python raises in the tick");
    assert!(
        f.rec.st().stopped.is_empty(),
        "no pause on a record it cannot read"
    );
}

/// R3a B1: an off.json / safe.json that exists but cannot be read or parsed keeps the guard on (fail closed), and
/// the alert says why. `bad`: "{" (malformed JSON) or None (a file with no read permission).
fn guard_unreadable(name: &str, bad: Option<&str>) -> (TempData, std::path::PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let d = TempData::new();
    let f = queue_fakes(&d);
    let g = d.file(&[name]);
    let flag = name.trim_end_matches(".json");
    std::fs::write(
        &g,
        format!(r#"{{"{flag}": true, "since": "x", "reason": "test"}}"#),
    )
    .unwrap();
    match bad {
        Some(text) => std::fs::write(&g, text).unwrap(),
        None => std::fs::set_permissions(&g, std::fs::Permissions::from_mode(0o000)).unwrap(),
    }
    let file = run_mode(&d, &f, "test", false);
    let _ = std::fs::set_permissions(&g, std::fs::Permissions::from_mode(0o600));
    (d, file)
}

#[test]
fn an_unreadable_off_file_keeps_actions_off() {
    for bad in [Some("{"), None] {
        let (d, file) = guard_unreadable("off.json", bad);
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "6\n",
            "{bad:?}: no slot write while the off record cannot be read"
        );
        assert!(d.decisions().contains("WOULD slots"), "{bad:?}");
        assert_eq!(d.json(&["status.json"])["mode"], json!("off"), "{bad:?}");
        let off: Vec<_> = d
            .pushed()
            .into_iter()
            .filter(|r| r["name"] == json!("OFF"))
            .collect();
        assert!(
            off.iter().any(|r| r["text"]
                .as_str()
                .unwrap()
                .contains("off.json: cannot be read (")),
            "{bad:?}: {off:?}"
        );
    }
}

#[test]
fn an_unreadable_safe_file_keeps_safe_mode_on() {
    for bad in [Some("{"), None] {
        let (d, _file) = guard_unreadable("safe.json", bad);
        let safe: Vec<_> = d
            .pushed()
            .into_iter()
            .filter(|r| r["name"] == json!("SAFE_MODE"))
            .collect();
        assert!(
            safe.iter().any(|r| r["text"]
                .as_str()
                .unwrap()
                .contains("safe.json: cannot be read (")),
            "{bad:?}: {safe:?}"
        );
    }
}

#[test]
fn a_live_tools_value_that_is_not_a_table_is_no_empty_guard() {
    // R4 B7: `live_tools = ["go"]` was read as {} (no live tool ever runs, so deletes and the trim go on); now
    // every live-tool check refuses it, as Python's spec.get raises
    let d = TempData::new();
    let f = queue_fakes(&d);
    base_settings(&d, &[]);
    for bad in [json!(["go"]), json!("go"), json!(7)] {
        let o = Options {
            kernel: false,
            sizes: false,
            slow_jobs: false,
            check_readings: false,
            sampler: Some(red()),
            ..Options::default()
        };
        let s = Supervisor::new(profile(json!({"live_tools": bad})), o, f.deps()).unwrap();
        let e = mm_super::deps::live_spec(&s.live_spec).unwrap_err();
        assert_eq!(e.code, "E_PROFILE", "{bad}");
        assert!(
            e.what.starts_with("live_tools: not a table"),
            "{bad}: {}",
            e.what
        );
    }
    for empty in [json!([]), json!(""), json!({}), Value::Null] {
        let o = Options {
            kernel: false,
            sizes: false,
            slow_jobs: false,
            check_readings: false,
            sampler: Some(red()),
            ..Options::default()
        };
        let s = Supervisor::new(profile(json!({"live_tools": empty})), o, f.deps()).unwrap();
        assert!(mm_super::deps::live_spec(&s.live_spec).is_ok(), "{empty}");
    }
}
