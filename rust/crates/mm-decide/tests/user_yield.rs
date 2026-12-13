// SPDX-License-Identifier: Apache-2.0
//! U1 pure decision tests for `[user_yield]` in `mm-decide` (T1, T5, T6, T7), and the N-B ramp hold P-tests
//! (contract 2.6).
//!
//! Signature assumptions not fixed verbatim in the specification are isolated in `mod api` below, in one block.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use serde_json::{Value, json};

const NOW: f64 = 1_800_000_000.0;

/// Single-site adapter for every open Rust signature in `mm-decide`.
mod api {
    use mm_base::MmError;
    use mm_decide::{
        MacIdleFacts, Settings, SlotInput, SlotOutcome, UserYieldInput, slot_decide_value,
        user_yield_decide,
    };
    use serde_json::{Map, Value};

    /// The controller's `user_yield` key of the last RED/AMBER step down (N-B), as a public constant.
    pub use mm_decide::USER_YIELD_DOWN_HOLD_KEY as DOWN_HOLD_KEY;

    /// Normalized view of `user_yield_decide`'s output.
    #[derive(Debug, Clone, PartialEq)]
    pub struct DecideOut {
        pub state: String,
        pub cap: Option<i64>,
        pub reasons: Vec<String>,
        pub drain_eta_s: Option<i64>,
        pub yield_state: Map<String, Value>,
    }

    /// Input builder for `user_yield_decide`.
    #[derive(Debug, Clone)]
    pub struct YieldReq {
        pub enabled: bool,
        pub platform: String,
        pub monitors: Vec<String>,
        pub persons: Vec<String>,
        pub mac_idle_s: Option<f64>,
        pub mac_console_user: bool,
        pub mac_locked: bool,
        pub probe_ok: bool,
        pub probe_error: Option<String>,
        pub busy: i64,
        pub ceiling: i64,
        pub prev: Option<Map<String, Value>>,
        pub now: f64,
    }

    impl Default for YieldReq {
        fn default() -> Self {
            Self {
                enabled: true,
                platform: "linux".into(),
                monitors: Vec::new(),
                persons: Vec::new(),
                mac_idle_s: None,
                mac_console_user: false,
                mac_locked: false,
                probe_ok: true,
                probe_error: None,
                busy: 0,
                ceiling: 8,
                prev: None,
                now: super::NOW,
            }
        }
    }

    /// Calls `mm_decide::user_yield_decide`.
    pub fn decide_yield(req: &YieldReq, s: &Settings) -> Result<DecideOut, MmError> {
        let mac_idle = if req.platform == "darwin" {
            Some(MacIdleFacts {
                idle_s: req.mac_idle_s,
                console_user: req.mac_console_user,
                locked: req.mac_locked,
            })
        } else {
            None
        };
        let inp = UserYieldInput {
            enabled: req.enabled,
            platform: req.platform.clone(),
            monitors: req.monitors.clone(),
            persons: req.persons.clone(),
            mac_idle,
            probe_ok: req.probe_ok,
            probe_error: req.probe_error.clone(),
            busy: req.busy,
            ceiling: req.ceiling,
            prev: req.prev.clone(),
            now: req.now,
            ..UserYieldInput::default()
        };
        let out = user_yield_decide(&inp, s)?;
        Ok(DecideOut {
            state: out.state.as_str().to_string(),
            cap: out.cap,
            reasons: out.reasons,
            drain_eta_s: out.drain_eta_s,
            yield_state: out.yield_state,
        })
    }

    /// Constructs `SlotInput` with the `yield_cap` and `yield_why` fields.
    #[allow(clippy::too_many_arguments)]
    pub fn slot_input(
        now: f64,
        mac_state: &str,
        reasons: &[&str],
        slots: i64,
        busy: f64,
        waiting: f64,
        override_: Option<Value>,
        free_pct: Option<f64>,
        yield_cap: Option<i64>,
        yield_why: Option<&str>,
    ) -> SlotInput {
        SlotInput {
            now,
            mac_state: mac_state.into(),
            reasons: reasons.iter().map(|r| (*r).into()).collect(),
            slots,
            busy,
            waiting,
            wx_waiting: false,
            override_,
            events: Vec::new(),
            free_pct,
            yield_cap,
            yield_why: yield_why.map(str::to_string),
        }
    }

    pub fn slot_decide(
        state: Option<&Value>,
        inp: &SlotInput,
        s: &Settings,
    ) -> Result<SlotOutcome, MmError> {
        slot_decide_value(state, inp, s)
    }
}

fn settings_with(over: &[(&str, Value)]) -> mm_decide::Settings {
    let mut flat = mm_base::settings::resolve(&mm_base::settings::defaults());
    flat.insert("slots.cores".into(), json!(10));
    flat.insert("slots.floor".into(), json!(3));
    flat.insert("slots.ceiling".into(), json!(8));
    flat.insert("slots.green_free_pct".into(), json!(50));
    flat.insert("slots.raise_green_minutes".into(), json!(5));
    for (k, v) in over {
        flat.insert((*k).into(), v.clone());
    }
    mm_decide::Settings::from_flat(flat).unwrap()
}

fn calm_state(now: f64) -> Value {
    json!({
        "last_change": now - 3600.0,
        "green_since": now - 3600.0,
        "demand_since": now - 3600.0
    })
}

// ------------------------------------------------------------------------------------------------ T1

