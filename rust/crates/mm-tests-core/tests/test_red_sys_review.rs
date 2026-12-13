// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_red_sys_review.py: an upgrade must retain the last good owner settings.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use common::{Loader, base_settings, write_settings};
use serde_json::{Value, json};

// from tests/test_red_sys_review.py: RedSysUpgradeReview.test_bad_owner_file_after_upgrade_keeps_pre_upgrade_lastgood
data_test! {
    fn bad_owner_file_after_upgrade_keeps_pre_upgrade_lastgood(data) {
        // All other settings and defaults are unchanged from 6af93dc. This is the flat cache that its Settings.load()
        // wrote before the upgrade.
        let mut legacy = base_settings(json!({"slots.floor": 7, "slots.ceiling": 10}));
        legacy.shift_remove("slots.red_sys_needs_memory_sign");
        legacy.shift_remove("slots.red_sys_comp_growth_mb_60s");
        common::write_atomic(&data.join("state").join("settings.lastgood.json"), &Value::Object(legacy).to_string());

        // An ordinary TOML boolean typo on the first start of the new version.
        write_settings(data, &[("slots.red_sys_needs_memory_sign", json!("false"))]);
        let mut settings = Loader::new();
        let loaded = settings.load();
        assert!(settings.problem().is_some_and(|p| !p.is_empty()), "the bad owner value must still be reported");
        let loaded = loaded.expect("the upgrade discarded a valid pre-upgrade last-good cache");
        assert_eq!(loaded["slots.floor"], 7, "retain owner values, rather than replacing them with defaults");
        assert_eq!(loaded["slots.red_sys_needs_memory_sign"], true);
        assert_eq!(loaded["slots.red_sys_comp_growth_mb_60s"], 256);
    }
}
