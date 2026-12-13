// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_core.py: T6 alert rules and the alert store, T7 the slot controller, T12 settings, the
//! queue-trial classification, demand, settings, the own logs and secret masking (B1).
//! Not ported here (other crates): T1Parsers, T10Names, SlotTrialGate (NOT-PORTED.md).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::float_cmp
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::{
    Ctl, Loader, NOW, SharedClock, Store, TempDir, alert_line, append_line, base_settings,
    classify, defaults, evaluate, mask, mask_obj, num, resolve, sample, schema_entry,
    settings_json_schema, trial_settings, validate, validate_real, with, write_settings,
    write_settings_text, write_slots,
};
use mm_base::pyjson;
use serde_json::{Value, json};

const T0: f64 = NOW;
const G: &str = "GREEN";

fn s() -> common::Flat {
    base_settings(json!({}))
}

fn named<'a>(conds: &'a [Value], name: &str) -> Vec<&'a Value> {
    conds.iter().filter(|c| c["name"] == name).collect()
}

/// Python DRILLS: name -> (snapshot planting the condition, expected level).
fn drills() -> Vec<(&'static str, Value, &'static str)> {
    vec![
        (
            "MEM_RED",
            json!({"state": ["RED", ["compressor +2000 MB in 60 s"]], "top_outside": [["AppC", 3100.0]]}),
            "ACTION",
        ),
        (
            "MEM_AMBER",
            json!({"state": ["AMBER", ["free 45% < 50%"]]}),
            "ATTENTION",
        ),
        (
            "KERNEL_SUSPEND",
            json!({"kernel_events": [{"kind": "suspending", "process": "AppA", "pid": 1,
            "why": "swap exhaustion", "time": "2026-01-01 09:13:09"}]}),
            "ACTION",
        ),
        (
            "GUARD_KILL",
            json!({"kills_new": ["{\"pid\": 5, \"reason\": \"proc-cap\"}"]}),
            "ACTION",
        ),
        ("DISK_LOW", json!({"disk_gb": 35.0}), "ACTION"),
        (
            "DISK_TREND",
            json!({"disk_gb": 50.0, "disk_rate_gb_h": 5.0}),
            "ATTENTION",
        ),
        (
            "CACHE_BIG",
            json!({"cache_gb": 50.0, "disk_gb": 100.0}),
            "ACTION",
        ),
        ("CODEX98", json!({"usage": {"codex_week": 98}}), "ACTION"),
        ("CODEX95", json!({"usage": {"codex_week": 95}}), "ATTENTION"),
        (
            "CLAUDE98",
            json!({"usage": {"claude_week": 98, "claude_5h": 10}}),
            "ACTION",
        ),
        (
            "CLAUDE_PROJ",
            json!({"usage": {"proj": 120.0}}),
            "ATTENTION",
        ),
        ("FIVE_H", json!({"usage": {"claude_5h": 85}}), "ATTENTION"),
        (
            "QWAIT",
            json!({"queue": {"slots": 5, "busy": [], "tickets": [{"name": "1-2", "mode": "S", "age_s": 1500,
            "label": "S x"}]}}),
            "ATTENTION",
        ),
        (
            "HEAD_BLOCK",
            json!({"queue": {"slots": 5, "busy": [{"slot": ".slot.1", "mode": "S", "pid": 9,
            "label": "S 9 x", "since": NOW - 60.0}],
            "tickets": [{"name": "1-3", "mode": "X", "age_s": 700, "label": "X trim"}]}}),
            "ATTENTION",
        ),
        (
            "LONG_CALL",
            json!({"queue": {"slots": 5, "busy": [{"slot": ".slot.2", "mode": "S", "pid": 8,
            "label": "S 8 go test", "since": NOW - 1500.0}], "tickets": []}}),
            "ATTENTION",
        ),
        (
            "REFUSED",
            json!({"refused_recent": [{"pid": 7, "end": NOW - 10.0, "mode": "A", "cwd": "/w",
            "cmd": "go test ./..."}]}),
            "ATTENTION",
        ),
        (
            "SLOT_CPU",
            json!({"slot_cpu": {".slot.3": 9.0}}),
            "ATTENTION",
        ),
        ("IDLE_ROOM", json!({"idle_minutes": 40}), "INFO"),
        ("FSEV", json!({"fsev_mb": 1500}), "ATTENTION"),
        (
            "CACHE_5M",
            json!({"cache5m": {"m5": 3e6, "h1": 1e6}}),
            "ATTENTION",
        ),
        ("POWER", json!({"on_ac": false}), "ACTION"),
        ("RESUMED", json!({"resumed_gap_s": 2280}), "INFO"),
        (
            "RECIPIENT_WAIT",
            json!({"recipient_wait": ["Read", 900]}),
            "ATTENTION",
        ),
        (
            "SOURCE_STALE",
            json!({"stale_sources": {"queue-sampler": "last line 400 s old"}}),
            "ATTENTION",
        ),
        (
            "GUARD_DOWN",
            json!({"stale_sources": {"memory-guard": "heartbeat 300 s old"}}),
            "ACTION",
        ),
        (
            "JOB_DEAD",
            json!({"jobs_dead": [[4242, "/tmp/x.rc"]]}),
            "ATTENTION",
        ),
        (
            "READINGS_MISMATCH",
            json!({"readings_mismatch": ["free_pct fast=80.0 command=60.0"]}),
            "ACTION",
        ),
        (
            "OFF",
            json!({"off": {"off": true, "since": "2026-01-01 10:00:00", "reason": "test"}}),
            "ATTENTION",
        ),
        (
            "TRIM_NEEDED",
            json!({"trim": {"needed_min": 70}, "trim_needed_ok": true}),
            "ACTION",
        ),
        (
            "CLEANUP_LIST",
            json!({"cleanup": {"count": 1, "bytes": 4e9, "top": [{"rule": "R1", "path": "/w/a",
            "bytes": 4e9}]}}),
            "INFO",
        ),
    ]
}

