// SPDX-License-Identifier: Apache-2.0
//! U4 pure decision tests for `[user_yield]` probes v2 (contract 5.3, tests 5.5.2, 5.5.3, 5.5.4, 5.5.6): process
//! hits and manual flags give USER_ACTIVE with the normal cap; precedence UNKNOWN > USER_ACTIVE > monitor drain >
//! IDLE_FULL; screen sleep (only awake monitors drain; all asleep = sessions ignored); `last_active_epoch` set, kept,
//! repaired and null when disabled; `mm resources` copies it.
//!
//! Every name the U4 code adds is guessed in `mod api` below, in one block, so the lead can align the names in one
//! place.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;
const NOW_I: i64 = 1_800_000_000;
const KEY: &str = "last_active_epoch";

/// Single-site adapter for the U4 decision API.
mod api {
    use mm_base::MmError;
    use mm_decide::{MacIdleFacts, PyNum, Settings, UserYieldInput, user_yield_decide};
    use serde_json::{Map, Value};

    /// GUESS (alignment switch): whether `UserYieldInput.monitors` holds every connected monitor (true) or only the
    /// awake ones (false). `monitors_asleep` holds the connected monitors whose dpms says asleep in both cases.
    pub const MONITORS_INCLUDES_ASLEEP: bool = true; // ALIGNED (join): the real probe gives every connected monitor

    /// Normalized view of `user_yield_decide`'s output, plus `status_value()`.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Out {
        pub state: String,
        pub cap: Option<i64>,
        pub reasons: Vec<String>,
        pub drain_eta_s: Option<i64>,
        pub yield_state: Map<String, Value>,
        pub status: Value,
    }

    /// Input builder.
    #[derive(Debug, Clone)]
    pub struct Req {
        pub enabled: bool,
        pub platform: String,
        pub awake: Vec<String>,
        pub asleep: Vec<String>,
        pub persons: Vec<String>,
        pub mac_idle_s: Option<f64>,
        pub mac_console_user: bool,
        pub mac_locked: bool,
        pub procs_hit: Vec<String>,
        pub manual_hit: Vec<String>,
        pub probe_ok: bool,
        pub probe_error: Option<String>,
        pub busy: i64,
        pub ceiling: i64,
        pub prev: Option<Map<String, Value>>,
        pub now: f64,
    }

    impl Default for Req {
        fn default() -> Self {
            Self {
                enabled: true,
                platform: "linux".into(),
                awake: Vec::new(),
                asleep: Vec::new(),
                persons: Vec::new(),
                mac_idle_s: None,
                mac_console_user: false,
                mac_locked: false,
                procs_hit: Vec::new(),
                manual_hit: Vec::new(),
                probe_ok: true,
                probe_error: None,
                busy: 0,
                ceiling: 8,
                prev: None,
                now: super::NOW,
            }
        }
    }

    /// GUESS: `UserYieldInput` gains `procs_hit: Vec<String>`, `manual_hit: Vec<String>` and
    /// `monitors_asleep: Vec<String>` (contract 5.3 names them); `UserYieldDecision::status_value()` gains
    /// `last_active_epoch`, and `yield_state` (controller.json) keeps it under the same key.
    pub fn decide(req: &Req, s: &Settings) -> Result<Out, MmError> {
        let mac_idle = (req.platform == "darwin").then_some(MacIdleFacts {
            idle_s: req.mac_idle_s,
            console_user: req.mac_console_user,
            locked: req.mac_locked,
        });
        let mut monitors = req.awake.clone();
        if MONITORS_INCLUDES_ASLEEP {
            monitors.extend(req.asleep.iter().cloned());
            monitors.sort();
        }
        let inp = UserYieldInput {
            enabled: req.enabled,
            platform: req.platform.clone(),
            monitors,
            monitors_asleep: req.asleep.clone(),
            persons: req.persons.clone(),
            procs_hit: req.procs_hit.clone(),
            manual_hit: req.manual_hit.clone(),
            mac_idle,
            probe_ok: req.probe_ok,
            probe_error: req.probe_error.clone(),
            busy: req.busy,
            ceiling: req.ceiling,
            prev: req.prev.clone(),
            now: req.now,
            // U5b (contract 7.3) adds `remote_persons`; empty here (these U4 cases have no remote session)
            ..UserYieldInput::default()
        };
        let out = user_yield_decide(&inp, s)?;
        let status = out.status_value();
        Ok(Out {
            state: out.state.as_str().to_string(),
            cap: out.cap,
            reasons: out.reasons,
            drain_eta_s: out.drain_eta_s,
            yield_state: out.yield_state,
            status,
        })
    }

    /// Existing: the controller.json `user_yield` validator (an invalid entry is repaired and named).
    pub fn state_valid(v: &Value, now: f64) -> bool {
        mm_decide::user_yield_state_valid(v, PyNum::Float(now))
    }

    /// Existing: the status object when `user_yield.enabled` is false.
    pub fn off_status() -> Value {
        mm_decide::user_yield_off_status()
    }
}

