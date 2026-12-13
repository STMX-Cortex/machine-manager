// SPDX-License-Identifier: Apache-2.0
//! U2 capacity block through the supervisor: disabled = status.json byte-identical and no `capacity` key (C2);
//! enabled = one host entry that passes the strict schema, keyed by the machine_id when host_name is "" (C4, C7);
//! enabling it only reports (status without the block and the decisions log stay the same); the U1 cap feeds it.
//!
//! This file uses only existing entry points (settings.toml, `Supervisor::tick`, status.json, the U1 probe seam):
//! no guessed program names, so it needs no `mod api`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use common::*;
use mm_base::MmError;
use mm_super::user_yield::ProbeFacts;
use mm_super::{Options, Supervisor};
use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;

/// The top-level status.json keys of the base release (before `[capacity]`) for a machine without ready_work.
const BASE_STATUS_KEYS: [&str; 21] = [
    "alerts",
    "busy",
    "calls",
    "disk_gb",
    "facts",
    "heartbeat",
    "idle_minutes",
    "kind",
    "machine_id",
    "mode",
    "readings",
    "reasons",
    "red_since",
    "sampler",
    "schema_version",
    "slots",
    "slots_would",
    "state",
    "time",
    "user_yield",
    "waiting",
];

fn set_queue_busy(q: &FakeQueue, busy_count: usize, waiting_count: usize) {
    let busy: Vec<Value> = (0..busy_count)
        .map(|i| {
            json!({"slot": format!(".slot.{i}"), "mode": "S", "pid": null,
                   "label": format!("S job {i}"), "since": NOW - 60.0, "kind": null})
        })
        .collect();
    let tickets: Vec<Value> = (0..waiting_count)
        .map(|i| {
            json!({"name": format!("t{i}"), "mode": "S", "age_s": 60,
                   "label": format!("S waiting {i}"), "kind": null})
        })
        .collect();
    let mut r = q.read.lock().unwrap();
    r.insert("busy".into(), Value::Array(busy));
    r.insert("tickets".into(), Value::Array(tickets));
}

fn build_sup(f: &Fakes, clock: &Arc<Mutex<f64>>) -> Supervisor {
    build_sup_with(f, clock, json!({}))
}

/// [`build_sup`] with `profile_extra` over the test profile.
fn build_sup_with(f: &Fakes, clock: &Arc<Mutex<f64>>, profile_extra: Value) -> Supervisor {
    let tc = Arc::clone(clock);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(Box::new(move |now, ticks| {
            let mut d = calm_sample(now);
            d.insert("free_pct".into(), json!(80.0));
            d.insert("load1".into(), json!(2));
            d.insert("load5".into(), json!(2));
            Ok::<_, MmError>((d, ticks))
        })),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    Supervisor::new(profile(profile_extra), o, f.deps()).unwrap()
}

/// The status.json text and the decisions log after `ticks` ticks 30 s apart, in a fresh data folder.
fn run(
    settings: &[(&str, &str)],
    busy: usize,
    ticks: usize,
    probe: Option<ProbeFacts>,
) -> (String, String) {
    let d = TempData::new();
    d.settings(settings);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, busy, 1);
    let f = Fakes::new(Some(q));
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup(&f, &t);
    if let Some(p) = probe {
        s.seams.user_yield_probe = Some(Box::new(move || p.clone()));
    }
    for i in 0..ticks {
        if i > 0 {
            *t.lock().unwrap() += 30.0;
        }
        s.tick().unwrap();
    }
    (d.read(&["status.json"]), d.decisions())
}

const BASE: [(&str, &str); 4] = [
    ("slots.cores", "10"),
    ("slots.floor", "2"),
    ("slots.ceiling", "8"),
    ("schedule.ps_s", "10"),
];

fn with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let mut v = BASE.to_vec();
    v.extend_from_slice(extra);
    v
}

const CAPACITY_ON: [(&str, &str); 5] = [
    ("capacity.enabled", "true"),
    ("capacity.p_pairs", "[\"0,1\", \"2,3\"]"),
    ("capacity.e_pairs", "[\"4,5\"]"),
    ("capacity.tags", "[\"ext4\"]"),
    ("capacity.max_fsync_slots", "1"),
];

fn parse(text: &str) -> Value {
    mm_base::pyjson::loads(text).unwrap_or_else(|e| panic!("status.json not JSON ({e:?}): {text}"))
}

fn schema(name: &str) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas");
    mm_alerts::schema::load_from(&dir, name).unwrap()
}

/// status.json against the status schema, and its `capacity` block against the strict capacity schema.
fn status_problems(st: &Value) -> Vec<String> {
    let mut p = mm_alerts::schema::validate(st, &schema("status")).unwrap();
    p.extend(mm_alerts::schema::validate_strict(&st["capacity"], &schema("capacity")).unwrap());
    p
}

fn platform_tag() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match (os, std::env::consts::ARCH) {
        ("darwin", "aarch64") => "arm64",
        (_, a) => a,
    };
    format!("{os}-{arch}").to_lowercase()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

