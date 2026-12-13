// SPDX-License-Identifier: Apache-2.0
//! Slot hysteresis in the supervisor (tests/test_slot_hysteresis.py, a part): an hour on a full fixture queue, the
//! unreadable controller.json and its copy, a failed copy, the unreadable clear record.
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
use mm_super::{Options, Supervisor};
use serde_json::{Value, json};

type T = Arc<Mutex<f64>>;
type FreeAt = Arc<dyn Fn(usize) -> f64 + Send + Sync>;

const NOW: f64 = 1_800_000_000.0;

struct Hour {
    d: TempData,
    f: Fakes,
    t: T,
    k: Arc<Mutex<usize>>,
}

fn hour(over: &[(&str, &str)]) -> Hour {
    let d = TempData::new();
    let mut kv = vec![
        ("slots.cores", "10"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("slots.green_free_pct", "50"),
        ("slots.raise_green_minutes", "5"),
    ];
    kv.extend_from_slice(over);
    d.settings(&kv);
    let q = FakeQueue::new(&d.file(&["queue"]), 6);
    {
        let busy: Vec<Value> = (0..10)
            .map(|i| {
                json!({"slot": format!(".slot.{i}"), "mode": "S", "pid": null,
                             "label": format!("S fixture {i}"), "since": NOW - 60.0, "kind": null})
            })
            .collect();
        let tickets: Vec<Value> = (0..3)
            .map(|i| {
                json!({"name": format!("t{i}"), "mode": "S", "age_s": 60,
                             "label": format!("S waiting {i}"), "kind": null})
            })
            .collect();
        let mut r = q.read.lock().unwrap();
        r.insert("busy".into(), Value::Array(busy));
        r.insert("tickets".into(), Value::Array(tickets));
    }
    let f = Fakes::new(Some(q));
    Hour {
        d,
        f,
        t: Arc::new(Mutex::new(NOW)),
        k: Arc::new(Mutex::new(0)),
    }
}

fn build(h: &Hour, free_at: FreeAt) -> Supervisor {
    let (tc, kc) = (Arc::clone(&h.t), Arc::clone(&h.k));
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(Box::new(move |now, ticks| {
            let mut d = calm_sample(now);
            let k = *kc.lock().unwrap();
            d.insert("free_pct".into(), json!(free_at(k)));
            d.insert("load1".into(), json!(2));
            d.insert("load5".into(), json!(2));
            Ok::<_, MmError>((d, ticks))
        })),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(json!({})), o, h.f.deps()).unwrap()
}

fn run(h: &Hour, s: &mut Supervisor, minutes: usize) {
    for k in 0..minutes {
        *h.k.lock().unwrap() = k;
        s.tick().unwrap();
        *h.t.lock().unwrap() += 60.0;
    }
}