fn quiet() -> Vec<Value> {
    vec![
        json!({"disk_gb": 41.0}),
        json!({"disk_gb": 100.0, "disk_rate_gb_h": 5.0}),
        json!({"cache_gb": 29.0, "disk_gb": 100.0}),
        json!({"usage": {"codex_week": 94, "claude_week": 97, "claude_5h": 84, "proj": 95.0}}),
        json!({"queue": {"slots": 5, "busy": [], "tickets": [{"name": "1-2", "mode": "S", "age_s": 1100, "label": "S"}]}}),
        json!({"slot_cpu": {".slot.3": 3.9}}),
        json!({"idle_minutes": 29}),
        json!({"fsev_mb": 900}),
        json!({"cache5m": {"m5": 0.5e6, "h1": 0}}),
        json!({"on_ac": true}),
        json!({"recipient_wait": ["Read", 600]}),
        json!({"state": ["GREEN", ["ok"]]}),
        json!({"state": ["STEADY", ["x"]]}),
        json!({"readings_mismatch": []}),
        json!({"off": null}),
        json!({"trim": {"needed_min": 70}, "trim_needed_ok": false}),
    ]
}

fn active_keys(data: &std::path::Path) -> Value {
    let text = std::fs::read_to_string(data.join("alerts-state.json")).unwrap();
    serde_json::from_str::<Value>(&text).unwrap()["active"].clone()
}

// ------------------------------------------------------------------------------------------------ T6Alerts

// from tests/test_core.py: T6Alerts.test_each_alert_fires_with_its_level_and_one_line
#[test]
fn t6_each_alert_fires_with_its_level_and_one_line() {
    let s = s();
    for (name, snap, level) in drills() {
        let all = evaluate(&snap, &s, NOW, &[], None);
        let got = named(&all, name);
        assert!(!got.is_empty(), "{name}");
        assert_eq!(got[0]["level"], level, "{name}");
        let line = alert_line(&with(got[0], json!({"why": "new"})));
        assert!(line.chars().count() <= 200, "{line}");
        assert!(!line.contains('\n'));
    }
}

// from tests/test_core.py: T6Alerts.test_quiet_values_fire_nothing
#[test]
fn t6_quiet_values_fire_nothing() {
    let s = s();
    for snap in quiet() {
        assert_eq!(
            evaluate(&snap, &s, NOW, &[], None),
            Vec::<Value>::new(),
            "{snap}"
        );
    }
}

// from tests/test_core.py: T6Alerts.test_store_lifecycle_for_every_alert
data_test! {
    fn t6_store_lifecycle_for_every_alert(data) {
        // new -> pushed once; same -> silent; repeat time -> pushed (not INFO); absent 5 min -> cleared
        let s = s();
        let clock = SharedClock::new(NOW);
        let mut st = Store::new(&s, clock.clone(), Some("m1"));
        for (name, snap, level) in drills() {
            let all = evaluate(&snap, &s, NOW, &[], None);
            let c = named(&all, name)[0].clone();
            let raise_once = |st: &mut Store| {
                st.begin();
                st.raise_cond(&c);
                st.pushed()
            };
            clock.set(NOW);
            let first = raise_once(&mut st);
            assert_eq!(first.len(), 1, "{name} first push");
            assert_eq!((&first[0]["machine_id"], &first[0]["schema_version"]), (&json!("m1"), &json!(1)));
            clock.set(NOW + 60.0);
            assert_eq!(raise_once(&mut st), Vec::<Value>::new(), "{name} dedupe");
            let rep = match level {
                "ACTION" => 30.0 * 60.0,
                "ATTENTION" => 3.0 * 3600.0,
                _ => 10.0 * 3600.0,
            };
            clock.set(NOW + 60.0 + rep);
            assert_eq!(raise_once(&mut st).len(), if level == "INFO" { 0 } else { 1 }, "{name} repeat");
            clock.set(clock.get() + 10.0);
            st.begin();
            st.finish();
            assert!(active_keys(data).get(c["key"].as_str().unwrap()).is_some(), "{name} held");
            clock.set(clock.get() + 301.0);
            st.begin();
            st.finish();
            assert!(active_keys(data).get(c["key"].as_str().unwrap()).is_none(), "{name}");
            if level != "INFO" {
                assert_eq!(st.pushed().last().unwrap()["why"], "cleared", "{name}");
            }
        }
    }
}

// from tests/test_core.py: T6Alerts.test_band_ack_and_level_rise
data_test! {
    fn t6_band_ack_and_level_rise(_data) {
        let s = s();
        let clock = SharedClock::new(NOW);
        let mut st = Store::new(&s, clock.clone(), None);
        let disk = |st: &mut Store, v: f64| {
            st.begin();
            let c = evaluate(&json!({"disk_gb": v}), &s, clock.get(), &["DISK_LOW"], None)[0].clone();
            st.raise_cond(&c);
            st.pushed()
        };
        assert_eq!(disk(&mut st, 38.0).len(), 1);
        clock.set(clock.get() + 60.0);
        assert_eq!(disk(&mut st, 30.0), Vec::<Value>::new(), "8 GB worse: inside the band");
        clock.set(clock.get() + 60.0);
        assert_eq!(disk(&mut st, 27.0)[0]["why"], "worse by a band");
        assert!(st.ack("DISK_LOW"));
        clock.set(clock.get() + 31.0 * 60.0);
        assert_eq!(disk(&mut st, 27.0), Vec::<Value>::new(), "acked: no repeat");
        clock.set(clock.get() + 60.0);
        assert_eq!(disk(&mut st, 16.0)[0]["why"], "worse by a band");
        st.begin();
        st.raise_text("MEM", "MEM_AMBER", "ATTENTION", "amber");
        st.ack("MEM");
        clock.set(clock.get() + 60.0);
        st.begin();
        st.raise_text("MEM", "MEM_RED", "ACTION", "red");
        assert_eq!(st.pushed()[0]["why"], "level rose");
        assert!(!st.ack("NOPE"));
    }
}

