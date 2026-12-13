// SPDX-License-Identifier: Apache-2.0
//! R4-fix item 2 (T7): an off.json / safe.json that exists and holds valid JSON of the wrong shape (off.json = [],
//! safe.json = {"safe": []}) keeps the guard on in act mode, and the alert names the control file, as for an
//! unreadable file (R3a B1). No Python test: a coordinator decision that differs from Python on purpose.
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
use mm_super::deps::Obj;
use mm_super::{Options, Sampler, Supervisor};
use serde_json::{Value, json};

type T = Arc<Mutex<f64>>;

fn clock() -> T {
    Arc::new(Mutex::new(mm_base::time::now()))
}

fn red() -> Sampler {
    Box::new(move |now, ticks| {
        let mut d = calm_sample(now);
        for (k, v) in obj(json!({"free_pct": 30})) {
            d.insert(k, v);
        }
        Ok::<_, MmError>((d, ticks))
    })
}

fn sup(f: &Fakes, sampler: Sampler, t: &T) -> Supervisor {
    let tc = Arc::clone(t);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(sampler),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(json!({})), o, f.deps()).unwrap()
}

/// Act mode ("test" slot writes, observe off) with the control file `name` holding `doc`; two RED ticks. Returns
/// the data folder and the test slots file (6 before the ticks; RED would write 3).
fn run_with(name: &str, doc: &str) -> (TempData, std::path::PathBuf) {
    let d = TempData::new();
    let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 5)));
    std::fs::write(d.file(&[name]), doc).unwrap();
    let test_slots = d.root.join("test-slots");
    std::fs::write(&test_slots, "6\n").unwrap();
    let p = format!("{:?}", test_slots.to_str().unwrap());
    d.settings(&[
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("mode.observe", "false"),
        ("mode.slot_writes", "\"test\""),
        ("mode.slots_file", &p),
    ]);
    let t = clock();
    let mut s = sup(&f, red(), &t);
    for _ in 0..2 {
        s.tick().unwrap();
        *t.lock().unwrap() += 10.0;
    }
    (d, test_slots)
}

fn alerts(d: &TempData, name: &str) -> Vec<Obj> {
    d.pushed()
        .into_iter()
        .filter(|r| r["name"] == json!(name))
        .collect()
}

fn text_has(rs: &[Obj], what: &str) -> bool {
    rs.iter()
        .any(|r| r["text"].as_str().is_some_and(|t| t.contains(what)))
}

#[test]
fn r4_2_an_off_file_of_the_wrong_shape_keeps_actions_off() {
    // the control: no off.json, act mode writes the RED slots
    // (each TempData holds the data-folder lock: drop one before the next)
    {
        let (d, file) = run_with("other.json", "{}");
        assert_eq!(std::fs::read_to_string(file).unwrap(), "3\n");
        drop(d);
    }
    for doc in ["[]", "7", "{\"off\": []}", "{\"off\": \"yes\"}"] {
        let (d, file) = run_with("off.json", doc);
        assert_eq!(
            std::fs::read_to_string(file).unwrap(),
            "6\n",
            "off.json = {doc}: no slot write"
        );
        assert_eq!(
            d.json(&["status.json"])["mode"],
            json!("off"),
            "off.json = {doc}"
        );
        let off = alerts(&d, "OFF");
        assert!(text_has(&off, "off.json"), "off.json = {doc}: {off:?}");
    }
}

#[test]
fn r4_2_a_safe_file_of_the_wrong_shape_keeps_safe_mode_on() {
    // the control: a well-formed safe record raises SAFE_MODE
    {
        let (d, _file) = run_with(
            "safe.json",
            r#"{"safe": true, "since": "x", "reason": "test"}"#,
        );
        assert!(
            !alerts(&d, "SAFE_MODE").is_empty(),
            "the fixture raises SAFE_MODE"
        );
        drop(d);
    }
    for doc in ["{\"safe\": []}", "[]", "{\"safe\": \"yes\"}"] {
        let (d, _file) = run_with("safe.json", doc);
        let safe = alerts(&d, "SAFE_MODE");
        assert!(text_has(&safe, "safe.json"), "safe.json = {doc}: {safe:?}");
        let st: Value = d.json(&["status.json"]);
        assert!(st.is_object(), "{st}");
    }
}
