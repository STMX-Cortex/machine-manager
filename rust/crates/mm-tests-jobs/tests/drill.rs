// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_drill.py: the memory drill (core/mmdrill.py, mm-jobs C8) on a fake reader and a fake memory
//! child: each stop rule, the refusals, the release on every exit path, the pass checks. One real child holds 16 MB
//! to prove grow and release. No test fills real memory beyond that. The CLI test is in NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{alerts, jobs};
use mm_tests_jobs::holds::PYTHON;
use mm_tests_jobs::*;
use serde_json::{Map, Value, json};
use std::fs;
use std::sync::{Arc, Mutex};

/// `S = base_settings()`: red_free_pct 35 -> floor 45.
fn settings() -> Settings {
    base_settings(&[])
}

fn floor() -> f64 {
    settings().num("slots.red_free_pct").unwrap() + 10.0
}

#[derive(Debug, Default)]
struct ChildState {
    held: i64,
    released: i64,
    /// The `held` value at each release (the `Rel` child of test_interrupt_and_error_release_at_once).
    released_at: Vec<i64>,
}

/// `FakeChild(fail_at, interrupt_at)`.
struct FakeChild {
    st: Arc<Mutex<ChildState>>,
    fail_at: Option<i64>,
    interrupt_at: Option<i64>,
}

impl jobs::DrillChild for FakeChild {
    fn grow(&mut self, mb: i64) -> Result<i64, jobs::DrillFault> {
        let mut st = self.st.lock().unwrap();
        if self.fail_at.is_some_and(|f| st.held >= f) {
            return Err(jobs::DrillFault::Error("planted grow fault".into()));
        }
        if self.interrupt_at.is_some_and(|f| st.held >= f) {
            return Err(jobs::DrillFault::Interrupt);
        }
        st.held += mb;
        Ok(st.held)
    }
    fn release(&mut self) {
        let mut st = self.st.lock().unwrap();
        st.released += 1;
        let h = st.held;
        st.released_at.push(h);
    }
}

/// `World`: a fake machine; free falls by held*used*100/total; the supervisor turns AMBER below amber_at.
#[derive(Debug, Clone)]
struct World {
    free0: f64,
    total: f64,
    amber_at: Option<f64>,
    swap_per_step: f64,
    step: i64,
    used: f64,
    t: Arc<Mutex<f64>>,
    child: Arc<Mutex<Option<Arc<Mutex<ChildState>>>>>,
}

impl World {
    fn new() -> World {
        World {
            free0: 80.0,
            total: 16384.0,
            amber_at: None,
            swap_per_step: 0.0,
            step: 512,
            used: 1.0,
            t: Arc::new(Mutex::new(now())),
            child: Arc::new(Mutex::new(None)),
        }
    }

    fn held(&self) -> i64 {
        self.child
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |c| c.lock().unwrap().held)
    }

    fn released(&self) -> i64 {
        self.child
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |c| c.lock().unwrap().released)
    }

    fn reading(&self) -> Map<String, Value> {
        let held = self.held() as f64;
        let free = self.free0 - held * self.used * 100.0 / self.total;
        let state = if self.amber_at.is_some_and(|a| free < a) {
            "AMBER"
        } else {
            "GREEN"
        };
        obj(&[
            ("free_pct", json!(free)),
            (
                "swap_used_mb",
                json!(100.0 + self.swap_per_step * held / self.step as f64),
            ),
            ("state", json!(state)),
            ("comp_mb", json!(900.0 + held * (1.0 - self.used))),
            ("status_fresh", json!(true)),
        ])
    }

    fn reader(&self) -> Box<dyn FnMut(f64) -> Map<String, Value> + '_> {
        Box::new(move |_| self.reading())
    }

    fn clock(&self) -> Box<dyn FnMut() -> f64 + '_> {
        Box::new(move || *self.t.lock().unwrap())
    }

    fn sleeper(&self) -> Box<dyn FnMut(f64) + '_> {
        Box::new(move |s| *self.t.lock().unwrap() += s)
    }

    fn factory(
        &self,
        fail_at: Option<i64>,
        interrupt_at: Option<i64>,
    ) -> Box<dyn FnMut() -> Box<dyn jobs::DrillChild> + '_> {
        Box::new(move || {
            let st = Arc::new(Mutex::new(ChildState::default()));
            *self.child.lock().unwrap() = Some(st.clone());
            Box::new(FakeChild {
                st,
                fail_at,
                interrupt_at,
            })
        })
    }
}

