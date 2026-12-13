// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_slot_trial_review_r2.py (independent confirmation of a5b8fe2; synthetic readings only):
//! ConfirmRoundOneFix.test_future_demand_resets_to_now_and_holds_exactly_normal_interval, and the legacy-input part
//! of test_declared_missing_start_and_legacy_input_behaviors. The other tests drive the supervisor's `_proc_facts`
//! (T4); see NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::float_cmp
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::{NOW, evaluate, num, slot_decide, trial_settings};
use serde_json::{Value, json};

// from tests/test_slot_trial_review_r2.py: ConfirmRoundOneFix.test_future_demand_resets_to_now_and_holds_exactly_normal_interval
#[test]
fn future_demand_resets_to_now_and_holds_exactly_normal_interval() {
    let s = trial_settings(json!({}));
    let state = json!({"green_since": NOW - 7200.0, "last_change": NOW - 7200.0, "demand_since": NOW + 3600.0});
    let mut inp = json!({"now": NOW, "mac_state": "GREEN", "slots": 5, "busy": 5, "waiting": 2});
    let mut result = slot_decide(&state, &inp, &s);
    assert_eq!(num(&result["state"]["demand_since"]), NOW);
    assert_eq!(result["slots"], Value::Null);
    let hold = num(&s["slots.raise_green_minutes"]) * 60.0;
    for (elapsed, expected) in [(hold - 1.0, Value::Null), (hold, json!(6))] {
        inp["now"] = json!(NOW + elapsed);
        result = slot_decide(&result["state"], &inp, &s);
        assert_eq!(result["slots"], expected, "elapsed={elapsed}");
    }
}

// from tests/test_slot_trial_review_r2.py: ConfirmRoundOneFix.test_declared_missing_start_and_legacy_input_behaviors
// (the legacy `slot_cpu` input part; the supervisor part is T4's)
#[test]
fn declared_missing_start_and_legacy_input_behaviors_legacy_part() {
    let alerts = evaluate(
        &json!({"slot_cpu": {".slot.1": 4.5}}),
        &trial_settings(json!({})),
        NOW,
        &[],
        None,
    );
    assert_eq!(alerts.iter().filter(|c| c["name"] == "SLOT_CPU").count(), 1);
}