// from tests/test_core.py: T6Alerts.test_disk_hysteresis_and_flap
data_test! {
    fn t6_disk_hysteresis_and_flap(_data) {
        let s = s();
        assert!(evaluate(&json!({"disk_gb": 42.0}), &s, NOW, &[], None).is_empty());
        assert!(!evaluate(&json!({"disk_gb": 42.0}), &s, NOW, &["DISK_LOW"], None).is_empty());
        assert!(evaluate(&json!({"disk_gb": 46.0}), &s, NOW, &["DISK_LOW"], None).is_empty());
        let clock = SharedClock::new(NOW);
        let mut st = Store::new(&s, clock.clone(), None);
        let mut seq = Vec::new();
        for state in ["RED", "AMBER", "RED", "AMBER", "RED"] {
            st.begin();
            for c in evaluate(&json!({"state": [state, ["x"]]}), &s, clock.get(), &[], None) {
                st.raise_text(c["key"].as_str().unwrap(), c["name"].as_str().unwrap(), c["level"].as_str().unwrap(),
                              c["text"].as_str().unwrap());
            }
            st.finish();
            seq.extend(st.pushed().iter().map(|r| (r["name"].clone(), r["why"].clone())));
            clock.set(clock.get() + 60.0);
        }
        assert_eq!(seq, vec![(json!("MEM_RED"), json!("new"))]);
    }
}

// from tests/test_core.py: T6Alerts.test_watchdog_keys_survive_the_supervisor
data_test! {
    fn t6_watchdog_keys_survive_the_supervisor(data) {
        let s = s();
        let mut st = Store::new(&s, SharedClock::new(NOW), None);
        st.begin();
        st.raise_text("SELF_STALE", "SELF_STALE", "ACTION", "x");
        st.begin();
        st.finish();
        assert!(active_keys(data).get("SELF_STALE").is_some());
    }
}

// from tests/test_core.py: T6Alerts.test_names_in_texts_come_from_the_profile
#[test]
fn t6_names_in_texts_come_from_the_profile() {
    let s = s();
    let c = &evaluate(
        &json!({"usage": {"codex_week": 98}}),
        &s,
        NOW,
        &[],
        Some(&json!({"owner": "Ada"})),
    )[0];
    assert!(c["text"].as_str().unwrap().contains("tell Ada"));
    let c = &evaluate(
        &json!({"cache_gb": 50.0, "disk_gb": 100.0}),
        &s,
        NOW,
        &[],
        Some(&json!({"trim_command": "trim-now"})),
    )[0];
    assert_eq!(c["command"], "trim-now");
}

// ------------------------------------------------------------------------------------------------ T7Controller

fn ctl() -> Ctl {
    // called without free_pct: margin 0 keeps the raise rules as they were (test_slot_hysteresis.py tests it)
    Ctl::new(
        &base_settings(json!({"slots.raise_free_margin_pct": 0})),
        json!({}),
    )
}

// from tests/test_core.py: T7Controller.test_raise_needs_15_min_green_demand_and_one_step
#[test]
fn t7_raise_needs_15_min_green_demand_and_one_step() {
    let mut c = ctl();
    assert_eq!(
        c.decide_full(T0, G, &[], 5, 5, 3, false, None, &[]),
        (None, None)
    );
    assert_eq!(c.decide(T0 + 14.0 * 60.0, G, &[], 5, 5, 3, false), None);
    assert_eq!(c.decide(T0 + 15.0 * 60.0, G, &[], 5, 5, 3, false), Some(6));
    assert_eq!(c.decide(T0 + 16.0 * 60.0, G, &[], 6, 6, 3, false), None);
    assert_eq!(c.decide(T0 + 30.0 * 60.0, G, &[], 6, 6, 3, false), Some(7));
}

// from tests/test_core.py: T7Controller.test_down_at_once_floor_ceiling_events_holds_pin
#[test]
fn t7_down_at_once_floor_ceiling_events_holds_pin() {
    let mut c = ctl();
    assert_eq!(c.decide(T0, "RED", &["x"], 8, 8, 0, false), Some(3));
    assert_eq!(c.decide(T0 + 10.0, "RED", &["x"], 3, 3, 0, false), None);
    let mut c = ctl();
    assert_eq!(c.decide(T0, "AMBER", &["x"], 6, 6, 0, false), Some(5));
    assert_eq!(c.decide(T0 + 60.0, "AMBER", &["x"], 5, 5, 0, false), None);
    assert_eq!(
        c.decide(T0 + 121.0, "AMBER", &["x"], 5, 5, 0, false),
        Some(4)
    );
    for ev in ["timing-failure", "guard-kill"] {
        assert_eq!(
            ctl().decide_full(T0, G, &[], 6, 6, 0, false, None, &[ev]).0,
            Some(5)
        );
    }
    let mut c = ctl();
    c.decide(T0, G, &[], 10, 10, 5, false);
    assert_eq!(c.decide(T0 + 3600.0, G, &[], 10, 10, 5, false), None);
    let mut c = ctl();
    c.decide(T0, "RED", &["x"], 3, 3, 5, false);
    c.decide(T0 + 60.0, G, &[], 3, 3, 5, false);
    assert_eq!(c.decide(T0 + 25.0 * 60.0, G, &[], 3, 3, 5, false), None);
    assert_eq!(c.decide(T0 + 31.0 * 60.0, G, &[], 3, 3, 5, false), Some(4));
    let pin = json!({"slots": 7, "until": T0 + 3600.0, "reason": "test"});
    let mut c = ctl();
    assert_eq!(
        c.decide_full(T0, G, &[], 5, 5, 0, false, Some(pin.clone()), &[])
            .0,
        Some(7)
    );
    assert_eq!(
        c.decide_full(T0 + 120.0, "RED", &["x"], 7, 7, 0, false, Some(pin), &[])
            .0,
        Some(3)
    );
}

// from tests/test_core.py: T7Controller.test_write_slots_atomic
#[test]
fn t7_write_slots_atomic() {
    let d = TempDir::new("slots");
    let p = d.path().join("slots");
    write_slots(&p, 4);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "4\n");
    assert!(!d.path().join("slots.new").exists());
}

// ------------------------------------------------------------------------------------------------ T12Settings

