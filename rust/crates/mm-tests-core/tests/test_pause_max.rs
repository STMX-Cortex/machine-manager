// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_pause_max.py: the classify part of PauseMax.test_hold_back_reasons_match_how_classify_builds_them
//! and PauseMax.test_range. Every other test runs a real call under the supervisor (T4); see NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use common::{Loader, classify, defaults, validate};
use serde_json::{Value, json};

const KERNEL_RED: &str = "kernel memorystatus event (no paging space or suspending)";
const DISK_GB: f64 = 200.0;

// from tests/test_pause_max.py: PauseMax.test_hold_back_reasons_match_how_classify_builds_them
// (the classify part; the mmsuper.critical and mmsuper.cap_holds assertions are T4's)
data_test! {
    fn hold_back_reasons_match_how_classify_builds_them(_data) {
        let s = Loader::new().load().unwrap();
        let w: Vec<Value> = (0..2)
            .map(|k: i32| json!({"t": 1_800_000_000.0 - 60.0 + 60.0 * f64::from(k), "free_pct": 70,
                "swap_used_mb": 1900 + 10 * k, "swap_total_mb": 2000, "comp_mb": 300, "pressure": 1, "seg_pct": 95,
                "load1": 1, "load5": 1, "sys_pct": 10}))
            .collect();
        let r = classify(&Value::Array(w), &s, Some(DISK_GB), true);
        assert_eq!(r[0], "RED");
        let mut reasons: Vec<String> = r[1].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
        reasons.sort();
        let mut want = vec![KERNEL_RED.to_string(), "compressor segments 95% of limit".to_string(),
                            "swap 1910 of 2000 MB and growing".to_string()];
        want.sort();
        assert_eq!(reasons, want, "fixture: the three reasons");
    }
}

// from tests/test_pause_max.py: PauseMax.test_range
#[test]
fn range() {
    let base = defaults();
    for bad in [json!(-1), json!(1441), json!("5"), json!(true)] {
        let mut f = base.clone();
        f.insert("pause_newest_call.max_minutes".into(), bad.clone());
        assert!(!validate(&f).is_empty(), "{bad}");
    }
    for good in [json!(0), json!(0.5), json!(20), json!(1440)] {
        let mut f = base.clone();
        f.insert("pause_newest_call.max_minutes".into(), good.clone());
        assert_eq!(validate(&f), Vec::<String>::new(), "{good}");
    }
}
