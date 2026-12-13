// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_slot_hysteresis.py (main 45b4bd5): slot hysteresis at the free-memory border.
//!
//! Free memory that sits at 49-51% around slots.amber_free_pct (50) made the slot count flap. The fix: a GREEN raise
//! also needs free_pct >= amber + slots.raise_free_margin_pct; no raise until slots.raise_hold_after_down_minutes
//! after the last step down; `mm on` / `mm restart --clear-safe` start a fresh self-check window; the refusal is
//! visible; both settings have a default, a range and a schema entry. Plus the review and re-check rounds (invalid
//! stored times, an unreadable controller.json, the clear record's write and read).
//! Synthetic readings and a fixed clock only; launchctl is a fake; no live data, no live install.
//! Each test names its Python source: `// from tests/test_slot_hysteresis.py: Class.test_name`.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::float_cmp
)]

use mm_tests_jobs::slot_trial::NOW;
use mm_tests_parity::api::sup::{Opts, SampleFn, Supervisor, TestClock};
use mm_tests_parity::api::{self, decide, f, faults, num, recover};
use mm_tests_parity::*;
use serde_json::{Map, Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MARGIN: &str = "slots.raise_free_margin_pct";
const HOLD: &str = "slots.raise_hold_after_down_minutes";

/// `settings(**over)`: the defaults with the vectors' machine values (cores 10, floor 3, ceiling 10), plus the two
/// border values of the finding: GREEN at 51% free (slots.green_free_pct 50) and a raise after 5 GREEN minutes.
fn settings(over: &[(&str, Value)]) -> Settings {
    let mut all: Vec<(&str, Value)> = vec![
        ("slots.green_free_pct", json!(50)),
        ("slots.raise_green_minutes", json!(5)),
    ];
    all.extend(over.iter().cloned());
    base_settings(&all)
}

/// `old(**over)`: today's behaviour, margin 0 and hold 0.
fn old(over: &[(&str, Value)]) -> Settings {
    let mut all: Vec<(&str, Value)> = vec![(MARGIN, json!(0)), (HOLD, json!(0))];
    all.extend(over.iter().cloned());
    settings(&all)
}

fn sget(s: &Settings, key: &str) -> f64 {
    num(s.get(key).unwrap()).unwrap()
}

fn free_v(free: Option<f64>) -> Value {
    free.map_or(Value::Null, f)
}

/// `inp(now, mac_state="GREEN", free_pct=80.0, slots=5, **over)`: full demand, every slot busy and work waiting.
/// `kw` may name mac_state, free_pct and slots (the Python named parameters) and any other key (`**over`).
fn inp(now: f64, kw: &[(&str, Value)]) -> Value {
    let get = |k: &str| {
        kw.iter()
            .rev()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.clone())
    };
    let mac = get("mac_state").unwrap_or(json!("GREEN"));
    let free = get("free_pct").unwrap_or(json!(80.0));
    let slots = get("slots").and_then(|v| v.as_i64()).unwrap_or(5);
    let mut d = json!({"now": f(now), "mac_state": mac, "reasons": [], "slots": slots, "busy": slots.max(9),
                       "waiting": 3, "wx_waiting": false, "override": null, "events": [], "free_pct": free});
    for (k, v) in kw {
        if !matches!(*k, "mac_state" | "free_pct" | "slots") {
            d[*k] = v.clone();
        }
    }
    d
}

/// `inp(now, mac_state, free_pct, slots)`.
fn inp4(now: f64, mac: &str, free: Option<f64>, slots: i64) -> Value {
    inp(
        now,
        &[
            ("mac_state", json!(mac)),
            ("free_pct", free_v(free)),
            ("slots", json!(slots)),
        ],
    )
}

/// `calm_state(now)`: a controller that has been GREEN with demand and no change for an hour.
fn calm_state(now: f64) -> Value {
    json!({"last_change": f(now - 3600.0), "green_since": f(now - 3600.0), "demand_since": f(now - 3600.0)})
}

/// `dict(state, **over)`.
fn with(state: &Value, over: &[(&str, Value)]) -> Value {
    let mut st = state.clone();
    for (k, v) in over {
        st[*k] = v.clone();
    }
    st
}

fn decide(state: &Value, i: &Value, s: &Settings) -> Value {
    decide::slot_decide(state, i, s)
}

fn slots_of(r: &Value) -> Option<i64> {
    r["slots"].as_i64()
}

fn held_of(r: &Value) -> Option<String> {
    r["held"].as_str().map(String::from)
}

fn problem_of(r: &Value) -> Option<String> {
    r.get("problem").and_then(Value::as_str).map(String::from)
}

/// `tests/slot_trial_helpers.sample(t, free_pct=...)`.
fn sample(t: f64, free: f64) -> Value {
    json!({"t": f(t), "free_pct": f(free), "swap_used_mb": 100.0, "swap_total_mb": 2048.0, "comp_mb": 300.0,
           "pressure": 1, "seg_pct": 5.0, "load1": 2.0, "load5": 4.0, "sys_pct": 10.0})
}

type Change = (f64, i64, i64, String);

/// `simulate(free_at, s, minutes, tick_s, slots, start)`: one sample per tick, classify on the last 31 minutes,
/// then one slot_decide step. (changes [(t, old, new, why)], states [mac_state per tick], final slots).
fn simulate_with(
    mut free_at: impl FnMut(usize, f64) -> f64,
    s: &Settings,
    minutes: f64,
    tick_s: f64,
    mut slots: i64,
    start: f64,
) -> (Vec<Change>, Vec<String>, i64) {
    let (mut window, mut st, mut changes, mut states): (
        Vec<Value>,
        Value,
        Vec<Change>,
        Vec<String>,
    ) = (Vec::new(), json!({}), Vec::new(), Vec::new());
    for k in 0..(minutes * 60.0 / tick_s) as usize {
        let t = start + k as f64 * tick_s;
        let free = free_at(k, t);
        window.push(sample(t, free));
        window.retain(|x| t - num(&x["t"]).unwrap() <= 1860.0);
        let (mac, reasons, _complete) = decide::classify(&window, s);
        states.push(mac.clone());
        let i = inp(
            t,
            &[
                ("mac_state", json!(mac)),
                ("free_pct", f(free)),
                ("slots", json!(slots)),
                ("reasons", json!(reasons)),
            ],
        );
        let r = decide(&st, &i, s);
        st = r["state"].clone();
        if let Some(n) = slots_of(&r)
            && n != slots
        {
            changes.push((
                t - start,
                slots,
                n,
                r["why"].as_str().unwrap_or("").to_string(),
            ));
            slots = n;
        }
    }
    (changes, states, slots)
}

fn simulate(
    free_at: impl FnMut(usize, f64) -> f64,
    s: &Settings,
) -> (Vec<Change>, Vec<String>, i64) {
    simulate_with(free_at, s, 60.0, 60.0, 6, NOW)
}

/// `border_cycle(k, t)`: a 7-minute cycle, one minute at 49% (AMBER), six at 51% (GREEN).
fn border_cycle(k: usize, _t: f64) -> f64 {
    if k.is_multiple_of(7) { 49.0 } else { 51.0 }
}

/// `jitter(seed, tick_s=10)`: random segments inside 49-51%: 1-2 minutes at 49.0-49.9% (AMBER), then 5-9 minutes
/// at 50.0-51.0% (GREEN), a new random value every tick inside the segment's band (Python's own random numbers).
fn jitter(seed: u32) -> impl FnMut(usize, f64) -> f64 {
    let tick_s = 10i64;
    let mut rnd = PyRandom::new(seed);
    let mut bands: Vec<(f64, f64)> = Vec::new();
    while (bands.len() as i64) * tick_s < 3600 {
        let amber = rnd.randint(1, 2) * 60 / tick_s;
        let green = rnd.randint(5, 9) * 60 / tick_s;
        bands.extend(std::iter::repeat_n((49.0, 49.9), amber as usize));
        bands.extend(std::iter::repeat_n((50.0, 51.0), green as usize));
    }
    let values: Vec<f64> = bands
        .iter()
        .map(|(lo, hi)| mm_base::py::round(rnd.uniform(*lo, *hi), 1))
        .collect();
    move |k, _t| values[k]
}

fn downs(changes: &[Change]) -> Vec<f64> {
    changes
        .iter()
        .filter(|c| c.2 < c.1)
        .map(|c| c.0 / MIN)
        .collect()
}

fn ups(changes: &[Change]) -> Vec<f64> {
    changes
        .iter()
        .filter(|c| c.2 > c.1)
        .map(|c| c.0 / MIN)
        .collect()
}

fn max_changes() -> usize {
    sget(&settings(&[]), "self.max_slot_changes_per_hour") as usize
}

// The fixture's own check: the port of Python's random gives CPython's numbers.
#[test]
fn fixture_pyrandom_matches_cpython() {
    let mut r = PyRandom::new(0);
    let a: Vec<i64> = (0..5).map(|_| r.randint(1, 2)).collect();
    let b: Vec<i64> = (0..3).map(|_| r.randint(5, 9)).collect();
    let c: Vec<f64> = (0..4)
        .map(|_| mm_base::py::round(r.uniform(49.0, 49.9), 1))
        .collect();
    assert_eq!(
        (a, b, c),
        (
            vec![2, 2, 1, 2, 2],
            vec![8, 7, 8],
            vec![49.3, 49.8, 49.2, 49.1]
        )
    );
    assert_eq!(r.random(), 0.1397457849666789);
    let mut r = PyRandom::new(7);
    assert_eq!(
        (r.getrandbits(32), r.getrandbits(32)),
        (1_390_851_128, 4_071_050_724)
    );
}

// ------------------------------------------------------------------------------------------- 1. the oscillation

// from tests/test_slot_hysteresis.py: Oscillation.test_the_fixture_is_the_border_of_the_finding
#[test]
fn oscillation_the_fixture_is_the_border_of_the_finding() {
    let (_, states, _) = simulate(border_cycle, &settings(&[]));
    let mut set: Vec<String> = states;
    set.sort();
    set.dedup();
    assert_eq!(
        set,
        vec!["AMBER", "GREEN"],
        "49% is AMBER and 51% is GREEN with these settings"
    );
}

// from tests/test_slot_hysteresis.py: Oscillation.test_old_behaviour_with_margin_0_and_hold_0_flaps_over_the_limit
#[test]
fn oscillation_old_behaviour_with_margin_0_and_hold_0_flaps_over_the_limit() {
    let (changes, _, _) = simulate(border_cycle, &old(&[]));
    assert_eq!(
        downs(&changes),
        vec![0.0, 7.0, 14.0, 21.0, 28.0, 35.0, 42.0, 49.0, 56.0],
        "{changes:?}"
    );
    assert_eq!(
        ups(&changes),
        vec![6.0, 13.0, 20.0, 27.0, 34.0, 41.0, 48.0, 55.0],
        "{changes:?}"
    );
    assert_eq!(changes.len(), 17);
    assert!(changes.len() > max_changes(), "the finding: over the limit");
    let first: Vec<(i64, i64)> = changes[..2].iter().map(|c| (c.1, c.2)).collect();
    assert_eq!(first, vec![(6, 5), (5, 6)]);
}

// from tests/test_slot_hysteresis.py: Oscillation.test_defaults_give_at_most_3_changes_in_the_hour
#[test]
fn oscillation_defaults_give_at_most_3_changes_in_the_hour() {
    let (changes, _, _final) = simulate(border_cycle, &settings(&[]));
    assert!(changes.len() <= 3, "{changes:?}");
    assert!(
        changes.iter().all(|c| c.2 < c.1),
        "no raise below 55% free: {changes:?}"
    );
}

// from tests/test_slot_hysteresis.py: Oscillation.test_defaults_keep_the_down_steps_of_the_old_behaviour
#[test]
fn oscillation_defaults_keep_the_down_steps_of_the_old_behaviour() {
    let (new, _, _) = simulate(border_cycle, &settings(&[]));
    let (before, _, _) = simulate(border_cycle, &old(&[]));
    let got: Vec<(f64, i64, i64)> = new.iter().map(|c| (c.0, c.1, c.2)).collect();
    assert_eq!(
        got,
        vec![(0.0, 6, 5), (7.0 * MIN, 5, 4), (14.0 * MIN, 4, 3)]
    );
    let whys: Vec<&String> = new.iter().map(|c| &c.3).collect();
    let old_whys: Vec<&String> = before
        .iter()
        .filter(|c| c.2 < c.1)
        .map(|c| &c.3)
        .take(3)
        .collect();
    assert_eq!(whys, old_whys, "the same AMBER why text");
}

