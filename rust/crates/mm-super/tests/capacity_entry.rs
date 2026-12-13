// SPDX-License-Identifier: Apache-2.0
//! U2 capacity host entry: the pure function's rules 2.4.1-11 as a case table (C3), the strict status schema for
//! each case and its refusals (C4), the platform tag (C6), and the host key without a host_name (C7).
//!
//! The pure function lives in mm-decide; this file sits in mm-super because it also needs the schema checker
//! (mm-alerts). Every program name the tests call is in `mod api` below, in one block.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::float_cmp
)]

use std::path::Path;

use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;

/// Single-site adapter for the open U2 signatures in `mm-decide`.
mod api {
    use mm_base::MmError;
    use mm_decide::{CapacityInput, Settings, capacity_entry};
    use serde_json::{Map, Value};

    /// What the supervisor gathers for one host entry (contract 2.4), in test words.
    #[derive(Debug, Clone)]
    pub struct Req {
        /// the status record's machine_id (the host key when capacity.host_name is "")
        pub machine_id: String,
        /// the status record's time
        pub time: f64,
        /// the machine state word (GREEN, STEADY, AMBER, RED, UNKNOWN)
        pub machine_state: String,
        /// None = no queue part in the status record (rule 2)
        pub queue: Option<Queue>,
        /// status `user_yield.state` (OFF when user_yield is disabled)
        pub yield_state: String,
        /// status `user_yield.cap`
        pub yield_cap: Option<i64>,
        /// status `user_yield.drain_eta_s`
        pub drain_eta_s: Option<i64>,
        /// machine memory in MB (None = unknown)
        pub mem_total_mb: Option<f64>,
        /// status `readings.free_pct` (None = unknown)
        pub free_pct: Option<f64>,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct Queue {
        /// status `slots` (the queue's slot count; None = null)
        pub slots: Option<i64>,
        /// status `busy` (the number of busy entries)
        pub busy: i64,
    }

    impl Default for Req {
        fn default() -> Self {
            Self {
                machine_id: "test-machine".into(),
                time: super::NOW,
                machine_state: "GREEN".into(),
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 0,
                }),
                yield_state: "OFF".into(),
                yield_cap: None,
                drain_eta_s: None,
                mem_total_mb: Some(65536.0),
                free_pct: Some(50.0),
            }
        }
    }

    /// `mm_decide::capacity_entry`: the host entry (the value under `capacity.hosts.<host>`). The platform tag comes
    /// from the build target inside the function (rule 9); `slots.ceiling` and `capacity.*` come from `s`.
    pub fn entry(req: &Req, s: &Settings) -> Result<Map<String, Value>, MmError> {
        let inp = CapacityInput {
            machine_id: req.machine_id.clone(),
            time: req.time,
            machine_state: req.machine_state.clone(),
            queue_present: req.queue.is_some(),
            slots_now: req.queue.and_then(|q| q.slots),
            busy: req.queue.map_or(0, |q| q.busy),
            yield_state: req.yield_state.clone(),
            yield_cap: req.yield_cap,
            drain_eta_s: req.drain_eta_s,
            mem_total_mb: req.mem_total_mb,
            free_pct: req.free_pct,
        };
        capacity_entry(&inp, s)
    }
}

use api::{Queue, Req};

// ------------------------------------------------------------------------------------------------ helpers

const P4: [&str; 4] = ["0,1", "2,3", "4,5", "6,7"];
const E2: [&str; 2] = ["8,9", "10,11"];

/// Defaults, slots.ceiling 10, floor 2, capacity enabled with 4 P pairs and 2 E pairs, then `over`.
fn settings_with(over: &[(&str, Value)]) -> mm_decide::Settings {
    let mut flat = mm_base::settings::resolve(&mm_base::settings::defaults());
    flat.insert("slots.cores".into(), json!(12));
    flat.insert("slots.floor".into(), json!(2));
    flat.insert("slots.ceiling".into(), json!(10));
    flat.insert("capacity.enabled".into(), json!(true));
    flat.insert("capacity.host_name".into(), json!(""));
    flat.insert("capacity.p_pairs".into(), json!(P4));
    flat.insert("capacity.e_pairs".into(), json!(E2));
    flat.insert("capacity.max_fsync_slots".into(), json!(1));
    flat.insert("capacity.tags".into(), json!([]));
    flat.insert("capacity.per_slot_gb".into(), json!(0));
    flat.insert("capacity.ram_reserve_gb".into(), json!(4));
    for (k, v) in over {
        flat.insert((*k).into(), v.clone());
    }
    mm_decide::Settings::from_flat(flat).unwrap()
}

fn entry(req: &Req, s: &mm_decide::Settings) -> Map<String, Value> {
    api::entry(req, s).unwrap_or_else(|e| panic!("capacity_entry failed for {req:?}: {e:?}"))
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not a list: {v}"))
        .iter()
        .map(|x| {
            x.as_str()
                .unwrap_or_else(|| panic!("not a str: {x}"))
                .to_string()
        })
        .collect()
}

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an int: {v}"))
}

