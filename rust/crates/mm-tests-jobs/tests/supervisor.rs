// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_supervisor.py: the supervisor on a fixture queue: slot writes by mode (T7), observe mode
//! and the off switch (B2), status.json and the pool record (schemas), bad settings (T12), tick errors (T5), the
//! pause on fixture processes (T7), the readings check (B3) and masking in what it writes (B1); and the slot-trial
//! CPU accounting of `_proc_facts` (items 3, 4). Code: mm-super (C7). `mm run --dry-run` and `mm status` are CLI
//! tests: NOT-PORTED.md.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::{alerts, jobs, supervisor};
use mm_tests_jobs::holds::{PYTHON, descendants, flock_held};
use mm_tests_jobs::slot_trial::{NOW, busy, busy_default};
use mm_tests_jobs::*;
use serde_json::{Map, Value, json};
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SECRET: &str = "GH_TOKEN=ghp_PLANTEDPLANTEDPLANTEDPLANTED1234";

/// `sampler_of(**kw)`.
fn sampler_of(over: &[(&str, Value)]) -> supervisor::Sampler {
    let over: Vec<(String, Value)> = over
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect();
    Box::new(move |t| {
        let mut d = obj(&[
            ("t", json!(t)),
            ("free_pct", json!(80)),
            ("swap_used_mb", json!(100)),
            ("swap_total_mb", json!(2048)),
            ("comp_mb", json!(300)),
            ("pressure", json!(1)),
            ("seg_pct", json!(1)),
            ("load1", json!(1)),
            ("load5", json!(1)),
            ("sys_pct", Value::Null),
            ("sys_pct_fixture", json!(10)),
        ]);
        for (k, v) in &over {
            d.insert(k.clone(), v.clone());
        }
        d
    })
}

fn red() -> supervisor::Sampler {
    sampler_of(&[("free_pct", json!(30))])
}

fn calm() -> supervisor::Sampler {
    sampler_of(&[])
}

const HOLDER: &str = r#"
import fcntl, os, subprocess, sys, time
f = open(sys.argv[1], "a+")
fcntl.flock(f, fcntl.LOCK_EX)
f.seek(0); f.truncate(); f.write("S %d " % os.getpid() + sys.argv[2] + "\n"); f.flush()
child = subprocess.Popen(["/bin/sleep", "300"])
time.sleep(300)
"#;

/// `Base`: the fixture queue (5 slots) and a gh that always fails.
struct Base {
    td: TempData,
    q: std::path::PathBuf,
    kids: Kids,
    clock: Arc<Mutex<f64>>,
}

impl Base {
    fn new(name: &str) -> Base {
        let td = TempData::new(name);
        let q = td.queue_dir(5);
        let fake = script(&td.root.join("fake-gh.sh"), "#!/bin/sh\nexit 1\n");
        mm_base::paths::set_env("MM_GH", &s(&fake));
        Base {
            td,
            q,
            kids: Kids::default(),
            clock: Arc::new(Mutex::new(now())),
        }
    }

    /// `sup(sampler, clock, **kw)`: check_readings False unless set; the test's clock.
    fn sup(
        &self,
        sampler: supervisor::Sampler,
        edit: impl FnOnce(&mut supervisor::Opts),
    ) -> supervisor::Supervisor {
        let c = self.clock.clone();
        let mut o = supervisor::Opts {
            clock: Some(Box::new(move || *c.lock().unwrap())),
            sampler: Some(sampler),
            ..Default::default()
        };
        edit(&mut o);
        supervisor::Supervisor::new(&self.td.profile(), o)
    }

    fn ticks(&self, sup: &mut supervisor::Supervisor, n: usize) {
        for _ in 0..n {
            sup.tick();
            *self.clock.lock().unwrap() += 10.0;
        }
    }

    fn advance(&self, s: f64) {
        *self.clock.lock().unwrap() += s;
    }

    fn decisions(&self) -> String {
        fs::read_to_string(self.td.data.join("state").join("decisions.log")).unwrap_or_default()
    }

    fn status(&self) -> Value {
        read_json(&self.td.data.join("status.json"))
    }

    fn pushed_names(&self) -> Vec<String> {
        self.td
            .pushed()
            .iter()
            .map(|r| r["name"].as_str().unwrap_or("").to_string())
            .collect()
    }

