// SPDX-License-Identifier: Apache-2.0
//! The watchdog check (tests/test_watchdog.py) with a fake service manager: a stale supervisor, memory guard or
//! queue sampler is seen; after `mm stop` it restarts nothing.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use std::time::{Duration, SystemTime};

use common::*;
use mm_base::Settings;
use mm_super::watch::{StatusAge, check, label, status_age};
use serde_json::{Value, json};

struct W {
    d: TempData,
    f: Fakes,
    now: f64,
    p: mm_super::Obj,
}

impl W {
    fn new() -> W {
        let d = TempData::new();
        let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 3)));
        f.host.st().service = Some("launchd".into());
        std::fs::create_dir_all(d.file(&["guard"])).unwrap();
        let guard = d
            .file(&["guard", "state.json"])
            .to_string_lossy()
            .into_owned();
        let p = profile(json!({"memory_guard": {"state_file": guard}}));
        let w = W {
            d,
            f,
            now: mm_base::time::now(),
            p,
        };
        w.fresh(5.0, 5.0, 30.0);
        w
    }

    fn fresh(&self, st_age: f64, guard_age: f64, ll_age: f64) {
        std::fs::write(
            self.d.file(&["status.json"]),
            json!({"time": self.now - st_age, "state": "GREEN"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            self.d.file(&["guard", "state.json"]),
            json!({"heartbeat_epoch": self.now - guard_age}).to_string(),
        )
        .unwrap();
        let ll = std::fs::File::options()
            .append(true)
            .open(self.d.file(&["queue", "load.log"]))
            .unwrap();
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs_f64(self.now - ll_age);
        ll.set_modified(t).unwrap();
    }

    fn wd(&self, restart: bool) -> Vec<String> {
        check(
            self.now,
            &Settings::defaults(),
            &self.p,
            restart,
            &self.f.deps(),
        )
        .unwrap()
    }

    fn calls(&self) -> Vec<String> {
        self.f.service.st().calls.clone()
    }
}

#[test]
fn all_fresh_is_quiet() {
    let w = W::new();
    assert_eq!(w.wd(true), Vec::<String>::new());
    assert!(w.calls().is_empty());
    assert!(w.d.pushed().is_empty());
    assert_eq!(
        w.f.rec.st().stamps,
        vec![w.now],
        "each run writes the stamp"
    );
}

#[test]
fn stale_supervisor_alerts_and_restarts() {
    let mut w = W::new();
    w.fresh(200.0, 5.0, 30.0);
    let p = w.wd(true);
    assert!(p[0].contains("status.json 200 s old"), "{p:?}");
    assert_eq!(
        w.calls(),
        vec![
            "print com.example.machine-manager-test",
            "kickstart com.example.machine-manager-test"
        ]
    );
    let recs = w.d.pushed();
    assert_eq!(
        recs.iter().map(|r| r["name"].clone()).collect::<Vec<_>>(),
        vec![json!("SELF_STALE")]
    );
    assert!(recs[0]["text"].as_str().unwrap().contains("kickstart rc=0"));
    w.now += 60.0;
    w.fresh(260.0, 5.0, 30.0);
    w.wd(true);
    assert_eq!(w.calls().len(), 4);
    assert_eq!(w.d.pushed().len(), 1, "dedupe");
    w.now += 120.0;
    w.fresh(5.0, 5.0, 30.0);
    w.wd(true);
    w.now += 301.0;
    w.fresh(5.0, 5.0, 30.0);
    w.wd(true);
    let why: Vec<Value> = w.d.pushed().iter().map(|r| r["why"].clone()).collect();
    assert_eq!(why, vec![json!("new"), json!("cleared")]);
}

#[test]
fn not_loaded_supervisor_is_bootstrapped() {
    let w = W::new();
    w.f.service.st().loaded = false;
    w.fresh(500.0, 5.0, 30.0);
    w.wd(true);
    assert_eq!(w.calls()[1], "bootstrap com.example.machine-manager-test");
    let names: Vec<Value> = w.d.pushed().iter().map(|r| r["name"].clone()).collect();
    assert_eq!(names, vec![json!("SELF_UNLOADED"), json!("SELF_STALE")]);
}

#[test]
fn failing_kickstart_is_reported() {
    let w = W::new();
    w.f.service.st().rc = Some(113);
    w.fresh(500.0, 5.0, 30.0);
    w.wd(true);
    assert!(
        w.d.pushed()[0]["text"]
            .as_str()
            .unwrap()
            .contains("kickstart rc=113")
    );
}

#[test]
fn no_restart_flag_and_missing_status() {
    let w = W::new();
    std::fs::remove_file(w.d.file(&["status.json"])).unwrap();
    let p = w.wd(false);
    assert!(p[0].contains("no status.json"), "{p:?}");
    assert!(w.calls().is_empty());
}

#[test]
fn an_unreadable_status_file_counts_as_stale_and_restarts() {
    // Python: read_json gives None, so age is None: "no status.json", SELF_STALE, a restart, paused pids continued
    let w = W::new();
    std::fs::remove_file(w.d.file(&["status.json"])).unwrap();
    std::fs::create_dir(w.d.file(&["status.json"])).unwrap();
    w.f.rec.st().paused.insert("4200".into(), json!("t"));
    let p = w.wd(true);
    assert_eq!(p[0], "no status.json", "{p:?}");
    assert_eq!(
        w.calls(),
        vec![
            "print com.example.machine-manager-test",
            "kickstart com.example.machine-manager-test"
        ]
    );
    assert_eq!(w.d.pushed()[0]["name"], json!("SELF_STALE"));
    assert_eq!(
        w.f.rec.st().resumed,
        vec![("watchdog: supervisor stale".to_string(), vec![4200])]
    );
}

#[test]
fn an_unreadable_pause_record_is_an_error() {
    // mmrecover.read_paused raises: the check raises (never "nothing paused")
    let w = W::new();
    w.fresh(900.0, 5.0, 30.0);
    w.f.rec.st().paused_error = Some("bad record".into());
    let e = check(w.now, &Settings::defaults(), &w.p, true, &w.f.deps()).unwrap_err();
    assert_eq!(e.code, "JSONDecodeError");
    assert!(w.f.rec.st().resumed.is_empty());
}

#[test]
fn guard_and_sampler_stale() {
    let w = W::new();
    w.fresh(5.0, 300.0, 400.0);
    w.wd(true);
    let mut got: Vec<(String, String)> =
        w.d.pushed()
            .iter()
            .map(|r| {
                (
                    r["name"].as_str().unwrap().into(),
                    r["level"].as_str().unwrap().into(),
                )
            })
            .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("GUARD_DOWN".into(), "ACTION".into()),
            ("SOURCE_STALE".into(), "ATTENTION".into())
        ]
    );
    assert!(w.calls().is_empty(), "only the supervisor is restarted");
}