// from tests/test_slot_hysteresis.py: Oscillation.test_random_free_memory_between_49_and_51_gives_at_most_3_changes
#[test]
fn oscillation_random_free_memory_between_49_and_51_gives_at_most_3_changes() {
    for seed in 0..20 {
        let (changes, states, _) = simulate_with(jitter(seed), &settings(&[]), 60.0, 10.0, 6, NOW);
        assert!(states.iter().any(|s| s == "AMBER"), "seed {seed}");
        assert!(changes.len() <= 3, "seed {seed}: {changes:?}");
        assert!(
            changes.iter().all(|c| c.2 < c.1),
            "seed {seed}: {changes:?}"
        );
    }
}

// from tests/test_slot_hysteresis.py: Oscillation.test_random_border_with_margin_0_and_hold_0_still_raises
#[test]
fn oscillation_random_border_with_margin_0_and_hold_0_still_raises() {
    let mut counts = Vec::new();
    for seed in 0..20 {
        let (changes, _, _) = simulate_with(jitter(seed), &old(&[]), 60.0, 10.0, 6, NOW);
        assert!(changes.iter().any(|c| c.2 > c.1), "seed {seed}");
        counts.push(changes.len());
    }
    assert!(*counts.iter().min().unwrap() >= 10, "{counts:?}");
    assert!(*counts.iter().max().unwrap() > max_changes(), "{counts:?}");
}

// from tests/test_slot_hysteresis.py: Oscillation.test_margin_alone_or_hold_alone
#[test]
fn oscillation_margin_alone_or_hold_alone() {
    let (only_margin, _, _) = simulate(border_cycle, &settings(&[(HOLD, json!(0))]));
    assert!(only_margin.iter().all(|c| c.2 < c.1), "{only_margin:?}");
    assert!(only_margin.len() <= 3);
    let (only_hold, _, _) = simulate(border_cycle, &settings(&[(MARGIN, json!(0))]));
    // At the floor (3) an AMBER minute is no step down, so the hold runs from the last real step down:
    // downs at 0, 7, 14 (floor); raise at 34 (hold 14+15=29, GREEN since 29 + 5 min); down at 35; raise at 55
    // (hold 35+15=50, GREEN since 50 + 5 min); down at 56.
    let got: Vec<(f64, i64, i64)> = only_hold.iter().map(|c| (c.0 / MIN, c.1, c.2)).collect();
    assert_eq!(
        got,
        vec![
            (0.0, 6, 5),
            (7.0, 5, 4),
            (14.0, 4, 3),
            (34.0, 3, 4),
            (35.0, 4, 3),
            (55.0, 3, 4),
            (56.0, 4, 3)
        ]
    );
    assert!(only_hold.len() <= max_changes());
}

// from tests/test_slot_hysteresis.py: Oscillation.test_a_slower_cycle_with_margin_0_raises_only_after_the_hold
#[test]
fn oscillation_a_slower_cycle_with_margin_0_raises_only_after_the_hold() {
    let (changes, _, _) = simulate(
        |k, _| if k.is_multiple_of(20) { 49.0 } else { 51.0 },
        &settings(&[(MARGIN, json!(0))]),
    );
    assert_eq!(downs(&changes), vec![0.0, 20.0, 40.0]);
    assert_eq!(
        ups(&changes),
        vec![15.0, 35.0, 55.0],
        "15 minutes after each down, not 5"
    );
}

// ------------------------------------------------------------------------------------------- 1. the raise margin