// from tests/test_core.py: T12Settings.test_validate_catches_each_kind
#[test]
fn t12_validate_catches_each_kind() {
    let good = base_settings(json!({}));
    assert_eq!(validate(&good), Vec::<String>::new());
    for (k, v) in [
        ("slots.floor", json!(0)),
        ("slots.ceiling", json!("8")),
        ("launch_gate.enabled", json!("false")),
        ("mode.slot_writes", json!("on")),
        ("slots.sustain_samples", json!(2.5)),
        ("disk.low_gb", json!(true)),
    ] {
        let mut flat = good.clone();
        flat.insert(k.to_string(), v);
        assert!(validate(&flat).iter().any(|p| p.starts_with(k)), "{k}");
    }
    let mut missing = good.clone();
    missing.shift_remove("repeat.action_minutes");
    assert!(validate(&missing).contains(&"repeat.action_minutes: missing".to_string()));
    let mut pair = good.clone();
    pair.insert("slots.floor".into(), json!(9));
    pair.insert("slots.ceiling".into(), json!(8));
    assert!(validate(&pair).contains(&"slots.floor > slots.ceiling".to_string()));
    let mut low = good.clone();
    low.insert("disk.low_gb".into(), json!(50));
    assert!(validate(&low).contains(&"disk.low_gb >= disk.recover_gb".to_string()));
    let mut test = good.clone();
    test.insert("mode.slot_writes".into(), json!("test"));
    test.insert("mode.slots_file".into(), json!("/q/slots"));
    assert_eq!(
        validate_real(&test, Some("/q/slots")),
        vec!["mode.slot_writes test must not name the real gates/slots"]
    );
}

// from tests/test_core.py: T12Settings.test_defaults_are_safe
#[test]
fn t12_defaults_are_safe() {
    let d = defaults();
    assert_eq!(
        [
            &d["mode.observe"],
            &d["mode.slot_writes"],
            &d["deletes.enabled"],
            &d["launch_gate.enabled"],
            &d["pause_newest_call.enabled"],
            &d["banner.enabled"]
        ],
        [
            &json!(true),
            &json!("off"),
            &json!(false),
            &json!(false),
            &json!(false),
            &json!(false)
        ]
    );
    assert_eq!(validate(&d), Vec::<String>::new());
    // Python os.cpu_count(): sysconf(_SC_NPROCESSORS_ONLN), the online logical processors (not the processors this
    // process may use); `getconf _NPROCESSORS_ONLN` reads the same value outside the code under test
    let out = std::process::Command::new("getconf")
        .arg("_NPROCESSORS_ONLN")
        .output()
        .unwrap();
    assert!(out.status.success(), "getconf _NPROCESSORS_ONLN failed");
    let cpus: i64 = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let cores = resolve(&d)["slots.cores"].clone();
    assert!(pyjson::value_is_int(&cores), "{cores}");
    assert_eq!(
        pyjson::number_to_i64(cores.as_number().unwrap()).unwrap(),
        cpus
    );
}

// from tests/test_core.py: T12Settings.test_overrides_unknown_keys_bad_file_keep_last_good
data_test! {
    fn t12_overrides_unknown_keys_bad_file_keep_last_good(data) {
        let file = data.join("settings.toml");
        let bump = || {
            let m = std::fs::metadata(&file).unwrap().modified().unwrap();
            common::bump_mtime(&file, m, 5);
        };
        let mut st = Loader::new();
        assert_eq!(st.load().unwrap()["slots.floor"], 3);
        assert_eq!(st.problem(), None);
        for bad in ["[slots\nfloor = 3", "[slots]\nfloor = 0\n", "[slots]\nflor = 3\n"] {
            std::fs::write(&file, bad).unwrap();
            bump();
            assert_eq!(st.load().unwrap()["slots.floor"], 3, "the last good value stays");
            assert!(st.problem().is_some_and(|p| !p.is_empty()), "{bad}");
        }
        assert!(st.problem().unwrap().contains("slots.flor: unknown setting"));
        let mut st2 = Loader::new(); // a restart with a bad file reads the saved last good values
        assert_eq!(st2.load().unwrap()["slots.floor"], 3);
        assert!(st2.problem().is_some());
        std::fs::remove_file(&file).unwrap();
        let mut st3 = Loader::new();
        assert_eq!(st3.load().unwrap()["slots.floor"], 2, "no settings.toml: the defaults");
    }
}

// ------------------------------------------------------------------------------------------------ SlotTrialClassification
// Coarse rule items 1 and 4 from the 2026-10-15 queue trial.

fn trial_classify(over: Value) -> Value {
    classify(
        &json!([sample(NOW - 60.0, json!({})), sample(NOW, over)]),
        &trial_settings(json!({})),
        Some(100.0),
        false,
    )
}

// from tests/test_core.py: SlotTrialClassification.test_item1_trial_burst_leaves_green_in_one_sample
#[test]
fn trial_item1_trial_burst_leaves_green_in_one_sample() {
    let r = trial_classify(json!({"load1": 28, "load5": 4}));
    assert_eq!(r[0], "STEADY");
    assert_eq!(r[2], true);
    assert!(
        r[1].as_array()
            .unwrap()
            .iter()
            .any(|x| x.as_str().unwrap().contains("load1")),
        "{}",
        r[1]
    );
}

// from tests/test_core.py: SlotTrialClassification.test_item1_green_load1_band_is_strict
#[test]
fn trial_item1_green_load1_band_is_strict() {
    for (load, expected) in [
        (json!(7.99), "GREEN"),
        (json!(8), "STEADY"),
        (json!(8.01), "STEADY"),
    ] {
        assert_eq!(
            trial_classify(json!({"load1": load}))[0],
            expected,
            "load1={load}"
        );
    }
}