struct Drill {
    td: TempData,
    q: std::path::PathBuf,
    st: Settings,
    prof: Map<String, Value>,
    queue: Value,
}

impl Drill {
    fn new(name: &str) -> Drill {
        let td = TempData::new(name);
        let q = td.queue_dir(3);
        write_json(
            &td.path(&["guard", "state.json"]),
            &json!({"heartbeat_epoch": now()}),
        );
        write_json(
            &td.path(&["status.json"]),
            &json!({"time": now(), "state": "GREEN"}),
        );
        let prof = td.profile();
        let queue = prof["queue"].clone();
        Drill {
            td,
            q,
            st: settings(),
            prof,
            queue,
        }
    }

    /// `run_drill(w, probe=lambda: [], **kw)` with the World's parts; `edit` changes the arguments first.
    fn run<'a>(&'a self, w: &'a World, edit: impl FnOnce(&mut jobs::DrillArgs<'a>)) -> Value {
        let mut a = jobs::DrillArgs {
            profile: &self.prof,
            s: &self.st,
            queue: Some(&self.queue),
            step_mb: w.step,
            settle_s: 25.0,
            time_limit_s: 900.0,
            reader: w.reader(),
            child_factory: w.factory(None, None),
            clock: w.clock(),
            sleep: w.sleeper(),
            total: w.total,
            after_s: 60.0,
            probe: Box::new(|| Ok(vec![])),
        };
        edit(&mut a);
        jobs::drill_run(a)
    }
}

fn steps(rec: &Value) -> Vec<Value> {
    rec["steps"].as_array().cloned().unwrap_or_default()
}