#[test]
fn t1_defaults_slot_decisions_byte_identical_without_yield() {
    let s = settings_with(&[("slots.ceiling", json!(10))]);
    let calm = calm_state(NOW);

    // 1) RED goes to floor
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "RED",
            &["free 20% < 35%"],
            8,
            8.0,
            2.0,
            None,
            Some(20.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r.decision.slots, Some(3));
    assert_eq!(r.decision.why.as_deref(), Some("RED: free 20% < 35%"));
    assert_eq!(r.held, None);
    assert_eq!(r.problem, None);
    assert!(!r.decision.state.contains_key("user_yield"));

    // 2) AMBER steps down 1
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "AMBER",
            &["free 45% < 50%"],
            8,
            8.0,
            2.0,
            None,
            Some(45.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r.decision.slots, Some(7));
    assert_eq!(r.decision.why.as_deref(), Some("AMBER: free 45% < 50%"));

    // 3) GREEN with demand & margin raises by 1
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(NOW, "GREEN", &[], 6, 6.0, 3.0, None, Some(80.0), None, None),
        &s,
    )
    .unwrap();
    assert_eq!(r.decision.slots, Some(7));
    assert_eq!(
        r.decision.why.as_deref(),
        Some("GREEN 60 min, 3 waiting, all 6 slots busy")
    );

    // 4) STEADY makes no change
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "STEADY",
            &[],
            6,
            6.0,
            3.0,
            None,
            Some(60.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r.decision.slots, None);
    assert_eq!(r.decision.why, None);

    // 5) Active pin applies normally
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "GREEN",
            &[],
            6,
            6.0,
            0.0,
            Some(json!({"slots": 9, "until": NOW + 600.0, "reason": "bench"})),
            Some(80.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r.decision.slots, Some(9));
    assert_eq!(r.decision.why.as_deref(), Some("pin: bench"));

    // 6) Above ceiling without pin drops to ceiling at once
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "STEADY",
            &[],
            12,
            12.0,
            0.0,
            None,
            Some(70.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r.decision.slots, Some(10));
    assert_eq!(
        r.decision.why.as_deref(),
        Some("above ceiling: 12 > ceiling 10")
    );
}

// ------------------------------------------------------------------------------------------------ T5

#[test]
fn t5_decide_table_all_rows() {
    // Row 1: OFF when enabled = false (even if monitors/persons/probe_ok=false)
    {
        let s = settings_with(&[("user_yield.enabled", json!(false))]);
        let out = api::decide_yield(
            &api::YieldReq {
                enabled: false,
                monitors: vec!["card0-HDMI-A-1".into()],
                persons: vec!["alice".into()],
                probe_ok: false,
                busy: 8,
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "OFF");
        assert_eq!(out.cap, None);
        assert_eq!(out.drain_eta_s, None);
    }

    // Row 2a: USER_ACTIVE on Linux with explicit active_slots > 0
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.active_slots", json!(3)),
            ("user_yield.drain_pairs", json!(2)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                monitors: vec!["card0-HDMI-A-1".into()],
                persons: vec!["alice".into()],
                busy: 8,
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "USER_ACTIVE");
        assert_eq!(out.cap, Some(3));
        assert_eq!(out.drain_eta_s, None);
        assert!(!out.reasons.is_empty());
    }

    // Row 2b: USER_ACTIVE on Linux with active_slots == 0 -> max(1, ceiling - drain_pairs)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.active_slots", json!(0)),
            ("user_yield.drain_pairs", json!(2)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                persons: vec!["alice".into()],
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "USER_ACTIVE");
        assert_eq!(out.cap, Some(6));
        assert_eq!(out.drain_eta_s, None);
    }

    // Row 2c: USER_ACTIVE on macOS -> max(1, ceiling - mac_yield_slots)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.mac_yield_slots", json!(2)),
            ("user_yield.mac_idle_s", json!(300)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "darwin".into(),
                mac_idle_s: Some(10.0),
                mac_console_user: true,
                mac_locked: false,
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "USER_ACTIVE");
        assert_eq!(out.cap, Some(6));
        assert_eq!(out.drain_eta_s, None);
    }

    // Row 3: MONITOR_DRAINING on Linux (no person, monitor connected, drain_pairs > 0, busy > target)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.drain_pairs", json!(2)),
            ("user_yield.drain_eta_default_s", json!(180)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                monitors: vec!["card0-DP-1".into()],
                persons: vec![],
                busy: 7,
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "MONITOR_DRAINING");
        assert_eq!(out.cap, Some(6));
        assert_eq!(out.drain_eta_s, Some(180));
    }

    // Row 4: MONITOR_READY on Linux (no person, monitor connected, drain_pairs > 0, busy <= target)
    for busy in [6, 2, 0] {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.drain_pairs", json!(2)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                monitors: vec!["card0-DP-1".into()],
                persons: vec![],
                busy,
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "MONITOR_READY", "busy={busy}");
        assert_eq!(out.cap, Some(6), "busy={busy}");
        assert_eq!(out.drain_eta_s, None, "busy={busy}");
    }

    // Row 5a: UNKNOWN on Linux -> USER_ACTIVE cap (fail toward the person)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.active_slots", json!(2)),
            ("user_yield.drain_pairs", json!(2)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                probe_ok: false,
                probe_error: Some("loginctl: exit 1".into()),
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "UNKNOWN");
        assert_eq!(out.cap, Some(2));
        assert_eq!(out.drain_eta_s, None);
    }

    // Row 5b: UNKNOWN on Linux with active_slots == 0 -> max(1, ceiling - drain_pairs)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.active_slots", json!(0)),
            ("user_yield.drain_pairs", json!(3)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                probe_ok: false,
                probe_error: Some("loginctl: timeout".into()),
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "UNKNOWN");
        assert_eq!(out.cap, Some(5));
        assert_eq!(out.drain_eta_s, None);
    }

    // Row 5c: UNKNOWN on macOS -> max(1, ceiling - mac_yield_slots)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.mac_yield_slots", json!(3)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "darwin".into(),
                probe_ok: false,
                probe_error: Some("ioreg: bad plist".into()),
                ceiling: 8,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "UNKNOWN");
        assert_eq!(out.cap, Some(5));
        assert_eq!(out.drain_eta_s, None);
    }

    // Row 6: IDLE_FULL (Linux idle; Linux monitor with drain_pairs = 0; macOS locked/idle/no console)
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.drain_pairs", json!(2)),
            ("user_yield.mac_idle_s", json!(300)),
        ]);
        // Linux: no monitor, no person
        let out = api::decide_yield(&api::YieldReq::default(), &s).unwrap();
        assert_eq!(out.state, "IDLE_FULL");
        assert_eq!(out.cap, None);
        assert_eq!(out.drain_eta_s, None);

        // Linux: monitor connected, drain_pairs = 0 -> monitor drain off -> IDLE_FULL
        let s_nodrain = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.drain_pairs", json!(0)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                monitors: vec!["card0-HDMI-A-1".into()],
                busy: 8,
                ceiling: 8,
                ..Default::default()
            },
            &s_nodrain,
        )
        .unwrap();
        assert_eq!(out.state, "IDLE_FULL");
        assert_eq!(out.cap, None);

        // macOS: idle 10 s but locked -> IDLE_FULL
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "darwin".into(),
                mac_idle_s: Some(10.0),
                mac_console_user: true,
                mac_locked: true,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "IDLE_FULL");
        assert_eq!(out.cap, None);

        // macOS: idle 900 s unlocked -> IDLE_FULL
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "darwin".into(),
                mac_idle_s: Some(900.0),
                mac_console_user: true,
                mac_locked: false,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "IDLE_FULL");
        assert_eq!(out.cap, None);

        // macOS: no console user -> IDLE_FULL
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "darwin".into(),
                mac_idle_s: Some(5.0),
                mac_console_user: false,
                mac_locked: false,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, "IDLE_FULL");
        assert_eq!(out.cap, None);
    }
}

