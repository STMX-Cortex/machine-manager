// SPDX-License-Identifier: Apache-2.0
//! U5b pure decision tests (contract 7.3, tests 7.5.4 and 7.5.5): with `user_yield.headless_remote_only = true` and
//! no awake monitor (none connected, or all asleep) only `remote_persons` count (reason `"{n} remote session(s)"`);
//! otherwise today's rule. `yield_procs`, `manual_flags`, UNKNOWN, precedence and `last_active_epoch` are unchanged.
//! With the setting `false` (the default) every input gives exactly the main d586153 result, and `remote_persons`
//! has no effect at all.
//!
//! Uses the exact U5b names of contract 7.3 (`UserYieldInput.remote_persons`; they do not exist on main, so this
//! file compiles only with the U5b code).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_decide::{MacIdleFacts, Settings, UserYieldDecision, UserYieldInput, user_yield_decide};
use serde_json::{Map, Value, json};

const NOW: f64 = 1_800_000_000.0;
const NOW_I: i64 = 1_800_000_000;
const HKEY: &str = "user_yield.headless_remote_only";
const MON: &str = "card0-HDMI-A-1";
const MON2: &str = "card0-DP-1";

/// Linux, ceiling 8, drain_pairs 2, active_slots 0: the USER_ACTIVE cap is 6; `headless` sets the key (None = the
/// shipped default).
fn settings(headless: Option<bool>) -> Settings {
    let mut flat = mm_base::settings::resolve(&mm_base::settings::defaults());
    flat.insert("slots.cores".into(), json!(10));
    flat.insert("slots.floor".into(), json!(1));
    flat.insert("slots.ceiling".into(), json!(8));
    flat.insert("user_yield.enabled".into(), json!(true));
    flat.insert("user_yield.drain_pairs".into(), json!(2));
    flat.insert("user_yield.active_slots".into(), json!(0));
    if let Some(h) = headless {
        flat.insert(HKEY.into(), json!(h));
    }
    Settings::from_flat(flat).unwrap()
}

fn v(x: &[&str]) -> Vec<String> {
    x.iter().map(|s| (*s).to_string()).collect()
}

/// One Linux tick's facts. `monitors` = every connected monitor (awake and asleep), as the real probe gives it.
#[derive(Debug, Clone, Default)]
struct Case {
    awake: Vec<String>,
    asleep: Vec<String>,
    persons: Vec<String>,
    remote: Vec<String>,
    procs: Vec<String>,
    manual: Vec<String>,
    fail: Option<String>,
    prev: Option<Map<String, Value>>,
}

fn input(c: &Case) -> UserYieldInput {
    let mut monitors = c.awake.clone();
    monitors.extend(c.asleep.iter().cloned());
    monitors.sort();
    UserYieldInput {
        enabled: true,
        platform: "linux".into(),
        monitors,
        monitors_asleep: c.asleep.clone(),
        persons: c.persons.clone(),
        remote_persons: c.remote.clone(),
        procs_hit: c.procs.clone(),
        manual_hit: c.manual.clone(),
        probe_ok: c.fail.is_none(),
        probe_error: c.fail.clone(),
        busy: 0,
        ceiling: 8,
        prev: c.prev.clone(),
        now: NOW,
        ..UserYieldInput::default()
    }
}

fn decide(c: &Case, headless: Option<bool>) -> UserYieldDecision {
    user_yield_decide(&input(c), &settings(headless)).unwrap()
}

/// (state, cap, reasons) of a decision.
fn view(d: &UserYieldDecision) -> (String, Option<i64>, Vec<String>) {
    (d.state.as_str().to_string(), d.cap, d.reasons.clone())
}

fn want(state: &str, cap: Option<i64>, reasons: &[&str]) -> (String, Option<i64>, Vec<String>) {
    (state.to_string(), cap, v(reasons))
}

fn flag() -> String {
    std::env::temp_dir()
        .join("mm-u5b-flags")
        .join("away")
        .to_str()
        .unwrap()
        .to_string()
}