// from tests/test_core.py: SlotTrialClassification.test_item1_green_load1_band_scales_with_cores_and_setting
#[test]
fn trial_item1_green_load1_band_scales_with_cores_and_setting() {
    for (cores, band) in [(5, 0.8), (10, 0.4), (10, 1.2)] {
        for (offset, expected) in [(-0.01, "GREEN"), (0.0, "STEADY")] {
            let s =
                trial_settings(json!({"slots.cores": cores, "slots.green_load1_per_core": band}));
            let load = f64::from(cores) * band + offset;
            assert_eq!(
                classify(
                    &json!([sample(NOW, json!({"load1": load}))]),
                    &s,
                    None,
                    false
                )[0],
                expected,
                "cores={cores} band={band} offset={offset}"
            );
        }
    }
}

// from tests/test_core.py: SlotTrialClassification.test_item1_unknown_load1_cannot_authorize_green
#[test]
fn trial_item1_unknown_load1_cannot_authorize_green() {
    for value in [Value::Null, json!("2"), json!(true)] {
        assert_eq!(
            trial_classify(json!({"load1": value}))[0],
            "STEADY",
            "load1={value}"
        );
    }
    let mut x = common::obj(sample(NOW, json!({})));
    x.shift_remove("load1");
    assert_eq!(
        classify(&json!([x]), &trial_settings(json!({})), None, false)[0],
        "STEADY"
    );
}

// from tests/test_core.py: SlotTrialClassification.test_item4_existing_load5_band_and_memory_thresholds_stay
#[test]
fn trial_item4_existing_load5_band_and_memory_thresholds_stay() {
    for (reading, expected) in [
        (json!({"load5": 8}), "STEADY"),
        (json!({"load5": 14}), "STEADY"),
        (json!({"load5": 14.01}), "AMBER"),
        (json!({"free_pct": 55}), "GREEN"),
        (json!({"free_pct": 54.99}), "STEADY"),
        (json!({"free_pct": 50}), "STEADY"),
        (json!({"free_pct": 49.99}), "AMBER"),
        (json!({"free_pct": 35}), "AMBER"),
        (json!({"free_pct": 34.99}), "RED"),
        (json!({"pressure": 4}), "RED"),
    ] {
        assert_eq!(trial_classify(reading.clone())[0], expected, "{reading}");
    }
}

// from tests/test_core.py: SlotTrialClassification.test_item4_red_load_still_needs_two_samples_above_twice_cores
#[test]
fn trial_item4_red_load_still_needs_two_samples_above_twice_cores() {
    for (loads, expected) in [
        ((json!(2), json!(28)), "GREEN"),
        ((json!(20), json!(20)), "GREEN"),
        ((json!(20.01), json!(20.01)), "RED"),
    ] {
        // Raising the GREEN band isolates the unchanged RED threshold/sustain rule.
        let s = trial_settings(json!({"slots.green_load1_per_core": 4}));
        let window = json!([
            sample(NOW - 60.0, json!({"load1": loads.0})),
            sample(NOW, json!({"load1": loads.1}))
        ]);
        assert_eq!(classify(&window, &s, None, false)[0], expected, "{loads:?}");
    }
}

// ------------------------------------------------------------------------------------------------ SlotTrialDemand

fn controller(over: Value) -> Ctl {
    Ctl::new(&trial_settings(over), json!({}))
}