/// `RaiseMargin.decide(free, s=None, state=None, **over)`.
fn rm_decide(
    free: Option<f64>,
    s: Option<&Settings>,
    state: Option<&Value>,
    over: &[(&str, Value)],
) -> Value {
    let default_s = settings(&[]);
    let st = state.cloned().unwrap_or_else(|| calm_state(NOW));
    let mut kw: Vec<(&str, Value)> = vec![("free_pct", free_v(free))];
    kw.extend(over.iter().cloned());
    decide(&st, &inp(NOW, &kw), s.unwrap_or(&default_s))
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_defaults
#[test]
fn raise_margin_defaults() {
    let d = api::settings::defaults();
    assert_eq!((num(&d[MARGIN]), num(&d[HOLD])), (Some(5.0), Some(15.0)));
    assert_eq!(api::settings::validate(&d), Vec::<String>::new());
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_raise_at_55_and_not_under
#[test]
fn raise_margin_raise_at_55_and_not_under() {
    for (free, want) in [
        (51.0, None),
        (54.0, None),
        (54.9, None),
        (54.99, None),
        (55.0, Some(6)),
        (55.1, Some(6)),
        (80.0, Some(6)),
    ] {
        assert_eq!(
            slots_of(&rm_decide(Some(free), None, None, &[])),
            want,
            "free {free}"
        );
    }
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_margin_follows_amber_free_pct
#[test]
fn raise_margin_margin_follows_amber_free_pct() {
    let s = settings(&[
        ("slots.amber_free_pct", json!(40)),
        ("slots.red_free_pct", json!(30)),
        ("slots.green_free_pct", json!(40)),
    ]);
    assert_eq!(slots_of(&rm_decide(Some(44.9), Some(&s), None, &[])), None);
    assert_eq!(
        slots_of(&rm_decide(Some(45.0), Some(&s), None, &[])),
        Some(6)
    );
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_own_margin_value
#[test]
fn raise_margin_own_margin_value() {
    for (margin, edge) in [(1, 51.0), (10, 60.0), (50, 100.0)] {
        let s = settings(&[(MARGIN, json!(margin))]);
        assert_eq!(
            slots_of(&rm_decide(Some(edge), Some(&s), None, &[])),
            Some(6),
            "margin {margin}"
        );
        assert_eq!(
            slots_of(&rm_decide(Some(edge - 0.1), Some(&s), None, &[])),
            None,
            "margin {margin}"
        );
    }
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_margin_0_has_no_free_check_of_its_own
#[test]
fn raise_margin_margin_0_has_no_free_check_of_its_own() {
    // Margin 0 = today's behaviour: slot_decide does not check free memory (classify alone decides GREEN), so a
    // GREEN input raises at any free value, also under slots.amber_free_pct.
    let s = settings(&[(MARGIN, json!(0))]);
    for free in [Some(49.9), Some(50.0), Some(20.0), None] {
        let r = rm_decide(free, Some(&s), None, &[]);
        assert_eq!(
            (slots_of(&r), held_of(&r)),
            (Some(6), None),
            "free {free:?}"
        );
    }
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_margin_0_is_the_old_rule
#[test]
fn raise_margin_margin_0_is_the_old_rule() {
    let s = settings(&[(MARGIN, json!(0)), (HOLD, json!(0))]);
    assert_eq!(
        slots_of(&rm_decide(Some(50.0), Some(&s), None, &[])),
        Some(6)
    );
    assert_eq!(
        slots_of(&rm_decide(Some(51.0), Some(&s), None, &[])),
        Some(6)
    );
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_unknown_free_memory_gives_no_raise
#[test]
fn raise_margin_unknown_free_memory_gives_no_raise() {
    for margin in [1, 5, 50] {
        let r = rm_decide(None, Some(&settings(&[(MARGIN, json!(margin))])), None, &[]);
        assert_eq!(slots_of(&r), None, "margin {margin}");
        assert_eq!(
            held_of(&r).as_deref(),
            Some("raise held: free memory unknown"),
            "margin {margin}"
        );
    }
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_margin_0_with_unknown_free_memory_is_todays_raise
#[test]
fn raise_margin_margin_0_with_unknown_free_memory_is_todays_raise() {
    let s = settings(&[(MARGIN, json!(0)), (HOLD, json!(0))]);
    assert_eq!(slots_of(&rm_decide(None, Some(&s), None, &[])), Some(6));
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_a_missing_free_pct_key_is_unknown_too
#[test]
fn raise_margin_a_missing_free_pct_key_is_unknown_too() {
    let mut i = inp(NOW, &[]);
    i.as_object_mut().unwrap().remove("free_pct");
    let r = decide(&calm_state(NOW), &i, &settings(&[]));
    assert_eq!(
        (slots_of(&r), held_of(&r).as_deref()),
        (None, Some("raise held: free memory unknown"))
    );
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_margin_never_stops_a_raise_for_other_reasons_only
#[test]
fn raise_margin_margin_never_stops_a_raise_for_other_reasons_only() {
    assert_eq!(slots_of(&rm_decide(Some(99.0), None, None, &[])), Some(6));
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_the_old_raise_rules_still_apply_above_the_margin
#[test]
fn raise_margin_the_old_raise_rules_still_apply_above_the_margin() {
    let st = calm_state(NOW);
    let d = |over: &[(&str, Value)], state: Option<&Value>| {
        slots_of(&rm_decide(Some(80.0), None, state, over))
    };
    assert_eq!(d(&[("waiting", json!(0))], None), None, "no demand");
    assert_eq!(
        d(&[("wx_waiting", json!(true))], None),
        None,
        "a wide job waits"
    );
    assert_eq!(d(&[("slots", json!(10))], None), None, "at the ceiling");
    assert_eq!(
        d(&[("mac_state", json!("STEADY"))], None),
        None,
        "STEADY never raises"
    );
    assert_eq!(
        d(&[], Some(&with(&st, &[("last_red", f(NOW - 600.0))]))),
        None,
        "held after RED"
    );
    assert_eq!(
        d(&[], Some(&with(&st, &[("last_change", f(NOW - 60.0))]))),
        None,
        "a change 1 min ago"
    );
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_held_text_for_free_memory_under_the_margin
#[test]
fn raise_margin_held_text_for_free_memory_under_the_margin() {
    let r = rm_decide(Some(52.0), None, None, &[]);
    assert_eq!(
        (slots_of(&r), held_of(&r).as_deref()),
        (
            None,
            Some("raise held: free 52% < 55% (amber 50% + margin 5%)")
        )
    );
    let s = settings(&[(MARGIN, json!(10))]);
    assert_eq!(
        held_of(&rm_decide(Some(51.0), Some(&s), None, &[])).as_deref(),
        Some("raise held: free 51% < 60% (amber 50% + margin 10%)")
    );
    assert_eq!(
        held_of(&rm_decide(Some(54.6), None, None, &[])).as_deref(),
        Some("raise held: free 54.6% < 55% (amber 50% + margin 5%)"),
        "%g: a fraction is shown, never rounded up to the border"
    );
    let s = settings(&[
        (MARGIN, json!(2.5)),
        ("slots.amber_free_pct", json!(47.5)),
        ("slots.red_free_pct", json!(30)),
    ]);
    assert_eq!(
        held_of(&rm_decide(Some(49.5), Some(&s), None, &[])).as_deref(),
        Some("raise held: free 49.5% < 50% (amber 47.5% + margin 2.5%)")
    );
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_held_is_none_on_a_raise_and_when_an_old_rule_refuses
#[test]
fn raise_margin_held_is_none_on_a_raise_and_when_an_old_rule_refuses() {
    assert_eq!(held_of(&rm_decide(Some(80.0), None, None, &[])), None);
    for over in [
        ("waiting", json!(0)),
        ("wx_waiting", json!(true)),
        ("slots", json!(10)),
        ("mac_state", json!("STEADY")),
        ("mac_state", json!("AMBER")),
        ("mac_state", json!("RED")),
    ] {
        let r = rm_decide(Some(51.0), None, None, std::slice::from_ref(&over));
        assert_eq!(held_of(&r), None, "{over:?}");
    }
    let st = with(&calm_state(NOW), &[("last_red", f(NOW - 600.0))]);
    assert_eq!(held_of(&rm_decide(Some(51.0), None, Some(&st), &[])), None);
    let st = with(&calm_state(NOW), &[("last_change", f(NOW - 60.0))]);
    assert_eq!(held_of(&rm_decide(Some(51.0), None, Some(&st), &[])), None);
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_held_key_is_always_present
#[test]
fn raise_margin_held_key_is_always_present() {
    for (free, state) in [
        (80.0, "GREEN"),
        (51.0, "GREEN"),
        (49.0, "AMBER"),
        (30.0, "RED"),
    ] {
        let r = decide(
            &calm_state(NOW),
            &inp4(NOW, state, Some(free), 6),
            &settings(&[]),
        );
        assert!(r.as_object().unwrap().contains_key("held"), "{state}: {r}");
    }
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_a_hold_does_not_count_as_a_change
#[test]
fn raise_margin_a_hold_does_not_count_as_a_change() {
    let st = calm_state(NOW);
    let r = rm_decide(Some(52.0), None, Some(&st), &[]);
    assert_eq!(num(&r["state"]["last_change"]), num(&st["last_change"]));
    assert!(r["state"].get("last_down").is_none());
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_unknown_comes_before_free_and_free_before_down
#[test]
fn raise_margin_unknown_comes_before_free_and_free_before_down() {
    let st = with(&calm_state(NOW), &[("last_down", f(NOW - 6.0 * MIN))]);
    assert_eq!(
        held_of(&rm_decide(None, None, Some(&st), &[])).as_deref(),
        Some("raise held: free memory unknown")
    );
    assert!(
        held_of(&rm_decide(Some(52.0), None, Some(&st), &[]))
            .unwrap_or_default()
            .starts_with("raise held: free 52% < 55%")
    );
    assert_eq!(
        held_of(&rm_decide(Some(60.0), None, Some(&st), &[])).as_deref(),
        Some("raise held: 6 min since the last step down < 15 min")
    );
}

// from tests/test_slot_hysteresis.py: RaiseMargin.test_one_step_at_a_time
#[test]
fn raise_margin_one_step_at_a_time() {
    assert_eq!(
        slots_of(&rm_decide(Some(90.0), None, None, &[("slots", json!(7))])),
        Some(8)
    );
}

// ------------------------------------------------------------------------------------------- 2. the hold after a down

/// `HoldAfterDown.after_down(s, down_at, minutes, free)`: a step down at `down_at`, then GREEN with demand and free
/// memory above the margin.
fn after_down(s: &Settings, down_at: f64, minutes: &[f64], free: f64) -> Vec<(f64, Option<i64>)> {
    let st = json!({"last_change": f(down_at), "last_down": f(down_at), "green_since": f(down_at),
                    "demand_since": f(down_at - 3600.0)});
    minutes
        .iter()
        .map(|m| {
            (
                *m,
                slots_of(&decide(
                    &st,
                    &inp(down_at + m * MIN, &[("free_pct", f(free))]),
                    s,
                )),
            )
        })
        .collect()
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_no_raise_for_15_minutes_after_a_down
#[test]
fn hold_after_down_no_raise_for_15_minutes_after_a_down() {
    let got = after_down(
        &settings(&[]),
        NOW,
        &[5.0, 10.0, 14.0, 14.99, 15.0, 16.0],
        60.0,
    );
    assert_eq!(
        got,
        vec![
            (5.0, None),
            (10.0, None),
            (14.0, None),
            (14.99, None),
            (15.0, Some(6)),
            (16.0, Some(6))
        ]
    );
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_held_text_for_the_hold
#[test]
fn hold_after_down_held_text_for_the_hold() {
    let st = json!({"last_change": f(NOW), "last_down": f(NOW), "green_since": f(NOW), "demand_since": f(NOW - 3600.0)});
    let r = decide(
        &st,
        &inp(NOW + 6.0 * MIN, &[("free_pct", f(60.0))]),
        &settings(&[]),
    );
    assert_eq!(
        (slots_of(&r), held_of(&r).as_deref()),
        (
            None,
            Some("raise held: 6 min since the last step down < 15 min")
        )
    );
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_the_hold_counts_from_the_last_down_through_the_controller
#[test]
fn hold_after_down_the_hold_counts_from_the_last_down_through_the_controller() {
    // AMBER steps down at t=0; GREEN at 60% from t=1 min: the raise comes at t=15 min, not at t=5 min.
    let s = settings(&[]);
    let r = decide(&calm_state(NOW), &inp4(NOW, "AMBER", Some(49.0), 6), &s);
    assert_eq!(slots_of(&r), Some(5));
    let (mut st, slots) = (r["state"].clone(), 5);
    let mut raised = None;
    for k in 1..31 {
        let t = NOW + f64::from(k) * MIN;
        let r = decide(&st, &inp4(t, "GREEN", Some(60.0), slots), &s);
        st = r["state"].clone();
        if let Some(n) = slots_of(&r) {
            raised = Some((k, n));
            break;
        }
    }
    assert_eq!(raised, Some((15, 6)));
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_own_hold_value
#[test]
fn hold_after_down_own_hold_value() {
    for (hold, edge) in [(30, 30.0), (60, 60.0), (240, 240.0)] {
        let got = after_down(
            &settings(&[(HOLD, json!(hold))]),
            NOW,
            &[edge - 0.5, edge],
            60.0,
        );
        assert_eq!(
            got,
            vec![(edge - 0.5, None), (edge, Some(6))],
            "hold {hold}"
        );
    }
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_hold_0_leaves_the_old_wait
#[test]
fn hold_after_down_hold_0_leaves_the_old_wait() {
    let got = after_down(&settings(&[(HOLD, json!(0))]), NOW, &[4.9, 5.0], 60.0);
    assert_eq!(
        got,
        vec![(4.9, None), (5.0, Some(6))],
        "slots.raise_green_minutes (5) alone"
    );
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_the_longer_rule_wins
#[test]
fn hold_after_down_the_longer_rule_wins() {
    let got = after_down(
        &settings(&[("slots.raise_green_minutes", json!(20))]),
        NOW,
        &[15.0, 19.9, 20.0],
        60.0,
    );
    assert_eq!(
        got,
        vec![(15.0, None), (19.9, None), (20.0, Some(6))],
        "raise_green_minutes 20 > hold 15"
    );
    let s = settings(&[("slots.hold_after_red_minutes", json!(30))]);
    let st = json!({"last_change": f(NOW), "last_down": f(NOW), "last_red": f(NOW), "green_since": f(NOW),
                    "demand_since": f(NOW - 3600.0)});
    assert_eq!(
        slots_of(&decide(
            &st,
            &inp(NOW + 15.0 * MIN, &[("free_pct", f(60.0))]),
            &s
        )),
        None,
        "red hold 30"
    );
    assert_eq!(
        slots_of(&decide(
            &st,
            &inp(NOW + 30.0 * MIN, &[("free_pct", f(60.0))]),
            &s
        )),
        Some(6)
    );
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_no_down_ever_means_no_hold
#[test]
fn hold_after_down_no_down_ever_means_no_hold() {
    let st = calm_state(NOW);
    assert!(st.get("last_down").is_none());
    assert_eq!(
        slots_of(&decide(
            &st,
            &inp(NOW, &[("free_pct", f(60.0))]),
            &settings(&[])
        )),
        Some(6)
    );
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_an_old_down_does_not_hold
#[test]
fn hold_after_down_an_old_down_does_not_hold() {
    let st = with(&calm_state(NOW), &[("last_down", f(NOW - 3600.0))]);
    assert_eq!(
        slots_of(&decide(
            &st,
            &inp(NOW, &[("free_pct", f(60.0))]),
            &settings(&[])
        )),
        Some(6)
    );
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_a_later_down_restarts_the_hold
#[test]
fn hold_after_down_a_later_down_restarts_the_hold() {
    let s = settings(&[]);
    let st = json!({"last_change": f(NOW), "last_down": f(NOW), "green_since": null, "demand_since": f(NOW - 3600.0)});
    let r = decide(&st, &inp4(NOW + 10.0 * MIN, "AMBER", Some(49.0), 5), &s);
    assert_eq!(slots_of(&r), Some(4));
    let mut st = r["state"].clone();
    for (m, want) in [(15.0, None), (20.0, None), (24.9, None), (25.0, Some(5))] {
        let got = decide(
            &st,
            &inp(NOW + m * MIN, &[("free_pct", f(60.0)), ("slots", json!(4))]),
            &s,
        );
        st = got["state"].clone();
        assert_eq!(slots_of(&got), want, "minute {m}");
    }
}

// from tests/test_slot_hysteresis.py: HoldAfterDown.test_a_raise_does_not_start_a_hold
#[test]
fn hold_after_down_a_raise_does_not_start_a_hold() {
    let s = settings(&[]);
    let r = decide(
        &calm_state(NOW),
        &inp(NOW, &[("free_pct", f(60.0)), ("slots", json!(5))]),
        &s,
    );
    assert_eq!(slots_of(&r), Some(6));
    let r2 = decide(
        &r["state"],
        &inp(
            NOW + 5.0 * MIN,
            &[("free_pct", f(60.0)), ("slots", json!(6))],
        ),
        &s,
    );
    assert_eq!(
        slots_of(&r2),
        Some(7),
        "the next raise after raise_green_minutes, no 15-minute hold"
    );
}

// ------------------------------------------------------------------------------------------- unchanged paths

// from tests/test_slot_hysteresis.py: Unchanged.test_amber_steps_down_at_once_during_a_hold_and_under_the_margin
#[test]
fn unchanged_amber_steps_down_at_once_during_a_hold_and_under_the_margin() {
    let s = settings(&[]);
    let st = json!({"last_change": f(NOW - 3.0 * MIN), "last_down": f(NOW - 3.0 * MIN), "green_since": null});
    for free in [Some(49.0), None] {
        let i = inp(
            NOW,
            &[
                ("mac_state", json!("AMBER")),
                ("free_pct", free_v(free)),
                ("slots", json!(6)),
                ("reasons", json!(["free 49% < 50%"])),
            ],
        );
        let r = decide(&st, &i, &s);
        assert_eq!(slots_of(&r), Some(5), "free {free:?}");
        assert!(
            r["why"].as_str().unwrap_or("").starts_with("AMBER: "),
            "{}",
            r["why"]
        );
    }
}

// from tests/test_slot_hysteresis.py: Unchanged.test_amber_step_interval_is_unchanged
#[test]
fn unchanged_amber_step_interval_is_unchanged() {
    let s = settings(&[]);
    for (gap, want) in [(60.0, None), (119.0, None), (120.0, Some(5))] {
        let st = json!({"last_change": f(NOW - gap), "last_down": f(NOW - gap)});
        assert_eq!(
            slots_of(&decide(&st, &inp4(NOW, "AMBER", Some(49.0), 6), &s)),
            want,
            "gap {gap}"
        );
    }
}

// from tests/test_slot_hysteresis.py: Unchanged.test_amber_stops_at_the_floor
#[test]
fn unchanged_amber_stops_at_the_floor() {
    assert_eq!(
        slots_of(&decide(
            &json!({}),
            &inp4(NOW, "AMBER", Some(49.0), 3),
            &settings(&[])
        )),
        None
    );
}

// from tests/test_slot_hysteresis.py: Unchanged.test_timing_failure_still_steps_down
#[test]
fn unchanged_timing_failure_still_steps_down() {
    let i = inp(
        NOW,
        &[
            ("mac_state", json!("STEADY")),
            ("free_pct", f(60.0)),
            ("slots", json!(6)),
            ("events", json!(["timing-failure"])),
        ],
    );
    assert_eq!(
        slots_of(&decide(&calm_state(NOW), &i, &settings(&[]))),
        Some(5)
    );
}

// from tests/test_slot_hysteresis.py: Unchanged.test_red_goes_to_the_floor_during_a_hold_and_with_unknown_free_memory
#[test]
fn unchanged_red_goes_to_the_floor_during_a_hold_and_with_unknown_free_memory() {
    let s = settings(&[]);
    let st = json!({"last_change": f(NOW - 60.0), "last_down": f(NOW - 60.0)});
    for free in [Some(30.0), None, Some(80.0)] {
        let i = inp(
            NOW,
            &[
                ("mac_state", json!("RED")),
                ("free_pct", free_v(free)),
                ("slots", json!(8)),
                ("reasons", json!(["free 30% < 35%"])),
            ],
        );
        let r = decide(&st, &i, &s);
        assert_eq!(
            (slots_of(&r), r["why"].as_str()),
            (Some(3), Some("RED: free 30% < 35%")),
            "free {free:?}"
        );
    }
}

// from tests/test_slot_hysteresis.py: Unchanged.test_red_same_as_old_settings
#[test]
fn unchanged_red_same_as_old_settings() {
    for s in [settings(&[]), old(&[])] {
        let i = inp(
            NOW,
            &[
                ("mac_state", json!("RED")),
                ("free_pct", f(30.0)),
                ("slots", json!(7)),
                ("reasons", json!(["x"])),
            ],
        );
        assert_eq!(slots_of(&decide(&calm_state(NOW), &i, &s)), Some(3));
    }
}

// from tests/test_slot_hysteresis.py: Unchanged.test_pin_raises_during_the_hold_and_under_the_margin
#[test]
fn unchanged_pin_raises_during_the_hold_and_under_the_margin() {
    let pin = json!({"slots": 7, "until": f(NOW + 600.0), "reason": "test"});
    let st = json!({"last_change": f(NOW - 60.0), "last_down": f(NOW - 60.0)});
    for free in [Some(51.0), None] {
        let i = inp(
            NOW,
            &[
                ("mac_state", json!("STEADY")),
                ("free_pct", free_v(free)),
                ("slots", json!(4)),
                ("override", pin.clone()),
            ],
        );
        let r = decide(&st, &i, &settings(&[]));
        assert_eq!(
            (slots_of(&r), r["why"].as_str()),
            (Some(7), Some("pin: test")),
            "free {free:?}"
        );
    }
}

// from tests/test_slot_hysteresis.py: Unchanged.test_pin_still_caps_and_red_still_beats_the_pin
#[test]
fn unchanged_pin_still_caps_and_red_still_beats_the_pin() {
    let pin = json!({"slots": 5, "until": f(NOW + 600.0), "reason": "cap"});
    let i = inp(
        NOW,
        &[
            ("mac_state", json!("GREEN")),
            ("free_pct", f(80.0)),
            ("slots", json!(5)),
            ("override", pin.clone()),
        ],
    );
    assert_eq!(
        slots_of(&decide(&calm_state(NOW), &i, &settings(&[]))),
        None,
        "GREEN at the pin: no raise above it"
    );
    let i = inp(
        NOW,
        &[
            ("mac_state", json!("RED")),
            ("free_pct", f(80.0)),
            ("slots", json!(5)),
            ("override", pin),
        ],
    );
    assert_eq!(
        slots_of(&decide(&calm_state(NOW), &i, &settings(&[]))),
        Some(3)
    );
}

// from tests/test_slot_hysteresis.py: Unchanged.test_expired_pin_falls_back_to_the_new_raise_rules
#[test]
fn unchanged_expired_pin_falls_back_to_the_new_raise_rules() {
    let pin = json!({"slots": 7, "until": f(NOW - 1.0), "reason": "old"});
    let i = inp(
        NOW,
        &[
            ("mac_state", json!("GREEN")),
            ("free_pct", f(51.0)),
            ("slots", json!(5)),
            ("override", pin),
        ],
    );
    assert_eq!(
        slots_of(&decide(&calm_state(NOW), &i, &settings(&[]))),
        None,
        "51% is under the margin"
    );
}

// from tests/test_slot_hysteresis.py: Unchanged.test_state_is_not_changed_in_place
#[test]
fn unchanged_state_is_not_changed_in_place() {
    // The Rust API takes the state by reference (it cannot change it); the case keeps the Python check.
    let st = json!({"last_change": f(NOW - 60.0), "last_down": f(NOW - 60.0)});
    let copy = st.clone();
    let _ = decide(&st, &inp(NOW, &[("free_pct", f(51.0))]), &settings(&[]));
    assert_eq!(st, copy);
}

// ------------------------------------------------------------------------------------------- 5. settings

/// `SettingsRanges.problems(key, value)`.
fn problems(key: &str, value: Value) -> Vec<String> {
    let mut flat = api::settings::defaults();
    flat.insert(key.to_string(), value);
    api::settings::validate(&flat)
        .into_iter()
        .filter(|p| p.starts_with(key))
        .collect()
}

// from tests/test_slot_hysteresis.py: SettingsRanges.test_margin_range_0_to_50
#[test]
fn settings_ranges_margin_range_0_to_50() {
    for v in [json!(0), json!(1), json!(5), json!(25), json!(50)] {
        assert_eq!(problems(MARGIN, v.clone()), Vec::<String>::new(), "{v}");
    }
    for v in [
        json!(-1),
        json!(-0.1),
        json!(50.1),
        json!(51),
        json!(100),
        json!("5"),
        json!(true),
        Value::Null,
    ] {
        assert_eq!(problems(MARGIN, v.clone()).len(), 1, "{v}");
    }
}

// from tests/test_slot_hysteresis.py: SettingsRanges.test_hold_range_0_to_240
#[test]
fn settings_ranges_hold_range_0_to_240() {
    for v in [json!(0), json!(1), json!(15), json!(240)] {
        assert_eq!(problems(HOLD, v.clone()), Vec::<String>::new(), "{v}");
    }
    for v in [
        json!(-1),
        json!(240.5),
        json!(241),
        json!(1000),
        json!("15"),
        json!(false),
        Value::Null,
    ] {
        assert_eq!(problems(HOLD, v.clone()).len(), 1, "{v}");
    }
}

// from tests/test_slot_hysteresis.py: SettingsRanges.test_a_missing_key_is_a_problem
#[test]
fn settings_ranges_a_missing_key_is_a_problem() {
    for key in [MARGIN, HOLD] {
        let mut flat = api::settings::defaults();
        flat.remove(key);
        assert!(
            api::settings::validate(&flat).contains(&format!("{key}: missing")),
            "{key}"
        );
    }
}

// from tests/test_slot_hysteresis.py: SettingsRanges.test_schema_file_has_both_with_range
#[test]
fn settings_ranges_schema_file_has_both_with_range() {
    let schema = read_json(
        &mm_tests_jobs::code_dir()
            .join("schemas")
            .join("settings.schema.json"),
    );
    for (key, hi) in [(MARGIN, 50.0), (HOLD, 240.0)] {
        assert!(
            schema["required"].as_array().unwrap().contains(&json!(key)),
            "{key}"
        );
        let p = &schema["properties"][key];
        assert_eq!(
            (num(&p["minimum"]), num(&p["maximum"])),
            (Some(0.0), Some(hi)),
            "{key}"
        );
        assert!(
            matches!(p["type"].as_str(), Some("number" | "integer")),
            "{key}: {p}"
        );
    }
}

/// `{"slots.cores": 10, "slots.floor": 3, "slots.ceiling": 10, **over}` (the settings.toml of the file tests).
fn machine<'a>(over: &[(&'a str, Value)]) -> Vec<(&'a str, Value)> {
    let mut all: Vec<(&'a str, Value)> = vec![
        ("slots.cores", json!(10)),
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(10)),
    ];
    all.extend(over.iter().cloned());
    all
}

// from tests/test_slot_hysteresis.py: SettingsFile.test_a_bad_value_in_settings_toml_is_refused
#[test]
fn settings_file_a_bad_value_in_settings_toml_is_refused() {
    let td = temp_data("t6-settings-bad");
    for (key, bad) in [(MARGIN, 51), (MARGIN, -1), (HOLD, 241), (HOLD, -1)] {
        td.write_settings(&machine(&[(key, json!(bad))]));
        let (problem, _) = api::settings::load_file();
        assert!(
            problem.as_deref().is_some_and(|p| p.contains(key)),
            "{key}={bad}: {problem:?}"
        );
    }
}

// from tests/test_slot_hysteresis.py: SettingsFile.test_good_values_load
#[test]
fn settings_file_good_values_load() {
    let td = temp_data("t6-settings-good");
    td.write_settings(&machine(&[(MARGIN, json!(0)), (HOLD, json!(240))]));
    let (problem, values) = api::settings::load_file();
    assert!(problem.is_none(), "{problem:?}");
    let v = values.unwrap();
    assert_eq!((sget(&v, MARGIN), sget(&v, HOLD)), (0.0, 240.0));
}

// from tests/test_slot_hysteresis.py: SettingsFile.test_settings_show_lists_both_with_their_defaults
#[test]
fn settings_file_settings_show_lists_both_with_their_defaults() {
    let td = temp_data("t6-settings-show");
    let r = mm(&td, &["settings", "show", "slots"], &[]);
    assert_eq!(r.rc, 0, "{}", r.stderr);
    for (key, default) in [(MARGIN, "5"), (HOLD, "15")] {
        let line: Vec<&str> = splitlines(&r.stdout)
            .into_iter()
            .filter(|l| l.starts_with(&format!("{key}=")))
            .collect();
        assert_eq!(
            line,
            vec![format!("{key}={default} default={default} differs=no")],
            "{}",
            r.stdout
        );
    }
}

// ------------------------------------------------------------------------------------------- 3. the self-check window

/// `SelfCheckWindow.check(changes, cleared_at, now=NOW, **over)`: the action.
fn check(changes: &[f64], cleared_at: Option<f64>, over: &[(&str, Value)]) -> Value {
    let s = settings(over);
    let inp = json!({"now": f(NOW), "slot_changes": changes.iter().map(|t| f(*t)).collect::<Vec<_>>(),
                     "cleared_at": free_v(cleared_at), "data_writable": true, "data_free_mb": 10000});
    decide::self_check(&inp, &s)
}

fn action(r: &Value) -> &str {
    r["action"].as_str().unwrap_or("")
}

fn back(step: f64, n: usize, from: f64) -> Vec<f64> {
    (0..n).map(|k| from - step * k as f64).collect()
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_no_clear_counts_the_whole_hour
#[test]
fn self_check_window_no_clear_counts_the_whole_hour() {
    assert_eq!(action(&check(&back(60.0, 13, NOW), None, &[])), "safe");
    assert_eq!(action(&check(&back(60.0, 12, NOW), None, &[])), "ok");
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_changes_before_the_clear_do_not_count
#[test]
fn self_check_window_changes_before_the_clear_do_not_count() {
    let old = back(60.0, 20, NOW - 600.0);
    assert_eq!(action(&check(&old, Some(NOW - 300.0), &[])), "ok");
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_changes_after_the_clear_still_count
#[test]
fn self_check_window_changes_after_the_clear_still_count() {
    let old = back(60.0, 20, NOW - 1800.0);
    let after12 = back(10.0, 12, NOW);
    let after13 = back(10.0, 13, NOW);
    let both = |a: &[f64]| [old.as_slice(), a].concat();
    assert_eq!(
        action(&check(&both(&after12), Some(NOW - 1000.0), &[])),
        "ok",
        "12 after the clear: at the limit"
    );
    let r = check(&both(&after13), Some(NOW - 1000.0), &[]);
    assert_eq!(action(&r), "safe");
    assert!(
        r["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x.as_str().unwrap_or("").contains("changed 13 times")),
        "{}",
        r["reasons"]
    );
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_a_change_at_the_clear_time_does_not_count
#[test]
fn self_check_window_a_change_at_the_clear_time_does_not_count() {
    let cleared = NOW - 1000.0;
    let twelve = back(10.0, 12, NOW);
    assert_eq!(
        action(&check(
            &[vec![cleared], twelve.clone()].concat(),
            Some(cleared),
            &[]
        )),
        "ok"
    );
    assert_eq!(
        action(&check(
            &[vec![cleared + 0.001], twelve].concat(),
            Some(cleared),
            &[]
        )),
        "safe"
    );
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_the_hour_still_applies_after_a_clear
#[test]
fn self_check_window_the_hour_still_applies_after_a_clear() {
    let changes = [back(1.0, 5, NOW - 3600.0), back(10.0, 12, NOW)].concat();
    assert_eq!(
        action(&check(&changes, Some(NOW - 7200.0), &[])),
        "ok",
        "an old clear widens nothing"
    );
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_a_clear_in_the_future_is_not_used
#[test]
fn self_check_window_a_clear_in_the_future_is_not_used() {
    assert_eq!(
        action(&check(&back(60.0, 13, NOW), Some(NOW + 600.0), &[])),
        "safe"
    );
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_own_limit_applies_after_the_clear
#[test]
fn self_check_window_own_limit_applies_after_the_clear() {
    let after = back(10.0, 5, NOW);
    let lim = "self.max_slot_changes_per_hour";
    assert_eq!(
        action(&check(&after, Some(NOW - 1000.0), &[(lim, json!(4))])),
        "safe"
    );
    assert_eq!(
        action(&check(&after, Some(NOW - 1000.0), &[(lim, json!(5))])),
        "ok"
    );
}

// from tests/test_slot_hysteresis.py: SelfCheckWindow.test_in_safe_mode_the_answer_is_alert_not_safe
#[test]
fn self_check_window_in_safe_mode_the_answer_is_alert_not_safe() {
    let inp = json!({"now": f(NOW), "slot_changes": back(1.0, 13, NOW).iter().map(|t| f(*t)).collect::<Vec<_>>(),
                     "cleared_at": null, "safe": true});
    assert_eq!(action(&decide::self_check(&inp, &settings(&[]))), "alert");
}

// ------------------------------------------------------------------------------------------- the recovery fixture

const SUP: &str = "com.example.machine-manager-test";

/// `test_recovery.Base`: the fixture queue (5 slots) and a fake launchctl that records each call; with
/// FAKE_HEARTBEAT_PID set, a bootstrap of the supervisor's plist writes a fresh status.json heartbeat (the Python
/// FAKE_LAUNCHCTL, as a shell script).
struct Base {
    td: TempData,
    q: PathBuf,
    calls: PathBuf,
}

impl Base {
    fn new(name: &str) -> Base {
        let td = temp_data(name);
        let q = td.queue_dir(5);
        let calls = td.root.join("launchctl.txt");
        let fake = script(
            &td.root.join("launchctl.sh"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{calls}'\nfor last; do :; done\n\
                 if [ \"$1\" = bootstrap ] && [ -n \"$FAKE_HEARTBEAT_PID\" ]; then\n  case \"$last\" in\n    \
                 *'{SUP}.plist')\n      p=\"$MM_DATA/status.json\"\n      \
                 t=$(/usr/bin/perl -MTime::HiRes=time -e 'printf \"%.6f\", time')\n      \
                 printf '{{\"time\": %s, \"state\": \"GREEN\", \"heartbeat\": {{\"pid\": %s, \"tick\": 1}}}}' \
                 \"$t\" \"$FAKE_HEARTBEAT_PID\" > \"$p.tmp\" && mv \"$p.tmp\" \"$p\";;\n  esac\nfi\n",
                calls = s(&calls)
            ),
        );
        mm_base::paths::set_env("MM_LAUNCHCTL", &s(&fake));
        Base { td, q, calls }
    }

    /// `self.sup(sampler=CALM, clock=None)` with `boot=lambda: {"boot_time": 1000.0, ...}`.
    fn sup(&self, sampler: Option<SampleFn>, clock: Option<TestClock>) -> Supervisor {
        self.sup_opts(Opts {
            sampler,
            clock,
            ..Opts::default()
        })
    }

    fn sup_opts(&self, mut o: Opts) -> Supervisor {
        if o.sampler.is_none() {
            o.sampler = Some(Box::new(|t| sample_of(&[], t)));
        }
        o.boot = Some(json!({"boot_time": 1000.0, "panics": [], "missing_jobs": []}));
        Supervisor::new(&self.td.profile(), o)
    }

    /// `self.run_mm(*args, **env)`: (rc, stdout lines, stderr).
    fn run_mm(&self, args: &[&str], env: &[(&str, &str)]) -> (i32, Vec<String>, String) {
        let r = mm(&self.td, args, env);
        (r.rc, r.lines(), r.stderr)
    }

    fn launchctl(&self) -> Vec<Vec<String>> {
        splitlines(&read(&self.calls))
            .into_iter()
            .map(|l| l.split_whitespace().map(String::from).collect())
            .collect()
    }

    fn recovery_log(&self) -> String {
        read(&self.td.path(&["state", "recovery.log"]))
    }

    fn decisions(&self) -> String {
        read(&self.td.path(&["state", "decisions.log"]))
    }

    fn clear_file(&self) -> PathBuf {
        self.td.path(&["state", "self-check-clear.json"])
    }

    fn controller_json(&self) -> PathBuf {
        self.td.path(&["state", "controller.json"])
    }

    fn pushed_named(&self, name: &str) -> Vec<Value> {
        self.td
            .pushed()
            .into_iter()
            .filter(|r| r["name"] == name)
            .collect()
    }

    fn pushed_names(&self) -> Vec<String> {
        self.td
            .pushed()
            .iter()
            .map(|r| r["name"].as_str().unwrap_or("").to_string())
            .collect()
    }
}

/// Python `text.splitlines()` (mm-base, C14).
fn splitlines(text: &str) -> Vec<&str> {
    mm_base::py::splitlines(text, false)
}

fn now() -> f64 {
    mm_tests_jobs::now()
}

fn set_mode(p: &Path, mode: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

fn changes_value(ts: &[f64]) -> Value {
    Value::Array(ts.iter().map(|t| f(*t)).collect())
}

/// `ClearRecord.trip(sup, now)`: 13 changes in the hour give safe mode.
fn trip(sup: &mut Supervisor, now: f64) {
    sup.state_set("slot_changes", changes_value(&back(60.0, 13, now)));
    assert_eq!(action(&sup.check_self(0.1, 0)), "safe");
    assert!(recover::safe_state().is_some());
}

fn rec_num(rec: &Value, key: &str) -> f64 {
    num(&rec[key]).unwrap_or_else(|| panic!("{key} is not a number: {rec}"))
}

// ------------------------------------------------------------------------------------------- 3. the clear record

// from tests/test_slot_hysteresis.py: ClearRecord.test_mm_on_after_a_safe_trip_starts_a_fresh_window
#[test]
fn clear_record_mm_on_after_a_safe_trip_starts_a_fresh_window() {
    let b = Base::new("t6-clear-on");
    let clock = TestClock::new(now());
    let mut sup = b.sup(None, Some(clock.clone()));
    trip(&mut sup, clock.get());
    clock.add(30.0);
    let (rc, out, err) = b.run_mm(&["on"], &[]);
    assert_eq!(
        (rc, out),
        (0, vec!["actions=on safe=cleared".to_string()]),
        "{err}"
    );
    assert!(recover::safe_state().is_none());
    let rec = read_json(&b.clear_file());
    assert_eq!(
        (rec["why"].as_str(), rec["was_safe"].as_bool()),
        (Some("mm on"), Some(true))
    );
    assert!((rec_num(&rec, "cleared_at") - now()).abs() <= 120.0);
    assert!(rec.get("machine_id").is_some(), "{rec}");
    clock.set(clock.get().max(rec_num(&rec, "cleared_at")) + 10.0);
    let r = sup.check_self(0.1, 0);
    assert_eq!(action(&r), "ok", "{}", r["reasons"]);
    assert!(
        recover::safe_state().is_none(),
        "no trip again on the old changes"
    );
    assert_eq!(
        sup.state_get("slot_changes")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        13,
        "the list is not trimmed"
    );
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_changes_after_mm_on_still_count
#[test]
fn clear_record_changes_after_mm_on_still_count() {
    let b = Base::new("t6-clear-after");
    let clock = TestClock::new(now());
    let mut sup = b.sup(None, Some(clock.clone()));
    trip(&mut sup, clock.get());
    assert_eq!(b.run_mm(&["on"], &[]).0, 0);
    let cleared = rec_num(&read_json(&b.clear_file()), "cleared_at");
    let base = clock.get().max(cleared);
    let mut ch: Vec<Value> = sup
        .state_get("slot_changes")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    ch.extend((0..12).map(|k| f(base + 1.0 + f64::from(k))));
    sup.state_set("slot_changes", Value::Array(ch.clone()));
    clock.set(base + 20.0);
    assert_eq!(
        action(&sup.check_self(0.1, 0)),
        "ok",
        "12 new changes: at the limit"
    );
    let mut ch: Vec<Value> = sup
        .state_get("slot_changes")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    ch.push(f(base + 15.0));
    sup.state_set("slot_changes", Value::Array(ch));
    assert_eq!(
        action(&sup.check_self(0.1, 0)),
        "safe",
        "13 new changes trip again"
    );
    let reason = recover::safe_state().unwrap()["reason"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(reason.contains("changed 13 times"), "{reason}");
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_mm_on_without_safe_mode_also_writes_the_record
#[test]
fn clear_record_mm_on_without_safe_mode_also_writes_the_record() {
    let b = Base::new("t6-clear-nosafe");
    let (rc, out, _) = b.run_mm(&["on"], &[]);
    assert_eq!((rc, out), (0, vec!["actions=on".to_string()]));
    let rec = read_json(&b.clear_file());
    assert_eq!(
        (rec["why"].as_str(), rec["was_safe"].as_bool()),
        (Some("mm on"), Some(false))
    );
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_clear_safe_writes_the_record_with_its_time
#[test]
fn clear_record_clear_safe_writes_the_record_with_its_time() {
    let b = Base::new("t6-clear-time");
    recover::enter_safe("test", NOW);
    let cur = recover::clear_safe("unit test", NOW + 5.0).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        cur.as_ref()
            .is_some_and(|c| c.get("safe").is_some_and(mm_base::py::truthy)),
        "{cur:?}"
    );
    assert_eq!(recover::read_clear(), (Some(NOW + 5.0), None));
    let rec = read_json(&b.clear_file());
    assert_eq!(
        (
            rec["why"].as_str(),
            rec["was_safe"].as_bool(),
            num(&rec["cleared_at"])
        ),
        (Some("unit test"), Some(true), Some(NOW + 5.0))
    );
    assert!(recover::safe_state().is_none());
    assert!(!b.td.path(&["state", "starts.json"]).exists());
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_no_record_is_no_clear
#[test]
fn clear_record_no_record_is_no_clear() {
    let b = Base::new("t6-clear-none");
    assert!(!b.clear_file().exists());
    assert_eq!(recover::read_clear(), (None, None));
    let mut sup = b.sup(None, None);
    trip(&mut sup, now());
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_an_unreadable_record_counts_every_change_and_says_so
#[test]
fn clear_record_an_unreadable_record_counts_every_change_and_says_so() {
    let b = Base::new("t6-clear-bad");
    let bad = [
        "{not json",
        "[]",
        "null",
        "\"x\"",
        "{}",
        "{\"cleared_at\": \"1800000000\"}",
        "{\"cleared_at\": true}",
        "{\"cleared_at\": NaN}",
        "{\"cleared_at\": Infinity}",
        "{\"cleared_at\": null}",
    ];
    for text in bad {
        fs::write(b.clear_file(), text).unwrap();
        let (cleared, problem) = recover::read_clear();
        assert_eq!(cleared, None, "{text}");
        assert!(
            problem.is_some_and(|p| !p.is_empty()),
            "{text}: an unreadable record is not 'no record'"
        );
    }
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_an_unreadable_record_trips_on_old_changes_and_logs_once_per_10_minutes
#[test]
fn clear_record_an_unreadable_record_trips_on_old_changes_and_logs_once_per_10_minutes() {
    let b = Base::new("t6-clear-log");
    let t = now();
    write(
        &b.clear_file(),
        dumps(&json!({"cleared_at": f(t - 600.0), "why": "mm on"})),
    );
    let clock = TestClock::new(t);
    let mut sup = b.sup(None, Some(clock.clone()));
    sup.state_set("slot_changes", changes_value(&back(1.0, 13, t - 900.0)));
    assert_eq!(
        action(&sup.check_self(0.1, 0)),
        "ok",
        "a good record: the 13 changes are before it"
    );
    fs::write(b.clear_file(), "{broken").unwrap();
    for _ in 0..3 {
        clock.add(60.0);
        let _ = sup.check_self(0.1, 0);
    }
    assert!(
        recover::safe_state().is_some(),
        "the stricter way: every change of the hour counts"
    );
    let line = "SELF-CHECK clear record unreadable";
    let decisions = b.decisions();
    assert_eq!(decisions.matches(line).count(), 1, "{decisions}");
    assert!(decisions.contains("every slot change of the hour counts"));
    assert_eq!(
        b.recovery_log().matches(line).count(),
        1,
        "{}",
        b.recovery_log()
    );
    clock.add(601.0);
    let _ = sup.check_self(0.1, 0);
    assert_eq!(
        b.decisions().matches(line).count(),
        2,
        "again after 10 minutes"
    );
}

// from tests/test_slot_hysteresis.py: ClearRecord.test_restart_clear_safe_starts_a_fresh_window (darwin_only)
#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs macOS (darwin_only)")]
fn clear_record_restart_clear_safe_starts_a_fresh_window() {
    let b = Base::new("t6-clear-restart");
    recover::enter_safe("self-check: the slot count changed 13 times", now());
    let (rc, out, err) = b.run_mm(
        &["restart", "--clear-safe"],
        &[("FAKE_HEARTBEAT_PID", "4343")],
    );
    assert_eq!(
        (rc, out),
        (0, vec!["restart=ok pid=4343 safe=cleared".to_string()]),
        "{err}"
    );
    let rec = read_json(&b.clear_file());
    assert_eq!(
        (rec["why"].as_str(), rec["was_safe"].as_bool()),
        (Some("mm restart --clear-safe"), Some(true))
    );
    let cleared = rec_num(&rec, "cleared_at");
    let clock = TestClock::new(now().max(cleared) + 5.0);
    let mut sup = b.sup(None, Some(clock));
    sup.state_set(
        "slot_changes",
        changes_value(&back(60.0, 13, cleared - 1.0)),
    );
    assert_eq!(action(&sup.check_self(0.1, 0)), "ok");
}

// ------------------------------------------------------------------------------------------- the supervisor, 60 minutes

/// The fixture queue read: full demand (10 busy slots without a process, 3 waiting tickets).
fn full_demand(_now: f64, mut read: Map<String, Value>) -> Map<String, Value> {
    let busy: Vec<Value> = (0..10)
        .map(|i| json!({"slot": format!(".slot.{i}"), "mode": "S", "pid": null, "label": format!("S fixture {i}"),
                        "since": f(NOW - 60.0), "kind": null}))
        .collect();
    let tickets: Vec<Value> = (0..3)
        .map(|i| json!({"name": format!("t{i}"), "mode": "S", "age_s": 60, "label": format!("S waiting {i}"),
                        "kind": null}))
        .collect();
    read.insert("busy".into(), Value::Array(busy));
    read.insert("tickets".into(), Value::Array(tickets));
    read
}

fn hour_settings<'a>(over: &[(&'a str, Value)]) -> Vec<(&'a str, Value)> {
    let mut all: Vec<(&'a str, Value)> = vec![
        ("slots.cores", json!(10)),
        ("slots.floor", json!(3)),
        ("slots.ceiling", json!(10)),
        ("slots.green_free_pct", json!(50)),
        ("slots.raise_green_minutes", json!(5)),
    ];
    all.extend(over.iter().cloned());
    all
}

/// `SupervisorHour.run_hour(free_at, minutes, **over)`: a tick once a simulated minute on the fixture queue with
/// full demand and free memory from `free_at(k, now)`; observe mode (WOULD lines, no slot file write).
fn run_hour(
    b: &Base,
    mut free_at: impl FnMut(usize, f64) -> f64 + Send + 'static,
    minutes: usize,
    over: &[(&str, Value)],
) -> Supervisor {
    b.td.write_settings(&hour_settings(over));
    mm_alerts::write_slots(&b.q.join("slots"), 6).unwrap();
    let clock = TestClock::new(NOW);
    let k = std::sync::Arc::new(std::sync::Mutex::new(0usize));
    let kk = k.clone();
    let sampler: SampleFn = Box::new(move |now| {
        let n = *kk.lock().unwrap();
        sample_of(
            &[
                ("free_pct", f(free_at(n, now))),
                ("load1", json!(2)),
                ("load5", json!(2)),
            ],
            now,
        )
    });
    let mut sup = b.sup_opts(Opts {
        sampler: Some(sampler),
        clock: Some(clock.clone()),
        disk_free_gb: Some(200.0),
        queue_read: Some(Box::new(full_demand)),
        ..Opts::default()
    });
    for n in 0..minutes {
        *k.lock().unwrap() = n;
        sup.tick();
        clock.add(60.0);
    }
    sup
}

fn slot_changes(sup: &Supervisor) -> Vec<f64> {
    sup.state_get("slot_changes")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|v| num(v).unwrap())
        .collect()
}

// from tests/test_slot_hysteresis.py: SupervisorHour.test_old_settings_flap_through_the_supervisor
#[test]
fn supervisor_hour_old_settings_flap_through_the_supervisor() {
    let b = Base::new("t6-hour-old");
    let sup = run_hour(
        &b,
        border_cycle,
        60,
        &[(MARGIN, json!(0)), (HOLD, json!(0))],
    );
    assert_eq!(slot_changes(&sup).len(), 17, "{}", b.decisions());
}

// from tests/test_slot_hysteresis.py: SupervisorHour.test_defaults_give_at_most_3_changes_and_a_hold_line
#[test]
fn supervisor_hour_defaults_give_at_most_3_changes_and_a_hold_line() {
    let b = Base::new("t6-hour-defaults");
    let sup = run_hour(&b, border_cycle, 60, &[]);
    assert!(slot_changes(&sup).len() <= 3, "{}", b.decisions());
    let log = b.decisions();
    assert!(!log.contains("-> 6: GREEN"), "{log}");
    let holds: Vec<&str> = splitlines(&log)
        .into_iter()
        .filter(|l| l.contains(" HOLD slots "))
        .collect();
    assert!(!holds.is_empty(), "{log}");
    assert!(
        holds.iter().all(|l| l.contains(": raise held: ")),
        "{holds:?}"
    );
    assert!(
        holds.len() <= 12,
        "at most once per 10 min per kind: {holds:?}"
    );
}

// from tests/test_slot_hysteresis.py: SupervisorHour.test_the_supervisor_passes_free_memory_and_raises_at_55
#[test]
fn supervisor_hour_the_supervisor_passes_free_memory_and_raises_at_55() {
    // AMBER for one minute, then 56% free: a raise 15 minutes after the step down.
    let b = Base::new("t6-hour-55");
    let sup = run_hour(&b, |k, _| if k == 0 { 49.0 } else { 56.0 }, 20, &[]);
    let log = b.decisions();
    let lines: Vec<&str> = splitlines(&log)
        .into_iter()
        .filter(|l| l.contains("WOULD slots"))
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].contains("WOULD slots 6 -> 5: AMBER"),
        "{}",
        lines[0]
    );
    assert!(
        lines[1].contains("WOULD slots 5 -> 6: GREEN"),
        "{}",
        lines[1]
    );
    let mut ch = slot_changes(&sup);
    ch.sort_by(f64::total_cmp);
    assert_eq!(ch, vec![NOW, NOW + 15.0 * 60.0]);
}

// ------------------------------------------------------------------------------------------- review round 1
// Exact texts from the coder's "review fixes done" message.
const CONTROLLER_UNREADABLE: &str = "SLOT_STATE"; // ATTENTION
const CLEAR_WRITE_ERROR: &str = "E_CLEAR the clear record state/self-check-clear.json was not written (PermissionError); \
safe mode and the unclean starts are kept; fix: make the data folder's state/ writable, then run it again";
const HOLD_NOTE: &str = "no raise for one full hold (slots.raise_hold_after_down_minutes)";

/// `BadLastDown.BAD` without NaN, inf and -inf: a Rust JSON value cannot hold them (NOT-PORTED.md).
fn bad_last_downs() -> Vec<Value> {
    vec![
        json!("broken"),
        f(NOW + 1e9),
        json!(true),
        json!(false),
        json!([f(NOW)]),
        json!({"t": f(NOW)}),
    ]
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_no_crash_and_no_raise
#[test]
fn bad_last_down_no_crash_and_no_raise() {
    for bad in bad_last_downs() {
        let st = with(&calm_state(NOW), &[("last_down", bad.clone())]);
        let r = decide(&st, &inp(NOW, &[("free_pct", f(80.0))]), &settings(&[]));
        assert_eq!(slots_of(&r), None, "{bad}: {r}");
    }
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_held_text_and_problem_name_the_key
#[test]
fn bad_last_down_held_text_and_problem_name_the_key() {
    for bad in bad_last_downs() {
        let st = with(&calm_state(NOW), &[("last_down", bad.clone())]);
        let r = decide(&st, &inp(NOW, &[("free_pct", f(80.0))]), &settings(&[]));
        assert_eq!(
            held_of(&r).as_deref(),
            Some("raise held: controller state invalid (last_down)"),
            "{bad}"
        );
        assert_eq!(
            problem_of(&r).as_deref(),
            Some("slot controller state invalid: last_down"),
            "{bad}"
        );
        assert!(
            r["state"].get("last_down").is_none(),
            "{bad}: an invalid last_down is dropped"
        );
        assert_eq!(num(&r["state"]["raise_hold_since"]), Some(NOW), "{bad}");
    }
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_one_full_hold_after_the_repair
#[test]
fn bad_last_down_one_full_hold_after_the_repair() {
    let s = settings(&[]);
    let r = decide(
        &with(&calm_state(NOW), &[("last_down", json!("broken"))]),
        &inp(NOW, &[("free_pct", f(80.0))]),
        &s,
    );
    let st = r["state"].clone();
    for (m, want) in [(6.0, None), (14.9, None), (15.0, Some(6))] {
        let r = decide(&st, &inp(NOW + m * MIN, &[("free_pct", f(80.0))]), &s);
        assert_eq!(slots_of(&r), want, "minute {m}");
    }
    let r = decide(&st, &inp(NOW + 6.0 * MIN, &[("free_pct", f(80.0))]), &s);
    assert_eq!(
        held_of(&r).as_deref(),
        Some("raise held: 6 min since the controller state was repaired < 15 min")
    );
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_other_invalid_times_become_now
#[test]
fn bad_last_down_other_invalid_times_become_now() {
    // NaN is left out (a Rust JSON value cannot hold it); 10 ** 400 keeps its digits (arbitrary_precision).
    let huge = jv(&format!("1{}", "0".repeat(400)));
    for key in ["last_change", "green_since", "last_red", "demand_since"] {
        for bad in [json!("x"), json!(true), f(NOW + 61.0), huge.clone()] {
            let r = decide(
                &with(&calm_state(NOW), &[(key, bad.clone())]),
                &inp(NOW, &[("free_pct", f(80.0))]),
                &settings(&[]),
            );
            assert_eq!(slots_of(&r), None, "{key}={bad}");
            assert!(
                problem_of(&r).unwrap_or_default().contains(key),
                "{key}={bad}: {r}"
            );
            assert_eq!(
                num(&r["state"]["raise_hold_since"]),
                Some(NOW),
                "{key}={bad}"
            );
        }
    }
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_a_time_up_to_60_s_ahead_is_valid
#[test]
fn bad_last_down_a_time_up_to_60_s_ahead_is_valid() {
    let st = with(
        &calm_state(NOW),
        &[("last_down", f(NOW - 3600.0)), ("last_red", f(NOW + 60.0))],
    );
    let r = decide(
        &st,
        &inp(NOW, &[("free_pct", f(80.0))]),
        &settings(&[("slots.hold_after_red_minutes", json!(0))]),
    );
    assert_eq!(problem_of(&r), None, "{r}");
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_valid_state_has_no_problem
#[test]
fn bad_last_down_valid_state_has_no_problem() {
    let r = decide(
        &calm_state(NOW),
        &inp(NOW, &[("free_pct", f(80.0))]),
        &settings(&[]),
    );
    assert_eq!(problem_of(&r), None, "{r}");
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_step_down_still_works
#[test]
fn bad_last_down_step_down_still_works() {
    for bad in bad_last_downs() {
        let st = with(&calm_state(NOW), &[("last_down", bad.clone())]);
        let r = decide(&st, &inp4(NOW, "AMBER", Some(49.0), 6), &settings(&[]));
        assert_eq!(slots_of(&r), Some(5), "{bad}: {r}");
        assert_eq!(
            num(&r["state"]["last_down"]),
            Some(NOW),
            "{bad}: a valid time replaces the bad value"
        );
    }
}

// from tests/test_slot_hysteresis.py: BadLastDown.test_red_still_goes_to_the_floor
#[test]
fn bad_last_down_red_still_goes_to_the_floor() {
    for bad in bad_last_downs() {
        let st = with(&calm_state(NOW), &[("last_down", bad.clone())]);
        assert_eq!(
            slots_of(&decide(
                &st,
                &inp4(NOW, "RED", Some(30.0), 7),
                &settings(&[])
            )),
            Some(3),
            "{bad}"
        );
    }
}

// from tests/test_slot_hysteresis.py: ClockBack.test_a_clock_that_goes_back_gives_no_crash_and_no_early_raise
#[test]
fn clock_back_a_clock_that_goes_back_gives_no_crash_and_no_early_raise() {
    let s = settings(&[]);
    let r = decide(&calm_state(NOW), &inp4(NOW, "AMBER", Some(49.0), 6), &s);
    assert_eq!(slots_of(&r), Some(5));
    let mut st = r["state"].clone();
    let back_t = NOW - 3600.0; // the clock goes back one hour after the step down
    for k in 0..15 {
        let r = decide(
            &st,
            &inp(
                back_t + f64::from(k) * MIN,
                &[("free_pct", f(80.0)), ("slots", json!(5))],
            ),
            &s,
        );
        st = r["state"].clone();
        assert_eq!(
            slots_of(&r),
            None,
            "minute {k} after the clock went back: {r}"
        );
    }
}

// from tests/test_slot_hysteresis.py: ClockBack.test_a_step_down_still_works_after_the_clock_goes_back
#[test]
fn clock_back_a_step_down_still_works_after_the_clock_goes_back() {
    let st = with(
        &calm_state(NOW),
        &[("last_down", f(NOW)), ("last_change", f(NOW))],
    );
    let r = decide(
        &st,
        &inp4(NOW - 3600.0, "AMBER", Some(49.0), 6),
        &settings(&[]),
    );
    assert_eq!(
        slots_of(&r),
        Some(5),
        "an AMBER step down is never blocked by a last_down in the future"
    );
}

// from tests/test_slot_hysteresis.py: ReadClearLimits.test_huge_and_deep_records_are_a_problem_not_an_exception
#[test]
fn read_clear_limits_huge_and_deep_records_are_a_problem_not_an_exception() {
    let b = Base::new("t6-clear-limits");
    let deep = format!("{}{}", "[".repeat(1500), "]".repeat(1500));
    let texts = [
        format!("{{\"cleared_at\": 1{}}}", "0".repeat(400)),
        deep.clone(),
        format!("{{\"cleared_at\": {deep}}}"),
        "{\"cleared_at\": 1e400}".to_string(),
    ];
    for text in texts {
        fs::write(b.clear_file(), &text).unwrap();
        let (cleared, problem) = recover::read_clear();
        let head: String = text.chars().take(30).collect();
        assert_eq!(cleared, None, "{head}");
        assert!(problem.is_some_and(|p| !p.is_empty()), "{head}");
        assert_eq!(read(&b.clear_file()), text, "{head}: the file is kept");
    }
}

// from tests/test_slot_hysteresis.py: ReadClearLimits.test_the_supervisor_counts_every_change_with_such_a_record
#[test]
fn read_clear_limits_the_supervisor_counts_every_change_with_such_a_record() {
    let b = Base::new("t6-clear-deep");
    fs::write(
        b.clear_file(),
        format!("{}{}", "[".repeat(1500), "]".repeat(1500)),
    )
    .unwrap();
    let t = now();
    let mut sup = b.sup(None, Some(TestClock::new(t)));
    sup.state_set("slot_changes", changes_value(&back(60.0, 13, t)));
    assert_eq!(action(&sup.check_self(0.1, 0)), "safe");
}

// from tests/test_slot_hysteresis.py: ClearWriteFails.test_clear_safe_reports_the_error_and_keeps_safe_mode
#[test]
fn clear_write_fails_clear_safe_reports_the_error_and_keeps_safe_mode() {
    let b = Base::new("t6-clear-wfail");
    recover::enter_safe("test", NOW);
    let starts = b.td.path(&["state", "starts.json"]);
    write(&starts, dumps(&json!([f(NOW - 60.0)])));
    let res = {
        let _fault = faults::write_atomic_permission("self-check-clear");
        recover::clear_safe("unit test", NOW + 5.0)
    };
    let (code, text) = res.expect_err("E_CLEAR");
    assert_eq!(code, "E_CLEAR");
    assert_eq!(text, CLEAR_WRITE_ERROR);
    assert!(recover::safe_state().is_some(), "safe mode stays");
    assert_eq!(
        read_json(&starts),
        json!([f(NOW - 60.0)]),
        "the crash history stays"
    );
}

// from tests/test_slot_hysteresis.py: ClearWriteFails.test_mm_on_reports_the_error_and_keeps_safe_mode
#[test]
fn clear_write_fails_mm_on_reports_the_error_and_keeps_safe_mode() {
    let b = Base::new("t6-clear-on-fail");
    recover::enter_safe("test", now());
    let state = b.td.path(&["state"]);
    let starts = state.join("starts.json");
    write(&starts, dumps(&json!([f(now() - 60.0)])));
    let before = read(&starts);
    set_mode(&state, 0o500);
    let (rc, out, err) = b.run_mm(&["on"], &[]);
    set_mode(&state, 0o700);
    assert_eq!((rc, out), (2, vec![CLEAR_WRITE_ERROR.to_string()]), "{err}");
    assert!(recover::safe_state().is_some(), "safe mode stays");
    assert_eq!(read(&starts), before, "the crash history stays");
    assert!(!state.join("self-check-clear.json").exists());
}

// from tests/test_slot_hysteresis.py: ClearWriteFailsWithOff.test_mm_on_failure_keeps_the_off_switch_too
#[test]
fn clear_write_fails_with_off_mm_on_failure_keeps_the_off_switch_too() {
    let b = Base::new("t6-clear-off-fail");
    recover::enter_safe("test", now());
    write(
        &b.td.path(&["off.json"]),
        dumps(&json!({"off": true, "since": "x", "reason": "t"})),
    );
    let state = b.td.path(&["state"]);
    set_mode(&state, 0o500);
    let (rc, out, err) = b.run_mm(&["on"], &[]);
    set_mode(&state, 0o700);
    assert_eq!((rc, out), (2, vec![CLEAR_WRITE_ERROR.to_string()]), "{err}");
    assert!(
        recover::off_state().is_some(),
        "a failed clear changes nothing: off stays"
    );
    assert!(recover::safe_state().is_some());
}

// ------------------------------------------------------------------------------------------- SupervisorReview

type FreeAt = Box<dyn Fn(f64) -> f64 + Send>;

/// `SupervisorReview.build(free_at, clock, mode="off", slots=6, **over)`: (sup, the test slot file).
fn build(
    b: &Base,
    free_at: FreeAt,
    clock: &TestClock,
    mode: &str,
    slots: i64,
) -> (Supervisor, PathBuf) {
    let file = b.td.root.join("test-slots");
    let mut over: Vec<(&str, Value)> = Vec::new();
    if mode == "test" {
        over = vec![
            ("mode.observe", json!(false)),
            ("mode.slot_writes", json!("test")),
            ("mode.slots_file", json!(s(&file))),
        ];
    }
    b.td.write_settings(&hour_settings(&over));
    mm_alerts::write_slots(&b.q.join("slots"), slots).unwrap();
    mm_alerts::write_slots(&file, slots).unwrap();
    let sampler: SampleFn = Box::new(move |now| {
        sample_of(
            &[
                ("free_pct", f(free_at(now))),
                ("load1", json!(2)),
                ("load5", json!(2)),
            ],
            now,
        )
    });
    let sup = b.sup_opts(Opts {
        sampler: Some(sampler),
        clock: Some(clock.clone()),
        disk_free_gb: Some(200.0),
        queue_read: Some(Box::new(full_demand)),
        ..Opts::default()
    });
    (sup, file)
}

fn free_const(v: f64) -> FreeAt {
    Box::new(move |_| v)
}

/// `tick_until(sup, clock, end, step=60)`: ticks every `step` seconds up to `end`; the times with a raise in the
/// decisions log.
fn tick_until(b: &Base, sup: &mut Supervisor, clock: &TestClock, end: f64) -> Vec<f64> {
    let mut raises = Vec::new();
    while clock.get() <= end {
        let n = b.decisions().matches(": GREEN").count();
        sup.tick();
        if b.decisions().matches(": GREEN").count() > n {
            raises.push(clock.get());
        }
        clock.add(60.0);
    }
    raises
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_last_down_survives_a_restart_and_the_hold_still_applies
#[test]
fn supervisor_review_last_down_survives_a_restart_and_the_hold_still_applies() {
    let b = Base::new("t6-review-restart");
    let t0 = NOW;
    let clock = TestClock::new(t0);
    let free = move |now: f64| if now < t0 + 30.0 { 49.0 } else { 60.0 };
    let (mut sup, _) = build(&b, Box::new(free), &clock, "off", 6);
    sup.tick(); // AMBER: 6 -> 5
    assert!(
        b.decisions().contains("WOULD slots 6 -> 5: AMBER"),
        "{}",
        b.decisions()
    );
    let saved = read_json(&b.controller_json());
    assert_eq!(num(&saved["controller"]["last_down"]), Some(t0));
    clock.add(60.0);
    tick_until(&b, &mut sup, &clock, t0 + 5.0 * MIN);
    let (mut sup2, _) = build(&b, Box::new(free), &clock, "off", 5); // a restart on the same data folder
    assert_eq!(num(&sup2.controller()["last_down"]), Some(t0));
    let raises = tick_until(&b, &mut sup2, &clock, t0 + 20.0 * MIN);
    assert!(!raises.is_empty(), "{}", b.decisions());
    assert!(
        raises[0] >= t0 + 15.0 * MIN,
        "the hold holds after the restart: {raises:?}"
    );
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_an_unreadable_controller_json_is_kept_alerted_and_holds
#[test]
fn supervisor_review_an_unreadable_controller_json_is_kept_alerted_and_holds() {
    let b = Base::new("t6-review-unreadable");
    let path = b.controller_json();
    fs::write(&path, "{broken controller").unwrap();
    let t0 = NOW;
    let clock = TestClock::new(t0);
    let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
    let raises = tick_until(&b, &mut sup, &clock, t0 + 20.0 * MIN);
    let kept = PathBuf::from(format!("{}.unreadable", s(&path)));
    assert!(kept.exists());
    assert_eq!(
        read(&kept),
        "{broken controller",
        "the bad file is kept as it was"
    );
    let alerts = b.pushed_named(CONTROLLER_UNREADABLE);
    assert!(!alerts.is_empty(), "{:?}", b.pushed_names());
    assert_eq!(alerts[0]["level"], "ATTENTION");
    assert_eq!(
        alerts[0]["text"].as_str().unwrap_or(""),
        format!(
            "state/controller.json unreadable (JSONDecodeError), kept as state/controller.json.unreadable; \
                 a fresh record starts, {HOLD_NOTE}"
        )
    );
    assert!(!raises.is_empty(), "{}", b.decisions());
    assert!(
        raises[0] >= t0 + 15.0 * MIN,
        "one full hold from the detection time: {raises:?}"
    );
}

fn unreadable(path: &Path, n: Option<u32>) -> PathBuf {
    match n {
        None => PathBuf::from(format!("{}.unreadable", s(path))),
        Some(n) => PathBuf::from(format!("{}.unreadable.{n}", s(path))),
    }
}

fn remove_if(p: &Path) {
    if lexists(p) {
        fs::remove_file(p).unwrap();
    }
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_the_fresh_record_and_a_non_object_file
#[test]
fn supervisor_review_the_fresh_record_and_a_non_object_file() {
    let b = Base::new("t6-review-nonobject");
    let path = b.controller_json();
    for text in ["[1, 2]", "\"x\"", "null"] {
        remove_if(&path);
        remove_if(&unreadable(&path, None));
        fs::write(&path, text).unwrap();
        let clock = TestClock::new(NOW);
        let (sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
        assert_eq!(
            num(&sup.controller()["raise_hold_since"]),
            Some(NOW),
            "{text}"
        );
        assert_eq!(read(&unreadable(&path, None)), text, "{text}");
    }
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_a_missing_controller_json_is_a_fresh_start_without_hold
#[test]
fn supervisor_review_a_missing_controller_json_is_a_fresh_start_without_hold() {
    let b = Base::new("t6-review-missing");
    let clock = TestClock::new(NOW);
    let (sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
    assert!(!sup.controller().contains_key("raise_hold_since"));
    assert!(!unreadable(&b.controller_json(), None).exists());
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_an_unreadable_controller_json_still_steps_down
#[test]
fn supervisor_review_an_unreadable_controller_json_still_steps_down() {
    let b = Base::new("t6-review-stepdown");
    fs::write(b.controller_json(), "not json at all").unwrap();
    let clock = TestClock::new(NOW);
    let (mut sup, _) = build(&b, free_const(49.0), &clock, "off", 6);
    sup.tick();
    assert!(
        b.decisions().contains("WOULD slots 6 -> 5: AMBER"),
        "{}",
        b.decisions()
    );
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_an_invalid_stored_time_gives_the_slot_state_alert
#[test]
fn supervisor_review_an_invalid_stored_time_gives_the_slot_state_alert() {
    let b = Base::new("t6-review-badtime");
    write(
        &b.controller_json(),
        dumps(&json!({"controller": {"last_down": "broken", "last_change": f(NOW - 3600.0)}})),
    );
    let clock = TestClock::new(NOW);
    let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
    let raises = tick_until(&b, &mut sup, &clock, NOW + 20.0 * MIN);
    let alerts = b.pushed_named(CONTROLLER_UNREADABLE);
    assert!(!alerts.is_empty(), "{:?}", b.pushed_names());
    assert_eq!(
        (
            alerts[0]["level"].as_str(),
            alerts[0]["text"].as_str().map(String::from)
        ),
        (
            Some("ATTENTION"),
            Some(format!(
                "slot controller state invalid: last_down; {HOLD_NOTE}"
            ))
        )
    );
    assert!(
        !raises.is_empty() && raises[0] >= NOW + 15.0 * MIN,
        "{raises:?}"
    );
}

// from tests/test_slot_hysteresis.py: SupervisorReview.test_a_safe_mode_reduction_starts_the_hold
#[test]
fn supervisor_review_a_safe_mode_reduction_starts_the_hold() {
    let b = Base::new("t6-review-safe");
    let t0 = NOW;
    let clock = TestClock::new(t0);
    let (mut sup, file) = build(&b, free_const(60.0), &clock, "test", 8);
    recover::enter_safe("test", t0);
    sup.tick();
    assert_eq!(
        read(&file).split_whitespace().next(),
        Some("5"),
        "safe mode: at most 5"
    );
    recover::clear_safe("unit test", t0 + 30.0).unwrap_or_else(|e| panic!("{e:?}"));
    clock.add(60.0);
    let raises = tick_until(&b, &mut sup, &clock, t0 + 25.0 * MIN);
    assert!(!raises.is_empty(), "{}", b.decisions());
    assert!(
        raises[0] >= t0 + 15.0 * MIN,
        "no raise for 15 minutes: {raises:?}"
    );
    assert_eq!(
        read(&file).split_whitespace().next().map(String::from),
        Some((5 + raises.len()).to_string())
    );
    assert!(
        b.decisions().contains("SET slots 8 -> 5: safe mode"),
        "{}",
        b.decisions()
    );
}

// ------------------------------------------------------------------------------------------- re-check round
const TIME_FIELDS: [&str; 7] = [
    "last_down",
    "last_change",
    "last_red",
    "last_trim",
    "green_since",
    "demand_since",
    "raise_hold_since",
];
const ALLOWED_NULL: [&str; 2] = ["green_since", "demand_since"]; // bind: the fields the code itself writes as null

/// `NullTimes.state_with_null(key)`.
fn state_with_null(key: &str) -> Value {
    let mut st = with(
        &calm_state(NOW),
        &[
            ("last_down", f(NOW - 3600.0)),
            ("last_red", f(NOW - 7200.0)),
            ("last_trim", f(NOW - 7200.0)),
            ("raise_hold_since", f(NOW - 7200.0)),
        ],
    );
    st[key] = Value::Null;
    st
}

// from tests/test_slot_hysteresis.py: NullTimes.test_no_crash_and_repair_with_one_full_hold
#[test]
fn null_times_no_crash_and_repair_with_one_full_hold() {
    let s = settings(&[]);
    for key in TIME_FIELDS {
        let r = decide(
            &state_with_null(key),
            &inp(NOW, &[("free_pct", f(80.0))]),
            &s,
        );
        if ALLOWED_NULL.contains(&key) {
            assert_eq!(problem_of(&r), None, "{key}: {r}");
            continue;
        }
        assert_eq!(slots_of(&r), None, "{key}: {r}");
        assert!(
            problem_of(&r).unwrap_or_default().contains(key),
            "{key}: {r}"
        );
        assert_eq!(num(&r["state"]["raise_hold_since"]), Some(NOW), "{key}");
        let mut st = r["state"].clone();
        // A repaired last_red / last_trim becomes now, so its own 30-minute hold (the longer) also applies.
        let edge = match key {
            "last_red" => sget(&s, "slots.hold_after_red_minutes"),
            "last_trim" => sget(&s, "slots.hold_after_trim_minutes"),
            _ => 15.0,
        }
        .max(15.0);
        for (m, want) in [(14.9, None), (edge - 0.1, None), (edge, Some(6))] {
            let got = decide(&st, &inp(NOW + m * MIN, &[("free_pct", f(80.0))]), &s);
            st = got["state"].clone();
            assert_eq!(slots_of(&got), want, "{key} minute {m}: {got}");
        }
    }
}

// from tests/test_slot_hysteresis.py: NullTimes.test_amber_and_timing_failure_still_step_down
#[test]
fn null_times_amber_and_timing_failure_still_step_down() {
    let s = settings(&[]);
    for key in TIME_FIELDS {
        let r = decide(
            &state_with_null(key),
            &inp4(NOW, "AMBER", Some(49.0), 6),
            &s,
        );
        assert_eq!(slots_of(&r), Some(5), "{key}: {r}");
        let i = inp(
            NOW,
            &[
                ("mac_state", json!("STEADY")),
                ("free_pct", f(60.0)),
                ("slots", json!(6)),
                ("events", json!(["timing-failure"])),
            ],
        );
        let r = decide(&state_with_null(key), &i, &s);
        assert_eq!(slots_of(&r), Some(5), "{key}: {r}");
    }
}

// from tests/test_slot_hysteresis.py: ReadClearLogFails.test_e_clear_is_raised_even_when_its_log_write_fails
#[test]
fn read_clear_log_fails_e_clear_is_raised_even_when_its_log_write_fails() {
    let _b = Base::new("t6-clear-logfail");
    recover::enter_safe("test", NOW);
    let res = {
        let _w = faults::write_atomic_permission("self-check-clear");
        let _l = faults::recover_log_fails();
        recover::clear_safe("unit test", NOW + 5.0)
    };
    let (code, _) = res.expect_err("E_CLEAR");
    assert_eq!(code, "E_CLEAR");
    assert!(recover::safe_state().is_some());
}

// from tests/test_slot_hysteresis.py: ReadClearLogFails.test_restart_clear_safe_with_a_failed_clear_write_never_stops_or_starts (darwin_only)
#[test]
#[cfg_attr(not(target_os = "macos"), ignore = "needs macOS (darwin_only)")]
fn read_clear_log_fails_restart_clear_safe_with_a_failed_clear_write_never_stops_or_starts() {
    let b = Base::new("t6-restart-fail");
    recover::enter_safe("test", now());
    let state = b.td.path(&["state"]);
    set_mode(&state, 0o500);
    let (rc, out, err) = b.run_mm(
        &["restart", "--clear-safe"],
        &[("FAKE_HEARTBEAT_PID", "4343")],
    );
    set_mode(&state, 0o700);
    assert_eq!((rc, out), (2, vec![CLEAR_WRITE_ERROR.to_string()]), "{err}");
    assert_eq!(
        b.launchctl(),
        Vec::<Vec<String>>::new(),
        "no bootout, no bootstrap"
    );
    assert!(recover::safe_state().is_some());
}

// ------------------------------------------------------------------------------------------- ControllerFileShapes

/// `ControllerFileShapes.held_full_hold(sup, clock, t0)`.
fn held_full_hold(b: &Base, sup: &mut Supervisor, clock: &TestClock, t0: f64) {
    let raises = tick_until(b, sup, clock, t0 + 16.0 * MIN);
    let alerts = b.pushed_named(CONTROLLER_UNREADABLE);
    assert!(!alerts.is_empty(), "{:?}", b.pushed_names());
    assert_eq!(alerts[0]["level"], "ATTENTION");
    assert!(raises.iter().all(|t| *t >= t0 + 15.0 * MIN), "{raises:?}");
}

fn reset_files(b: &Base, with_copy: bool) {
    let path = b.controller_json();
    let mut fs_: Vec<PathBuf> = vec![path.clone()];
    if with_copy {
        fs_.push(unreadable(&path, None));
    }
    fs_.push(b.td.path(&["alerts.jsonl"]));
    fs_.push(b.td.path(&["alerts-state.json"]));
    for p in fs_ {
        remove_if(&p);
    }
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_non_object_controller_record_is_held
#[test]
fn controller_file_shapes_a_non_object_controller_record_is_held() {
    let b = Base::new("t6-shapes-nonobject");
    for text in [
        "{\"controller\": []}",
        "{\"controller\": false}",
        "{\"controller\": 0}",
        "{\"controller\": \"\"}",
        "false",
        "0",
        "\"\"",
        "[]",
    ] {
        reset_files(&b, true);
        fs::write(b.controller_json(), text).unwrap();
        let clock = TestClock::new(NOW);
        let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
        held_full_hold(&b, &mut sup, &clock, NOW);
    }
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_dangling_link_is_unreadable_not_a_first_start
#[test]
fn controller_file_shapes_a_dangling_link_is_unreadable_not_a_first_start() {
    let b = Base::new("t6-shapes-dangling");
    let target = b.td.root.join("no-such-file");
    std::os::unix::fs::symlink(&target, b.controller_json()).unwrap();
    let clock = TestClock::new(NOW);
    let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
    assert_eq!(num(&sup.controller()["raise_hold_since"]), Some(NOW));
    held_full_hold(&b, &mut sup, &clock, NOW);
    assert!(!target.exists(), "the link target is not created");
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_an_existing_copy_is_kept_unchanged
#[test]
fn controller_file_shapes_an_existing_copy_is_kept_unchanged() {
    let b = Base::new("t6-shapes-copy");
    let path = b.controller_json();
    fs::write(unreadable(&path, None), "OLD COPY").unwrap();
    fs::write(&path, "{broken").unwrap();
    let clock = TestClock::new(NOW);
    let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
    sup.tick();
    assert_eq!(read(&unreadable(&path, None)), "OLD COPY");
    assert_eq!(
        read(&unreadable(&path, Some(2))),
        "{broken",
        "the new copy takes the next name"
    );
    let alerts = b.pushed_named(CONTROLLER_UNREADABLE);
    assert!(!alerts.is_empty(), "{:?}", b.pushed_names());
    assert!(
        alerts[0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("kept as state/controller.json.unreadable.2;")
    );
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_link_at_the_copy_path_is_not_followed
#[test]
fn controller_file_shapes_a_link_at_the_copy_path_is_not_followed() {
    let b = Base::new("t6-shapes-copylink");
    let path = b.controller_json();
    let target = b.td.root.join("outside-target");
    fs::write(&target, "TARGET").unwrap();
    std::os::unix::fs::symlink(&target, unreadable(&path, None)).unwrap();
    fs::write(&path, "{broken").unwrap();
    let clock = TestClock::new(NOW);
    let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
    sup.tick();
    assert_eq!(read(&target), "TARGET", "the link's target stays untouched");
    assert!(
        unreadable(&path, None).is_symlink(),
        "the link itself is not replaced"
    );
    assert_eq!(read(&unreadable(&path, Some(2))), "{broken");
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_dangling_link_copy_names_its_target
#[test]
fn controller_file_shapes_a_dangling_link_copy_names_its_target() {
    let b = Base::new("t6-shapes-linkcopy");
    let target = b.td.root.join("no-such-file");
    std::os::unix::fs::symlink(&target, b.controller_json()).unwrap();
    let clock = TestClock::new(NOW);
    let _ = build(&b, free_const(60.0), &clock, "off", 6);
    assert_eq!(
        read(&unreadable(&b.controller_json(), None)),
        format!("symbolic link to {}\n", s(&target))
    );
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_non_object_controller_key_has_the_state_text
#[test]
fn controller_file_shapes_a_non_object_controller_key_has_the_state_text() {
    let b = Base::new("t6-shapes-statetext");
    for text in [
        "{\"controller\": []}",
        "{\"controller\": false}",
        "{\"controller\": 0}",
        "{\"controller\": \"\"}",
    ] {
        reset_files(&b, false);
        fs::write(b.controller_json(), text).unwrap();
        let clock = TestClock::new(NOW);
        let (mut sup, _) = build(&b, free_const(60.0), &clock, "off", 6);
        sup.tick();
        let alerts = b.pushed_named(CONTROLLER_UNREADABLE);
        assert!(!alerts.is_empty(), "{text}: {:?}", b.pushed_names());
        assert_eq!(
            alerts[0]["text"].as_str().unwrap_or(""),
            format!("slot controller state invalid: state; {HOLD_NOTE}"),
            "{text}"
        );
    }
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_failed_copy_keeps_the_original_holds_and_is_tried_again
#[test]
fn controller_file_shapes_a_failed_copy_keeps_the_original_holds_and_is_tried_again() {
    let b = Base::new("t6-shapes-copyfail");
    let path = b.controller_json();
    fs::write(&path, "{broken").unwrap();
    let t0 = NOW;
    let clock = TestClock::new(t0);
    let mut sup = {
        let _fault = faults::keep_copy_fails("PermissionError");
        let (mut sup, _) = build(&b, free_const(80.0), &clock, "off", 6);
        for _ in 0..20 {
            // 20 minutes: far over every hold, and still no raise
            sup.tick();
            clock.add(60.0);
        }
        assert_eq!(
            read(&path),
            "{broken",
            "the original is kept and not replaced"
        );
        assert!(!lexists(&unreadable(&path, None)));
        sup
    };
    let log = b.decisions();
    assert!(
        !log.contains(": GREEN"),
        "no raise while the copy fails: {log}"
    );
    assert!(
        log.contains("HOLD slots 6: raise held: state/controller.json unreadable and not yet kept"),
        "{log}"
    );
    let alerts = b.pushed_named(CONTROLLER_UNREADABLE);
    assert!(!alerts.is_empty(), "{:?}", b.pushed_names());
    assert_eq!(
        (alerts[0]["level"].as_str(), alerts[0]["text"].as_str()),
        (
            Some("ATTENTION"),
            Some(
                "state/controller.json unreadable (JSONDecodeError), its copy failed \
            (PermissionError); the file is kept and not replaced, no raise until the copy works (tried each tick)"
            )
        )
    );
    let t_ok = clock.get();
    sup.tick(); // the copy works again: the next save keeps it, then a fresh record starts
    assert_eq!(read(&unreadable(&path, None)), "{broken");
    assert!(
        read_json(&path).is_object(),
        "now replaced by the fresh record"
    );
    clock.add(60.0);
    let raises = tick_until(&b, &mut sup, &clock, t_ok + 16.0 * MIN);
    assert!(!raises.is_empty(), "{}", b.decisions());
    assert!(
        raises[0] >= t_ok + 15.0 * MIN,
        "one full hold from the kept copy: {raises:?}"
    );
}

// from tests/test_slot_hysteresis.py: ControllerFileShapes.test_a_failed_copy_still_steps_down
#[test]
fn controller_file_shapes_a_failed_copy_still_steps_down() {
    let b = Base::new("t6-shapes-copyfail-down");
    let path = b.controller_json();
    fs::write(&path, "{broken").unwrap();
    let clock = TestClock::new(NOW);
    {
        let _fault = faults::keep_copy_fails("PermissionError");
        let (mut sup, _) = build(&b, free_const(49.0), &clock, "off", 6);
        sup.tick();
        clock.add(180.0);
        sup.tick();
        assert_eq!(read(&path), "{broken");
    }
    let log = b.decisions();
    assert!(log.contains("WOULD slots 6 -> 5: AMBER"), "{log}");
    assert!(log.contains("WOULD slots 5 -> 4: AMBER"), "{log}");
}