/// The tag rule 9 names for the build target.
fn expected_platform_tag() -> String {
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

/// Key order (2.3), types, and the bounds every entry keeps.
fn check_shape(e: &Map<String, Value>, with_mem: bool) {
    let mut want = vec![
        "host",
        "user_yield",
        "user_session_active",
        "drain_eta_s",
        "paused",
        "available",
        "free_p_pairs",
        "free_e_pairs",
        "max_fsync_slots",
        "capabilities",
        "slots",
        "ram",
    ];
    if with_mem {
        want.push("mem_avail_mb");
    }
    want.push("reasons");
    let got: Vec<&str> = e.keys().map(String::as_str).collect();
    assert_eq!(got, want, "entry keys and order: {e:?}");
    let slots: Vec<&str> = e["slots"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        slots,
        [
            "configured_ceiling",
            "effective_ceiling",
            "busy",
            "available"
        ]
    );
    let ram: Vec<&str> = e["ram"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(ram, ["available_gb", "per_slot_gb", "ram_ceiling"]);
    let caps: Vec<&str> = e["capabilities"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(caps, ["tags"]);
    assert!(e["user_session_active"].is_boolean() && e["paused"].is_boolean());
    assert!(int(&e["available"]) >= 0, "available >= 0: {e:?}");
    assert!(int(&e["max_fsync_slots"]) >= 0);
    assert!(int(&e["slots"]["busy"]) >= 0);
    let reasons = strs(&e["reasons"]);
    assert!(reasons.len() <= 8, "at most 8 reasons: {reasons:?}");
    assert!(reasons.iter().all(|r| r.chars().count() <= 200));
    // pairs offered: never more than available, max_fsync never more than the pairs offered
    let n = strs(&e["free_p_pairs"]).len() + strs(&e["free_e_pairs"]).len();
    assert!(n as i64 <= int(&e["available"]), "{e:?}");
    assert!(int(&e["max_fsync_slots"]) <= n as i64, "{e:?}");
}

fn approx(v: &Value, want: f64) {
    let got = v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"));
    assert!((got - want).abs() < 1e-9, "got {got}, want {want}");
}

// ------------------------------------------------------------------------------------------------ C3 cases

/// One row of the C3 table: name, settings over the base, request, and the record checks.
struct Case {
    name: &'static str,
    over: Vec<(&'static str, Value)>,
    req: Req,
}

/// The C3 case table (also used by C4: each entry must pass the strict schema).
fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "idle_all_pairs",
            over: vec![],
            req: Req {
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 2,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "idle_small_available_e_first",
            over: vec![],
            req: Req {
                yield_state: "IDLE_FULL".into(),
                queue: Some(Queue {
                    slots: Some(5),
                    busy: 0,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "user_active_cap_p_first",
            over: vec![("capacity.max_fsync_slots", json!(4))],
            req: Req {
                yield_state: "USER_ACTIVE".into(),
                yield_cap: Some(4),
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 1,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "ram_ceiling_smallest",
            over: vec![
                ("capacity.per_slot_gb", json!(8)),
                ("capacity.ram_reserve_gb", json!(4)),
            ],
            req: Req {
                yield_state: "IDLE_FULL".into(),
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 2,
                }),
                mem_total_mb: Some(65536.0),
                free_pct: Some(50.0),
                ..Req::default()
            },
        },
        Case {
            name: "red_paused",
            over: vec![],
            req: Req {
                machine_state: "RED".into(),
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 2,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "missing_queue",
            over: vec![],
            req: Req {
                queue: None,
                ..Req::default()
            },
        },
        Case {
            name: "busy_above_ceiling",
            over: vec![],
            req: Req {
                queue: Some(Queue {
                    slots: Some(4),
                    busy: 6,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "memory_unknown",
            over: vec![("capacity.per_slot_gb", json!(8))],
            req: Req {
                mem_total_mb: None,
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 3,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "monitor_draining",
            over: vec![],
            req: Req {
                yield_state: "MONITOR_DRAINING".into(),
                yield_cap: Some(6),
                drain_eta_s: Some(120),
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 2,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "slots_unknown",
            over: vec![],
            req: Req {
                queue: Some(Queue {
                    slots: None,
                    busy: 1,
                }),
                ..Req::default()
            },
        },
        Case {
            name: "unknown_probe",
            over: vec![],
            req: Req {
                yield_state: "UNKNOWN".into(),
                yield_cap: Some(4),
                queue: Some(Queue {
                    slots: Some(10),
                    busy: 0,
                }),
                ..Req::default()
            },
        },
    ]
}

fn case(name: &str) -> (Map<String, Value>, Case) {
    let c = cases().into_iter().find(|c| c.name == name).unwrap();
    let s = settings_with(&c.over);
    (entry(&c.req, &s), c)
}

#[test]
fn c3_idle_host_offers_all_pairs() {
    let (e, _) = case("idle_all_pairs");
    check_shape(&e, true);
    assert_eq!(e["host"], json!("test-machine"));
    assert_eq!(e["user_yield"], json!("OFF"));
    assert_eq!(
        e["user_session_active"],
        json!(false),
        "rule 11: OFF is no session"
    );
    assert_eq!(e["drain_eta_s"], Value::Null);
    assert_eq!(e["paused"], json!(false));
    assert_eq!(int(&e["available"]), 8, "10 - 2 busy");
    assert_eq!(
        strs(&e["free_p_pairs"]),
        P4,
        "pairs copied exactly, in order"
    );
    assert_eq!(strs(&e["free_e_pairs"]), E2);
    assert_eq!(int(&e["max_fsync_slots"]), 1, "min(setting 1, n 6)");
    assert_eq!(int(&e["slots"]["configured_ceiling"]), 10);
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 10);
    assert_eq!(int(&e["slots"]["busy"]), 2);
    assert_eq!(int(&e["slots"]["available"]), 8);
    approx(&e["ram"]["available_gb"], 32.0); // 65536 MB x 50 % / 1024
    approx(&e["ram"]["per_slot_gb"], 0.0);
    assert_eq!(
        e["ram"]["ram_ceiling"],
        Value::Null,
        "per_slot_gb 0 = no RAM ceiling"
    );
    assert_eq!(int(&e["mem_avail_mb"]), 32768);
    assert_eq!(
        strs(&e["reasons"]),
        Vec::<String>::new(),
        "nothing limits: no reason"
    );
}

#[test]
fn c3_idle_small_available_drops_e_pairs_first() {
    let (e, _) = case("idle_small_available_e_first");
    check_shape(&e, true);
    assert_eq!(e["user_yield"], json!("IDLE_FULL"));
    assert_eq!(e["user_session_active"], json!(false));
    assert_eq!(int(&e["available"]), 5);
    // n = 5: drop E from the end first (10,11), keep the fast cores for work
    assert_eq!(strs(&e["free_p_pairs"]), P4);
    assert_eq!(strs(&e["free_e_pairs"]), ["8,9"]);
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 5);
    assert_eq!(strs(&e["reasons"]), ["slots now 5"]);

    // n = 3: both E pairs go, then P from the end
    let s = settings_with(&[]);
    let e3 = entry(
        &Req {
            yield_state: "IDLE_FULL".into(),
            queue: Some(Queue {
                slots: Some(3),
                busy: 0,
            }),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(strs(&e3["free_p_pairs"]), ["0,1", "2,3", "4,5"]);
    assert_eq!(strs(&e3["free_e_pairs"]), Vec::<String>::new());
}

#[test]
fn c3_user_active_cap_drops_p_pairs_first() {
    let (e, _) = case("user_active_cap_p_first");
    check_shape(&e, true);
    assert_eq!(e["user_yield"], json!("USER_ACTIVE"));
    assert_eq!(e["user_session_active"], json!(true));
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 4, "the U1 cap");
    assert_eq!(int(&e["available"]), 3, "cap 4 - 1 busy");
    // n = 3: drop P from the end first (6,7 4,5 2,3), leave the fast cores to the person
    assert_eq!(strs(&e["free_p_pairs"]), ["0,1"]);
    assert_eq!(strs(&e["free_e_pairs"]), E2);
    assert_eq!(int(&e["max_fsync_slots"]), 3, "min(setting 4, n 3)");
    assert_eq!(strs(&e["reasons"]), ["user_yield USER_ACTIVE cap 4"]);

    // n = 5 of 6: only one P pair goes
    let s = settings_with(&[]);
    let e5 = entry(
        &Req {
            yield_state: "USER_ACTIVE".into(),
            yield_cap: Some(5),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(strs(&e5["free_p_pairs"]), ["0,1", "2,3", "4,5"]);
    assert_eq!(strs(&e5["free_e_pairs"]), E2);

    // n = 1: every P pair goes, then E from the end
    let e1 = entry(
        &Req {
            yield_state: "USER_ACTIVE".into(),
            yield_cap: Some(1),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(strs(&e1["free_p_pairs"]), Vec::<String>::new());
    assert_eq!(strs(&e1["free_e_pairs"]), ["8,9"]);
}

#[test]
fn c3_monitor_and_unknown_states_drop_p_first_and_session_flag() {
    let (d, _) = case("monitor_draining");
    check_shape(&d, true);
    assert_eq!(d["user_yield"], json!("MONITOR_DRAINING"));
    assert_eq!(
        d["user_session_active"],
        json!(false),
        "only USER_ACTIVE or UNKNOWN"
    );
    assert_eq!(int(&d["drain_eta_s"]), 120);
    assert_eq!(int(&d["available"]), 4, "cap 6 - 2 busy");
    assert_eq!(strs(&d["free_p_pairs"]), ["0,1", "2,3"]);
    assert_eq!(strs(&d["free_e_pairs"]), E2);

    let (u, _) = case("unknown_probe");
    check_shape(&u, true);
    assert_eq!(u["user_yield"], json!("UNKNOWN"));
    assert_eq!(
        u["user_session_active"],
        json!(true),
        "UNKNOWN fails toward the person"
    );
    assert_eq!(int(&u["available"]), 4);
    // n = 4 of 6: the last two P pairs go
    assert_eq!(strs(&u["free_p_pairs"]), ["0,1", "2,3"]);
    assert_eq!(strs(&u["free_e_pairs"]), E2);
    assert_eq!(strs(&u["reasons"]), ["user_yield UNKNOWN cap 4"]);

    let s = settings_with(&[]);
    let r = entry(
        &Req {
            yield_state: "MONITOR_READY".into(),
            yield_cap: Some(8),
            queue: Some(Queue {
                slots: Some(10),
                busy: 5,
            }),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(r["user_session_active"], json!(false));
    assert_eq!(r["drain_eta_s"], Value::Null);
    // n = 3: P first even when ready
    assert_eq!(strs(&r["free_p_pairs"]), ["0,1"]);
    assert_eq!(strs(&r["free_e_pairs"]), E2);
}

#[test]
fn c3_ram_ceiling_smallest_limit() {
    let (e, _) = case("ram_ceiling_smallest");
    check_shape(&e, true);
    approx(&e["ram"]["available_gb"], 32.0);
    approx(&e["ram"]["per_slot_gb"], 8.0);
    // busy 2 + floor((32 - 4) / 8) = 2 + 3
    assert_eq!(int(&e["ram"]["ram_ceiling"]), 5);
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 5);
    assert_eq!(int(&e["available"]), 3);
    let reasons = strs(&e["reasons"]);
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert!(
        reasons[0].starts_with("ram ceiling 5 (available 32") && reasons[0].ends_with(" GB)"),
        "{reasons:?}"
    );

    // less memory than the reserve: max(0, ...) keeps ram_ceiling at busy, never below it
    let s = settings_with(&[
        ("capacity.per_slot_gb", json!(2)),
        ("capacity.ram_reserve_gb", json!(4)),
    ]);
    let low = entry(
        &Req {
            mem_total_mb: Some(4096.0),
            free_pct: Some(50.0), // 2.0 GB < 4 GB reserve
            queue: Some(Queue {
                slots: Some(10),
                busy: 1,
            }),
            ..Req::default()
        },
        &s,
    );
    approx(&low["ram"]["available_gb"], 2.0);
    assert_eq!(
        int(&low["ram"]["ram_ceiling"]),
        1,
        "busy 1 + max(0, floor(-1))"
    );
    assert_eq!(int(&low["available"]), 0);
    assert_eq!(int(&low["mem_avail_mb"]), 2048);
}

#[test]
fn c3_available_gb_rounded_to_one_decimal() {
    let s = settings_with(&[]);
    let e = entry(
        &Req {
            mem_total_mb: Some(10000.0),
            free_pct: Some(33.0), // 3300 MB = 3.2226... GB
            ..Req::default()
        },
        &s,
    );
    approx(&e["ram"]["available_gb"], 3.2);
    // mem_avail_mb = floor(total_mb x free_pct / 100) from the unrounded value: 3300, not 3276 (3.2 x 1024)
    assert_eq!(int(&e["mem_avail_mb"]), 3300);
}

#[test]
fn c3_ram_ceiling_uses_the_unrounded_available_gb() {
    // 4055 MB free = 3.9599... GB: shown as 4.0, but the ceiling is busy + floor(3.96 / 1) = busy + 3, not busy + 4
    let s = settings_with(&[
        ("capacity.per_slot_gb", json!(1)),
        ("capacity.ram_reserve_gb", json!(0)),
    ]);
    let e = entry(
        &Req {
            mem_total_mb: Some(4055.0),
            free_pct: Some(100.0),
            queue: Some(Queue {
                slots: Some(10),
                busy: 2,
            }),
            ..Req::default()
        },
        &s,
    );
    check_shape(&e, true);
    approx(&e["ram"]["available_gb"], 4.0);
    assert_eq!(int(&e["mem_avail_mb"]), 4055);
    assert_eq!(
        int(&e["ram"]["ram_ceiling"]),
        5,
        "busy 2 + floor(3.96) = 5, not 2 + floor(4.0) = 6"
    );
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 5);
    assert_eq!(int(&e["available"]), 3);
    assert_eq!(strs(&e["reasons"]), ["ram ceiling 5 (available 4.0 GB)"]);
}

#[test]
fn c3_red_pauses_with_available_zero() {
    let (e, _) = case("red_paused");
    check_shape(&e, true);
    assert_eq!(e["paused"], json!(true));
    assert_eq!(int(&e["available"]), 0, "rule 6: paused -> 0");
    assert_eq!(strs(&e["free_p_pairs"]), Vec::<String>::new());
    assert_eq!(strs(&e["free_e_pairs"]), Vec::<String>::new());
    assert_eq!(int(&e["max_fsync_slots"]), 0, "min(setting, n 0)");
    assert_eq!(
        int(&e["slots"]["effective_ceiling"]),
        10,
        "rule 4 has no RED term"
    );
    assert_eq!(int(&e["slots"]["busy"]), 2);
    assert_eq!(strs(&e["reasons"]), ["machine state RED"]);

    // AMBER is no pause
    let s = settings_with(&[]);
    let a = entry(
        &Req {
            machine_state: "AMBER".into(),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(a["paused"], json!(false));
    assert_eq!(int(&a["available"]), 10);
}

#[test]
fn c3_missing_queue_pauses_with_reason() {
    let (e, _) = case("missing_queue");
    check_shape(&e, true);
    assert_eq!(e["paused"], json!(true));
    assert_eq!(int(&e["available"]), 0);
    assert_eq!(strs(&e["free_p_pairs"]), Vec::<String>::new());
    assert_eq!(strs(&e["free_e_pairs"]), Vec::<String>::new());
    assert_eq!(int(&e["max_fsync_slots"]), 0);
    assert_eq!(int(&e["slots"]["configured_ceiling"]), 10);
    assert_eq!(
        e["slots"]["effective_ceiling"],
        Value::Null,
        "no slots, cap or RAM ceiling"
    );
    assert_eq!(int(&e["slots"]["busy"]), 0);
    assert_eq!(int(&e["slots"]["available"]), 0);
    assert_eq!(strs(&e["reasons"]), ["no queue record"]);
}

#[test]
fn c3_busy_above_ceiling_gives_zero_not_negative() {
    let (e, _) = case("busy_above_ceiling");
    check_shape(&e, true);
    assert_eq!(e["paused"], json!(false));
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 4);
    assert_eq!(int(&e["slots"]["busy"]), 6);
    assert_eq!(int(&e["available"]), 0, "max(0, 4 - 6)");
    assert_eq!(int(&e["slots"]["available"]), 0);
    assert_eq!(strs(&e["free_p_pairs"]), Vec::<String>::new());
    assert_eq!(strs(&e["free_e_pairs"]), Vec::<String>::new());
    assert_eq!(int(&e["max_fsync_slots"]), 0);
    assert_eq!(strs(&e["reasons"]), ["slots now 4"]);
}

#[test]
fn c3_memory_unknown_gives_ram_nulls_and_no_mem_avail_mb() {
    let (e, _) = case("memory_unknown");
    check_shape(&e, false);
    assert!(!e.contains_key("mem_avail_mb"), "omitted when unknown");
    assert_eq!(e["ram"]["available_gb"], Value::Null);
    approx(&e["ram"]["per_slot_gb"], 8.0);
    assert_eq!(e["ram"]["ram_ceiling"], Value::Null);
    assert_eq!(int(&e["slots"]["effective_ceiling"]), 10);
    assert_eq!(int(&e["available"]), 7);

    // free_pct unknown: the same
    let s = settings_with(&[("capacity.per_slot_gb", json!(8))]);
    let f = entry(
        &Req {
            free_pct: None,
            ..Req::default()
        },
        &s,
    );
    check_shape(&f, false);
    assert_eq!(f["ram"]["available_gb"], Value::Null);
    assert_eq!(f["ram"]["ram_ceiling"], Value::Null);
}

/// Paused with nothing offered: available 0 (also in slots), no pairs, no fsync slot.
fn check_paused_empty(e: &Map<String, Value>, what: &str) {
    assert_eq!(e["paused"], json!(true), "{what}: paused: {e:?}");
    assert_eq!(int(&e["available"]), 0, "{what}: available 0");
    assert_eq!(
        int(&e["slots"]["available"]),
        0,
        "{what}: slots.available 0"
    );
    assert_eq!(
        strs(&e["free_p_pairs"]),
        Vec::<String>::new(),
        "{what}: no P pairs"
    );
    assert_eq!(
        strs(&e["free_e_pairs"]),
        Vec::<String>::new(),
        "{what}: no E pairs"
    );
    assert_eq!(int(&e["max_fsync_slots"]), 0, "{what}: no fsync slot");
}

#[test]
fn c3_queue_present_but_slots_null_is_paused_slots_unknown() {
    // queue record present, its slot count null: fail closed (paused, available 0, reason `slots unknown`)
    let (e, _) = case("slots_unknown");
    check_shape(&e, true);
    check_paused_empty(&e, "slots null");
    assert_eq!(
        e["slots"]["effective_ceiling"],
        Value::Null,
        "no slots, cap or RAM ceiling"
    );
    assert_eq!(int(&e["slots"]["busy"]), 1);
    assert_eq!(strs(&e["reasons"]), ["slots unknown"]);

    // slots null and a U1 cap that alone would leave room: still paused with nothing offered
    let s = settings_with(&[]);
    let c = entry(
        &Req {
            queue: Some(Queue {
                slots: None,
                busy: 1,
            }),
            yield_state: "USER_ACTIVE".into(),
            yield_cap: Some(3),
            ..Req::default()
        },
        &s,
    );
    check_shape(&c, true);
    check_paused_empty(&c, "slots null with a cap");
    let reasons = strs(&c["reasons"]);
    assert!(reasons.iter().any(|r| r == "slots unknown"), "{reasons:?}");
    assert!(
        reasons.iter().any(|r| r == "user_yield USER_ACTIVE cap 3"),
        "{reasons:?}"
    );

    // a missing queue record keeps its own reason (no `slots unknown`)
    let (m, _) = case("missing_queue");
    assert!(
        !strs(&m["reasons"]).iter().any(|r| r == "slots unknown"),
        "{m:?}"
    );
}

#[test]
fn c3_ram_ceiling_null_when_the_quotient_is_above_1024() {
    // a tiny per_slot_gb: floor((32 - 0) / 1e-300) is far above 1024, so no RAM ceiling (no saturation)
    let s = settings_with(&[
        ("capacity.per_slot_gb", json!(1e-300)),
        ("capacity.ram_reserve_gb", json!(0)),
    ]);
    let e = entry(&Req::default(), &s);
    check_shape(&e, true);
    approx(&e["ram"]["available_gb"], 32.0);
    assert_eq!(e["ram"]["ram_ceiling"], Value::Null, "{e:?}");
    assert_eq!(
        int(&e["slots"]["effective_ceiling"]),
        10,
        "the RAM term drops out"
    );
    assert_eq!(int(&e["available"]), 10);
    assert!(
        !strs(&e["reasons"])
            .iter()
            .any(|r| r.starts_with("ram ceiling")),
        "{e:?}"
    );

    // just above 1024: 32 / 0.03 = 1066.6 -> null
    let s = settings_with(&[
        ("capacity.per_slot_gb", json!(0.03)),
        ("capacity.ram_reserve_gb", json!(0)),
    ]);
    let e = entry(&Req::default(), &s);
    assert_eq!(e["ram"]["ram_ceiling"], Value::Null, "{e:?}");

    // exactly 1024 (32 / 0.03125, exact in binary): still a number
    let s = settings_with(&[
        ("capacity.per_slot_gb", json!(0.03125)),
        ("capacity.ram_reserve_gb", json!(0)),
    ]);
    let e = entry(&Req::default(), &s);
    assert_eq!(int(&e["ram"]["ram_ceiling"]), 1024, "{e:?}");
}

#[test]
fn c3_reasons_follow_the_rule_order() {
    // cap 4 (UNKNOWN), RAM ceiling 5, slots now 8, and RED: every reason present keeps the 2.4.10 order
    let s = settings_with(&[
        ("capacity.per_slot_gb", json!(4)),
        ("capacity.ram_reserve_gb", json!(4)),
    ]);
    let e = entry(
        &Req {
            machine_state: "RED".into(),
            yield_state: "UNKNOWN".into(),
            yield_cap: Some(4),
            mem_total_mb: Some(49152.0),
            free_pct: Some(50.0), // 24 GB: ram_ceiling = 0 + floor(20 / 4) = 5
            queue: Some(Queue {
                slots: Some(8),
                busy: 0,
            }),
            ..Req::default()
        },
        &s,
    );
    let reasons = strs(&e["reasons"]);
    let order = [
        "user_yield ",
        "ram ceiling ",
        "machine state RED",
        "slots now ",
        "no queue record",
    ];
    let idx: Vec<usize> = reasons
        .iter()
        .map(|r| {
            order
                .iter()
                .position(|p| r.starts_with(p))
                .unwrap_or_else(|| panic!("unknown reason {r:?}"))
        })
        .collect();
    assert!(idx.windows(2).all(|w| w[0] < w[1]), "order: {reasons:?}");
    assert_eq!(
        reasons.first().map(String::as_str),
        Some("user_yield UNKNOWN cap 4")
    );
    assert!(
        reasons.iter().any(|r| r == "machine state RED"),
        "{reasons:?}"
    );
}

#[test]
fn c3_settings_values_are_used_as_set() {
    // max_fsync_slots 0 offers no fsync slot; per_slot_gb shown as set
    let s = settings_with(&[
        ("capacity.max_fsync_slots", json!(0)),
        ("capacity.per_slot_gb", json!(1.5)),
    ]);
    let e = entry(&Req::default(), &s);
    assert_eq!(int(&e["max_fsync_slots"]), 0);
    approx(&e["ram"]["per_slot_gb"], 1.5);

    // no pairs configured: nothing offered, available unchanged
    let s = settings_with(&[
        ("capacity.p_pairs", json!([])),
        ("capacity.e_pairs", json!([])),
    ]);
    let e = entry(&Req::default(), &s);
    assert_eq!(int(&e["available"]), 10);
    assert_eq!(strs(&e["free_p_pairs"]), Vec::<String>::new());
    assert_eq!(strs(&e["free_e_pairs"]), Vec::<String>::new());
    assert_eq!(int(&e["max_fsync_slots"]), 0, "min(1, n 0)");
}

// ------------------------------------------------------------------------------------------------ C6, C7

#[test]
fn c6_platform_tag_present_and_tags_sorted_unique() {
    let tag = expected_platform_tag();
    let s = settings_with(&[("capacity.tags", json!(["zfs", "ext4", "ext4", tag.clone()]))]);
    let e = entry(&Req::default(), &s);
    let tags = strs(&e["capabilities"]["tags"]);
    let mut want = vec!["ext4".to_string(), "zfs".to_string(), tag.clone()];
    want.sort();
    assert_eq!(tags, want, "sorted, unique, platform tag {tag} included");

    // with no configured tags the platform tag is the only one
    let s = settings_with(&[]);
    let e = entry(&Req::default(), &s);
    assert_eq!(strs(&e["capabilities"]["tags"]), [tag]);
}

#[test]
fn c7_host_key_is_machine_id_without_host_name() {
    let s = settings_with(&[("capacity.host_name", json!(""))]);
    let e = entry(
        &Req {
            machine_id: "rack-07".into(),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(e["host"], json!("rack-07"));

    let s = settings_with(&[("capacity.host_name", json!("build-host-1"))]);
    let e = entry(
        &Req {
            machine_id: "rack-07".into(),
            ..Req::default()
        },
        &s,
    );
    assert_eq!(e["host"], json!("build-host-1"), "host_name wins when set");
}

// ------------------------------------------------------------------------------------------------ C4 schema

type Mutation = Box<dyn Fn(&mut Value)>;

fn schema(name: &str) -> Value {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas");
    mm_alerts::schema::load_from(&dir, name).unwrap()
}

/// A minimal valid machine status record carrying one capacity block.
fn record(host: &str, entry: &Map<String, Value>) -> Value {
    let mut hosts = Map::new();
    hosts.insert(host.to_string(), Value::Object(entry.clone()));
    json!({
        "kind": "machine",
        "time": NOW,
        "state": "GREEN",
        "machine_id": "test-machine",
        "schema_version": 1,
        "capacity": {"schema_version": 1, "time": NOW, "hosts": Value::Object(hosts)}
    })
}

/// The record against the status schema (whose `capacity` stays a free object: pool records share it), and its
/// `capacity` block against the strict capacity schema (schemas/capacity.schema.json).
fn problems(v: &Value) -> Vec<String> {
    let mut p = mm_alerts::schema::validate(v, &schema("status")).unwrap();
    p.extend(mm_alerts::schema::validate_strict(&v["capacity"], &schema("capacity")).unwrap());
    p
}

#[test]
fn c4_every_case_validates_against_the_strict_schema() {
    for c in cases() {
        let s = settings_with(&c.over);
        let e = entry(&c.req, &s);
        let host = e["host"].as_str().unwrap().to_string();
        assert_eq!(
            problems(&record(&host, &e)),
            Vec::<String>::new(),
            "case {} must validate: {e:?}",
            c.name
        );
    }
}

#[test]
fn c4_schema_refuses_extra_keys_a_second_host_and_bad_values() {
    let (good, _) = case("idle_all_pairs");
    assert_eq!(
        problems(&record("test-machine", &good)),
        Vec::<String>::new()
    );

    let mutate = |f: &dyn Fn(&mut Value)| -> Vec<String> {
        let mut r = record("test-machine", &good);
        f(&mut r);
        problems(&r)
    };
    let refused: Vec<(&str, Mutation)> = vec![
        (
            "extra key in the host entry",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["extra"] = json!(1);
            }),
        ),
        (
            "extra key in the capacity block",
            Box::new(|r: &mut Value| r["capacity"]["extra"] = json!(1)),
        ),
        (
            "extra key in slots",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["slots"]["extra"] = json!(1)
            }),
        ),
        (
            "extra key in ram",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["ram"]["extra"] = json!(1)
            }),
        ),
        (
            "extra key in capabilities",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["capabilities"]["extra"] = json!([]);
            }),
        ),
        (
            "a second host",
            Box::new(|r: &mut Value| {
                let first = r["capacity"]["hosts"]["test-machine"].clone();
                let mut second = first;
                second["host"] = json!("build-host-2");
                r["capacity"]["hosts"]["build-host-2"] = second;
            }),
        ),
        (
            "no host",
            Box::new(|r: &mut Value| r["capacity"]["hosts"] = json!({})),
        ),
        (
            "a host key outside the host_name pattern",
            Box::new(|r: &mut Value| {
                let e = r["capacity"]["hosts"]["test-machine"].clone();
                r["capacity"]["hosts"] = json!({"bad host!": e});
            }),
        ),
        (
            "schema_version 2",
            Box::new(|r: &mut Value| r["capacity"]["schema_version"] = json!(2)),
        ),
        (
            "negative available",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["available"] = json!(-1)
            }),
        ),
        (
            "an unknown user_yield word",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["user_yield"] = json!("BUSY")
            }),
        ),
        (
            "a missing required key (reasons)",
            Box::new(|r: &mut Value| {
                let _ = r["capacity"]["hosts"]["test-machine"]
                    .as_object_mut()
                    .unwrap()
                    .shift_remove("reasons");
            }),
        ),
        (
            "a missing required key (slots)",
            Box::new(|r: &mut Value| {
                let _ = r["capacity"]["hosts"]["test-machine"]
                    .as_object_mut()
                    .unwrap()
                    .shift_remove("slots");
            }),
        ),
        (
            "paused as a string",
            Box::new(|r: &mut Value| {
                r["capacity"]["hosts"]["test-machine"]["paused"] = json!("no")
            }),
        ),
    ];
    for (what, f) in &refused {
        assert!(
            !mutate(f.as_ref()).is_empty(),
            "the capacity schema must refuse {what}"
        );
    }

    // mem_avail_mb is not required
    let ok = mutate(&|r: &mut Value| {
        let _ = r["capacity"]["hosts"]["test-machine"]
            .as_object_mut()
            .unwrap()
            .shift_remove("mem_avail_mb");
    });
    assert_eq!(ok, Vec::<String>::new(), "mem_avail_mb may be omitted");
}

/// The capacity block of a valid entry with `f` applied to its one host entry.
fn block_with(f: &dyn Fn(&mut Value)) -> Value {
    let (good, _) = case("idle_all_pairs");
    let mut r = record("test-machine", &good);
    f(&mut r["capacity"]["hosts"]["test-machine"]);
    r["capacity"].clone()
}

fn pairs(n: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| json!(format!("{},{}", 2 * i, 2 * i + 1)))
            .collect(),
    )
}

/// `n` reasons of `len` characters each (for n <= 10).
fn reason_list(n: usize, len: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| json!(format!("{i}{}", "r".repeat(len - 1))))
            .collect(),
    )
}

