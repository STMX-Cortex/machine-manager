// SPDX-License-Identifier: Apache-2.0
//! Ported from tests/test_consistency.py: StatusAge.test_status_fresh_s_range (the settings part of the status.json
//! age limits). The other tests read the queue adapter, the pool adapter, `mm status`, mmplace, the launch gate or
//! `mm run`'s arguments (T1, T4, T5); see NOT-PORTED.md.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod common;

use common::{Loader, defaults, write_settings};
use serde_json::json;

// from tests/test_consistency.py: StatusAge.test_status_fresh_s_range
data_test! {
    fn status_fresh_s_range(data) {
        write_settings(data, &[("other.status_fresh_s", json!(5))]);
        let mut st = Loader::new();
        st.load();
        assert!(st.problem().unwrap_or_default().contains("other.status_fresh_s"));
        assert_eq!(defaults()["other.status_fresh_s"], 60);
    }
}
