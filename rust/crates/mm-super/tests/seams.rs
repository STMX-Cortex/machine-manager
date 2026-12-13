// SPDX-License-Identifier: Apache-2.0
//! The test seams (`Supervisor::seams`, `Supervisor::gate_and_pause`, `RealDeletes::cleanup_list_fault`) in place of
//! what the Python tests replace: `sup.deletes.kick`, `sup.bg.kick`, `sup.gh`, `sup._control`, `mmdecide.slot_decide`,
//! `sup._gate_and_pause`, `mmdelete.cleanup_list`.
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
use mm_super::deps::{DeleteCtx, Deletes, RealDeletes};
use mm_super::{GhSeam, Options, Sampler, Supervisor};
use serde_json::{Value, json};

type T = Arc<Mutex<f64>>;

fn sampler_of(over: Value) -> Sampler {
    Box::new(move |now, ticks| {
        let mut d = calm_sample(now);
        for (k, v) in obj(over.clone()) {
            d.insert(k, v);
        }
        Ok::<_, MmError>((d, ticks))
    })
}

/// A supervisor with slow jobs (and sizes) on, kernel and readings check off, the given clock.
fn slow_sup(f: &Fakes, p: Value, sizes: bool, t: &T) -> Supervisor {
    let tc = Arc::clone(t);
    let o = Options {
        kernel: false,
        sizes,
        slow_jobs: true,
        check_readings: false,
        sampler: Some(sampler_of(json!({}))),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(p), o, f.deps()).unwrap()
}

fn clock() -> T {
    Arc::new(Mutex::new(mm_base::time::now()))
}

#[test]
fn deletes_kick_gets_enabled_and_safe_mode_turns_it_off() {
    let d = TempData::new();
    d.settings(&[("mode.observe", "false"), ("deletes.enabled", "true")]);
    let got = Arc::new(Mutex::new(Vec::new()));
    for safe in [false, true] {
        if safe {
            std::fs::write(
                d.file(&["safe.json"]),
                r#"{"safe": true, "since": "x", "reason": "test"}"#,
            )
            .unwrap();
        }
        let f = Fakes::new(None);
        let t = clock();
        let mut s = slow_sup(&f, json!({}), false, &t);
        let g = Arc::clone(&got);
        s.seams.deletes_kick = Some(Box::new(move |enabled| {
            g.lock().unwrap().push(enabled);
            false
        }));
        s.tick().unwrap();
        assert!(
            f.deletes.st().passes.is_empty(),
            "the real job did not start"
        );
        assert!(
            s.state.get("cleanup_at").is_none(),
            "not started: no cleanup_at"
        );
    }
    assert_eq!(*got.lock().unwrap(), [true, false]);
}

#[test]
fn sizes_kick_follows_the_sizes_interval() {
    let d = TempData::new();
    d.settings(&[("disk.sizes_interval_minutes", "5")]);
    let f = Fakes::new(None);
    let t = clock();
    let mut s = slow_sup(&f, json!({"sizes": {"cache": "/nonexistent"}}), true, &t);
    let kicks = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&kicks);
    s.seams.sizes_kick = Some(Box::new(move || {
        *seen.lock().unwrap() += 1;
        true
    }));
    for _ in 0..31 {
        s.tick().unwrap();
        *t.lock().unwrap() += 10.0;
    }
    assert_eq!(*kicks.lock().unwrap(), 2, "at the start and after 5 min");
}

#[test]
fn the_gh_seam_replaces_the_legacy_pool_worker() {
    let _d = TempData::new();
    let mut f = Fakes::new(None);
    let pool = Arc::new(FakePool::default());
    f.pools.push(Arc::clone(&pool));
    let t = clock();
    // sup.gh = OneRead(rec): the read once, no slow read started
    let rec = json!({"time": 1.0, "errors": {"runs": "rc=1"}, "pool_id": "ci:example/project"});
    let mut s = slow_sup(&f, json!({}), false, &t);
    s.seams.gh = GhSeam::OneRead(Some(rec.clone()));
    s.tick().unwrap();
    assert_eq!(s.cache.github, Some(rec.clone()));
    assert_eq!(s.seams.gh, GhSeam::OneRead(None), "taken once");
    *t.lock().unwrap() += 3600.0;
    s.tick().unwrap();
    assert_eq!(s.cache.github, Some(rec), "the last read holds");
    assert_eq!(*pool.jobs.lock().unwrap(), 0);
    // sup.gh = None: nothing taken or started
    let mut s = slow_sup(&f, json!({}), false, &t);
    s.seams.gh = GhSeam::Off;
    s.tick().unwrap();
    assert_eq!(s.cache.github, None);
    assert_eq!(*pool.jobs.lock().unwrap(), 0);
    // the real worker starts the read
    let mut s = slow_sup(&f, json!({}), false, &t);
    s.tick().unwrap();
    s.pool_workers.get_mut("ci:example/project").unwrap().join();
    assert_eq!(*pool.jobs.lock().unwrap(), 1);
}