/// The one host entry of status.json's capacity block, after checking the block itself.
fn one_entry(st: &Value, want_host: &str) -> Value {
    let cap = st["capacity"]
        .as_object()
        .unwrap_or_else(|| panic!("status.json has no capacity object: {st}"));
    let mut keys: Vec<&str> = cap.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["hosts", "schema_version", "time"], "{st}");
    assert_eq!(cap["schema_version"], json!(1));
    assert_eq!(
        cap["time"].as_f64(),
        st["time"].as_f64(),
        "capacity.time = the status time"
    );
    let hosts = cap["hosts"].as_object().unwrap();
    let names: Vec<&str> = hosts.keys().map(String::as_str).collect();
    assert_eq!(names, [want_host], "one mm writes exactly one host entry");
    let e = hosts[want_host].clone();
    assert_eq!(e["host"], json!(want_host));
    e
}

// ------------------------------------------------------------------------------------------------ C2

#[test]
fn c2_disabled_status_json_byte_identical_and_no_capacity_key() {
    // A: no [capacity] section at all (the base). B: the section present but disabled, other keys set.
    let (a, a_log) = run(&BASE, 2, 4, None);
    let (b, b_log) = run(
        &with(&[
            ("capacity.enabled", "false"),
            ("capacity.host_name", "\"build-host-1\""),
            ("capacity.p_pairs", "[\"0,1\", \"2,3\"]"),
            ("capacity.e_pairs", "[\"4,5\"]"),
            ("capacity.tags", "[\"ext4\"]"),
            ("capacity.max_fsync_slots", "2"),
            ("capacity.per_slot_gb", "4"),
            ("capacity.ram_reserve_gb", "2"),
        ]),
        2,
        4,
        None,
    );
    assert!(!a.is_empty(), "status.json written");
    assert_eq!(
        a, b,
        "capacity disabled: status.json must be byte-identical"
    );
    assert_eq!(
        a_log, b_log,
        "capacity disabled: the decisions log must be identical"
    );
    let st = parse(&a);
    assert!(
        st.get("capacity").is_none(),
        "no capacity key when disabled: {st}"
    );
    let keys: Vec<&str> = st.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BASE_STATUS_KEYS, "the base key set, nothing new");
    assert!(
        !a.contains("capacity"),
        "the word capacity appears nowhere: {a}"
    );
}

// ------------------------------------------------------------------------------------------------ reporting only

#[test]
fn c2_enabled_only_adds_the_capacity_key_and_changes_no_decision() {
    let (a, a_log) = run(&BASE, 3, 6, None);
    let (b, b_log) = run(&with(&CAPACITY_ON), 3, 6, None);
    let sa = parse(&a);
    let mut sb = parse(&b);
    assert!(
        sb.get("capacity").is_some(),
        "enabled: capacity present: {b}"
    );
    let _ = sb.as_object_mut().unwrap().shift_remove("capacity");
    assert_eq!(
        sa, sb,
        "U2 only reports: status.json without the block is unchanged"
    );
    assert_eq!(a_log, b_log, "U2 only reports: no slot decision changes");
}

// ------------------------------------------------------------------------------------------------ C4, C7 end to end

#[test]
fn c4_c7_enabled_status_has_one_valid_entry_keyed_by_machine_id() {
    let (text, _) = run(&with(&CAPACITY_ON), 2, 2, None);
    let st = parse(&text);
    assert_eq!(
        status_problems(&st),
        Vec::<String>::new(),
        "status.json with capacity must pass the strict schema: {st}"
    );
    // host_name "" (default): the key is the record's machine_id
    let e = one_entry(&st, "test-machine");
    assert_eq!(
        e["user_yield"],
        json!("OFF"),
        "rule 11: user_yield disabled"
    );
    assert_eq!(e["user_session_active"], json!(false));
    assert_eq!(e["drain_eta_s"], Value::Null);
    assert_eq!(e["slots"]["configured_ceiling"], json!(8));
    assert_eq!(e["slots"]["busy"], st["busy"], "busy = status busy");
    assert_eq!(e["slots"]["busy"], json!(2));
    assert_ne!(
        st["state"],
        json!("RED"),
        "fixture expects a calm machine: {st}"
    );
    assert_eq!(e["paused"], json!(false));
    // slots now 8 (status slots), no cap, no RAM ceiling (per_slot_gb 0): 8 - 2 busy
    assert_eq!(st["slots"], json!(8));
    assert_eq!(e["slots"]["effective_ceiling"], json!(8));
    assert_eq!(e["available"], json!(6));
    assert_eq!(strs(&e["free_p_pairs"]), ["0,1", "2,3"]);
    assert_eq!(strs(&e["free_e_pairs"]), ["4,5"]);
    assert_eq!(e["max_fsync_slots"], json!(1));
    let tags = strs(&e["capabilities"]["tags"]);
    assert!(
        tags.contains(&"ext4".to_string()) && tags.contains(&platform_tag()),
        "{tags:?}"
    );
    let mut sorted = tags.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(tags, sorted, "tags sorted and unique");
    assert_eq!(e["ram"]["ram_ceiling"], Value::Null);
    // the machine memory comes from the host readers: a number or null, and mem_avail_mb only when known
    let gb = &e["ram"]["available_gb"];
    assert!(gb.is_number() || gb.is_null(), "{e}");
    assert_eq!(e.get("mem_avail_mb").is_some(), gb.is_number(), "{e}");
    assert_eq!(strs(&e["reasons"]), Vec::<String>::new());
}

