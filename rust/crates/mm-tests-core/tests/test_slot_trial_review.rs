// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_slot_trial_review.py (independent round-one review; synthetic inputs only): ReviewTimers and
//! ReviewVectors.test_updated_green_vectors_still_isolate_the_named_guard. Not ported here: ReviewCallCPU (the
//! supervisor's `_proc_facts`, T4) and ReviewVectors.test_all_vector_outputs_match_contract (every vector runs in
//! mm-conformance, T1). See NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::float_cmp
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::{Ctl, NOW, classify, num, sample, slot_decide, trial_settings, validate, vectors_of};
use serde_json::{Value, json};

fn settings() -> common::Flat {
    trial_settings(json!({}))
}

// from tests/test_slot_trial_review.py: ReviewTimers.test_backward_clock_step_does_not_keep_demand_in_the_future
#[test]
fn backward_clock_step_does_not_keep_demand_in_the_future() {
    let mut ctl = Ctl::new(&settings(), json!({"last_change": NOW - 7200.0}));
    ctl.decide(NOW, "STEADY", &[], 5, 5, 2, false);
    // The wall clock steps back an hour before GREEN starts. After this point GREEN and demand hold together for the
    // configured 15 minutes.
    ctl.decide(NOW - 3600.0, "GREEN", &[], 5, 5, 2, false);
    assert_eq!(num(&ctl.st()["green_since"]), NOW - 3600.0);
    assert_eq!(
        ctl.decide(NOW - 2700.0, "GREEN", &[], 5, 5, 2, false),
        Some(6),
        "a future demand timestamp adds an extra hour to the GREEN hold"
    );
}

// from tests/test_slot_trial_review.py: ReviewTimers.test_band_flapping_restarts_green_hold
#[test]
fn band_flapping_restarts_green_hold() {
    let mut ctl = Ctl::new(&settings(), json!({}));
    for (elapsed, load, expected) in [
        (0.0, json!(7.9), None),
        (890.0, json!(8), None),
        (900.0, json!(7.9), None),
        (1799.0, json!(7.9), None),
        (1800.0, json!(7.9), Some(6)),
    ] {
        let r = classify(
            &json!([sample(NOW + elapsed, json!({"load1": load}))]),
            &settings(),
            None,
            false,
        );
        let reasons: Vec<String> = r[1]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_str().unwrap().to_string())
            .collect();
        let reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
        assert_eq!(
            ctl.decide(
                NOW + elapsed,
                r[0].as_str().unwrap(),
                &reasons,
                5,
                5,
                2,
                false
            ),
            expected,
            "{elapsed}"
        );
    }
}

// from tests/test_slot_trial_review.py: ReviewTimers.test_demand_stopping_and_restarting_needs_full_hold
#[test]
fn demand_stopping_and_restarting_needs_full_hold() {
    for (busy, waiting) in [(4, 2), (5, 0)] {
        let mut ctl = Ctl::new(&settings(), json!({}));
        ctl.decide(NOW, "GREEN", &[], 5, 5, 2, false);
        ctl.decide(NOW + 890.0, "GREEN", &[], 5, busy, waiting, false);
        assert_eq!(
            ctl.st()["demand_since"],
            Value::Null,
            "busy={busy} waiting={waiting}"
        );
        assert_eq!(ctl.decide(NOW + 900.0, "GREEN", &[], 5, 5, 2, false), None);
        assert_eq!(ctl.decide(NOW + 1799.0, "GREEN", &[], 5, 5, 2, false), None);
        assert_eq!(
            ctl.decide(NOW + 1800.0, "GREEN", &[], 5, 5, 2, false),
            Some(6)
        );
    }
}

// from tests/test_slot_trial_review.py: ReviewTimers.test_upgrade_without_demand_time_and_hold_range_ends
#[test]
fn upgrade_without_demand_time_and_hold_range_ends() {
    for minutes in [1, 240] {
        let mut ctl = Ctl::new(
            &trial_settings(json!({"slots.raise_green_minutes": minutes})),
            json!({"green_since": NOW - 86400.0, "last_change": NOW - 86400.0}),
        );
        assert_eq!(
            ctl.decide(NOW, "GREEN", &[], 5, 5, 2, false),
            None,
            "minutes={minutes}"
        );
        assert_eq!(num(&ctl.st()["demand_since"]), NOW);
        let hold = f64::from(minutes) * 60.0;
        assert_eq!(
            ctl.decide(NOW + hold - 1.0, "GREEN", &[], 5, 5, 2, false),
            None
        );
        assert_eq!(
            ctl.decide(NOW + hold, "GREEN", &[], 5, 5, 2, false),
            Some(6)
        );
    }
}

// from tests/test_slot_trial_review.py: ReviewTimers.test_load1_band_range_ends_and_missing_reading
#[test]
fn load1_band_range_ends_and_missing_reading() {
    for band in [0.1, 4.0] {
        let band_json = if band == 4.0 { json!(4) } else { json!(band) };
        let s = trial_settings(json!({"slots.green_load1_per_core": band_json}));
        assert_eq!(validate(&s), Vec::<String>::new());
        for (load, expected) in [
            (json!(band * 10.0 - 0.001), "GREEN"),
            (json!(band * 10.0), "STEADY"),
            (json!(band * 10.0 + 0.001), "STEADY"),
            (Value::Null, "STEADY"),
        ] {
            // One sample: the unchanged sustained RED rule is not met.
            let got = classify(
                &json!([sample(NOW, json!({"load1": load}))]),
                &s,
                None,
                false,
            );
            assert_eq!(got[0], expected, "band={band} load={load}");
            assert_eq!(got[2], !load.is_null(), "band={band} load={load}");
        }
    }
}

// from tests/test_slot_trial_review.py: ReviewVectors.test_updated_green_vectors_still_isolate_the_named_guard
#[test]
fn updated_green_vectors_still_isolate_the_named_guard() {
    let cases: Vec<(String, Value, common::Flat)> = vectors_of("slot_decide");
    for name in [
        "green-at-ceiling",
        "green-held-after-red",
        "green-held-after-trim",
        "green-no-demand",
        "green-too-short",
        "green-wide-waiting",
    ] {
        let (_, vector, original) = cases
            .iter()
            .find(|(n, _, _)| n.trim_end_matches(".json") == name)
            .unwrap();
        let mut i = vector["input"].clone();
        let mut s = original.clone();
        assert_eq!(
            slot_decide(&i["state"], &i["inp"], &s)["slots"],
            Value::Null,
            "{name}"
        );
        let now = num(&i["inp"]["now"]);
        match name {
            "green-at-ceiling" => {
                let c = s["slots.ceiling"].as_i64().unwrap();
                s.insert("slots.ceiling".into(), json!(c + 1));
            }
            "green-held-after-red" => {
                i["state"]["last_red"] = json!(now - num(&s["slots.hold_after_red_minutes"]) * 60.0)
            }
            "green-held-after-trim" => i["inp"]["events"] = json!([]),
            "green-no-demand" => i["inp"]["waiting"] = s["slots.raise_requires_waiting"].clone(),
            "green-too-short" => {
                i["state"]["green_since"] = json!(now - num(&s["slots.raise_green_minutes"]) * 60.0)
            }
            _ => i["inp"]["wx_waiting"] = json!(false),
        }
        assert_eq!(
            slot_decide(&i["state"], &i["inp"], &s)["slots"],
            json!(i["inp"]["slots"].as_i64().unwrap() + 1),
            "{name}"
        );
    }
}