fn test_slots(d: &TempData) -> std::path::PathBuf {
    let file = d.root.join("test-slots");
    std::fs::write(&file, "6\n").unwrap();
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("mode.observe", "false"),
        ("mode.slot_writes", "\"test\""),
        ("mode.slots_file", &format!("{:?}", file.to_str().unwrap())),
    ]);
    file
}

fn queue_sup(f: &Fakes, t: &T) -> Supervisor {
    let tc = Arc::clone(t);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(sampler_of(json!({"free_pct": 30}))),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(json!({})), o, f.deps()).unwrap()
}

#[test]
fn no_control_leaves_the_slots_alone() {
    let d = TempData::new();
    let file = test_slots(&d);
    let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 5)));
    let t = clock();
    let mut s = queue_sup(&f, &t);
    s.seams.no_control = true;
    s.tick().unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "6\n");
    assert!(
        s.state.get("controller").is_none(),
        "the controller never ran"
    );
}

#[test]
fn slot_decide_can_be_replaced() {
    let d = TempData::new();
    let file = test_slots(&d);
    let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 5)));
    let t = clock();
    let mut s = queue_sup(&f, &t);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    s.seams.slot_decide = Some(Box::new(move |_st, inp, _s| {
        s2.lock().unwrap().push(inp.slots);
        Ok(mm_decide::SlotDecision {
            slots: Some(inp.slots + 2),
            why: Some("raise".into()),
            state: serde_json::Map::new(),
        })
    }));
    s.tick().unwrap();
    assert_eq!(*seen.lock().unwrap(), [6]);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "8\n");
}

#[test]
fn gate_and_pause_is_callable_and_pauses_nothing_in_safe_mode() {
    let d = TempData::new();
    d.settings(&[
        ("mode.observe", "false"),
        ("pause_newest_call.enabled", "true"),
    ]);
    let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 5)));
    f.rec.st().paused.insert("4300".into(), json!("t"));
    let t = clock();
    let mut s = queue_sup(&f, &t);
    f.rec.st().resumed.clear();
    f.rec.st().paused.insert("4300".into(), json!("t"));
    s.cache.queue = Some(obj(
        json!({"busy": [{"slot": ".slot.1", "pid": 4100, "since": 1.0, "label": "x"}],
                                   "tickets": [], "slots": 5}),
    ));
    let st = s.settings.load(true).cloned().unwrap();
    let safe = obj(json!({"safe": true, "since": "x", "reason": "test"}));
    let now = *t.lock().unwrap();
    s.gate_and_pause(
        now,
        &st,
        "RED",
        &["kernel pressure 4".to_string()],
        false,
        Some(&safe),
        true,
    )
    .unwrap();
    assert!(f.rec.st().stopped.is_empty(), "no pause in safe mode");
    assert!(
        f.rec.st().resumed.iter().any(|(_, p)| p == &vec![4300]),
        "a held pause is continued: {:?}",
        f.rec.st().resumed
    );
}

#[test]
fn the_cleanup_list_fault_fails_the_list_and_logs_keep() {
    let d = TempData::new();
    let rd = RealDeletes::default();
    *rd.cleanup_list_fault.lock().unwrap() = Some("planted".into());
    let pass = rd
        .pass(
            &mm_base::Settings::defaults(),
            &DeleteCtx::default(),
            false,
            1000.0,
            &mm_super::Obj::new(),
            "test-machine",
            true,
        )
        .unwrap();
    assert_eq!(pass.list, Some(Err("RuntimeError: planted".to_string())));
    let log = d.read(&["deletes.log"]);
    assert!(
        log.contains("KEEP rule=cleanup_list")
            && log.contains("cleanup list failed: RuntimeError: planted"),
        "{log}"
    );
}