#[test]
fn t5_cap_clamping_within_one_to_ceiling() {
    // Linux active_slots > ceiling -> clamped to ceiling
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.active_slots", json!(12)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                persons: vec!["alice".into()],
                ceiling: 6,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.cap, Some(6));
    }

    // Linux ceiling - drain_pairs < 1 -> clamped to 1
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.active_slots", json!(0)),
            ("user_yield.drain_pairs", json!(6)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "linux".into(),
                persons: vec!["alice".into()],
                ceiling: 4,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.cap, Some(1));
    }

    // macOS ceiling - mac_yield_slots < 1 -> clamped to 1
    {
        let s = settings_with(&[
            ("user_yield.enabled", json!(true)),
            ("user_yield.mac_yield_slots", json!(8)),
        ]);
        let out = api::decide_yield(
            &api::YieldReq {
                platform: "darwin".into(),
                mac_idle_s: Some(5.0),
                mac_console_user: true,
                mac_locked: false,
                ceiling: 4,
                ..Default::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.cap, Some(1));
    }
}

#[test]
fn t5_drain_eta_countdown_and_floor_zero() {
    let s = settings_with(&[
        ("user_yield.enabled", json!(true)),
        ("user_yield.drain_pairs", json!(2)),
        ("user_yield.drain_eta_default_s", json!(180)),
    ]);

    let t0 = api::decide_yield(
        &api::YieldReq {
            platform: "linux".into(),
            monitors: vec!["card0-HDMI-A-1".into()],
            busy: 7,
            ceiling: 8,
            prev: None,
            now: NOW,
            ..Default::default()
        },
        &s,
    )
    .unwrap();
    assert_eq!(t0.state, "MONITOR_DRAINING");
    assert_eq!(t0.drain_eta_s, Some(180));

    let t1 = api::decide_yield(
        &api::YieldReq {
            platform: "linux".into(),
            monitors: vec!["card0-HDMI-A-1".into()],
            busy: 7,
            ceiling: 8,
            prev: Some(t0.yield_state.clone()),
            now: NOW + 45.0,
            ..Default::default()
        },
        &s,
    )
    .unwrap();
    assert_eq!(t1.state, "MONITOR_DRAINING");
    assert_eq!(t1.drain_eta_s, Some(135));

    let t2 = api::decide_yield(
        &api::YieldReq {
            platform: "linux".into(),
            monitors: vec!["card0-HDMI-A-1".into()],
            busy: 7,
            ceiling: 8,
            prev: Some(t1.yield_state.clone()),
            now: NOW + 180.0,
            ..Default::default()
        },
        &s,
    )
    .unwrap();
    assert_eq!(t2.state, "MONITOR_DRAINING");
    assert_eq!(t2.drain_eta_s, Some(0));

    // Past drain_eta_default_s: floors at 0, never negative.
    let t3 = api::decide_yield(
        &api::YieldReq {
            platform: "linux".into(),
            monitors: vec!["card0-HDMI-A-1".into()],
            busy: 7,
            ceiling: 8,
            prev: Some(t2.yield_state.clone()),
            now: NOW + 500.0,
            ..Default::default()
        },
        &s,
    )
    .unwrap();
    assert_eq!(t3.state, "MONITOR_DRAINING");
    assert_eq!(t3.drain_eta_s, Some(0));

    // Once busy <= target, enters MONITOR_READY and drain_eta_s becomes None.
    let t4 = api::decide_yield(
        &api::YieldReq {
            platform: "linux".into(),
            monitors: vec!["card0-HDMI-A-1".into()],
            busy: 6,
            ceiling: 8,
            prev: Some(t3.yield_state),
            now: NOW + 510.0,
            ..Default::default()
        },
        &s,
    )
    .unwrap();
    assert_eq!(t4.state, "MONITOR_READY");
    assert_eq!(t4.drain_eta_s, None);
}

