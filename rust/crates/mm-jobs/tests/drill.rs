// SPDX-License-Identifier: Apache-2.0
//! The memory drill against tests/data/drill_cases.json (tests/gen/gen_drill.py on the Python reference): a
//! scripted reader, a counting clock, no sleep, a fake holder. No memory is filled and no process starts, except
//! the one real child test at the end (a few MB, killed at once).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::cell::Cell;
use std::sync::atomic::AtomicBool;

use common::{Fake, Tmp};
use mm_base::Settings;
use mm_jobs::JobError;
use mm_jobs::drill::{self, DrillHooks, DrillOpts, Holder};
use serde_json::{Map, Number, Value, json};

const CASES: &str = include_str!("data/drill_cases.json");

struct FakeHolder {
    held: i64,
    calls: i64,
    fail_at: Option<i64>,
}

impl Holder for FakeHolder {
    fn grow(&mut self, mb: i64) -> Result<i64, JobError> {
        self.calls += 1;
        if self.fail_at.is_some_and(|f| self.calls > f) {
            return Err(JobError::new("RuntimeError", "the drill child ended"));
        }
        self.held += mb;
        Ok(self.held)
    }
    fn release(&mut self) {}
}

#[test]
fn drill_cases_match_python() {
    let all: Value = serde_json::from_str(CASES).unwrap();
    let t = Tmp::new("drill");
    let data = t.path.join("data");
    mm_base::paths::set_env("MM_DATA", &data.to_string_lossy());
    for c in all["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("state")).unwrap();
        std::fs::write(
            data.join("status.json"),
            json!({"time": c["status_time"], "state": "GREEN"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            data.join("state/decisions.log"),
            "2000-01-01 00:00:00 slots WOULD 5 -> 4 AMBER\n2099-01-01 00:00:00 slots WOULD 4 -> 3 AMBER\n",
        )
        .unwrap();
        let mut s = Settings::defaults();
        s.set("schedule.tick_s", c["tick_s"].clone());
        let readings = c["readings"].as_array().unwrap().clone();
        let calls = Cell::new(0usize);
        let now = Cell::new(999.0f64);
        let fail_at = c["fail_at"].as_i64();
        let flag = AtomicBool::new(false);
        let hooks = DrillHooks {
            reader: Box::new(|_| {
                let r = &readings[calls.get().min(readings.len() - 1)];
                calls.set(calls.get() + 1);
                let mut m = Map::new();
                m.insert("free_pct".into(), r[0].clone());
                m.insert("swap_used_mb".into(), r[1].clone());
                m.insert("comp_mb".into(), json!(100));
                m.insert("state".into(), r[2].clone());
                m.insert("status_fresh".into(), json!(true));
                Ok(m)
            }),
            child_factory: Box::new(move || {
                Ok(Box::new(FakeHolder {
                    held: 0,
                    calls: 0,
                    fail_at,
                }) as Box<dyn Holder>)
            }),
            clock: Box::new(|| {
                now.set(now.get() + 1.0);
                now.get()
            }),
            sleep: Box::new(|_| {}),
            pushed: Box::new(|| {
                Ok(vec![
                    json!({"seq": 1, "name": "MEM_AMBER", "time": "2099-01-01 00:00:01"}),
                ])
            }),
            probe: Box::new(|_| Ok(vec![json!({"name": "MEM_AMBER"})])),
            interrupted: &flag,
        };
        let opts = DrillOpts {
            step_mb: 1024,
            settle_s: 0.0,
            time_limit_s: Number::from(900),
            after_s: 0.0,
            total: Some(16384.0),
        };
        let profile = json!({"machine_id": "m1"}).as_object().unwrap().clone();
        let rec = drill::run(&profile, &s, None, &opts, &Fake::default(), hooks).unwrap();
        let mut got: Map<String, Value> = rec
            .iter()
            .filter(|(k, _)| *k != "start" && *k != "file")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(Value::String(f)) = rec.get("file") {
            let written: Value =
                serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
            let mut without = rec.clone();
            without.shift_remove("file");
            got.insert("file_text".into(), json!(written == Value::Object(without)));
            let base = std::path::Path::new(f)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            got.insert("file_name".into(), json!(base[..6]));
        }
        assert_eq!(Value::Object(got), c["expect"], "{name}");
    }
}

#[test]
fn a_real_child_answers_and_is_killed() {
    // the child loop through a real process: this test binary cannot run child_main, so `cat` stands in for the
    // protocol (it echoes the MB asked for): grow writes, reads one line back, release kills it at once.
    let mut c = drill::Child::spawn(&["/bin/cat".to_string()]).unwrap();
    assert_eq!(c.grow(3).unwrap(), 3);
    c.release();
    assert!(c.grow(1).is_err());
}