/// Settings where the Linux USER_ACTIVE cap (`active_slots` 0 -> ceiling 8 - drain_pairs 2 = 6) and the macOS cap
/// (8 - mac_yield_slots 2 = 6) agree, so a process / manual hit on macOS gives 6 whichever rule the code uses.
fn settings_with(over: &[(&str, Value)]) -> mm_decide::Settings {
    let mut flat = mm_base::settings::resolve(&mm_base::settings::defaults());
    flat.insert("slots.cores".into(), json!(10));
    flat.insert("slots.floor".into(), json!(1));
    flat.insert("slots.ceiling".into(), json!(8));
    flat.insert("user_yield.enabled".into(), json!(true));
    flat.insert("user_yield.drain_pairs".into(), json!(2));
    flat.insert("user_yield.active_slots".into(), json!(0));
    flat.insert("user_yield.mac_yield_slots".into(), json!(2));
    for (k, v) in over {
        flat.insert((*k).into(), v.clone());
    }
    mm_decide::Settings::from_flat(flat).unwrap()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

/// An absolute flag path in the temp folder (only a string here; the decision does not touch the file).
fn flag_path(name: &str) -> String {
    std::env::temp_dir()
        .join("mm-u4-flags")
        .join(name)
        .to_str()
        .unwrap()
        .to_string()
}

fn prev_with(state: &str, last_active: Value) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("state".into(), json!(state));
    m.insert("since".into(), json!(NOW - 600.0));
    m.insert("drain_since".into(), Value::Null);
    m.insert("restore_to".into(), Value::Null);
    m.insert("last_ramp_at".into(), Value::Null);
    m.insert("unknown_ticks".into(), json!(0));
    m.insert(KEY.into(), last_active);
    m
}

fn has_reason(out: &api::Out, want: &str) -> bool {
    out.reasons.iter().any(|r| r == want)
}

// ------------------------------------------------------------------------------------------------ 5.3 process / manual