#[test]
fn c7_host_name_setting_names_the_entry() {
    let (text, _) = run(
        &with(&[
            ("capacity.enabled", "true"),
            ("capacity.host_name", "\"build-host-1\""),
        ]),
        0,
        1,
        None,
    );
    let st = parse(&text);
    assert_eq!(st["machine_id"], json!("test-machine"));
    one_entry(&st, "build-host-1");
}

// ------------------------------------------------------------------------------------------------ U1 cap feeds rule 4

#[test]
fn c3_user_yield_cap_from_status_limits_the_entry() {
    // the fake host is darwin: an unlocked console user idle 10 s is USER_ACTIVE, cap = 8 - mac_yield_slots 2 = 6
    let probe = ProbeFacts {
        mac_idle_s: Some(10.0),
        mac_console_user: true,
        mac_locked: false,
        probe_ok: true,
        ..ProbeFacts::default()
    };
    let mut settings = with(&CAPACITY_ON);
    settings.push(("user_yield.enabled", "true"));
    settings.push(("user_yield.mac_yield_slots", "2"));
    let (text, _) = run(&settings, 4, 1, Some(probe));
    let st = parse(&text);
    assert_eq!(st["user_yield"]["state"], json!("USER_ACTIVE"), "{st}");
    assert_eq!(st["user_yield"]["cap"], json!(6));
    let e = one_entry(&st, "test-machine");
    assert_eq!(e["user_yield"], json!("USER_ACTIVE"));
    assert_eq!(e["user_session_active"], json!(true));
    assert_eq!(
        e["slots"]["effective_ceiling"],
        json!(6),
        "min(slots 8, cap 6)"
    );
    assert_eq!(e["available"], json!(2), "cap 6 - 4 busy");
    // n = 2 of 3: the person's state drops the P pair from the end first
    assert_eq!(strs(&e["free_p_pairs"]), ["0,1"]);
    assert_eq!(strs(&e["free_e_pairs"]), ["4,5"]);
    assert_eq!(strs(&e["reasons"]), ["user_yield USER_ACTIVE cap 6"]);
    assert_eq!(status_problems(&st), Vec::<String>::new());
}

// ------------------------------------------------------------------------------------------------ N7d bad host key

/// status.json, the decisions log and errors.log after `ticks` ticks 30 s apart, with machine_id `mid`.
fn run_with_mid(settings: &[(&str, &str)], mid: &str, ticks: usize) -> (String, String, String) {
    let d = TempData::new();
    d.settings(settings);
    let q = FakeQueue::new(&d.file(&["queue"]), 8);
    set_queue_busy(&q, 2, 1);
    let f = Fakes::new(Some(q));
    let t = Arc::new(Mutex::new(NOW));
    let mut s = build_sup_with(&f, &t, json!({"machine_id": mid}));
    for i in 0..ticks {
        if i > 0 {
            *t.lock().unwrap() += 30.0;
        }
        s.tick().unwrap();
    }
    (
        d.read(&["status.json"]),
        d.decisions(),
        d.read(&["state", "errors.log"]),
    )
}

#[test]
fn n7d_machine_id_outside_the_host_pattern_omits_capacity_and_logs_once() {
    // host_name "" (default) and a machine_id the host pattern refuses: no capacity key, the ticks go on
    let bad = "bad host!";
    let (on, on_log, on_err) = run_with_mid(&with(&CAPACITY_ON), bad, 3);
    let (off, off_log, off_err) = run_with_mid(&BASE, bad, 3);
    let st = parse(&on);
    assert_eq!(
        st["machine_id"],
        json!(bad),
        "fixture: the record keeps the machine_id"
    );
    assert!(
        st.get("capacity").is_none(),
        "no capacity key for a bad host key: {st}"
    );
    assert_eq!(
        st["time"].as_f64(),
        Some(NOW + 60.0),
        "the third tick wrote status.json"
    );
    assert_eq!(on, off, "the rest of status.json is as with capacity off");
    assert_eq!(on_log, off_log, "no slot decision changes");
    let lines: Vec<&str> = on_err.lines().filter(|l| l.contains("capacity")).collect();
    assert_eq!(
        lines.len(),
        1,
        "one errors.log line per start, not one per tick: {on_err:?}"
    );
    assert!(
        !off_err.contains("capacity"),
        "capacity off: no capacity line: {off_err:?}"
    );
}