#[test]
fn t5_slot_decide_cap_below_floor_vs_pin_and_vs_ceiling() {
    let s = settings_with(&[
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(8)),
        ("user_yield.enabled", json!(true)),
    ]);
    let calm = calm_state(NOW);

    // Going down at once in EVERY machine state, with why text `user_yield <STATE>: <reasons>`.
    for mac_state in ["GREEN", "STEADY", "AMBER", "RED", "UNKNOWN"] {
        let r = api::slot_decide(
            Some(&calm),
            &api::slot_input(
                NOW,
                mac_state,
                &["pressure"],
                8,
                8.0,
                2.0,
                None,
                Some(80.0),
                Some(2),
                Some("user_yield USER_ACTIVE: alice (wayland)"),
            ),
            &s,
        )
        .unwrap();
        assert_eq!(
            r.decision.slots,
            Some(2),
            "cap=2 below floor=3 must win in {mac_state}"
        );
        let why = r.decision.why.as_deref().unwrap_or("");
        assert!(
            why.contains("user_yield USER_ACTIVE: alice (wayland)"),
            "{mac_state}: unexpected why={why:?}"
        );
    }

    // Cap below floor: floor (3) never pushes slots above cap (1), even when already at cap.
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "RED",
            &["free 20% < 35%"],
            1,
            1.0,
            0.0,
            None,
            Some(20.0),
            Some(1),
            Some("user_yield USER_ACTIVE: alice"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots, None,
        "already at cap=1; floor must not push up"
    );

    // Cap vs active pin: cap (4) is LOWER than pin (8) -> cap wins!
    let pin8 = Some(json!({"slots": 8, "until": NOW + 600.0, "reason": "bench"}));
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "GREEN",
            &[],
            8,
            8.0,
            0.0,
            pin8.clone(),
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: alice"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots,
        Some(4),
        "yield cap must win over higher pin"
    );

    // Cap vs active pin: pin (2) is LOWER than cap (4) -> pin (2) still applies.
    let pin2 = Some(json!({"slots": 2, "until": NOW + 600.0, "reason": "low"}));
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "GREEN",
            &[],
            6,
            6.0,
            0.0,
            pin2,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: alice"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots,
        Some(2),
        "lower pin must stay below higher yield cap"
    );

    // Cap vs ceiling: ceiling (6) is lower than yield_cap (8) without pin -> ceiling wins.
    let s_low_ceil = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(6)),
        ("user_yield.enabled", json!(true)),
    ]);
    let r = api::slot_decide(
        Some(&calm),
        &api::slot_input(
            NOW,
            "STEADY",
            &[],
            8,
            8.0,
            0.0,
            None,
            Some(70.0),
            Some(8),
            Some("user_yield MONITOR_READY: card0-DP-1"),
        ),
        &s_low_ceil,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots,
        Some(6),
        "ceiling must cap above-ceiling slots"
    );
}

// ------------------------------------------------------------------------------------------------ T6