fn idle_green(c: &mut Ctl) {
    c.decide(T0, G, &[], 5, 0, 0, false);
    assert_eq!(c.decide(T0 + 3600.0, G, &[], 5, 0, 0, false), None);
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

// from tests/test_core.py: SlotTrialDemand.test_item1_trial_burst_after_idle_green_never_raises
#[test]
fn demand_item1_trial_burst_after_idle_green_never_raises() {
    let mut c = controller(json!({}));
    idle_green(&mut c);
    let r = classify(
        &json!([
            sample(T0 + 3600.0, json!({})),
            sample(T0 + 3610.0, json!({"load1": 28}))
        ]),
        &trial_settings(json!({})),
        None,
        false,
    );
    let reasons = strs(&r[1]);
    let reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
    assert_eq!(
        c.decide(
            T0 + 3610.0,
            r[0].as_str().unwrap(),
            &reasons,
            5,
            5,
            3,
            false
        ),
        None
    );
}

// from tests/test_core.py: SlotTrialDemand.test_item2_idle_green_does_not_pay_for_new_demand
#[test]
fn demand_item2_idle_green_does_not_pay_for_new_demand() {
    let mut c = controller(json!({}));
    idle_green(&mut c);
    for elapsed in [0.0, 14.0 * 60.0, 15.0 * 60.0 - 1.0] {
        assert_eq!(
            c.decide(T0 + 3610.0 + elapsed, G, &[], 5, 5, 3, false),
            None,
            "elapsed={elapsed}"
        );
    }
    assert_eq!(
        c.decide(T0 + 3610.0 + 15.0 * 60.0, G, &[], 5, 5, 3, false),
        Some(6)
    );
}

// from tests/test_core.py: SlotTrialDemand.test_item2_both_waiters_and_all_slots_busy_must_hold
#[test]
fn demand_item2_both_waiters_and_all_slots_busy_must_hold() {
    for (busy, waiting) in [(4, 3), (5, 0)] {
        let mut c = controller(json!({}));
        c.decide(T0, G, &[], 5, busy, waiting, false);
        c.decide(T0 + 3600.0, G, &[], 5, busy, waiting, false);
        assert_eq!(
            c.decide(T0 + 3610.0, G, &[], 5, 5, 3, false),
            None,
            "busy={busy} waiting={waiting}"
        );
        assert_eq!(
            c.decide(T0 + 4510.0, G, &[], 5, 5, 3, false),
            Some(6),
            "busy={busy} waiting={waiting}"
        );
    }
}

// from tests/test_core.py: SlotTrialDemand.test_item2_losing_demand_resets_the_raise_hold
#[test]
fn demand_item2_losing_demand_resets_the_raise_hold() {
    for (busy, waiting) in [(4, 3), (5, 0)] {
        let mut c = controller(json!({}));
        c.decide(T0, G, &[], 5, 5, 3, false);
        c.decide(T0 + 600.0, G, &[], 5, busy, waiting, false);
        assert_eq!(c.decide(T0 + 610.0, G, &[], 5, 5, 3, false), None);
        assert_eq!(c.decide(T0 + 1509.0, G, &[], 5, 5, 3, false), None);
        assert_eq!(
            c.decide(T0 + 1510.0, G, &[], 5, 5, 3, false),
            Some(6),
            "busy={busy} waiting={waiting}"
        );
    }
}

// from tests/test_core.py: SlotTrialDemand.test_item2_green_time_starts_after_earlier_demand
#[test]
fn demand_item2_green_time_starts_after_earlier_demand() {
    let mut c = controller(json!({}));
    c.decide(T0, "STEADY", &[], 5, 5, 3, false);
    c.decide(T0 + 3600.0, G, &[], 5, 5, 3, false);
    assert_eq!(c.decide(T0 + 4499.0, G, &[], 5, 5, 3, false), None);
    assert_eq!(c.decide(T0 + 4500.0, G, &[], 5, 5, 3, false), Some(6));
}

// from tests/test_core.py: SlotTrialDemand.test_item2_green_interruption_restarts_joint_hold
#[test]
fn demand_item2_green_interruption_restarts_joint_hold() {
    let mut c = controller(json!({}));
    c.decide(T0, G, &[], 5, 5, 3, false);
    c.decide(T0 + 600.0, "STEADY", &[], 5, 5, 3, false);
    c.decide(T0 + 610.0, G, &[], 5, 5, 3, false);
    assert_eq!(c.decide(T0 + 1509.0, G, &[], 5, 5, 3, false), None);
    assert_eq!(c.decide(T0 + 1510.0, G, &[], 5, 5, 3, false), Some(6));
}

// from tests/test_core.py: SlotTrialDemand.test_item2_configured_hold_and_waiter_threshold_apply
#[test]
fn demand_item2_configured_hold_and_waiter_threshold_apply() {
    let mut c =
        controller(json!({"slots.raise_green_minutes": 2, "slots.raise_requires_waiting": 2}));
    idle_green(&mut c);
    c.decide(T0 + 3610.0, G, &[], 5, 5, 1, false);
    assert_eq!(c.decide(T0 + 4000.0, G, &[], 5, 5, 2, false), None);
    assert_eq!(c.decide(T0 + 4119.0, G, &[], 5, 5, 2, false), None);
    assert_eq!(c.decide(T0 + 4120.0, G, &[], 5, 5, 2, false), Some(6));
}

// from tests/test_core.py: SlotTrialDemand.test_item2_old_saved_state_does_not_credit_unknown_demand_time
#[test]
fn demand_item2_old_saved_state_does_not_credit_unknown_demand_time() {
    let mut c = Ctl::new(
        &trial_settings(json!({})),
        json!({"green_since": T0 - 3600.0, "last_change": T0 - 3600.0}),
    );
    assert_eq!(c.decide(T0, G, &[], 5, 5, 3, false), None);
}

// from tests/test_core.py: SlotTrialDemand.test_item4_red_floor_amber_steps_and_events_stay
#[test]
fn demand_item4_red_floor_amber_steps_and_events_stay() {
    let mut c = controller(json!({}));
    assert_eq!(c.decide(T0, "RED", &["trial"], 8, 8, 0, false), Some(3));
    assert_eq!(c.decide(T0 + 10.0, "RED", &[], 3, 3, 0, false), None);
    let mut c = controller(json!({}));
    assert_eq!(c.decide(T0, "AMBER", &[], 6, 6, 0, false), Some(5));
    assert_eq!(c.decide(T0 + 119.0, "AMBER", &[], 5, 5, 0, false), None);
    assert_eq!(c.decide(T0 + 120.0, "AMBER", &[], 5, 5, 0, false), Some(4));
    for event in ["guard-kill", "timing-failure"] {
        assert_eq!(
            controller(json!({}))
                .decide_full(T0, G, &[], 6, 6, 0, false, None, &[event])
                .0,
            Some(5)
        );
    }
}

// from tests/test_core.py: SlotTrialDemand.test_item4_raise_one_step_ceiling_and_exclusive_waiter_stay
#[test]
fn demand_item4_raise_one_step_ceiling_and_exclusive_waiter_stay() {
    for (slots, wx, expected) in [(5, false, Some(6)), (10, false, None), (5, true, None)] {
        let mut c = controller(json!({}));
        c.decide(T0, G, &[], slots, slots, 3, wx);
        assert_eq!(
            c.decide(T0 + 900.0, G, &[], slots, slots, 3, wx),
            expected,
            "slots={slots} wx={wx}"
        );
        if expected.is_some() {
            assert_eq!(c.decide(T0 + 901.0, G, &[], 6, 6, 3, false), None);
        }
    }
}

// from tests/test_core.py: SlotTrialDemand.test_item4_red_and_trim_holds_stay
#[test]
fn demand_item4_red_and_trim_holds_stay() {
    for event in ["red", "trim"] {
        let mut c = controller(json!({}));
        let events: &[&str] = if event == "trim" { &["trim"] } else { &[] };
        c.decide_full(
            T0,
            if event == "red" { "RED" } else { G },
            &[],
            3,
            3,
            3,
            false,
            None,
            events,
        );
        c.decide(T0 + 1.0, G, &[], 3, 3, 3, false);
        assert_eq!(
            c.decide(T0 + 1799.0, G, &[], 3, 3, 3, false),
            None,
            "{event}"
        );
        assert_eq!(
            c.decide(T0 + 1800.0, G, &[], 3, 3, 3, false),
            Some(4),
            "{event}"
        );
    }
}

// from tests/test_core.py: SlotTrialDemand.test_item4_red_and_amber_still_override_pin
#[test]
fn demand_item4_red_and_amber_still_override_pin() {
    let pin = json!({"slots": 7, "until": T0 + 3600.0, "reason": "trial"});
    assert_eq!(
        controller(json!({}))
            .decide_full(T0, G, &[], 5, 0, 0, false, Some(pin.clone()), &[])
            .0,
        Some(7)
    );
    assert_eq!(
        controller(json!({}))
            .decide_full(T0, "RED", &[], 7, 7, 0, false, Some(pin.clone()), &[])
            .0,
        Some(3)
    );
    assert_eq!(
        controller(json!({}))
            .decide_full(T0, "AMBER", &[], 7, 7, 0, false, Some(pin), &[])
            .0,
        Some(6)
    );
}

// ------------------------------------------------------------------------------------------------ SlotTrialSettings

// from tests/test_core.py: SlotTrialSettings.test_item1_new_load1_setting_default_and_schema_range
#[test]
fn trial_settings_item1_new_load1_setting_default_and_schema_range() {
    let key = "slots.green_load1_per_core";
    assert_eq!(defaults().get(key), Some(&json!(0.8)));
    let schema = &settings_json_schema()["properties"][key];
    assert_eq!(schema["type"], "number");
    assert_eq!(
        (num(&schema["minimum"]), num(&schema["maximum"])),
        (0.1, 4.0)
    );
}

// from tests/test_core.py: SlotTrialSettings.test_item1_new_load1_setting_accepts_endpoints_and_rejects_bad_values
// (the float("nan") and float("inf") values: trial_settings_item1_nan_and_inf_are_refused_where_they_enter)
#[test]
fn trial_settings_item1_new_load1_setting_accepts_endpoints_and_rejects_bad_values() {
    let key = "slots.green_load1_per_core";
    assert!(
        schema_entry(key).is_some(),
        "validation must recognize {key}"
    );
    for value in [json!(0.1), json!(0.8), json!(1), json!(4)] {
        assert_eq!(
            validate(&base_settings(json!({key: value}))),
            Vec::<String>::new(),
            "valid={value}"
        );
    }
    for value in [
        json!(0.099),
        json!(4.001),
        json!(0),
        json!(-1),
        json!(true),
        json!(false),
        json!("0.8"),
        Value::Null,
    ] {
        assert!(
            validate(&base_settings(json!({key: value})))
                .iter()
                .any(|p| p.starts_with(key)),
            "invalid={value}"
        );
    }
    let mut missing = base_settings(json!({}));
    missing.shift_remove(key);
    assert!(validate(&missing).contains(&format!("{key}: missing")));
}

// from tests/test_core.py: SlotTrialSettings.test_item1_new_load1_setting_accepts_endpoints_and_rejects_bad_values,
// the float("nan") and float("inf") values. A documented exception, not Python equality (rust/PORT.md, JSON numbers;
// review R1): a settings value cannot hold NaN or an infinity, so the port refuses them where they enter. In
// settings.toml they are the settings problem "Unsupported TOML number ..." and the last good settings stay (Python:
// tomllib reads a float, validate gives a problem that starts with the key, the last good settings stay); in JSON
// they are E_JSON_NUMBER.
data_test! {
    fn trial_settings_item1_nan_and_inf_are_refused_where_they_enter(data) {
        let key = "slots.green_load1_per_core";
        write_settings(data, &[(key, json!(1.2))]);
        let mut st = Loader::new();
        assert_eq!(num(&st.load().unwrap()[key]), 1.2);
        assert_eq!(st.problem(), None);
        for text in ["nan", "inf"] {
            write_settings_text(data, &[(key, text)]);
            assert_eq!(num(&st.load().unwrap()[key]), 1.2, "invalid={text}");
            let problem = st.problem().unwrap_or_default();
            assert!(
                problem.contains(&format!("Unsupported TOML number {text} at {key}")),
                "invalid={text}: {problem}"
            );
        }
        for text in ["NaN", "Infinity", "-Infinity", "1e400"] {
            let doc = format!("{{\"{key}\": {text}}}");
            assert_eq!(pyjson::loads(&doc).unwrap_err().code, "E_JSON_NUMBER", "{doc}");
        }
        for f in [f64::NAN, f64::INFINITY] {
            assert_eq!(pyjson::float_value(f).unwrap_err().code, "E_JSON_NUMBER", "{f}");
        }
    }
}

// from tests/test_core.py: SlotTrialSettings.test_item1_new_load1_setting_loads_override_and_keeps_last_good
data_test! {
    fn trial_settings_item1_new_load1_setting_loads_override_and_keeps_last_good(data) {
        let key = "slots.green_load1_per_core";
        write_settings(data, &[(key, json!(1.2))]);
        let mut st = Loader::new();
        assert_eq!(st.load().unwrap_or_default().get(key), Some(&json!(1.2)));
        assert_eq!(st.problem(), None);
        write_settings(data, &[(key, json!(4.01))]);
        assert_eq!(st.load().unwrap()[key], json!(1.2));
        assert!(st.problem().is_some());
    }
}

// from tests/test_core.py: SlotTrialSettings.test_item4_existing_hold_cpu_defaults_and_ranges_stay
#[test]
fn trial_settings_item4_existing_hold_cpu_defaults_and_ranges_stay() {
    for (key, default, lo, hi) in [
        ("slots.raise_green_minutes", json!(15), json!(1), json!(240)),
        ("queue.slot_cpu_cores", json!(4), json!(0.5), json!(64)),
    ] {
        assert_eq!(defaults()[key], default, "{key}");
        assert_eq!(
            schema_entry(key),
            Some(("num".to_string(), Some(num(&lo)), Some(num(&hi)))),
            "{key}"
        );
        for value in [&lo, &hi] {
            assert_eq!(
                validate(&base_settings(json!({key: value}))),
                Vec::<String>::new(),
                "{key}={value}"
            );
        }
        for value in [
            json!(num(&lo) - 0.01),
            json!(num(&hi) + 0.01),
            json!(true),
            json!("4"),
        ] {
            assert!(
                validate(&base_settings(json!({key: value})))
                    .iter()
                    .any(|p| p.starts_with(key)),
                "{key}={value}"
            );
        }
    }
}

// ------------------------------------------------------------------------------------------------ Logs

// from tests/test_core.py: Logs.test_own_logs_rotate_to_one_old_copy
#[test]
fn logs_own_logs_rotate_to_one_old_copy() {
    let d = TempDir::new("logs");
    let f = d.path().join("x.log");
    for i in 0..50 {
        append_line(&f, &format!("line {i:03} {}", "x".repeat(100)), 1000);
    }
    assert!(std::fs::metadata(&f).unwrap().len() <= 1000 + 120);
    assert!(d.path().join("x.log.1").exists());
    assert!(!d.path().join("x.log.2").exists());
    assert!(
        std::fs::read_to_string(&f)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .starts_with("line 049")
    );
}

// ------------------------------------------------------------------------------------------------ B1Masking

const SECRETS: [&str; 8] = [
    "GH_TOKEN=ghp_FAKEFAKEFAKEFAKEFAKEFAKEFAKE1234",
    "AWS_SECRET_ACCESS_KEY=Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFiY2RlZg",
    "--password hunter2-planted",
    "Authorization: Bearer planted.token.value.123456",
    "https://bob:planted-pass@example.com/x",
    "sk-plantedplantedplanted12345",
    "MY_API_KEY='planted value'",
    "x7Kq9Lm2Np4Rs6Tv8Wx0Yz1Ab3Cd5Ef7Gh9",
];
const PLANTED: [&str; 8] = [
    "ghp_FAKEFAKE",
    "Zm9vYmFy",
    "hunter2",
    "planted.token",
    "planted-pass",
    "sk-planted",
    "planted value",
    "x7Kq9Lm2Np4Rs6Tv8Wx0",
];

// from tests/test_core.py: B1Masking.test_each_planted_secret_is_masked
#[test]
fn b1_each_planted_secret_is_masked() {
    for (text, part) in SECRETS.iter().zip(PLANTED) {
        let out = mask(&format!("cmd {text} tail"));
        assert!(!out.contains(part), "{out}");
        assert!(out.contains("tail"));
    }
}

// from tests/test_core.py: B1Masking.test_ordinary_text_stays
#[test]
fn b1_ordinary_text_stays() {
    for t in [
        "/Users/a/Projects/x/go-build123/b001/exe/main",
        "go test -p 3 ./...",
        "free 30% < 35%",
        "commit 4f1c2d3e4f1c2d3e4f1c2d3e4f1c2d3e4f1c2d3e",
        "session 4f1c2d3e-4f1c-2d3e-4f1c-2d3e4f1c2d3e",
        "KEY=DISK_LOW level=ACTION",
    ] {
        assert_eq!(mask(t), t);
    }
}

// from tests/test_core.py: B1Masking.test_mask_obj_walks_structures (the Python tuple is a JSON array here)
#[test]
fn b1_mask_obj_walks_structures() {
    let o = mask_obj(&json!({"a": ["TOKEN=abcdefgh123"], "b": ["--token x1y2z3w4"], "c": 5}));
    assert_eq!(o, json!({"a": ["TOKEN=***"], "b": ["--token ***"], "c": 5}));
}

// ------------------------------------------------------------------------------------------------ R1 checked reads

// No Python test: the R1 JSON rule (rust/PORT.md, JSON numbers, checked reads) for core/mmcore.py off_state() and
// safe_state(). A documented exception, not Python equality: Python's read_json reads NaN, Infinity and 1e400 as
// floats; the port cannot hold them and refuses with E_JSON_NUMBER, never "no file", so the off switch and safe mode
// are not lost. Where Python's read_json gives its default (no file, not JSON), the port gives None as Python does.
// An exact big int is kept.
data_test! {
    fn off_and_safe_state_refuse_a_number_the_port_cannot_hold(data) {
        type Reader = fn() -> Result<Option<serde_json::Map<String, Value>>, mm_base::MmError>;
        let readers: [(&str, &str, Reader); 2] = [
            ("off.json", "off", mm_base::settings::off_state),
            ("safe.json", "safe", mm_base::settings::safe_state),
        ];
        let big = format!("1{}", "0".repeat(400));
        for (name, flag, read) in readers {
            let p = data.join(name);
            assert_eq!(read().unwrap(), None, "{name}: no file");
            assert_eq!(mm_base::fs::read_json_checked(&p).unwrap(), None, "{name}: no file");
            std::fs::write(&p, format!("{{\"{flag}\": true}}")).unwrap();
            assert_eq!(read().unwrap().unwrap()[flag], json!(true), "{name}");
            std::fs::write(&p, format!("{{\"{flag}\": false}}")).unwrap();
            assert_eq!(read().unwrap(), None, "{name}: {flag} false");
            std::fs::write(&p, "{\"").unwrap();
            // R3a B1 (coordinator decision): an existing file that is not JSON is an error, so actions stay off.
            // Python returns None here (python-bugs.md); read_json_checked keeps Python's None for other readers.
            assert_eq!(read().unwrap_err().code, "E_JSON", "{name}: not JSON");
            for text in ["NaN", "Infinity", "-Infinity", "1e400"] {
                for doc in [
                    format!("{{\"{flag}\": {text}}}"),
                    format!("{{\"{flag}\": true, \"since\": {text}}}"),
                ] {
                    std::fs::write(&p, &doc).unwrap();
                    assert_eq!(read().unwrap_err().code, "E_JSON_NUMBER", "{name}: {doc}");
                    assert_eq!(
                        mm_base::fs::read_json_checked(&p).unwrap_err().code,
                        "E_JSON_NUMBER",
                        "{name}: {doc}"
                    );
                }
            }
            // R4-fix B2: a flag that is not a bool (here an exact big int) is a control-file error, actions off
            std::fs::write(&p, format!("{{\"{flag}\": {big}}}")).unwrap();
            assert_eq!(read().unwrap_err().code, "E_CONTROL", "{name}: {flag} = a big int");
            std::fs::write(&p, format!("{{\"{flag}\": true, \"b\": {big}, \"n\": -{big}}}")).unwrap();
            let rec = read().unwrap().unwrap();
            assert_eq!(pyjson::number_text(rec["b"].as_number().unwrap()), big, "{name}");
            assert_eq!(
                pyjson::number_text(rec["n"].as_number().unwrap()),
                format!("-{big}"),
                "{name}"
            );
            assert!(pyjson::value_is_int(&rec["n"]), "{name}");
            std::fs::remove_file(&p).unwrap();
        }
    }
}