/// The 7.5.4 / 7.5.5 table: (name, facts, result with the setting true, result with the setting false = main).
#[allow(clippy::type_complexity)]
fn table() -> Vec<(
    &'static str,
    Case,
    (String, Option<i64>, Vec<String>),
    (String, Option<i64>, Vec<String>),
)> {
    let flag = flag();
    let manual_reason = format!("manual flag {flag}");
    vec![
        (
            "no monitor + local session only",
            Case {
                persons: v(&["person2"]),
                ..Case::default()
            },
            want("IDLE_FULL", None, &[]),
            want("USER_ACTIVE", Some(6), &["1 active session(s)"]),
        ),
        (
            "no monitor + one remote session",
            Case {
                persons: v(&["person1"]),
                remote: v(&["person1"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["1 remote session(s)"]),
            want("USER_ACTIVE", Some(6), &["1 active session(s)"]),
        ),
        (
            "no monitor + two remote and one local session",
            Case {
                persons: v(&["person1", "person2", "person3"]),
                remote: v(&["person1", "person3"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["2 remote session(s)"]),
            want("USER_ACTIVE", Some(6), &["3 active session(s)"]),
        ),
        (
            "all monitors asleep + remote session",
            Case {
                asleep: v(&[MON]),
                persons: v(&["person1"]),
                remote: v(&["person1"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["1 remote session(s)"]),
            want("IDLE_FULL", None, &[]),
        ),
        (
            "all monitors asleep + local session",
            Case {
                asleep: v(&[MON]),
                persons: v(&["person2"]),
                ..Case::default()
            },
            want("IDLE_FULL", None, &[]),
            want("IDLE_FULL", None, &[]),
        ),
        (
            "one awake monitor + local session",
            Case {
                awake: v(&[MON]),
                persons: v(&["person2"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["1 active session(s)"]),
            want("USER_ACTIVE", Some(6), &["1 active session(s)"]),
        ),
        (
            "one awake monitor + a remote and a local session (today's rule: every person)",
            Case {
                awake: v(&[MON]),
                persons: v(&["person1", "person2"]),
                remote: v(&["person1"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["2 active session(s)"]),
            want("USER_ACTIVE", Some(6), &["2 active session(s)"]),
        ),
        (
            "one awake and one asleep monitor + local session",
            Case {
                awake: v(&[MON2]),
                asleep: v(&[MON]),
                persons: v(&["person2"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["1 active session(s)"]),
            want("USER_ACTIVE", Some(6), &["1 active session(s)"]),
        ),
        (
            "one awake monitor, no session: the drain rule as before",
            Case {
                awake: v(&[MON]),
                ..Case::default()
            },
            want("MONITOR_READY", Some(6), &["1 monitor(s) connected"]),
            want("MONITOR_READY", Some(6), &["1 monitor(s) connected"]),
        ),
        (
            "no monitor + local session + a yield_procs hit",
            Case {
                persons: v(&["person2"]),
                procs: v(&["steam"]),
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &["process steam"]),
            want(
                "USER_ACTIVE",
                Some(6),
                &["process steam", "1 active session(s)"],
            ),
        ),
        (
            "no monitor + local session + a manual flag",
            Case {
                persons: v(&["person2"]),
                manual: vec![flag.clone()],
                ..Case::default()
            },
            want("USER_ACTIVE", Some(6), &[manual_reason.as_str()]),
            want(
                "USER_ACTIVE",
                Some(6),
                &[manual_reason.as_str(), "1 active session(s)"],
            ),
        ),
        (
            "probe failure with a remote session: UNKNOWN wins",
            Case {
                persons: v(&["person1"]),
                remote: v(&["person1"]),
                fail: Some("loginctl exit 1".into()),
                ..Case::default()
            },
            want("UNKNOWN", Some(6), &["loginctl exit 1"]),
            want("UNKNOWN", Some(6), &["loginctl exit 1"]),
        ),
        (
            "nothing at all",
            Case::default(),
            want("IDLE_FULL", None, &[]),
            want("IDLE_FULL", None, &[]),
        ),
    ]
}

#[test]
fn u5b_d1_headless_remote_only_true_decision_table() {
    for (name, case, on, _) in table() {
        let got = decide(&case, Some(true));
        assert_eq!(view(&got), on, "true: {name}");
        assert_eq!(got.drain_eta_s, None, "true: {name}");
    }
}

#[test]
fn u5b_d2_setting_false_or_default_gives_the_main_results_and_ignores_remote_persons() {
    for (name, case, _, off) in table() {
        let explicit = decide(&case, Some(false));
        assert_eq!(
            view(&explicit),
            off,
            "false: {name} (main d586153's result)"
        );
        let default = decide(&case, None);
        assert_eq!(default, explicit, "default = false: {name}");
        // remote_persons has no effect with the setting off: the whole decision equals the one without it
        let mut no_remote = case.clone();
        no_remote.remote.clear();
        assert_eq!(
            decide(&no_remote, Some(false)),
            explicit,
            "false: remote_persons changes nothing: {name}"
        );
    }
}

#[test]
fn u5b_d3_reasons_with_a_process_and_a_remote_session_and_the_session_count_is_remote_only() {
    // a hit and a remote session, headless: both reasons; the session reason counts the remote persons only
    let case = Case {
        persons: v(&["person1", "person2"]),
        remote: v(&["person1"]),
        procs: v(&["steam"]),
        ..Case::default()
    };
    let got = decide(&case, Some(true));
    assert_eq!(got.state.as_str(), "USER_ACTIVE");
    assert_eq!(got.cap, Some(6));
    let mut r = got.reasons.clone();
    r.sort();
    assert_eq!(r, v(&["1 remote session(s)", "process steam"]), "{got:?}");
}

#[test]
fn u5b_d4_last_active_epoch_set_on_a_remote_user_active_and_kept_when_only_local() {
    let key = mm_decide::LAST_ACTIVE_KEY;
    let remote = Case {
        persons: v(&["person1"]),
        remote: v(&["person1"]),
        ..Case::default()
    };
    let got = decide(&remote, Some(true));
    assert_eq!(got.yield_state.get(key), Some(&json!(NOW_I)), "{got:?}");
    assert_eq!(got.status_value()[key], json!(NOW_I));

    // the next tick only a local session, headless: IDLE_FULL keeps the stored value
    let local = Case {
        persons: v(&["person2"]),
        prev: Some(got.yield_state.clone()),
        ..Case::default()
    };
    let mut later = input(&local);
    later.now = NOW + 30.0;
    let next = user_yield_decide(&later, &settings(Some(true))).unwrap();
    assert_eq!(next.state.as_str(), "IDLE_FULL");
    assert_eq!(
        next.yield_state.get(key),
        Some(&json!(NOW_I)),
        "kept: {next:?}"
    );

    // a local session only, never active: null
    let fresh = decide(
        &Case {
            persons: v(&["person2"]),
            ..Case::default()
        },
        Some(true),
    );
    assert_eq!(fresh.status_value()[key], Value::Null, "{fresh:?}");
    assert!(
        fresh.yield_state.get(key).is_none_or(Value::is_null),
        "{fresh:?}"
    );
}

#[test]
fn u5b_d5_macos_is_unchanged_by_the_setting() {
    let mac = |headless: Option<bool>| {
        let inp = UserYieldInput {
            enabled: true,
            platform: "darwin".into(),
            mac_idle: Some(MacIdleFacts {
                idle_s: Some(10.0),
                console_user: true,
                locked: false,
            }),
            probe_ok: true,
            ceiling: 8,
            now: NOW,
            ..UserYieldInput::default()
        };
        user_yield_decide(&inp, &settings(headless)).unwrap()
    };
    let on = mac(Some(true));
    assert_eq!(on.state.as_str(), "USER_ACTIVE", "{on:?}");
    assert_eq!(on.reasons, v(&["console active"]));
    assert_eq!(on, mac(Some(false)), "macOS: the same decision either way");

    // review U5 N3: an idle Mac with a (stray) remote person and no monitor: remote_persons never counts on macOS
    let idle = |headless: Option<bool>| {
        let inp = UserYieldInput {
            enabled: true,
            platform: "darwin".into(),
            mac_idle: Some(MacIdleFacts {
                idle_s: Some(86_400.0),
                console_user: true,
                locked: false,
            }),
            persons: v(&["person1"]),
            remote_persons: v(&["person1"]),
            probe_ok: true,
            ceiling: 8,
            now: NOW,
            ..UserYieldInput::default()
        };
        user_yield_decide(&inp, &settings(headless)).unwrap()
    };
    let on = idle(Some(true));
    assert_ne!(on.state.as_str(), "USER_ACTIVE", "{on:?}");
    assert!(
        on.reasons.iter().all(|r| !r.contains("session")),
        "no session reason on macOS: {on:?}"
    );
    assert_eq!(
        on,
        idle(Some(false)),
        "macOS idle: the same decision either way"
    );
}