#[test]
fn u4_d1_process_hit_is_user_active_with_the_normal_cap_on_linux_and_macos() {
    let st = settings_with(&[]);

    // Linux, active_slots 0: cap = max(1, ceiling - drain_pairs) = 6
    let out = api::decide(
        &api::Req {
            procs_hit: s(&["steam"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(out.state, "USER_ACTIVE", "{out:?}");
    assert_eq!(out.cap, Some(6));
    assert!(
        has_reason(&out, "process steam"),
        "reason `process <name>`: {:?}",
        out.reasons
    );

    // Linux, active_slots 3: cap = 3 (the active_slots rule)
    let st3 = settings_with(&[("user_yield.active_slots", json!(3))]);
    let out = api::decide(
        &api::Req {
            procs_hit: s(&["gamescope"]),
            ..Default::default()
        },
        &st3,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(3)),
        "{out:?}"
    );
    assert!(has_reason(&out, "process gamescope"), "{:?}", out.reasons);

    // two hits: one reason each
    let out = api::decide(
        &api::Req {
            procs_hit: s(&["gamescope", "steam"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert!(
        has_reason(&out, "process steam") && has_reason(&out, "process gamescope"),
        "{:?}",
        out.reasons
    );

    // macOS with the console away: a process hit still gives USER_ACTIVE (cap 6 with these settings)
    let out = api::decide(
        &api::Req {
            platform: "darwin".into(),
            mac_idle_s: Some(900.0),
            mac_console_user: false,
            procs_hit: s(&["steam"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(6)),
        "{out:?}"
    );
    assert!(has_reason(&out, "process steam"), "{:?}", out.reasons);

    // no hit: unchanged (IDLE_FULL)
    let out = api::decide(&api::Req::default(), &st).unwrap();
    assert_eq!((out.state.as_str(), out.cap), ("IDLE_FULL", None));
}

#[test]
fn u4_d2_manual_flag_is_user_active_with_the_normal_cap_on_linux_and_macos() {
    let st = settings_with(&[]);
    let flag = flag_path("away-off");

    let out = api::decide(
        &api::Req {
            manual_hit: vec![flag.clone()],
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(6)),
        "{out:?}"
    );
    assert!(
        has_reason(&out, &format!("manual flag {flag}")),
        "reason `manual flag <path>`: {:?}",
        out.reasons
    );

    let st3 = settings_with(&[("user_yield.active_slots", json!(3))]);
    let out = api::decide(
        &api::Req {
            manual_hit: vec![flag.clone()],
            ..Default::default()
        },
        &st3,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(3)),
        "{out:?}"
    );

    let out = api::decide(
        &api::Req {
            platform: "darwin".into(),
            mac_idle_s: Some(10.0),
            mac_console_user: true,
            mac_locked: true, // locked console: away
            manual_hit: vec![flag.clone()],
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(6)),
        "{out:?}"
    );
    assert!(
        has_reason(&out, &format!("manual flag {flag}")),
        "{:?}",
        out.reasons
    );
}

#[test]
fn u4_d3_person_reason_text_is_unchanged() {
    let st = settings_with(&[]);
    let out = api::decide(
        &api::Req {
            persons: s(&["alice"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(out.state, "USER_ACTIVE");
    assert_eq!(
        out.reasons,
        vec!["1 active session(s)"],
        "existing person reasons unchanged"
    );
}

// ------------------------------------------------------------------------------------------------ 5.3 precedence

#[test]
fn u4_d4_precedence_unknown_then_user_active_then_drain_then_idle() {
    let st = settings_with(&[("user_yield.active_slots", json!(3))]);
    let flag = flag_path("busy");

    // probe failure beats every hit
    let out = api::decide(
        &api::Req {
            probe_ok: false,
            probe_error: Some("procs: process list not available".into()),
            procs_hit: s(&["steam"]),
            manual_hit: vec![flag.clone()],
            persons: s(&["alice"]),
            awake: s(&["card0-HDMI-A-1"]),
            busy: 8,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(out.state, "UNKNOWN", "{out:?}");
    assert_eq!(out.cap, Some(3), "UNKNOWN keeps the USER_ACTIVE cap");

    // a process hit or a manual flag beats the monitor drain (cap 3, not the drain target 6)
    for (procs, manual) in [(s(&["steam"]), vec![]), (vec![], vec![flag.clone()])] {
        for busy in [8, 2] {
            let out = api::decide(
                &api::Req {
                    procs_hit: procs.clone(),
                    manual_hit: manual.clone(),
                    awake: s(&["card0-HDMI-A-1"]),
                    busy,
                    ..Default::default()
                },
                &st,
            )
            .unwrap();
            assert_eq!(
                (out.state.as_str(), out.cap),
                ("USER_ACTIVE", Some(3)),
                "hit beats monitor drain (busy {busy}): {out:?}"
            );
        }
    }

    // the monitor drain beats IDLE_FULL
    let out = api::decide(
        &api::Req {
            awake: s(&["card0-HDMI-A-1"]),
            busy: 8,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("MONITOR_DRAINING", Some(6)),
        "{out:?}"
    );
}

// ------------------------------------------------------------------------------------------------ 5.2.2 screen sleep

#[test]
fn u4_d5_all_monitors_asleep_ignores_sessions_and_does_not_drain() {
    let st = settings_with(&[]);
    let asleep = s(&["card0-DP-1", "card0-HDMI-A-1"]);

    // all asleep + an active unlocked session = IDLE_FULL (headless)
    let out = api::decide(
        &api::Req {
            asleep: asleep.clone(),
            persons: s(&["alice"]),
            busy: 8,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("IDLE_FULL", None),
        "sessions ignored when every monitor sleeps: {out:?}"
    );

    // all asleep, no person, busy above the target: no drain
    for busy in [8, 2] {
        let out = api::decide(
            &api::Req {
                asleep: asleep.clone(),
                busy,
                ..Default::default()
            },
            &st,
        )
        .unwrap();
        assert_eq!(
            (out.state.as_str(), out.cap),
            ("IDLE_FULL", None),
            "asleep monitors never drain: {out:?}"
        );
    }

    // all asleep + a process hit / a manual flag = USER_ACTIVE (they still count)
    let out = api::decide(
        &api::Req {
            asleep: asleep.clone(),
            persons: s(&["alice"]),
            procs_hit: s(&["steam"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(6)),
        "{out:?}"
    );
    assert!(has_reason(&out, "process steam"), "{:?}", out.reasons);
    let flag = flag_path("on");
    let out = api::decide(
        &api::Req {
            asleep,
            manual_hit: vec![flag],
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(6)),
        "{out:?}"
    );
}

#[test]
fn u4_d6_mixed_monitors_drain_on_the_awake_ones_and_sessions_still_count() {
    let st = settings_with(&[]);
    let base = api::Req {
        awake: s(&["card0-HDMI-A-1"]),
        asleep: s(&["card0-DP-1"]),
        ..Default::default()
    };

    let out = api::decide(
        &api::Req {
            busy: 8,
            ..base.clone()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("MONITOR_DRAINING", Some(6)),
        "{out:?}"
    );
    assert!(
        !out.reasons.iter().any(|r| r.contains("2 monitor")),
        "only the awake monitor counts for the drain: {:?}",
        out.reasons
    );
    let out = api::decide(
        &api::Req {
            busy: 2,
            ..base.clone()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("MONITOR_READY", Some(6)),
        "{out:?}"
    );

    // not every monitor sleeps: a session counts as before
    let out = api::decide(
        &api::Req {
            persons: s(&["alice"]),
            busy: 8,
            ..base
        },
        &st,
    )
    .unwrap();
    assert_eq!(out.state, "USER_ACTIVE", "{out:?}");
}

#[test]
fn u4_d7_no_monitor_at_all_sessions_count_remote_desktop() {
    let st = settings_with(&[]);
    let out = api::decide(
        &api::Req {
            persons: s(&["alice"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(
        (out.state.as_str(), out.cap),
        ("USER_ACTIVE", Some(6)),
        "{out:?}"
    );
    // and an awake monitor with a session is USER_ACTIVE as in U1
    let out = api::decide(
        &api::Req {
            awake: s(&["card0-HDMI-A-1"]),
            persons: s(&["alice"]),
            busy: 8,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(out.state, "USER_ACTIVE", "{out:?}");
}

// ------------------------------------------------------------------------------------------------ 5.3 last_active_epoch

fn assert_epoch(out: &api::Out, want: i64, label: &str) {
    let ys = out
        .yield_state
        .get(KEY)
        .unwrap_or_else(|| panic!("{label}: controller user_yield has no {KEY}: {out:?}"));
    assert!(
        ys.is_i64() || ys.is_u64(),
        "{label}: {KEY} must be an integer, got {ys}"
    );
    assert_eq!(ys.as_i64(), Some(want), "{label}: controller {KEY}");
    assert_eq!(
        out.status.get(KEY),
        Some(&json!(want)),
        "{label}: status {KEY}: {}",
        out.status
    );
}

fn assert_epoch_null(out: &api::Out, label: &str) {
    assert!(
        out.status.as_object().unwrap().contains_key(KEY),
        "{label}: the status object always has {KEY}: {}",
        out.status
    );
    assert_eq!(
        out.status[KEY],
        Value::Null,
        "{label}: status {KEY} must be null: {}",
        out.status
    );
    assert!(
        out.yield_state.get(KEY).is_none_or(Value::is_null),
        "{label}: controller {KEY} must be null: {:?}",
        out.yield_state
    );
}

#[test]
fn u4_d8_last_active_epoch_set_on_user_active_for_each_reason_kind_and_on_unknown() {
    let st = settings_with(&[]);
    let old = prev_with("IDLE_FULL", json!(NOW_I - 5000));
    let cases: Vec<(&str, api::Req)> = vec![
        (
            "person",
            api::Req {
                persons: s(&["alice"]),
                ..Default::default()
            },
        ),
        (
            "process",
            api::Req {
                procs_hit: s(&["steam"]),
                ..Default::default()
            },
        ),
        (
            "manual flag",
            api::Req {
                manual_hit: vec![flag_path("f")],
                ..Default::default()
            },
        ),
        (
            "macos console",
            api::Req {
                platform: "darwin".into(),
                mac_idle_s: Some(10.0),
                mac_console_user: true,
                ..Default::default()
            },
        ),
        (
            "unknown",
            api::Req {
                probe_ok: false,
                probe_error: Some("loginctl: exit 1".into()),
                ..Default::default()
            },
        ),
    ];
    for (label, req) in cases {
        // never active before
        let out = api::decide(&req, &st).unwrap();
        assert!(
            out.state == "USER_ACTIVE" || out.state == "UNKNOWN",
            "{label}: {out:?}"
        );
        assert_epoch(&out, NOW_I, label);
        // an older stored value is moved to this tick
        let out = api::decide(
            &api::Req {
                prev: Some(old.clone()),
                ..req.clone()
            },
            &st,
        )
        .unwrap();
        assert_epoch(&out, NOW_I, &format!("{label} (after an older value)"));
    }

    // a fractional tick time still stores integer seconds (the second of that tick)
    let out = api::decide(
        &api::Req {
            persons: s(&["alice"]),
            now: NOW + 0.75,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    let v = &out.status[KEY];
    assert!(v.is_i64() || v.is_u64(), "integer seconds, got {v}");
    let n = v.as_i64().unwrap();
    assert!(n == NOW_I || n == NOW_I + 1, "the second of the tick: {n}");
}

#[test]
fn u4_d9_last_active_epoch_kept_through_idle_full_and_monitor_states_and_null_if_never() {
    let st = settings_with(&[]);
    let t0 = NOW_I - 900;
    let prev = prev_with("USER_ACTIVE", json!(t0));

    let idle = api::decide(
        &api::Req {
            prev: Some(prev.clone()),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(idle.state, "IDLE_FULL");
    assert_epoch(&idle, t0, "IDLE_FULL keeps it");

    let drain = api::decide(
        &api::Req {
            prev: Some(prev.clone()),
            awake: s(&["card0-HDMI-A-1"]),
            busy: 8,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(drain.state, "MONITOR_DRAINING");
    assert_epoch(&drain, t0, "MONITOR_DRAINING keeps it");

    let ready = api::decide(
        &api::Req {
            prev: Some(prev.clone()),
            awake: s(&["card0-HDMI-A-1"]),
            busy: 2,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(ready.state, "MONITOR_READY");
    assert_epoch(&ready, t0, "MONITOR_READY keeps it");

    // all monitors asleep with a session (headless IDLE_FULL) keeps it and does not set it
    let headless = api::decide(
        &api::Req {
            prev: Some(prev.clone()),
            asleep: s(&["card0-HDMI-A-1"]),
            persons: s(&["alice"]),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(headless.state, "IDLE_FULL");
    assert_epoch(&headless, t0, "headless IDLE_FULL keeps it");

    // the kept value goes on to the next tick (fed back as prev)
    let next = api::decide(
        &api::Req {
            prev: Some(idle.yield_state.clone()),
            now: NOW + 60.0,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_epoch(&next, t0, "kept across ticks");

    // never active: null (the key is there)
    let never = api::decide(&api::Req::default(), &st).unwrap();
    assert_epoch_null(&never, "never active");
    let never_drain = api::decide(
        &api::Req {
            awake: s(&["card0-HDMI-A-1"]),
            busy: 8,
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_epoch_null(&never_drain, "never active, MONITOR_DRAINING");
}

#[test]
fn u4_d10_last_active_epoch_null_when_disabled() {
    let st = settings_with(&[("user_yield.enabled", json!(false))]);
    let out = api::decide(
        &api::Req {
            enabled: false,
            persons: s(&["alice"]),
            procs_hit: s(&["steam"]),
            prev: Some(prev_with("USER_ACTIVE", json!(NOW_I - 60))),
            ..Default::default()
        },
        &st,
    )
    .unwrap();
    assert_eq!(out.state, "OFF");
    assert!(
        out.status.as_object().unwrap().contains_key(KEY),
        "{}",
        out.status
    );
    assert_eq!(
        out.status[KEY],
        Value::Null,
        "disabled: null: {}",
        out.status
    );

    // the fixed OFF object: the U1 keys plus the one new null key, nothing else
    assert_eq!(
        api::off_status(),
        json!({"state": "OFF", "cap": null, "reasons": [], "drain_eta_s": null, "since": null, KEY: null})
    );
}

#[test]
fn u4_d11_invalid_stored_last_active_epoch_repaired_to_null() {
    let st = settings_with(&[]);
    let bad: [Value; 6] = [
        json!("1800000000"),
        json!(-5),
        json!(1.5),
        json!(true),
        json!({}),
        json!([NOW_I]),
    ];
    for b in bad {
        // an IDLE_FULL tick does not set it: the bad value must not be carried on
        let out = api::decide(
            &api::Req {
                prev: Some(prev_with("USER_ACTIVE", b.clone())),
                ..Default::default()
            },
            &st,
        )
        .unwrap();
        assert_eq!(out.state, "IDLE_FULL");
        assert_epoch_null(&out, &format!("stored {b}"));
        // an active tick replaces it with this tick's time
        let out = api::decide(
            &api::Req {
                prev: Some(prev_with("IDLE_FULL", b.clone())),
                persons: s(&["alice"]),
                ..Default::default()
            },
            &st,
        )
        .unwrap();
        assert_epoch(&out, NOW_I, &format!("stored {b}, then active"));
    }
}

#[test]
fn u4_d12_validator_names_an_invalid_last_active_epoch_like_other_controller_state() {
    // contract 5.3: "an invalid stored value is repaired to null like other controller state" (U1: the invalid
    // `user_yield` entry is repaired and named in the `slot controller state invalid: ...` problem text)
    for b in [
        json!("x"),
        json!(-5),
        json!(1.5),
        json!(true),
        json!({}),
        json!([1]),
    ] {
        let entry = json!({"state": "IDLE_FULL", KEY: b});
        assert!(
            !api::state_valid(&entry, NOW),
            "{KEY}={b} must make the entry invalid"
        );
    }
    for good in [json!(NOW_I - 100), Value::Null] {
        let entry = json!({"state": "IDLE_FULL", KEY: good});
        assert!(api::state_valid(&entry, NOW), "{KEY}={good} is valid");
    }
    // an entry without the key (written before U4) stays valid
    assert!(api::state_valid(&json!({"state": "IDLE_FULL"}), NOW));
}

// ------------------------------------------------------------------------------------------------ mm resources

fn machine_row(uy: Value, s: &mm_decide::Settings) -> Map<String, Value> {
    let st = json!({
        "state": "GREEN",
        "time": NOW,
        "slots": 4,
        "busy": 2,
        "waiting": 0,
        "calls": 2,
        "user_yield": uy
    });
    let rec = mm_decide::machine_resource(&st, &json!("test-machine"), NOW, s).unwrap();
    mm_decide::resource_row(&Value::Object(rec), NOW, s).unwrap()
}

#[test]
fn u4_d13_resource_row_copies_last_active_epoch_and_nulls_a_bad_value() {
    let st = settings_with(&[]);
    let base = json!({
        "state": "IDLE_FULL",
        "cap": null,
        "reasons": [],
        "drain_eta_s": null,
        "since": NOW - 30.0,
        KEY: NOW_I - 120
    });
    let row = machine_row(base.clone(), &st);
    assert_eq!(
        row.get("user_yield"),
        Some(&base),
        "the machine row shows the same user_yield object: {row:?}"
    );

    let mut null_v = base.clone();
    null_v[KEY] = Value::Null;
    let row = machine_row(null_v.clone(), &st);
    assert_eq!(row.get("user_yield"), Some(&null_v), "{row:?}");

    for b in [json!("x"), json!(-5), json!(1.5), json!(true)] {
        let mut v = base.clone();
        v[KEY] = b.clone();
        let row = machine_row(v, &st);
        let uy = row
            .get("user_yield")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{row:?}"));
        assert_eq!(
            uy.get(KEY),
            Some(&Value::Null),
            "a bad {KEY} {b} becomes null: {uy:?}"
        );
        assert_eq!(
            uy.get("state"),
            Some(&json!("IDLE_FULL")),
            "the rest of the object stays"
        );
    }
}