#[test]
fn stopped_marker_means_no_restart_and_resumes_pauses() {
    let w = W::new();
    std::fs::write(
        w.d.file(&["state", "stopped.json"]),
        json!({"time": w.now}).to_string(),
    )
    .unwrap();
    w.f.rec.st().paused.insert("4100".into(), json!("t"));
    w.fresh(900.0, 5.0, 30.0);
    assert_eq!(w.wd(true), Vec::<String>::new());
    assert!(w.calls().is_empty());
    assert_eq!(
        w.f.rec.st().resumed,
        vec![("watchdog: supervisor stopped".to_string(), vec![4100])]
    );
    assert!(
        w.d.read(&["state", "watchdog.log"])
            .contains("resumed paused pids [4100]")
    );
}

#[test]
fn start_grace_means_no_restart() {
    let w = W::new();
    w.f.rec.st().start_ref = Some(w.now - 10.0);
    w.fresh(500.0, 5.0, 30.0);
    w.wd(true);
    assert!(w.calls().is_empty());
    assert!(
        w.d.read(&["state", "watchdog.log"])
            .contains("supervisor starting (10 s ago, grace")
    );
}

#[test]
fn labels_and_status_ages() {
    let p = profile(json!({}));
    assert_eq!(
        label(&p, ".watchdog"),
        "com.example.machine-manager-test.watchdog"
    );
    assert_eq!(
        label(&mm_super::Obj::new(), ""),
        "com.example.machine-manager"
    );
    let d = TempData::new();
    let f = d.file(&["s.json"]);
    assert_eq!(status_age(&f, 100.0), StatusAge::Missing);
    std::fs::write(&f, r#"{"time": "90"}"#).unwrap();
    assert_eq!(status_age(&f, 100.0), StatusAge::Age(10.0));
    // Python float(): spaces and digit underscores
    std::fs::write(&f, r#"{"time": " 9_0 "}"#).unwrap();
    assert_eq!(status_age(&f, 100.0), StatusAge::Age(10.0));
    std::fs::write(&f, r#"{"state": 1}"#).unwrap();
    assert_eq!(status_age(&f, 100.0), StatusAge::Missing);
    std::fs::write(&f, "{bad").unwrap();
    assert!(matches!(status_age(&f, 100.0), StatusAge::Unreadable(_)));
}