    /// `holder(label)`: a `python -c` holder of .slot.1 with the label, and its sleep child.
    fn holder(&mut self, label: &str) -> u32 {
        let slot = self.q.join(".slot.1");
        let p = self
            .kids
            .spawn(&[PYTHON, "-I", "-c", HOLDER, &s(&slot), label]);
        wait_until(
            || flock_held(&slot),
            Duration::from_secs(5),
            "the holder to lock .slot.1",
        );
        p
    }

    fn slots(&self) -> String {
        read(&self.q.join("slots"))
    }
}

impl Drop for Base {
    /// `kill_tree`: each child's own children too.
    fn drop(&mut self) {
        for c in &self.kids.kids {
            for pid in descendants(c.id()) {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------ SlotTrialCallCPU

/// `SlotTrialCallCPU.sup(cores, holders)`: a bare supervisor whose cache holds a queue with the holders and a
/// process tree (wrapper, child, worker) that together use `cores`, beside an outsider that must not count.
fn trial(cores: f64, holders: Option<Vec<Value>>) -> (TempData, supervisor::Supervisor) {
    let mut cache = Map::new();
    cache.insert(
        "queue".into(),
        json!({"slots": 5, "busy": holders.unwrap_or_else(busy_default), "tickets": []}),
    );
    cache.insert(
        "procs".into(),
        json!([{"pid": 4100, "ppid": 1, "cpu": 20.0, "rss_mb": 10, "comm": "wrapper"},
               {"pid": 4101, "ppid": 4100, "cpu": 30.0, "rss_mb": 20, "comm": "child"},
               {"pid": 4102, "ppid": 4101, "cpu": cores * 100.0 - 50.0, "rss_mb": 30, "comm": "worker"},
               {"pid": 9000, "ppid": 1, "cpu": 900.0, "rss_mb": 1000, "comm": "outsider"}]),
    );
    let td = TempData::new("slot_trial");
    let sup = supervisor::bare(&td, cache);
    (td, sup)
}

/// `read(sup, now, **over)`: _proc_facts, then the SLOT_CPU conditions of the rules over the cache.
fn trial_read(sup: &mut supervisor::Supervisor, t: f64, over: &[(&str, Value)]) -> Vec<Value> {
    sup.proc_facts(t);
    alerts::evaluate(
        &sup.cache_value(),
        &mm_tests_jobs::slot_trial::settings(over),
        t,
    )
    .into_iter()
    .filter(|c| c["name"] == "SLOT_CPU")
    .collect()
}

fn sustained(sup: &mut supervisor::Supervisor, over: &[(&str, Value)]) -> Vec<Value> {
    trial_read(sup, NOW, over);
    trial_read(sup, NOW + 60.0, over)
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_trial_wide_5_8_cores_over_two_slots_is_quiet
#[test]
fn item3_trial_wide_5_8_cores_over_two_slots_is_quiet() {
    assert_eq!(sustained(&mut trial(5.8, None).1, &[]), Vec::<Value>::new());
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_wide_8_5_cores_gives_exactly_one_attention
#[test]
fn item3_wide_8_5_cores_gives_exactly_one_attention() {
    let a = sustained(&mut trial(8.5, None).1, &[]);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0]["level"], "ATTENTION");
    assert!(a[0]["text"].as_str().unwrap().contains("8.5"), "{a:?}");
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_shared_4_5_cores_still_alerts
#[test]
fn item3_shared_4_5_cores_still_alerts() {
    let a = sustained(&mut trial(4.5, Some(busy(4100, &[".slot.1"], "S"))).1, &[]);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0]["level"], "ATTENTION");
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_cap_is_strict_and_scales_with_actual_held_slots
#[test]
fn item3_cap_is_strict_and_scales_with_actual_held_slots() {
    let cases: [(&[&str], &str, f64, usize); 6] = [
        (&[".slot.1"], "S", 4.0, 0),
        (&[".slot.1", ".slot.2"], "W", 8.0, 0),
        (&[".slot.1", ".slot.2"], "W", 8.01, 1),
        (&[".slot.1", ".slot.2", ".slot.3"], "W", 12.0, 0),
        (&[".slot.1", ".slot.2", ".slot.3"], "W", 12.01, 1),
        (&[".slot.1"], "W", 4.5, 1),
    ];
    for (slots, mode, cores, count) in cases {
        let got = sustained(&mut trial(cores, Some(busy(4100, slots, mode))).1, &[]);
        assert_eq!(
            got.len(),
            count,
            "slots={slots:?} mode={mode} cores={cores}: {got:?}"
        );
    }
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_configured_per_slot_cpu_cap_applies_to_call_width
#[test]
fn item3_configured_per_slot_cpu_cap_applies_to_call_width() {
    let over = [("queue.slot_cpu_cores", json!(3))];
    assert_eq!(
        sustained(&mut trial(5.8, None).1, &over),
        Vec::<Value>::new()
    );
    assert_eq!(sustained(&mut trial(6.1, None).1, &over).len(), 1);
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_call_alert_key_survives_slot_rename_and_order
#[test]
fn item3_call_alert_key_survives_slot_rename_and_order() {
    let (_td, mut sup) = trial(8.5, None);
    let before = sustained(&mut sup, &[]);
    let mut q = sup.cache_get("queue").unwrap();
    q["busy"] = json!(busy(4100, &[".slot.4", ".slot.3"], "W"));
    sup.cache_set("queue", q);
    trial_read(&mut sup, NOW + 120.0, &[]);
    let after = trial_read(&mut sup, NOW + 180.0, &[]);
    assert_eq!(before.len(), 1, "{before:?}");
    assert_eq!(after.len(), 1, "{after:?}");
    assert_eq!(
        before[0]["key"], after[0]["key"],
        "identity belongs to the call, not its slot names"
    );
    let key = after[0]["key"].as_str().unwrap();
    assert!(!key.contains(".slot."), "{key}");
    assert!(!key.contains(".gate.lock"), "{key}");
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_distinct_calls_get_distinct_alerts_even_with_same_command
#[test]
fn item3_distinct_calls_get_distinct_alerts_even_with_same_command() {
    let mut holders = busy(4100, &[".slot.1"], "S");
    holders.extend(busy(4200, &[".slot.2"], "S"));
    for h in &mut holders {
        h["label"] = json!(format!("S {} identical command", h["pid"]));
    }
    let (_td, mut sup) = trial(4.5, Some(holders));
    let mut procs = sup.cache_get("procs").unwrap();
    procs
        .as_array_mut()
        .unwrap()
        .push(json!({"pid": 4200, "ppid": 1, "cpu": 450, "rss_mb": 10, "comm": "second"}));
    sup.cache_set("procs", procs);
    let a = sustained(&mut sup, &[]);
    assert_eq!(a.len(), 2, "{a:?}");
    let keys: std::collections::BTreeSet<String> = a
        .iter()
        .map(|x| x["key"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(keys.len(), 2);
    assert!(keys.iter().all(|k| !k.contains(".slot.")), "{a:?}");
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_replacement_call_cannot_inherit_previous_call_cpu_history
#[test]
fn item3_replacement_call_cannot_inherit_previous_call_cpu_history() {
    let (_td, mut sup) = trial(4.5, Some(busy(4100, &[".slot.1"], "S")));
    sustained(&mut sup, &[]);
    let mut q = sup.cache_get("queue").unwrap();
    q["busy"] = json!(busy(4200, &[".slot.1"], "S"));
    sup.cache_set("queue", q);
    sup.cache_set(
        "procs",
        json!([{"pid": 4200, "ppid": 1, "cpu": 450, "rss_mb": 10, "comm": "replacement"}]),
    );
    assert_eq!(
        trial_read(&mut sup, NOW + 120.0, &[]),
        Vec::<Value>::new(),
        "a new call needs its own two readings"
    );
    assert_eq!(trial_read(&mut sup, NOW + 180.0, &[]).len(), 1);
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item3_duplicate_holder_row_does_not_inflate_width
#[test]
fn item3_duplicate_holder_row_does_not_inflate_width() {
    let mut holders = busy(4100, &[".slot.1"], "S");
    holders.push(holders[0].clone());
    assert_eq!(sustained(&mut trial(4.5, Some(holders)).1, &[]).len(), 1);
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item4_cpu_alert_still_needs_two_above_cap_readings
#[test]
fn item4_cpu_alert_still_needs_two_above_cap_readings() {
    let (_td, mut sup) = trial(4.5, Some(busy(4100, &[".slot.1"], "S")));
    assert_eq!(trial_read(&mut sup, NOW, &[]), Vec::<Value>::new());
    assert_eq!(trial_read(&mut sup, NOW + 60.0, &[]).len(), 1);
    let set_worker_cpu = |sup: &mut supervisor::Supervisor, cpu: i64| {
        let mut procs = sup.cache_get("procs").unwrap();
        procs[2]["cpu"] = json!(cpu);
        sup.cache_set("procs", procs);
    };
    set_worker_cpu(&mut sup, 300); // the whole call drops to 3.5 cores
    assert_eq!(trial_read(&mut sup, NOW + 120.0, &[]), Vec::<Value>::new());
    set_worker_cpu(&mut sup, 400);
    assert_eq!(trial_read(&mut sup, NOW + 180.0, &[]), Vec::<Value>::new());
    assert_eq!(trial_read(&mut sup, NOW + 240.0, &[]).len(), 1);
}

// from tests/test_supervisor.py: SlotTrialCallCPU.test_item4_process_tree_outsider_accounting_stays
#[test]
fn item4_process_tree_outsider_accounting_stays() {
    let (_td, mut sup) = trial(5.8, None);
    sustained(&mut sup, &[]);
    assert_eq!(
        sup.cache_get("top_outside"),
        Some(json!([["outsider", 1000]]))
    );
}

// ------------------------------------------------------------------------------------------------ SlotWrites

/// `run_mode(mode, observe, n)`: a test slots file at 6, the mode's settings, n RED ticks.
fn run_mode(b: &Base, mode: &str, observe: bool, n: usize) -> std::path::PathBuf {
    let test_slots = b.td.root.join("test-slots");
    mm_alerts::write_slots(&test_slots, 6).unwrap();
    b.td.write_settings(&[
        ("mode.observe", json!(observe)),
        ("mode.slot_writes", json!(mode)),
        ("mode.slots_file", json!(s(&test_slots))),
    ]);
    let mut sup = b.sup(red(), |_| {});
    b.ticks(&mut sup, n);
    test_slots
}

// from tests/test_supervisor.py: SlotWrites.test_test_mode_writes_only_the_test_file
#[test]
fn test_mode_writes_only_the_test_file() {
    let b = Base::new("sup_test_mode");
    let f = run_mode(&b, "test", false, 2);
    assert_eq!(read(&f), "3\n");
    assert_eq!(b.slots(), "5\n", "the queue's slots file is untouched");
    assert!(
        b.decisions().contains("SET slots 6 -> 3: RED"),
        "{}",
        b.decisions()
    );
    let st = b.status();
    assert_eq!(
        (&st["state"], &st["mode"], &st["machine_id"]),
        (&json!("RED"), &json!("act"), &json!("test-machine"))
    );
    assert!(b.pushed_names().iter().any(|n| n == "MEM_RED"));
}

// from tests/test_supervisor.py: SlotWrites.test_observe_mode_only_records_would
#[test]
fn observe_mode_only_records_would() {
    let b = Base::new("sup_observe_mode");
    let f = run_mode(&b, "test", true, 2);
    assert_eq!(read(&f), "6\n");
    assert!(
        b.decisions().contains("WOULD slots 5 -> 3"),
        "{}",
        b.decisions()
    );
    assert_eq!(b.status()["mode"], "observe");
}

// from tests/test_supervisor.py: SlotWrites.test_off_switch_turns_actions_off_and_alerts
#[test]
fn off_switch_turns_actions_off_and_alerts() {
    let b = Base::new("sup_off_switch");
    write_json(
        &b.td.data.join("off.json"),
        &json!({"off": true, "since": "x", "reason": "test"}),
    );
    let f = run_mode(&b, "test", false, 2);
    assert_eq!(read(&f), "6\n", "off: no write");
    assert!(b.decisions().contains("WOULD slots"), "{}", b.decisions());
    assert_eq!(b.status()["mode"], "off");
    assert!(b.pushed_names().iter().any(|n| n == "OFF"));
}

// from tests/test_supervisor.py: SlotWrites.test_live_mode_needs_the_flag
#[test]
fn live_mode_needs_the_flag() {
    let b = Base::new("sup_live_needs_flag");
    run_mode(&b, "live", false, 2);
    assert_eq!(b.slots(), "5\n");
    assert!(
        b.decisions().contains("WOULD slots 5 -> 3"),
        "{}",
        b.decisions()
    );
    assert!(
        b.decisions()
            .contains("(live writes refused: this run lacks --allow-live-slots)"),
        "{}",
        b.decisions()
    );
}

// from tests/test_supervisor.py: SlotWrites.test_live_mode_with_flag_writes_the_queue
#[test]
fn live_mode_with_flag_writes_the_queue() {
    let b = Base::new("sup_live_with_flag");
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("mode.slot_writes", json!("live")),
    ]);
    let mut sup = b.sup(red(), |o| o.allow_live_slots = true);
    b.ticks(&mut sup, 1);
    assert_eq!(b.slots(), "3\n");
}

// ------------------------------------------------------------------------------------------------ ActFromTheRealFile

const ACT: [(&str, bool, &str); 1] = [("mode.observe", false, "live")];

fn write_act(b: &Base) {
    let (k, v, w) = ACT[0];
    b.td.write_settings(&[(k, json!(v)), ("mode.slot_writes", json!(w))]);
}

// from tests/test_supervisor.py: ActFromTheRealFile.test_the_switch_to_act_starts_from_the_file_in_the_same_run_and_after_a_start
// (the last `mm status` line check is a CLI test)
#[test]
fn the_switch_to_act_starts_from_the_file_in_the_same_run_and_after_a_start() {
    let b = Base::new("sup_act_from_file");
    // observe_red_then_green
    let mut sup = b.sup(red(), |o| o.allow_live_slots = true);
    b.ticks(&mut sup, 1);
    sup.set_sampler(calm());
    b.ticks(&mut sup, 3);
    let st = b.status();
    assert_eq!(
        (&st["mode"], &st["slots"], &st["slots_would"]),
        (&json!("observe"), &json!(5), &json!(3)),
        "observe holds its own 3"
    );
    assert!(
        b.decisions().contains("WOULD slots 5 -> 3"),
        "{}",
        b.decisions()
    );
    write_act(&b); // the switch, read at the next tick of the running supervisor
    b.ticks(&mut sup, 3);
    let st = b.status();
    assert_eq!(
        (&st["mode"], &st["slots"], &st["slots_would"]),
        (&json!("act"), &json!(5), &json!(5))
    );
    assert_eq!(
        b.slots(),
        "5\n",
        "a GREEN Mac keeps the file's 5: no write of the observe 3"
    );
    assert!(!b.decisions().contains(" SET slots "), "{}", b.decisions());
    let mut fresh = b.sup(calm(), |o| o.allow_live_slots = true); // a supervisor start in act mode
    b.ticks(&mut fresh, 2);
    assert_eq!(b.slots(), "5\n");
    assert_eq!(b.status()["slots_would"], json!(5));
}

// from tests/test_supervisor.py: ActFromTheRealFile.test_a_hand_change_is_kept_and_decisions_step_from_it
#[test]
fn a_hand_change_is_kept_and_decisions_step_from_it() {
    let b = Base::new("sup_hand_change");
    write_act(&b);
    let mut sup = b.sup(calm(), |o| o.allow_live_slots = true);
    b.ticks(&mut sup, 2);
    mm_alerts::write_slots(&b.q.join("slots"), 7).unwrap(); // a person sets 7 (or a rollback sets 5)
    b.ticks(&mut sup, 3);
    assert_eq!(b.slots(), "7\n", "GREEN: the hand value stays");
    sup.set_sampler(sampler_of(&[("free_pct", json!(45))])); // AMBER: one step down, from the file's 7
    b.ticks(&mut sup, 1);
    assert_eq!(b.slots(), "6\n");
    assert!(
        b.decisions().contains("SET slots 7 -> 6: AMBER"),
        "{}",
        b.decisions()
    );
}

// from tests/test_supervisor.py: ActFromTheRealFile.test_an_unreadable_file_gets_no_decision_and_no_write
#[test]
fn an_unreadable_file_gets_no_decision_and_no_write() {
    let b = Base::new("sup_unreadable_slots");
    write_act(&b);
    fs::write(b.q.join("slots"), "garbage\n").unwrap();
    let mut sup = b.sup(red(), |o| o.allow_live_slots = true);
    sup.state_set("virtual_slots", json!(5));
    b.ticks(&mut sup, 3);
    assert_eq!(
        b.slots(),
        "garbage\n",
        "no guess written over a file it cannot read"
    );
    assert_eq!(
        b.decisions().matches(" SKIP slots: ").count(),
        1,
        "logged once per 10 min"
    );
    assert_eq!(b.status()["slots_would"], Value::Null);
}

// ------------------------------------------------------------------------------------------------ Banner

/// `run_red(dry)`: no alerts yet, banner.enabled, MM_BANNER_CMD records each banner; two RED ticks.
fn run_red(b: &Base, dry: bool) -> Vec<String> {
    for f in ["alerts-state.json", "alerts.jsonl"] {
        let _ = fs::remove_file(b.td.data.join(f));
    }
    let rec = b.td.root.join("banners.txt");
    let tool = script(
        &b.td.root.join("banner.sh"),
        &format!("#!/bin/sh\necho \"$1\" >> {}\n", s(&rec)),
    );
    b.td.write_settings(&[("banner.enabled", json!(true))]);
    mm_base::paths::set_env("MM_BANNER_CMD", &s(&tool));
    let mut sup = b.sup(red(), |o| o.dry_run = dry);
    b.ticks(&mut sup, 2);
    mm_base::paths::set_env("MM_BANNER_CMD", "");
    if rec.exists() {
        read(&rec).lines().map(String::from).collect()
    } else {
        vec![]
    }
}

// from tests/test_supervisor.py: Banner.test_banner_on_action_but_never_in_a_dry_run
#[test]
fn banner_on_action_but_never_in_a_dry_run() {
    let b = Base::new("sup_banner");
    assert_eq!(run_red(&b, true), Vec::<String>::new());
    let lines = run_red(&b, false);
    assert!(
        !lines.is_empty() && lines[0].starts_with("ACTION MEM_RED"),
        "{lines:?}"
    );
}

// ------------------------------------------------------------------------------------------------ Records

// from tests/test_supervisor.py: Records.test_status_and_pool_records_match_their_schemas
#[test]
fn status_and_pool_records_match_their_schemas() {
    let b = Base::new("sup_records");
    let mut sup = b.sup(calm(), |_| {});
    b.ticks(&mut sup, 2);
    let st = b.status();
    assert_eq!(alerts::schema_problems(&st, "status"), Vec::<String>::new());
    assert_eq!(
        (&st["kind"], &st["schema_version"], &st["heartbeat"]["tick"]),
        (&json!("machine"), &json!(1), &json!(2))
    );
    let pool = read_json(&b.td.data.join("pools").join("ci_example_project.json"));
    assert_eq!(
        alerts::schema_problems(&pool, "status"),
        Vec::<String>::new()
    );
    assert_eq!(
        (&pool["kind"], &pool["machine_id"], &pool["state"]),
        (
            &json!("pool"),
            &json!("ci:example/project"),
            &json!("UNKNOWN")
        )
    );
    let res = read_json(&b.td.data.join("resources.json"));
    assert_eq!(
        alerts::schema_problems(&res, "resource"),
        Vec::<String>::new()
    );
    let kinds: Vec<&Value> = res["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["resource"])
        .collect();
    assert_eq!(
        kinds,
        [&json!("pool"), &json!("service"), &json!("service")]
    );
    for r in b.td.pushed() {
        assert_eq!(
            alerts::schema_problems(&r, "alert"),
            Vec::<String>::new(),
            "{r}"
        );
    }
    let head = read(&b.td.data.join("metrics.csv"));
    assert!(
        head.starts_with("time,machine_id,state"),
        "{}",
        head.lines().next().unwrap_or("")
    );
}

// ------------------------------------------------------------------------------------------------ PoolStart

// from tests/test_supervisor.py: PoolStart.test_no_stale_pool_alert_before_the_first_read_is_due
#[test]
fn no_stale_pool_alert_before_the_first_read_is_due() {
    let b = Base::new("sup_pool_start");
    let mut sup = b.sup(calm(), |_| {});
    sup.tick();
    let keys = |b: &Base| -> Vec<(String, String)> {
        b.td.pushed()
            .iter()
            .map(|r| {
                (
                    r["key"].as_str().unwrap_or("").to_string(),
                    r["level"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    };
    assert!(!keys(&b).iter().any(|(k, _)| k == "SOURCE_STALE:gh"));
    b.advance(31.0 * 60.0);
    sup.tick();
    assert!(
        keys(&b).contains(&("SOURCE_STALE:gh".to_string(), "ATTENTION".to_string())),
        "never read after the stale limit: the alert comes"
    );
}

// ------------------------------------------------------------------------------------------------ BadSettings

// from tests/test_supervisor.py: BadSettings.test_raises_and_clears_settings_bad
#[test]
fn raises_and_clears_settings_bad() {
    let b = Base::new("sup_settings_bad");
    let mut sup = b.sup(calm(), |_| {});
    sup.tick();
    let f = b.td.data.join("settings.toml");
    let good = read(&f);
    fs::write(&f, "[slots\n").unwrap();
    set_time(&f, now() + 5.0);
    b.advance(10.0);
    sup.tick();
    let bad: Vec<(Value, Value)> =
        b.td.pushed()
            .into_iter()
            .filter(|r| r["name"] == "SETTINGS_BAD")
            .map(|r| (r["level"].clone(), r["command"].clone()))
            .collect();
    assert_eq!(bad, [(json!("ACTION"), json!("mm check"))]);
    fs::write(&f, good).unwrap();
    set_time(&f, now() + 10.0);
    for _ in 0..2 {
        b.advance(400.0);
        sup.tick();
    }
    let whys: Vec<Value> =
        b.td.pushed()
            .into_iter()
            .filter(|r| r["name"] == "SETTINGS_BAD")
            .map(|r| r["why"].clone())
            .collect();
    assert_eq!(whys, [json!("new"), json!("cleared")]);
}

// from tests/test_supervisor.py: BadSettings.test_no_settings_at_all_still_alerts
#[test]
fn no_settings_at_all_still_alerts() {
    let b = Base::new("sup_no_settings");
    fs::write(b.td.data.join("settings.toml"), "[broken\n").unwrap();
    let mut sup = supervisor::Supervisor::new(&b.td.profile(), supervisor::Opts::default());
    sup.tick();
    let got: Vec<(Value, Value)> =
        b.td.pushed()
            .into_iter()
            .map(|r| (r["name"].clone(), r["level"].clone()))
            .collect();
    assert_eq!(got, [(json!("SETTINGS_BAD"), json!("ACTION"))]);
    assert_eq!(b.status()["heartbeat"]["note"], "no valid settings");
}

// ------------------------------------------------------------------------------------------------ TickErrorsAndDryRun

// from tests/test_supervisor.py: TickErrorsAndDryRun.test_failing_ticks_raise_supervisor_error
#[test]
fn failing_ticks_raise_supervisor_error() {
    let b = Base::new("sup_tick_errors");
    supervisor::run_loop_opts(
        &b.td.profile(),
        Some(4),
        0.0,
        supervisor::Opts {
            sampler_error: Some("planted sampler fault".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        read(&b.td.data.join("state").join("errors.log"))
            .lines()
            .count(),
        4
    );
    assert!(
        b.status()["heartbeat"]["note"]
            .as_str()
            .unwrap()
            .contains("planted sampler fault")
    );
    let got: Vec<(Value, Value)> =
        b.td.pushed()
            .into_iter()
            .map(|r| (r["name"].clone(), r["level"].clone()))
            .collect();
    assert_eq!(got, [(json!("SUPERVISOR_ERROR"), json!("ACTION"))]);
}

// ------------------------------------------------------------------------------------------------ Pause

fn paused_sorted() -> Vec<u32> {
    let mut v: Vec<u32> = jobs::read_paused()
        .keys()
        .map(|k| k.parse().unwrap())
        .collect();
    v.sort_unstable();
    v
}

// from tests/test_supervisor.py: Pause.test_pause_and_resume_fixture_tree_only
#[test]
fn pause_and_resume_fixture_tree_only() {
    let mut b = Base::new("sup_pause_tree");
    let l = s(&b.q.join("launcher.py"));
    let p = b.kids.spawn(&[PYTHON, "-I", &l, "--", "/bin/sleep", "300"]);
    let other = b.kids.sleeper(); // not in the queue: never paused
    let slot = b.q.join(".slot.1");
    let mut kids: Vec<u32> = Vec::new();
    wait_until(
        || {
            kids = descendants(p).into_iter().filter(|x| *x != p).collect();
            !kids.is_empty() && flock_held(&slot)
        },
        Duration::from_secs(10),
        "the launcher runs its command",
    );
    b.td.write_settings(&[
        ("mode.observe", json!(false)),
        ("pause_newest_call.enabled", json!(true)),
    ]);
    let mut sup = b.sup(
        sampler_of(&[("free_pct", json!(70)), ("pressure", json!(4))]),
        |_| {},
    );
    b.ticks(&mut sup, 2);
    let mut want = kids.clone();
    want.push(p);
    want.sort_unstable();
    assert_eq!(paused_sorted(), want);
    assert!(stopped(p) && stopped(kids[0]));
    assert!(
        !stopped(other),
        "a process outside the call's tree is never paused"
    );
    let mut resumed = supervisor::pauser_resume();
    resumed.sort_unstable();
    assert_eq!(resumed, want);
    assert!(!stopped(p));
}

// from tests/test_supervisor.py: Pause.test_observe_mode_logs_would_pause_masked
#[test]
fn observe_mode_logs_would_pause_masked() {
    let mut b = Base::new("sup_would_pause_masked");
    b.holder(&format!("go test {SECRET}"));
    b.td.write_settings(&[("pause_newest_call.enabled", json!(true))]);
    let mut sup = b.sup(
        sampler_of(&[("free_pct", json!(70)), ("pressure", json!(4))]),
        |_| {},
    );
    b.ticks(&mut sup, 2);
    let log = b.decisions();
    assert!(log.contains("WOULD-PAUSE"), "{log}");
    assert!(!log.contains("ghp_PLANTED"), "{log}");
    assert!(
        jobs::read_paused().is_empty(),
        "nothing stopped in observe mode"
    );
}

// ------------------------------------------------------------------------------------------------ ReadingsCheck

// from tests/test_supervisor.py: ReadingsCheck.test_mismatch_raises_action_and_falls_back
#[test]
fn mismatch_raises_action_and_falls_back() {
    let b = Base::new("sup_readings_mismatch");
    let used = Arc::new(Mutex::new(Vec::<f64>::new()));
    let u2 = used.clone();
    let mut inner = calm();
    let mut sup = supervisor::Supervisor::new(
        &b.td.profile(),
        supervisor::Opts {
            check_readings: true,
            readings_check: Some(Box::new(|_t| {
                (
                    vec!["free_pct fast=80.0 command=60.0".to_string()],
                    Map::new(),
                    Map::new(),
                )
            })),
            command_sampler: Some(Box::new(move |t| {
                u2.lock().unwrap().push(t);
                inner(t)
            })),
            ..Default::default()
        },
    );
    sup.tick();
    assert!(!used.lock().unwrap().is_empty(), "the fallback sampler ran");
    let got: Vec<(String, String)> =
        b.td.pushed()
            .iter()
            .map(|r| {
                (
                    r["name"].as_str().unwrap_or("").into(),
                    r["level"].as_str().unwrap_or("").into(),
                )
            })
            .collect();
    assert!(
        got.contains(&("READINGS_MISMATCH".into(), "ACTION".into())),
        "{got:?}"
    );
    assert_eq!(b.status()["sampler"], "commands");
}

// ------------------------------------------------------------------------------------------------ Masking

/// Every file below `d` (but the fixture queue folder), for the planted secret.
fn files_below(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in fs::read_dir(d).unwrap().flatten() {
        let p = e.path();
        let ft = e.file_type().unwrap();
        if ft.is_dir() {
            if e.file_name() != "queue" {
                files_below(&p, out);
            }
        } else if ft.is_file() {
            out.push(p);
        }
    }
}

// from tests/test_supervisor.py: Masking.test_queue_label_secret_never_reaches_alerts_or_evidence
#[test]
fn queue_label_secret_never_reaches_alerts_or_evidence() {
    let mut b = Base::new("sup_masking");
    b.holder(&format!("go test {SECRET}"));
    set_time(&b.q.join(".slot.1"), now() - 3600.0); // a long call: LONG_CALL carries the label
    b.td.write_settings(&[]);
    let mut sup = b.sup(red(), |_| {});
    b.ticks(&mut sup, 2);
    let names = b.pushed_names();
    assert!(names.iter().any(|n| n == "LONG_CALL"), "{names:?}");
    assert!(names.iter().any(|n| n == "MEM_RED"), "{names:?}");
    let mut files = Vec::new();
    files_below(&b.td.data, &mut files);
    for f in files {
        let text = String::from_utf8_lossy(&fs::read(&f).unwrap()).into_owned();
        assert!(!text.contains("ghp_PLANTED"), "{}", f.display());
    }
    assert!(
        !names_of(&b.td.data.join("evidence")).is_empty(),
        "MEM_RED made an evidence bundle"
    );
}

fn names_of(d: &std::path::Path) -> Vec<String> {
    names(d)
}