fn reason(rec: &Value) -> String {
    rec["stop_reason"].as_str().unwrap_or("").to_string()
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

// from tests/test_drill.py: Drill.test_stops_at_amber_and_passes_when_the_response_follows
#[test]
fn stops_at_amber_and_passes_when_the_response_follows() {
    let d = Drill::new("stops_at_amber");
    let mut w = World::new();
    w.amber_at = Some(50.0);
    let st = settings();
    let data = d.td.data.clone();
    let rec = {
        let t = w.t.clone();
        d.run(&w, |a| {
            a.probe = Box::new(|| Ok(vec![json!({"name": "MEM_AMBER"})]));
            // the supervisor answers during the drill's wait after the stop
            a.sleep = Box::new(move |s| {
                let now_t = {
                    let mut g = t.lock().unwrap();
                    *g += s;
                    *g
                };
                if s == 60.0 {
                    let line = format!(
                        "{} WOULD slots 5 -> 4: AMBER: free 49% < 50%\n",
                        mm_base::time::now_local(Some(now_t))
                    );
                    let p = data.join("state").join("decisions.log");
                    let old_text = read(&p);
                    fs::write(&p, old_text + &line).unwrap();
                    alerts::raise_one(&st, now_t, "MEM", "MEM_AMBER", "ATTENTION", "amber");
                }
            });
        })
    };
    assert_eq!(reason(&rec), "supervisor AMBER");
    assert_eq!(w.released(), 1);
    assert_eq!(
        rec["checks"],
        json!({"amber_reached": true, "slot_decision": true, "alert_pushed": true, "alert_in_hook": true})
    );
    assert_eq!(rec["passed"], json!(true));
    let file = std::path::PathBuf::from(rec["file"].as_str().unwrap());
    assert!(file.exists());
    let saved = read_json(&file);
    assert_eq!(
        (saved["machine_id"].clone(), saved["schema_version"].clone()),
        (json!("test-machine"), json!(1))
    );
    assert_eq!(f(&saved["floor_free_pct"]), floor());
    assert!(
        steps(&saved).iter().all(|x| f(&x["free_pct"]) > floor()),
        "{saved}"
    );
}

// from tests/test_drill.py: Drill.test_floor_is_never_crossed
#[test]
fn floor_is_never_crossed() {
    let d = Drill::new("floor_never_crossed");
    let w = World::new();
    let rec = d.run(&w, |_| {});
    assert!(reason(&rec).starts_with("floor next"), "{}", reason(&rec));
    assert!(
        steps(&rec).iter().all(|x| f(&x["free_pct"]) > floor()),
        "{rec}"
    );
    assert_eq!(
        rec["passed"],
        json!(false),
        "no AMBER: the drill did not pass"
    );
    assert_eq!(rec["checks"]["amber_reached"], json!(false));
}

// from tests/test_drill.py: Drill.test_swap_growth_and_time_limit
#[test]
fn swap_growth_and_time_limit() {
    let d = Drill::new("swap_growth_time_limit");
    let mut w = World::new();
    w.swap_per_step = settings().num("slots.amber_swap_growth_mb_30m").unwrap() / 2.0 + 1.0;
    assert!(reason(&d.run(&w, |_| {})).starts_with("swap +"));
    let mut w = World::new();
    w.total = 1e7; // far from the floor; the time limit comes before a third-step judgement
    let rec = d.run(&w, |a| a.time_limit_s = 60.0);
    assert_eq!(reason(&rec), "time limit 60s");
    assert_eq!(steps(&rec).len(), 3);
}

// from tests/test_drill.py: Drill.test_interrupt_and_error_release_at_once
#[test]
fn interrupt_and_error_release_at_once() {
    let d = Drill::new("interrupt_and_error_release");
    let mut released = Vec::new();
    for (fail_at, interrupt_at, want) in [
        (None, Some(1024), "interrupted"),
        (Some(512), None, "error: RuntimeError('planted grow fault')"),
    ] {
        let w = World::new();
        let rec = d.run(&w, |a| a.child_factory = w.factory(fail_at, interrupt_at));
        assert_eq!(reason(&rec), want);
        let c = w.child.lock().unwrap().clone().unwrap();
        released.extend(c.lock().unwrap().released_at.clone());
    }
    assert_eq!(
        released,
        [1024, 512],
        "the child is released on every exit path"
    );
}

// from tests/test_drill.py: Drill.test_refusals
#[test]
fn refusals() {
    let d = Drill::new("refusals");
    let w = World::new();
    write_json(
        &d.td.path(&["guard", "state.json"]),
        &json!({"heartbeat_epoch": now() - 600.0}),
    );
    assert_eq!(
        d.run(&w, |_| {}),
        json!({"refused": "E_DRILL memory guard not alive; fix: start the memory guard first"})
    );
    write_json(
        &d.td.path(&["guard", "state.json"]),
        &json!({"heartbeat_epoch": now()}),
    );
    fs::remove_file(d.td.path(&["status.json"])).unwrap();
    assert_eq!(
        d.run(&w, |_| {})["refused"],
        json!("E_DRILL supervisor status not fresh; fix: mm start, then retry")
    );
    write_json(
        &d.td.path(&["status.json"]),
        &json!({"time": now(), "state": "GREEN"}),
    );
    let mut kids = Kids::default();
    let slot = s(&d.q.join(".slot.1"));
    let (_, line) = kids.spawn_reading_line(&[
        PYTHON,
        "-I",
        "-c",
        "import fcntl,sys,time\nf=open(sys.argv[1],'a+')\nfcntl.flock(f,fcntl.LOCK_EX)\nf.write('S 1 x\\n');f.flush()\n\
         print('held',flush=True)\ntime.sleep(60)",
        &slot,
    ]);
    assert_eq!(line.trim(), "held");
    assert_eq!(
        d.run(&w, |_| {})["refused"],
        json!("E_DRILL queue busy=1 waiting=0; fix: run the drill when the queue is empty")
    );
    drop(kids);
    fs::create_dir_all(d.td.path(&["drills"])).unwrap();
    let lf = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(d.td.path(&["drills", ".lock"]))
        .unwrap();
    rustix::fs::flock(&lf, rustix::fs::FlockOperation::LockExclusive).unwrap();
    assert_eq!(
        d.run(&w, |_| {})["refused"],
        json!("E_DRILL another drill runs; fix: wait for it")
    );
}

// from tests/test_drill.py: Drill.test_compressed_memory_stops_as_not_used
#[test]
fn compressed_memory_stops_as_not_used() {
    let d = Drill::new("compressed_memory");
    let mut w = World::new();
    w.free0 = 76.0;
    w.used = 0.13;
    let rec = d.run(&w, |_| {});
    assert!(
        reason(&rec).starts_with("memory not used (compressed?)"),
        "{}",
        reason(&rec)
    );
    assert_eq!(steps(&rec).len(), 3);
    assert_eq!(w.released(), 1);
    assert!(
        steps(&rec)
            .iter()
            .all(|x| x.get("comp_mb").is_some_and(|c| f(c) > 900.0)),
        "{rec}"
    );
}

// from tests/test_drill.py: Drill.test_hard_cap_holds_whatever_free_says
#[test]
fn hard_cap_holds_whatever_free_says() {
    let d = Drill::new("hard_cap_holds");
    let mut w = World::new();
    w.used = 0.4;
    let rec = d.run(&w, |a| a.time_limit_s = 1e6);
    assert!(reason(&rec).starts_with("cap: held"), "{}", reason(&rec));
    let room = (80.0 - floor()) * w.total / 100.0;
    let most = steps(&rec)
        .iter()
        .map(|x| f(&x["held_mb"]))
        .fold(f64::MIN, f64::max);
    assert!(most <= room + w.step as f64, "{most} > {room} + step");
    assert!(most > room, "it stops at the first step past the room");
    assert_eq!(w.released(), 1);
}

// from tests/test_drill.py: Drill.test_start_free_unreadable_holds_nothing
#[test]
fn start_free_unreadable_holds_nothing() {
    let d = Drill::new("start_free_unreadable");
    let w = World::new();
    let rec = {
        let wr = &w;
        let mut n = 0;
        d.run(wr, |a| {
            a.reader = Box::new(move |_| {
                n += 1;
                let mut r = wr.reading();
                if n == 1 {
                    r.insert("free_pct".into(), Value::Null);
                }
                r
            });
        })
    };
    assert!(reason(&rec).starts_with("cap unknown"), "{}", reason(&rec));
    assert_eq!(rec["steps"], json!([]));
}

// from tests/test_drill.py: Drill.test_fill_is_not_compressible
// (the zlib half needs a compressor crate: NOT-PORTED.md; the no-repeated-page half is here)
#[test]
fn fill_is_not_compressible() {
    let b = jobs::drill_fill(2);
    assert_eq!(b.len(), 2 << 20);
    let pages: Vec<&[u8]> = b.chunks(4096).collect();
    let set: std::collections::HashSet<&[u8]> = pages.iter().copied().collect();
    assert_eq!(set.len(), pages.len(), "no repeated page");
}

// from tests/test_drill.py: Drill.test_real_child_grows_and_releases
#[test]
fn real_child_grows_and_releases() {
    let (mut c, pid) = jobs::drill_real_child(std::path::Path::new(env!(
        "CARGO_BIN_EXE_mm-t4-drill-child"
    )));
    let grown = (c.grow(8), c.grow(8));
    let rss_kb: f64 = {
        let out = std::process::Command::new("/bin/ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0.0)
    };
    c.release();
    assert_eq!(grown, (Ok(8), Ok(16)));
    assert!(
        rss_kb / 1024.0 > 15.0,
        "the pages are written, so they are resident: {rss_kb} KB"
    );
    assert_eq!(proc_stat(pid), "", "the child has ended");
}