#[test]
fn t6_ramp_up_step_in_green_blocked_in_steady_amber_stops_at_restore_to_and_pin() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("slots.raise_green_minutes", json!(15)),
        ("slots.raise_hold_after_down_minutes", json!(15)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);

    // Step 0: machine at 8 slots (below ceiling 10). Yield starts with cap=4 -> drops to 4, saves restore_to=8.
    let mut t = NOW;
    let mut cur = 8_i64;
    let r0 = api::slot_decide(
        Some(&calm_state(t)),
        &api::slot_input(
            t,
            "GREEN",
            &[],
            cur,
            cur as f64,
            0.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: alice"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r0.decision.slots, Some(4));
    cur = 4;
    let mut state = Value::Object(r0.decision.state.clone());
    assert_eq!(
        state["user_yield"]["restore_to"].as_i64(),
        Some(8),
        "restore_to must be saved in controller state under user_yield: {state}"
    );

    // Step 1: yield ends, GREEN, only 30s elapsed (< ramp_up_step_s = 60s) -> no raise yet.
    t += 30.0;
    let r1 = api::slot_decide(
        Some(&state),
        &api::slot_input(t, "GREEN", &[], cur, 0.0, 0.0, None, Some(80.0), None, None),
        &s,
    )
    .unwrap();
    assert_eq!(
        r1.decision.slots, None,
        "must wait ramp_up_step_s before first step"
    );
    state = Value::Object(r1.decision.state);

    // Step 2: 60s elapsed in GREEN -> +1 slot (4 -> 5), even without queue demand or 15m hold.
    t += 30.0;
    let r2 = api::slot_decide(
        Some(&state),
        &api::slot_input(t, "GREEN", &[], cur, 0.0, 0.0, None, Some(80.0), None, None),
        &s,
    )
    .unwrap();
    assert_eq!(r2.decision.slots, Some(5), "GREEN after 60s ramps 4 -> 5");
    cur = 5;
    state = Value::Object(r2.decision.state);

    // Step 3: 60s later in STEADY -> non-GREEN stops the ramp (no raise).
    t += 60.0;
    let r3 = api::slot_decide(
        Some(&state),
        &api::slot_input(
            t,
            "STEADY",
            &[],
            cur,
            0.0,
            0.0,
            None,
            Some(60.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r3.decision.slots, None, "STEADY must not ramp up");
    state = Value::Object(r3.decision.state);

    // Step 4: 180s later in AMBER -> non-GREEN stops the ramp, normal AMBER step down applies (5 -> 4).
    t += 180.0;
    let r4 = api::slot_decide(
        Some(&state),
        &api::slot_input(
            t,
            "AMBER",
            &["free 48% < 50%"],
            cur,
            0.0,
            0.0,
            None,
            Some(48.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r4.decision.slots,
        Some(4),
        "AMBER acts normally during ramp"
    );
    cur = 4;
    state = Value::Object(r4.decision.state);

    // Step 5 (contract 2.6 N-B): the AMBER step down set a raise hold (raise_hold_after_down_minutes = 15). Back in
    // GREEN, the ramp waits the hold out with restore_to kept, then goes one slot per 60s up to restore_to (8).
    let t_amber = t;
    loop {
        t += 60.0;
        if t - t_amber >= 900.0 {
            break;
        }
        let r = api::slot_decide(
            Some(&state),
            &api::slot_input(t, "GREEN", &[], cur, 0.0, 0.0, None, Some(80.0), None, None),
            &s,
        )
        .unwrap();
        assert_eq!(
            r.decision.slots,
            None,
            "N-B: no ramp step {} s after the AMBER step down (hold 15 min)",
            t - t_amber
        );
        state = Value::Object(r.decision.state);
        assert_eq!(
            state["user_yield"]["restore_to"].as_i64(),
            Some(8),
            "N-B: restore_to stays during the hold: {state}"
        );
    }
    t -= 60.0;
    let mut steps = 0;
    while cur < 8 {
        t += 60.0;
        steps += 1;
        assert!(
            steps <= 6,
            "the ramp must resume after the hold: still at {cur}"
        );
        let r = api::slot_decide(
            Some(&state),
            &api::slot_input(t, "GREEN", &[], cur, 0.0, 0.0, None, Some(80.0), None, None),
            &s,
        )
        .unwrap();
        if let Some(n) = r.decision.slots {
            assert_eq!(n, cur + 1, "one slot per step after the hold");
            cur = n;
        }
        state = Value::Object(r.decision.state);
    }
    assert_eq!(cur, 8);

    // Step 6: at restore_to = 8 (below ceiling 10), another 60s in GREEN does NOT ramp to 9.
    t += 60.0;
    let r_done = api::slot_decide(
        Some(&state),
        &api::slot_input(t, "GREEN", &[], cur, 8.0, 3.0, None, Some(80.0), None, None),
        &s,
    )
    .unwrap();
    assert_eq!(
        r_done.decision.slots, None,
        "ramp must stop at restore_to=8; normal 15m controller rules apply after"
    );
}

#[test]
fn t6_ramp_up_never_exceeds_pin_or_lowered_ceiling() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);

    // Start at 8, yield down to 4 (restore_to = 8).
    let mut t = NOW;
    let r0 = api::slot_decide(
        Some(&calm_state(t)),
        &api::slot_input(
            t,
            "GREEN",
            &[],
            8,
            8.0,
            0.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: alice"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r0.decision.slots, Some(4));
    let mut state = Value::Object(r0.decision.state.clone());

    // Active pin = 6 while ramping from 4 toward restore_to = 8 -> stops at 6, never 7.
    let pin6 = Some(json!({"slots": 6, "until": t + 3600.0, "reason": "cap-test"}));
    let mut cur = 4;
    for expected in [Some(5), Some(6), None] {
        t += 60.0;
        let r = api::slot_decide(
            Some(&state),
            &api::slot_input(
                t,
                "GREEN",
                &[],
                cur,
                0.0,
                0.0,
                pin6.clone(),
                Some(80.0),
                None,
                None,
            ),
            &s,
        )
        .unwrap();
        assert_eq!(r.decision.slots, expected, "pin=6 must bound ramp-up");
        if let Some(n) = r.decision.slots {
            cur = n;
        }
        state = Value::Object(r.decision.state);
    }

    // Lowered ceiling = 5 while restore_to = 8 -> never ramps above 5.
    let s_ceil5 = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(5)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);
    let mut cur = 4;
    let mut st2 = Value::Object(r0.decision.state);
    let mut t2 = NOW;
    for expected in [Some(5), None] {
        t2 += 60.0;
        let r = api::slot_decide(
            Some(&st2),
            &api::slot_input(
                t2,
                "GREEN",
                &[],
                cur,
                0.0,
                0.0,
                None,
                Some(80.0),
                None,
                None,
            ),
            &s_ceil5,
        )
        .unwrap();
        assert_eq!(r.decision.slots, expected, "ceiling=5 must bound ramp-up");
        if let Some(n) = r.decision.slots {
            cur = n;
        }
        st2 = Value::Object(r.decision.state);
    }
}

// ------------------------------------------------------------------------------------------------ T7

#[test]
fn t7_invalid_user_yield_in_controller_state_repaired_and_named() {
    let s = settings_with(&[("user_yield.enabled", json!(true))]);
    let bad_entries: [Value; 6] = [
        json!("broken"),
        json!([]),
        json!({"restore_to": "bad"}),
        json!({"restore_to": 0}),
        json!({"restore_to": true}),
        json!({"since": NOW + 10_000.0}),
    ];
    for entry in bad_entries {
        let mut st = calm_state(NOW);
        st.as_object_mut()
            .unwrap()
            .insert("user_yield".into(), entry.clone());
        let r = api::slot_decide(
            Some(&st),
            &api::slot_input(NOW, "GREEN", &[], 6, 6.0, 0.0, None, Some(80.0), None, None),
            &s,
        )
        .unwrap();
        let problem = r
            .problem
            .as_deref()
            .unwrap_or_else(|| panic!("expected invalid-state problem for {entry}"));
        assert!(
            problem.starts_with("slot controller state invalid: ")
                && problem.contains("user_yield"),
            "unexpected problem for {entry}: {problem:?}"
        );
    }
}

#[test]
fn t7_valid_user_yield_state_survives_json_roundtrip() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);

    let r0 = api::slot_decide(
        Some(&calm_state(NOW)),
        &api::slot_input(
            NOW,
            "GREEN",
            &[],
            8,
            8.0,
            0.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: alice"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r0.decision.slots, Some(4));

    // Simulate process restart via JSON dump + reload of controller state.
    let saved = mm_base::pyjson::dumps_sorted(&Value::Object(r0.decision.state));
    let reloaded = mm_base::pyjson::loads(&saved).unwrap();
    assert_eq!(reloaded["user_yield"]["restore_to"].as_i64(), Some(8));

    let r1 = api::slot_decide(
        Some(&reloaded),
        &api::slot_input(
            NOW + 60.0,
            "GREEN",
            &[],
            4,
            0.0,
            0.0,
            None,
            Some(80.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r1.problem, None);
    assert_eq!(
        r1.decision.slots,
        Some(5),
        "reloaded restore_to must drive ramp-up after restart"
    );
}

#[test]
fn machine_resource_exposes_user_yield_object_from_status() {
    let s = settings_with(&[]);
    let uy = json!({
        "state": "USER_ACTIVE",
        "cap": 4,
        "reasons": ["alice (wayland)"],
        "drain_eta_s": null,
        "since": NOW - 30.0,
        // U4 5.3: the object gains last_active_epoch (integer Unix seconds)
        "last_active_epoch": 1_800_000_000
    });
    let st = json!({
        "state": "GREEN",
        "time": NOW,
        "slots": 4,
        "busy": 2,
        "waiting": 0,
        "calls": 2,
        "user_yield": uy
    });
    let rec = mm_decide::machine_resource(&st, &json!("test-machine"), NOW, &s).unwrap();
    let row = mm_decide::resource_row(&Value::Object(rec.clone()), NOW, &s).unwrap();
    // mm resources row for the machine and mm resources --json show the same user_yield object.
    assert!(
        rec.get("user_yield") == Some(&uy) || row.get("user_yield") == Some(&uy),
        "expected user_yield object on machine resource/row; rec={rec:?} row={row:?}"
    );
}

// ------------------------------------------------------------------------------------------------ T11: Cap never raises

#[test]
fn t11_cap_above_current_slots_never_raises() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(8)),
        ("slots.raise_green_minutes", json!(15)),
        ("user_yield.enabled", json!(true)),
    ]);
    let recent = json!({
        "last_change": NOW - 60.0,
        "green_since": NOW - 60.0,
        "demand_since": NOW - 60.0
    });

    // STEADY, slots=2, cap=4 -> no change (cap never raises count).
    let r = api::slot_decide(
        Some(&recent),
        &api::slot_input(
            NOW,
            "STEADY",
            &[],
            2,
            2.0,
            3.0,
            None,
            Some(60.0),
            Some(4),
            Some("user_yield USER_ACTIVE: 1 active session(s)"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots, None,
        "STEADY: cap 4 must not raise slots 2"
    );

    // GREEN without normal raise eligibility, slots=2, cap=4 -> no change.
    let r = api::slot_decide(
        Some(&recent),
        &api::slot_input(
            NOW,
            "GREEN",
            &[],
            2,
            2.0,
            3.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: 1 active session(s)"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots, None,
        "GREEN (not held): cap 4 must not raise slots 2"
    );

    // GREEN with no waiting demand even when calm, slots=2, cap=4 -> no change.
    let r = api::slot_decide(
        Some(&calm_state(NOW)),
        &api::slot_input(
            NOW,
            "GREEN",
            &[],
            2,
            0.0,
            0.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield MONITOR_READY: 1 monitor(s) connected"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(
        r.decision.slots, None,
        "GREEN (no demand): cap 4 must not raise slots 2"
    );
}

// ------------------------------------------------------------------------------------------------ T14 (decide): Invalid user_yield / last_ramp_at

#[test]
fn t14_invalid_user_yield_last_ramp_at_repaired_and_no_jump_up() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);

    // When restore_to is non-null, last_ramp_at must be a valid stamp; missing, null, bad type,
    // or far-future stamp is invalid (repaired + named) and must cause NO jump up.
    let bad_entries = [
        json!({"state": "IDLE_FULL", "restore_to": 8}),
        json!({"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": null}),
        json!({"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": "bad"}),
        json!({"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": NOW + 10_000.0}),
    ];
    for entry in bad_entries {
        let mut st = calm_state(NOW);
        st.as_object_mut()
            .unwrap()
            .insert("user_yield".into(), entry.clone());
        let r = api::slot_decide(
            Some(&st),
            &api::slot_input(NOW, "GREEN", &[], 4, 4.0, 3.0, None, Some(80.0), None, None),
            &s,
        )
        .unwrap();
        let problem = r
            .problem
            .as_deref()
            .unwrap_or_else(|| panic!("expected invalid-state problem for {entry}"));
        assert!(
            problem.starts_with("slot controller state invalid: ")
                && problem.contains("user_yield"),
            "unexpected problem for {entry}: {problem:?}"
        );
        assert_eq!(
            r.decision.slots, None,
            "invalid user_yield entry must not jump slots up: {entry}"
        );
        assert!(
            r.decision
                .state
                .get("raise_hold_since")
                .is_some_and(Value::is_number),
            "repair must set raise_hold_since: {:?}",
            r.decision.state
        );
    }
}

// ------------------------------------------------------------------------------------------------ T17: Resource row sanitization

#[test]
fn t17_resource_rows_sanitize_and_drop_non_machine_user_yield() {
    let s = settings_with(&[]);

    // 1) Non-machine record's user_yield must be dropped.
    let pool_rec = json!({
        "resource": "pool",
        "id": "pool-a",
        "location": "local",
        "time": NOW,
        "read_time": NOW,
        "state": "GREEN",
        "user_yield": {
            "state": "USER_ACTIVE",
            "cap": 4,
            "reasons": ["spoofed"],
            "drain_eta_s": null,
            "since": NOW
        }
    });
    let pool_row = mm_decide::resource_row(&pool_rec, NOW, &s).unwrap();
    assert!(
        !pool_row.contains_key("user_yield"),
        "non-machine record must drop user_yield: {pool_row:?}"
    );

    // 2) Machine record with wrongly typed cap, negative drain_eta_s, 20 reasons (one > 200 chars),
    //    and an extra unknown field.
    let mut reasons: Vec<Value> = (0..20).map(|i| json!(format!("reason-{i}"))).collect();
    reasons[0] = json!("r".repeat(250));
    let raw_uy = json!({
        "state": "MONITOR_DRAINING",
        "cap": "not-an-int",
        "reasons": reasons,
        "drain_eta_s": -10,
        "since": NOW - 5.0,
        "injected_key": "must-not-appear"
    });
    let st = json!({
        "state": "GREEN",
        "time": NOW,
        "slots": 6,
        "busy": 6,
        "waiting": 0,
        "calls": 6,
        "user_yield": raw_uy
    });
    let rec = mm_decide::machine_resource(&st, &json!("test-machine"), NOW, &s).unwrap();
    let row = mm_decide::resource_row(&Value::Object(rec), NOW, &s).unwrap();
    let uy = row
        .get("user_yield")
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("expected sanitized user_yield on machine row: {row:?}"));
    assert_eq!(uy.get("state"), Some(&json!("MONITOR_DRAINING")));
    assert_eq!(
        uy.get("cap"),
        Some(&Value::Null),
        "wrongly typed cap must become null"
    );
    assert_eq!(
        uy.get("drain_eta_s"),
        Some(&Value::Null),
        "negative drain_eta_s must become null"
    );
    assert!(uy.get("since").is_some_and(Value::is_number));
    assert!(
        !uy.contains_key("injected_key"),
        "only the 5 known keys may be copied"
    );
    let out_reasons = uy.get("reasons").and_then(Value::as_array).unwrap();
    assert_eq!(out_reasons.len(), 8, "20 reasons must be capped at 8");
    assert!(
        out_reasons[0].as_str().unwrap().chars().count() <= 200,
        "reason text must be cut to at most 200 chars"
    );

    // 3) Out-of-range caps (0, 17, bool, float) -> null; invalid state word -> whole object dropped.
    for bad_cap in [json!(0), json!(17), json!(true), json!(4.5)] {
        let st_bad_cap = json!({
            "state": "GREEN",
            "time": NOW,
            "slots": 6,
            "busy": 2,
            "waiting": 0,
            "calls": 2,
            "user_yield": {
                "state": "USER_ACTIVE",
                "cap": bad_cap,
                "reasons": [],
                "drain_eta_s": null,
                "since": NOW
            }
        });
        let rec =
            mm_decide::machine_resource(&st_bad_cap, &json!("test-machine"), NOW, &s).unwrap();
        let row = mm_decide::resource_row(&Value::Object(rec), NOW, &s).unwrap();
        assert_eq!(
            row["user_yield"]["cap"],
            Value::Null,
            "bad cap {bad_cap} must sanitize to null"
        );
    }

    let st_bad_state = json!({
        "state": "GREEN",
        "time": NOW,
        "slots": 6,
        "busy": 2,
        "waiting": 0,
        "calls": 2,
        "user_yield": {
            "state": "BOGUS_STATE",
            "cap": 4,
            "reasons": [],
            "drain_eta_s": null,
            "since": NOW
        }
    });
    let rec = mm_decide::machine_resource(&st_bad_state, &json!("test-machine"), NOW, &s).unwrap();
    let row = mm_decide::resource_row(&Value::Object(rec), NOW, &s).unwrap();
    assert!(
        !row.contains_key("user_yield"),
        "unknown state word must drop user_yield object: {row:?}"
    );
}

// ------------------------------------------------------------------------------------------------ P-tests 2.6 N-B

/// One GREEN tick with no cap and no demand (the ramp alone may raise).
fn green_tick(state: &Value, t: f64, cur: i64, s: &mm_decide::Settings) -> (Option<i64>, Value) {
    let r = api::slot_decide(
        Some(state),
        &api::slot_input(t, "GREEN", &[], cur, 0.0, 0.0, None, Some(80.0), None, None),
        s,
    )
    .unwrap();
    (r.decision.slots, Value::Object(r.decision.state))
}

/// GREEN ticks every 60 s from `t0 + 60` while `t - hold_from < 900`: no raise, restore_to kept. Then GREEN ticks
/// every 60 s until `cur` reaches `restore_to` (at most the distance + 2 ticks), one slot per step.
fn hold_then_resume(
    mut state: Value,
    t0: f64,
    hold_from: f64,
    mut cur: i64,
    restore_to: i64,
    s: &mm_decide::Settings,
    what: &str,
) {
    let mut t = t0;
    let max_steps = restore_to - cur + 2;
    loop {
        t += 60.0;
        if t - hold_from >= 900.0 {
            break;
        }
        let (slots, st) = green_tick(&state, t, cur, s);
        assert_eq!(
            slots,
            None,
            "N-B {what}: no ramp step {} s into the 15 min hold (cur {cur})",
            t - hold_from
        );
        assert_eq!(
            st["user_yield"]["restore_to"].as_i64(),
            Some(restore_to),
            "N-B {what}: restore_to stays during the hold: {st}"
        );
        state = st;
    }
    t -= 60.0;
    let mut steps = 0;
    while cur < restore_to {
        t += 60.0;
        steps += 1;
        assert!(
            steps <= max_steps,
            "N-B {what}: the ramp must resume after the hold; still at {cur}"
        );
        let (slots, st) = green_tick(&state, t, cur, s);
        if let Some(n) = slots {
            assert_eq!(n, cur + 1, "N-B {what}: one slot per step after the hold");
            cur = n;
        }
        state = st;
    }
}

#[test]
fn p_nb_ramp_waits_out_a_red_set_hold_then_resumes() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("slots.raise_hold_after_down_minutes", json!(15)),
        // a RED hold read as hold_after_red_minutes is 15 min too
        ("slots.hold_after_red_minutes", json!(15)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);
    // the cap lowers 8 -> 4 (restore_to 8); a cap lowering starts no hold
    let t0 = NOW;
    let r0 = api::slot_decide(
        Some(&calm_state(t0)),
        &api::slot_input(
            t0,
            "GREEN",
            &[],
            8,
            8.0,
            0.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: a person"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r0.decision.slots, Some(4));
    let state = Value::Object(r0.decision.state);

    // the person leaves; 30 s later RED steps 4 -> floor 2 (a machine-state step down: a raise hold)
    let t_red = t0 + 30.0;
    let r1 = api::slot_decide(
        Some(&state),
        &api::slot_input(
            t_red,
            "RED",
            &["free 10% < 35%"],
            4,
            0.0,
            0.0,
            None,
            Some(10.0),
            None,
            None,
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r1.decision.slots, Some(2), "RED acts as before");
    let state = Value::Object(r1.decision.state);
    assert_eq!(state["user_yield"]["restore_to"].as_i64(), Some(8));

    // back in GREEN: no ramp step for 15 min after the RED step, then 2 -> 3 -> ... -> 8
    hold_then_resume(state, t_red, t_red, 2, 8, &s, "RED");
}

#[test]
fn p_nb_ramp_waits_out_a_slot_state_repair_hold_then_resumes() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("slots.raise_hold_after_down_minutes", json!(15)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);
    // a ramp in progress (4 of restore_to 8) and an invalid stamp elsewhere in the controller state
    let t0 = NOW;
    let state = json!({
        "last_change": t0 - 3600.0,
        "green_since": t0 - 3600.0,
        "demand_since": null,
        "last_trim": "not-a-time",
        "user_yield": {"state": "IDLE_FULL", "restore_to": 8, "last_ramp_at": t0 - 600.0}
    });
    let r0 = api::slot_decide(
        Some(&state),
        &api::slot_input(t0, "GREEN", &[], 4, 0.0, 0.0, None, Some(80.0), None, None),
        &s,
    )
    .unwrap();
    assert!(
        r0.problem
            .as_deref()
            .is_some_and(|p| p.contains("slot controller state invalid") && p.contains("last_trim")),
        "the repair is named: {:?}",
        r0.problem
    );
    assert_eq!(r0.decision.slots, None, "no raise on the repair tick");
    let state = Value::Object(r0.decision.state);
    assert!(state["raise_hold_since"].is_number(), "{state}");
    assert_eq!(state["user_yield"]["restore_to"].as_i64(), Some(8));

    // the repair hold lasts 15 min from the repair tick; the ramp waits, then resumes 4 -> ... -> 8
    hold_then_resume(state, t0, t0, 4, 8, &s, "SLOT_STATE repair");
}

#[test]
fn p_nb_a_cap_lowering_starts_no_hold() {
    let s = settings_with(&[
        ("slots.floor", json!(2)),
        ("slots.ceiling", json!(10)),
        ("slots.raise_hold_after_down_minutes", json!(15)),
        ("user_yield.enabled", json!(true)),
        ("user_yield.ramp_up_step_s", json!(60)),
    ]);
    let t0 = NOW;
    let r0 = api::slot_decide(
        Some(&calm_state(t0)),
        &api::slot_input(
            t0,
            "GREEN",
            &[],
            8,
            8.0,
            0.0,
            None,
            Some(80.0),
            Some(4),
            Some("user_yield USER_ACTIVE: a person"),
        ),
        &s,
    )
    .unwrap();
    assert_eq!(r0.decision.slots, Some(4));
    let mut state = Value::Object(r0.decision.state);
    // cap ends; one ramp_up_step_s after the cap, one slot per 60 s: 4 -> 8 well inside 15 min
    let mut cur = 4;
    let mut t = t0;
    for want in [5, 6, 7, 8] {
        t += 60.0;
        let (slots, st) = green_tick(&state, t, cur, &s);
        assert_eq!(
            slots,
            Some(want),
            "a cap lowering must not hold the ramp (t +{} s)",
            t - t0
        );
        cur = want;
        state = st;
    }
}

#[test]
fn p_nb_user_yield_decide_keeps_down_hold_at_from_prev() {
    let s = settings_with(&[("user_yield.enabled", json!(true))]);
    // the documented key name (controller.json `user_yield.down_hold_at`)
    assert_eq!(api::DOWN_HOLD_KEY, "down_hold_at");
    let stamp = NOW - 120.0;
    let mut prev = serde_json::Map::new();
    prev.insert("state".into(), json!("IDLE_FULL"));
    prev.insert("since".into(), json!(NOW - 600.0));
    prev.insert("drain_since".into(), Value::Null);
    prev.insert("restore_to".into(), json!(8));
    prev.insert("last_ramp_at".into(), json!(NOW - 60.0));
    prev.insert("unknown_ticks".into(), json!(0));
    prev.insert(api::DOWN_HOLD_KEY.into(), json!(stamp));

    // feature on, idle or a person working: the stamp is kept as it was
    for (what, persons) in [
        ("IDLE_FULL", vec![]),
        ("USER_ACTIVE", vec!["person-1".to_string()]),
    ] {
        let out = api::decide_yield(
            &api::YieldReq {
                persons,
                prev: Some(prev.clone()),
                ..api::YieldReq::default()
            },
            &s,
        )
        .unwrap();
        assert_eq!(out.state, what);
        assert_eq!(
            out.yield_state
                .get(api::DOWN_HOLD_KEY)
                .and_then(Value::as_f64),
            Some(stamp),
            "N-B: {what} keeps {} from prev: {:?}",
            api::DOWN_HOLD_KEY,
            out.yield_state
        );
        assert_eq!(
            out.yield_state.get("restore_to").and_then(Value::as_i64),
            Some(8)
        );
    }

    // no stamp in prev: none in the new state (present only after a RED/AMBER step down)
    let mut no_stamp = prev.clone();
    let _ = no_stamp.shift_remove(api::DOWN_HOLD_KEY);
    let out = api::decide_yield(
        &api::YieldReq {
            prev: Some(no_stamp),
            ..api::YieldReq::default()
        },
        &s,
    )
    .unwrap();
    assert!(
        !out.yield_state.contains_key(api::DOWN_HOLD_KEY),
        "{:?}",
        out.yield_state
    );

    // feature off: the state is reset and the stamp is not kept
    let off = settings_with(&[("user_yield.enabled", json!(false))]);
    let out = api::decide_yield(
        &api::YieldReq {
            enabled: false,
            prev: Some(prev),
            ..api::YieldReq::default()
        },
        &off,
    )
    .unwrap();
    assert_eq!(out.state, "OFF");
    assert!(
        !out.yield_state.contains_key(api::DOWN_HOLD_KEY),
        "{:?}",
        out.yield_state
    );
}