fn changes(s: &Supervisor) -> usize {
    s.state
        .get("slot_changes")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

fn border_cycle() -> FreeAt {
    Arc::new(|k| if k % 7 == 0 { 49.0 } else { 51.0 })
}

#[test]
fn old_settings_flap_through_the_supervisor() {
    let h = hour(&[
        ("slots.raise_free_margin_pct", "0"),
        ("slots.raise_hold_after_down_minutes", "0"),
    ]);
    let mut s = build(&h, border_cycle());
    run(&h, &mut s, 60);
    assert_eq!(changes(&s), 17, "{}", h.d.decisions());
}

#[test]
fn defaults_give_at_most_3_changes_and_hold_lines() {
    let h = hour(&[]);
    let mut s = build(&h, border_cycle());
    run(&h, &mut s, 60);
    assert!(changes(&s) <= 3, "{}", h.d.decisions());
    let log = h.d.decisions();
    assert!(!log.contains("-> 6: GREEN"), "{log}");
    let holds: Vec<&str> = log.lines().filter(|l| l.contains(" HOLD slots ")).collect();
    assert!(!holds.is_empty(), "{log}");
    assert!(
        holds.iter().all(|l| l.contains(": raise held: ")),
        "{holds:?}"
    );
    assert!(holds.len() <= 12, "{holds:?}");
}

#[test]
fn raises_15_minutes_after_the_step_down() {
    let h = hour(&[]);
    let mut s = build(&h, Arc::new(|k| if k == 0 { 49.0 } else { 56.0 }));
    run(&h, &mut s, 20);
    let log = h.d.decisions();
    let lines: Vec<&str> = log.lines().filter(|l| l.contains("WOULD slots")).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("WOULD slots 6 -> 5: AMBER"), "{lines:?}");
    assert!(lines[1].contains("WOULD slots 5 -> 6: GREEN"), "{lines:?}");
    let got: Vec<f64> = s.state["slot_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(got, vec![NOW, NOW + 15.0 * 60.0]);
}

fn slot_state(s: &Supervisor) -> Option<String> {
    s.state["held"]
        .get("SLOT_STATE")
        .and_then(|h| h["text"].as_str())
        .map(str::to_string)
}

#[test]
fn an_unreadable_controller_json_is_kept_and_holds_raises() {
    let h = hour(&[]);
    let ctl = h.d.file(&["state", "controller.json"]);
    std::fs::write(&ctl, "{broken").unwrap();
    let mut s = build(&h, Arc::new(|_| 80.0));
    assert_eq!(
        std::fs::read_to_string(h.d.file(&["state", "controller.json.unreadable"])).unwrap(),
        "{broken"
    );
    assert_eq!(
        slot_state(&s).unwrap(),
        "state/controller.json unreadable (JSONDecodeError), kept as state/controller.json.unreadable; a fresh \
         record starts, no raise for one full hold (slots.raise_hold_after_down_minutes)"
    );
    assert!(
        h.f.rec
            .st()
            .logs
            .iter()
            .any(|l| l.starts_with("SLOT_STATE "))
    );
    run(&h, &mut s, 1);
    assert!(std::fs::read_to_string(&ctl).unwrap().starts_with('{'));
    assert!(
        mm_base::pyjson::loads(&std::fs::read_to_string(&ctl).unwrap())
            .unwrap()
            .is_object()
    );
    run(&h, &mut s, 13);
    assert!(!h.d.decisions().contains(": GREEN"), "{}", h.d.decisions());
    run(&h, &mut s, 4);
    assert!(
        h.d.decisions().contains("WOULD slots 6 -> 7: GREEN"),
        "{}",
        h.d.decisions()
    );
}

#[test]
fn a_link_is_kept_as_a_line_naming_its_target() {
    let h = hour(&[]);
    let ctl = h.d.file(&["state", "controller.json"]);
    std::os::unix::fs::symlink("elsewhere.json", &ctl).unwrap();
    let s = build(&h, Arc::new(|_| 80.0));
    assert_eq!(
        std::fs::read_to_string(h.d.file(&["state", "controller.json.unreadable"])).unwrap(),
        "symbolic link to elsewhere.json\n"
    );
    assert!(slot_state(&s).unwrap().contains("unreadable (a link)"));
}

#[test]
fn a_failed_copy_keeps_the_original_and_holds_every_raise() {
    let h = hour(&[]);
    let ctl = h.d.file(&["state", "controller.json"]);
    std::fs::write(&ctl, "{broken").unwrap();
    let mut s;
    {
        let _g = mm_super::ctlfile::patch_keep_copy(Box::new(|_, _, _| {
            (None, Some("PermissionError".into()))
        }));
        s = build(&h, Arc::new(|_| 80.0));
        run(&h, &mut s, 20);
        assert_eq!(std::fs::read_to_string(&ctl).unwrap(), "{broken");
        assert!(!h.d.file(&["state", "controller.json.unreadable"]).exists());
    }
    let log = h.d.decisions();
    assert!(!log.contains(": GREEN"), "{log}");
    assert!(
        log.contains("HOLD slots 6: raise held: state/controller.json unreadable and not yet kept"),
        "{log}"
    );
    assert_eq!(
        slot_state(&s).unwrap(),
        "state/controller.json unreadable (JSONDecodeError), its copy failed (PermissionError); the file is kept \
         and not replaced, no raise until the copy works (tried each tick)"
    );
    let n =
        h.f.rec
            .st()
            .logs
            .iter()
            .filter(|l| l.starts_with("SLOT_STATE "))
            .count();
    assert_eq!(n, 1, "one recovery-log line per new text");
    run(&h, &mut s, 1);
    assert_eq!(
        std::fs::read_to_string(h.d.file(&["state", "controller.json.unreadable"])).unwrap(),
        "{broken"
    );
    assert!(
        mm_base::pyjson::loads(&std::fs::read_to_string(&ctl).unwrap())
            .unwrap()
            .is_object()
    );
}

#[test]
fn a_present_null_controller_is_invalid_state() {
    let h = hour(&[]);
    std::fs::write(
        h.d.file(&["state", "controller.json"]),
        r#"{"controller": null}"#,
    )
    .unwrap();
    let mut s = build(&h, Arc::new(|_| 80.0));
    run(&h, &mut s, 1);
    assert_eq!(
        slot_state(&s).unwrap(),
        "slot controller state invalid: state; no raise for one full hold (slots.raise_hold_after_down_minutes)"
    );
}

#[test]
fn an_unreadable_clear_record_counts_every_change_and_says_so() {
    let h = hour(&[]);
    std::fs::write(h.d.file(&["state", "self-check-clear.json"]), "{broken").unwrap();
    let mut s = build(&h, Arc::new(|_| 80.0));
    s.check_self(0.1, 0).unwrap();
    s.check_self(0.1, 0).unwrap();
    let want = "SELF-CHECK clear record unreadable (self-check-clear.json: JSONDecodeError); every slot change of \
                the hour counts";
    assert_eq!(
        h.d.decisions().matches(want).count(),
        1,
        "{}",
        h.d.decisions()
    );
    assert!(h.f.rec.st().logs.iter().any(|l| l == want));
}