fn tags(n: usize) -> Value {
    Value::Array((0..n).map(|i| json!(format!("t{i:02}"))).collect())
}

#[test]
fn c4_strict_schema_refuses_lists_and_texts_over_their_bounds() {
    let cap = schema("capacity");
    let strict = |b: &Value| mm_alerts::schema::validate_strict(b, &cap).unwrap();
    let plain = |b: &Value| mm_alerts::schema::validate(b, &cap).unwrap();

    // at the bounds: 8 reasons, a 200-character reason, 64 pairs of each kind, 17 tags
    let at = block_with(&|e: &mut Value| {
        e["reasons"] = reason_list(8, 200);
        e["free_p_pairs"] = pairs(64);
        e["free_e_pairs"] = pairs(64);
        e["capabilities"]["tags"] = tags(17);
    });
    assert_eq!(
        strict(&at),
        Vec::<String>::new(),
        "the bounds themselves pass"
    );

    // one over each bound: refused by validate_strict, ignored by plain validate
    let over: Vec<(&str, Mutation)> = vec![
        (
            "9 reasons",
            Box::new(|e: &mut Value| e["reasons"] = reason_list(9, 10)),
        ),
        (
            "a 201-character reason",
            Box::new(|e: &mut Value| e["reasons"] = reason_list(1, 201)),
        ),
        (
            "65 P pairs",
            Box::new(|e: &mut Value| e["free_p_pairs"] = pairs(65)),
        ),
        (
            "65 E pairs",
            Box::new(|e: &mut Value| e["free_e_pairs"] = pairs(65)),
        ),
        (
            "18 tags",
            Box::new(|e: &mut Value| e["capabilities"]["tags"] = tags(18)),
        ),
    ];
    for (what, f) in &over {
        let b = block_with(f.as_ref());
        assert!(!strict(&b).is_empty(), "validate_strict must refuse {what}");
        assert_eq!(
            plain(&b),
            Vec::<String>::new(),
            "plain validate ignores maxItems/maxLength ({what})"
        );
    }

    // plain validate on other schemas keeps ignoring both keywords (the profile and storage schemas carry them)
    let list = json!({"type": "array", "maxItems": 1});
    let text = json!({"type": "string", "maxLength": 1});
    assert_eq!(
        mm_alerts::schema::validate(&json!([1, 2]), &list).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        mm_alerts::schema::validate(&json!("ab"), &text).unwrap(),
        Vec::<String>::new()
    );
    assert!(
        !mm_alerts::schema::validate_strict(&json!([1, 2]), &list)
            .unwrap()
            .is_empty()
    );
    assert!(
        !mm_alerts::schema::validate_strict(&json!("ab"), &text)
            .unwrap()
            .is_empty()
    );
}
