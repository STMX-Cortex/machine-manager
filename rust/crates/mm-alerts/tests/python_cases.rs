// SPDX-License-Identifier: Apache-2.0
//! mm-alerts against the Python results in tests/data/cases.json (written by tests/gen/gen_cases.py): full
//! condition texts, the display functions, collapse, find_alert, the schema checker on the real schemas, read_pushed,
//! and one AlertStore scenario replayed step by step (the state file and alerts.jsonl after each step).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mm_alerts::schema;
use mm_alerts::{
    AlertStore, CondExt, Condition, DEFAULT_EXCLUDE, LINE_MAX, Names, Settings, alert_line,
    collapse, cond, display_id, evaluate, explain_hint, find_alert, read_pushed, shown_alert,
    shown_command,
};
use mm_decide::py_eq;
use serde_json::{Map, Value, json};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn cases() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/cases.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn settings(c: &Value) -> Settings {
    Settings::from_flat(c["settings"].as_object().unwrap().clone()).unwrap()
}

fn obj(v: &Value) -> &Map<String, Value> {
    v.as_object().unwrap()
}

/// A fresh folder of this test's own under the system temporary folder.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let base = std::env::temp_dir();
        for i in 0..1000 {
            let p = base.join(format!("mm-c2-{tag}-{}-{i}", std::process::id()));
            if std::fs::create_dir(&p).is_ok() {
                return TempDir(p);
            }
        }
        panic!("no temporary folder");
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn condition_texts_match_python() {
    let c = cases();
    let s = settings(&c);
    let mut fails = Vec::new();
    for case in c["conditions"].as_array().unwrap() {
        let active: BTreeSet<String> = case["active"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_string())
            .collect();
        let names = case["names"].as_object().map(|m| Names::from_map(Some(m)));
        let got = evaluate(
            obj(&case["snap"]),
            &s,
            case["now"].as_f64().unwrap(),
            &active,
            names.as_ref(),
        );
        let got = match got {
            Ok(g) => Value::Array(g.iter().map(Condition::to_value).collect()),
            Err(e) => {
                fails.push(format!("{}: error {e}", case["name"]));
                continue;
            }
        };
        if !py_eq(&got, &case["expected"]) {
            let (g, e) = (
                got.as_array().unwrap(),
                case["expected"].as_array().unwrap(),
            );
            for i in 0..g.len().max(e.len()) {
                if !py_eq(
                    g.get(i).unwrap_or(&Value::Null),
                    e.get(i).unwrap_or(&Value::Null),
                ) {
                    fails.push(format!(
                        "{} #{i}:\n  got {}\n  exp {}",
                        case["name"],
                        g.get(i).unwrap_or(&Value::Null),
                        e.get(i).unwrap_or(&Value::Null)
                    ));
                    break;
                }
            }
        }
    }
    for b in c["bad"].as_array().unwrap() {
        let r = evaluate(obj(&b["snap"]), &s, 1.8e9, &BTreeSet::new(), None);
        if r.is_err() != b["error"].as_bool().unwrap() {
            fails.push(format!(
                "bad {}: python error={} rust={r:?}",
                b["name"], b["error"]
            ));
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

#[test]
fn display_matches_python() {
    let c = cases();
    let mut fails = Vec::new();
    for d in c["display"].as_array().unwrap() {
        let rec = obj(&d["rec"]);
        let mut check = |what: &str, got: Value| {
            if !py_eq(&got, &d[what]) {
                fails.push(format!("{what} of {}: got {got} exp {}", d["rec"], d[what]));
            }
        };
        check("display_id", json!(display_id(rec)));
        check("explain_hint", json!(explain_hint(rec)));
        check("shown_command", json!(shown_command(rec.get("command"))));
        check("shown_alert", Value::Object(shown_alert(rec)));
        check("line200", json!(alert_line(rec, LINE_MAX)));
        check("line80", json!(alert_line(rec, 80)));
        check("line30", json!(alert_line(rec, 30)));
    }
    let recs: Vec<Map<String, Value>> = c["collapse"]["recs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| obj(r).clone())
        .collect();
    let got = Value::Array(collapse(&recs).into_iter().map(Value::Object).collect());
    if !py_eq(&got, &c["collapse"]["expected"]) {
        fails.push(format!(
            "collapse: got {got}\n exp {}",
            c["collapse"]["expected"]
        ));
    }
    for f in c["find"].as_array().unwrap() {
        let got = find_alert(obj(&c["active"]), f["ident"].as_str().unwrap()).cloned();
        let got = got.map_or(Value::Null, Value::Object);
        if !py_eq(&got, &f["expected"]) {
            fails.push(format!(
                "find {}: got {got} exp {}",
                f["ident"], f["expected"]
            ));
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

#[test]
fn schema_messages_match_python() {
    let c = cases();
    let dir = root().join("schemas");
    let mut fails = Vec::new();
    for case in c["schema"].as_array().unwrap() {
        let sch = match case["schema"].as_str() {
            Some(name) => schema::load_from(&dir, name).unwrap(),
            None => case["inline"].clone(),
        };
        // the retired Python snapshot predates the Rust-only [user_yield], [capacity] and [transport] keys: their "missing" lines are not in it
        let got = schema::validate(&case["doc"], &sch).map(|g| {
            g.into_iter()
                .filter(|m| {
                    !((m.starts_with("$: user_yield.")
                        || m.starts_with("$: capacity.")
                        || m.starts_with("$: transport."))
                        && m.ends_with(" is missing"))
                })
                .collect::<Vec<_>>()
        });
        match (got, case.get("expected")) {
            (Ok(g), Some(e)) if py_eq(&json!(g), e) => {}
            (Ok(g), e) => fails.push(format!(
                "{} {}: got {g:?} exp {e:?}",
                case["schema"], case["doc"]
            )),
            (Err(err), _) => fails.push(format!("{} {}: error {err}", case["schema"], case["doc"])),
        }
    }
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

#[test]
fn read_pushed_matches_python() {
    let c = cases();
    let tmp = TempDir::new("pushed");
    let log = tmp.0.join("alerts.jsonl");
    std::fs::write(&log, c["pushed_log"].as_str().unwrap()).unwrap();
    for p in c["pushed"].as_array().unwrap() {
        let got = read_pushed(
            p["after"].as_i64().unwrap(),
            &log,
            p["max_bytes"].as_u64().unwrap(),
        );
        let got = Value::Array(got.into_iter().map(Value::Object).collect());
        assert!(py_eq(&got, &p["expected"]), "{p}: got {got}");
    }
    assert!(read_pushed(0, &tmp.0.join("missing.jsonl"), 100).is_empty());
}

fn without_time(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(without_time).collect()),
        Value::Object(m) => {
            let mut m = m.clone();
            m.shift_remove("time");
            Value::Object(m)
        }
        other => other.clone(),
    }
}

fn log_records(p: &Path) -> Vec<Value> {
    std::fs::read_to_string(p)
        .map(|t| {
            t.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn store_scenario_matches_python() {
    let c = cases();
    let s = settings(&c);
    let tmp = TempDir::new("store");
    let now0 = 1_800_000_000.0_f64;
    let t = Arc::new(Mutex::new(now0));
    let tc = Arc::clone(&t);
    let mut st =
        AlertStore::new(s, &tmp.0, "test-mac").with_clock(Box::new(move || *tc.lock().unwrap()));
    let set = |x: f64| *t.lock().unwrap() = x;
    let steps = c["store"].as_array().unwrap();
    let mut n = 0;
    let mut fails: Vec<String> = Vec::new();
    let mut snapshot = |st: &AlertStore, step: &str, result: Value| {
        let exp = &steps[n];
        n += 1;
        assert_eq!(exp["step"], json!(step));
        let state = mm_base::fs::read_json(&st.state_file).unwrap_or(Value::Null);
        if !py_eq(&state, &exp["state"]) {
            fails.push(format!(
                "{step} state:\n got {state}\n exp {}",
                exp["state"]
            ));
        }
        let log = Value::Array(log_records(&st.log_file));
        if !py_eq(&without_time(&log), &without_time(&exp["log"])) {
            fails.push(format!("{step} log:\n got {log}\n exp {}", exp["log"]));
        }
        let pushed = Value::Array(st.pushed.iter().cloned().map(Value::Object).collect());
        if !py_eq(&without_time(&pushed), &without_time(&exp["pushed"])) {
            fails.push(format!(
                "{step} pushed:\n got {pushed}\n exp {}",
                exp["pushed"]
            ));
        }
        if !exp["result"].is_null() && !py_eq(&result, &exp["result"]) {
            fails.push(format!("{step} result: got {result} exp {}", exp["result"]));
        }
    };
    let a = cond("DISK_LOW", "DISK_LOW", "ACTION", "disk 15.0 GB free")
        .value(json!(15.0), json!(10))
        .worse_down()
        .command(Some("mm cleanup".into()));
    let q = cond(
        "QWAIT:calls",
        "QWAIT",
        "ATTENTION",
        "1 call waits: \"S 1 x\"",
    )
    .value(json!(25), json!(10));
    let idle = cond("IDLE_ROOM", "IDLE_ROOM", "INFO", "slots idle 31 min");
    let wd = cond("WD:memory-guard", "GUARD_DOWN", "ACTION", "guard down");
    let round = |st: &mut AlertStore,
                 at: f64,
                 raises: &[Condition],
                 scope: Option<&[&str]>,
                 exclude: &[&str]| {
        set(at);
        st.begin();
        for r in raises {
            st.raise_(r).unwrap();
        }
        st.finish(scope, exclude).unwrap();
    };
    round(
        &mut st,
        now0,
        &[a.clone(), q.clone(), idle.clone(), wd],
        None,
        &DEFAULT_EXCLUDE,
    );
    snapshot(&st, "round1", Value::Null);
    let mut a4 = a.clone();
    a4.value = json!(4.0);
    a4.text = "disk 4.0 GB free".into();
    let mut q_act = q.clone();
    q_act.level = "ACTION".into();
    round(
        &mut st,
        now0 + 60.0,
        &[a4, idle.clone(), q_act],
        None,
        &DEFAULT_EXCLUDE,
    );
    snapshot(&st, "round2-band-and-level", Value::Null);
    set(now0 + 70.0);
    let r = st.ack("DISK_LOW").unwrap();
    snapshot(&st, "ack", json!(r));
    let r = st.ack("NOPE").unwrap();
    snapshot(&st, "ack-missing", json!(r));
    let mut a45 = a.clone();
    a45.value = json!(4.5);
    let mut ctrl =
        cond("CTRL", "CTRL", "ATTENTION", "pipe | bell\u{7}").command(Some("ls\u{7}".into()));
    ctrl.investigate = json!({"question": "why?", "hypotheses": ["a", "b"]});
    round(
        &mut st,
        now0 + 400.0,
        &[a45.clone(), ctrl],
        None,
        &DEFAULT_EXCLUDE,
    );
    snapshot(&st, "round3-clear-after", Value::Null);
    round(
        &mut st,
        now0 + 400.0 + 1900.0,
        std::slice::from_ref(&a45),
        None,
        &DEFAULT_EXCLUDE,
    );
    snapshot(&st, "round4-ack-holds-repeat", Value::Null);
    round(&mut st, now0 + 400.0 + 3700.0, &[], None, &DEFAULT_EXCLUDE);
    snapshot(&st, "round5-absent", Value::Null);
    round(
        &mut st,
        now0 + 400.0 + 3700.0 + 301.0,
        &[],
        Some(&["WD:"]),
        &DEFAULT_EXCLUDE,
    );
    snapshot(&st, "round6-scope", Value::Null);
    round(&mut st, now0 + 5000.0, &[], None, &[]);
    snapshot(&st, "round7-no-exclude", Value::Null);
    set(now0 + 5100.0);
    st.begin();
    st.raise_(&a).unwrap();
    snapshot(&st, "raise-again", Value::Null);
    let r = st.clear("DISK_LOW").unwrap();
    snapshot(&st, "clear", json!(r));
    let r = st.clear("DISK_LOW").unwrap();
    snapshot(&st, "clear-missing", json!(r));
    st.raise_(&idle).unwrap();
    snapshot(&st, "clear-info-first", Value::Null);
    let r = st.clear("IDLE_ROOM").unwrap();
    snapshot(&st, "clear-info", json!(r));
    std::fs::write(&st.state_file, "{\"seq\": 3, \"act").unwrap();
    st.begin();
    st.raise_(&q).unwrap();
    snapshot(&st, "torn-state", Value::Null);
    std::fs::write(&st.state_file, "{\"seq\": 3, \"active\": {}}").unwrap();
    let r = st.raise_(&q);
    assert!(r.is_err(), "a state file without acks is Python's KeyError");
    snapshot(&st, "no-acks", json!("KeyError 'acks'"));
    assert!(fails.is_empty(), "{}", fails.join("\n"));

    // the log text is Python's json.dumps(sort_keys=True), line for line (the time is local time: compared apart)
    let py_lines: Vec<&str> = c["pushed_log"].as_str().unwrap().lines().collect();
    let rust_text = std::fs::read_to_string(&st.log_file).unwrap();
    let rust_lines: Vec<&str> = rust_text.lines().collect();
    assert_eq!(rust_lines.len(), 15);
    for (i, (r, p)) in rust_lines.iter().zip(&py_lines).enumerate() {
        let rv: Value = serde_json::from_str(r).unwrap();
        let pv: Value = serde_json::from_str(p).unwrap();
        let (rt, pt) = (rv["time"].as_str().unwrap(), pv["time"].as_str().unwrap());
        assert_eq!(*r, p.replace(pt, rt), "line {i}");
        assert_eq!(rt.chars().count(), 19, "line {i}: a %Y-%m-%d %H:%M:%S time");
    }
}

struct FakeHost {
    procs: Vec<mm_alerts::Proc>,
    argvs: Vec<Vec<String>>,
}

impl mm_alerts::EvidenceHost for FakeHost {
    fn read_ps(&self) -> Option<Vec<mm_alerts::Proc>> {
        Some(self.procs.clone())
    }
    fn evidence_argvs(&self) -> Vec<Vec<String>> {
        self.argvs.clone()
    }
    fn run(&self, argv: &[String], _timeout_s: f64) -> (Option<i64>, String) {
        if argv.len() == 1 {
            (Some(0), format!("  out of {}\n", argv[0]))
        } else {
            (None, String::new())
        }
    }
    fn platform(&self) -> String {
        "darwin".into()
    }
}

struct FakeQueue(PathBuf);

impl mm_alerts::EvidenceQueue for FakeQueue {
    fn sample_log(&self) -> PathBuf {
        self.0.join("queue/load.log")
    }
    fn history_log(&self) -> PathBuf {
        self.0.join("queue/history.log")
    }
    fn read(&self, _now: f64) -> Result<Value, String> {
        Ok(
            json!({"slots": 4, "busy": [{"slot": "1", "pid": 100, "label": "S 100 make"}, {"slot": "2", "pid": null}]}),
        )
    }
}

fn folder_files(d: &Path) -> Map<String, Value> {
    let mut names: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|n| {
            (
                n.clone(),
                json!(std::fs::read_to_string(d.join(&n)).unwrap()),
            )
        })
        .collect()
}

fn same_files(what: &str, got: &Map<String, Value>, exp: &Value, times: &[(String, String)]) {
    let exp = obj(exp);
    let gk: Vec<&String> = got.keys().collect();
    let ek: Vec<&String> = exp.keys().collect();
    assert_eq!(gk, ek, "{what}: the files");
    for (name, text) in exp {
        let mut want = text.as_str().unwrap().to_string();
        if name == "alert.json" {
            for (py, rs) in times {
                want = want.replace(py.as_str(), rs.as_str());
            }
        }
        assert_eq!(got[name].as_str().unwrap(), want, "{what}: {name}");
    }
}

#[test]
fn evidence_bundle_matches_python() {
    let c = cases();
    let s = settings(&c);
    let b = &c["bundle"];
    let tmp = TempDir::new("evidence");
    let data = &tmp.0;
    for (rel, text) in obj(&b["fixture"]) {
        let p = data.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text.as_str().unwrap()).unwrap();
    }
    let procs = b["procs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| mm_alerts::Proc {
            pid: p["pid"].as_i64().unwrap(),
            ppid: p["ppid"].as_i64().unwrap(),
            rss_mb: p["rss_mb"].as_f64().unwrap(),
            cpu: p["cpu"].as_f64().unwrap(),
            comm: p["comm"].as_str().unwrap().into(),
        })
        .collect();
    let argvs = b["argvs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            a.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect()
        })
        .collect();
    let host = FakeHost { procs, argvs };
    let queue = FakeQueue(data.clone());
    let now = b["now"].as_f64().unwrap();
    // alert.json's window and made are local time: Python's (UTC) strings become this machine's
    let times = vec![
        (
            b["window"][0].as_str().unwrap().to_string(),
            mm_base::time::now_local(Some(now - 1800.0)),
        ),
        (
            b["window"][1].as_str().unwrap().to_string(),
            mm_base::time::now_local(Some(now)),
        ),
    ];
    let sizes = json!({"a": 1});
    let usage = data.join("usage.json");
    let rec1 = obj(&b["rec1"]).clone();
    let d1 = mm_alerts::bundle(
        &mm_alerts::Bundle {
            rec: &rec1,
            now,
            data_dir: data,
            machine_id: "test-mac",
            queue: Some(&queue),
            host: &host,
            slot: None,
            sizes: Some(&sizes),
            usage_file: Some(&usage),
        },
        &s,
    )
    .unwrap();
    assert_eq!(d1, data.join("evidence").join(b["slot1"].as_str().unwrap()));
    same_files("bundle 1", &folder_files(&d1), &b["files1"], &times);
    let idx = data.join("state/evidence-index.json");
    assert_eq!(
        std::fs::read_to_string(&idx).unwrap(),
        b["index1"].as_str().unwrap()
    );

    let rec2 = obj(&b["rec2"]).clone();
    let mut args = mm_alerts::Bundle {
        rec: &rec2,
        now: now + 10.0,
        data_dir: data,
        machine_id: "test-mac",
        queue: None,
        host: &host,
        slot: Some("00"),
        sizes: None,
        usage_file: None,
    };
    let d2 = mm_alerts::bundle(&args, &s).unwrap();
    assert_eq!(d2, data.join("evidence").join(b["slot2"].as_str().unwrap()));
    let files2 = folder_files(&d2);
    assert_eq!(
        files2.keys().collect::<Vec<_>>(),
        obj(&b["files2"]).keys().collect::<Vec<_>>()
    );
    for (name, text) in obj(&b["files2"]) {
        if name != "alert.json" {
            assert_eq!(
                files2[name].as_str().unwrap(),
                text.as_str().unwrap(),
                "bundle 2: {name}"
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(&idx).unwrap(),
        b["index2"].as_str().unwrap()
    );
    args.now = now + 20.0;
    args.slot = None;
    let d3 = mm_alerts::bundle(&args, &s).unwrap();
    assert_eq!(d3, data.join("evidence").join(b["slot3"].as_str().unwrap()));
    for f in b["folder_for"].as_array().unwrap() {
        let key = f[1].as_str();
        let seq = if f[0].is_null() { None } else { Some(&f[0]) };
        let got = mm_alerts::folder_for(data, seq, key)
            .unwrap()
            .map(|p| p.strip_prefix(data).unwrap().to_path_buf());
        let exp = f[2].as_str().map(PathBuf::from);
        assert_eq!(got, exp, "folder_for {f}");
    }
}

#[test]
fn slot_controller_keeps_the_state_and_write_slots_renames() {
    let c = cases();
    let s = settings(&c);
    let mut ctl = mm_alerts::SlotController::new(s.clone(), Some(&json!({"last_change": 0.0})));
    let inp = mm_alerts::SlotInput {
        now: 1000.0,
        mac_state: "RED".into(),
        reasons: vec!["free 3%".into()],
        slots: 6,
        busy: 6.0,
        waiting: 2.0,
        ..mm_alerts::SlotInput::default()
    };
    let want =
        mm_decide::slot_decide(Some(&obj(&json!({"last_change": 0.0})).clone()), &inp, &s).unwrap();
    let got = ctl.decide(&inp).unwrap();
    assert_eq!(got, (want.slots, want.why.clone()));
    assert_eq!(ctl.st, want.state);
    assert_eq!(
        mm_alerts::SlotController::new(s, Some(&json!([1]))).st,
        Map::new()
    );

    let tmp = TempDir::new("slots");
    let target = tmp.0.join("slots");
    mm_alerts::write_slots(&target, 3).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "3\n");
    assert!(!tmp.0.join("slots.new").exists());
    assert!(mm_alerts::write_slots(&tmp.0.join("missing/slots"), 3).is_err());
}
