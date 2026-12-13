// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_pause_readings.py: the classify part of
//! PauseReadingUnits.test_k4_incomplete_load_never_advances_either_release_path. Every other test drives the
//! supervisor or mmrecover (T4); see NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use common::{base_settings, classify};
use serde_json::json;

// from tests/test_pause_readings.py: PauseReadingUnits.test_k4_incomplete_load_never_advances_either_release_path
// (the classify part: a window without load1 is not complete)
#[test]
fn k4_incomplete_load_is_not_complete() {
    let settings = base_settings(
        json!({"pause_newest_call.enabled": true, "pause_newest_call.max_minutes": 0.5,
                                        "pause_newest_call.resume_after_green_s": 60}),
    );
    let window = json!([{"t": 40, "free_pct": 80, "swap_used_mb": 100, "swap_total_mb": 2048, "comp_mb": 300,
                         "pressure": 1, "seg_pct": 1, "load1": null, "load5": 1}]);
    let complete = &classify(&window, &settings, None, false)[2];
    assert_eq!(complete, &json!(false));
}
