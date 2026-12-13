// SPDX-License-Identifier: Apache-2.0
//! Listed-number limits count every encountered pointer in escaped UTF-8 bytes.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing
)]

use mm_base::pyjson::{LISTED_BYTES_MAX, LISTED_COUNT_MAX, loads_listing_nonfinite};
use mm_tests_jobs::{TempData, run_within};
use serde_json::Value;
use std::time::Duration;

fn at_limit_error(doc: &str) {
    let err = loads_listing_nonfinite(doc).unwrap_err();
    assert_eq!(err.code, "E_JSON_LIMIT");
    assert_eq!(
        err.what,
        "more than 200000 non-finite numbers or 1 MiB of their places"
    );
    assert_eq!(err.fix, "write fewer non-finite numbers");
}

fn two_keys(long: &str) -> String {
    format!(r#"{{"a":Infinity,"{long}":-Infinity}}"#)
}

#[test]
fn c1_exact_pointer_budget_lists_both_values() {
    let _td = TempData::new("r7-c1");
    let key = "b".repeat(LISTED_BYTES_MAX - "/a/".len());
    let (value, listed) = loads_listing_nonfinite(&two_keys(&key)).unwrap();
    assert_eq!(value.get("a"), Some(&Value::Null));
    assert_eq!(value.get(&key), Some(&Value::Null));
    assert_eq!(
        listed,
        [
            ("/a".into(), f64::INFINITY),
            (format!("/{key}"), f64::NEG_INFINITY)
        ]
    );
}

#[test]
fn c2_one_byte_over_total_budget() {
    let _td = TempData::new("r7-c2");
    at_limit_error(&two_keys(&"b".repeat(LISTED_BYTES_MAX - "/a/".len() + 1)));
}

#[test]
fn c3_one_oversized_key() {
    let _td = TempData::new("r7-c3");
    let key = "k".repeat(LISTED_BYTES_MAX + 1);
    at_limit_error(&format!(r#"{{"{key}":NaN}}"#));
}

#[test]
fn c4_escaped_utf8_and_decimal_index_at_boundary() {
    let _td = TempData::new("r7-c4");
    let prefix = "/~0~1🦀/10/";
    let doc = |key: &str| format!(r#"{{"~/🦀":[0,0,0,0,0,0,0,0,0,0,{{"{key}":NaN}}]}}"#);
    let mut key = "k".repeat(LISTED_BYTES_MAX - prefix.len());
    let (value, listed) = loads_listing_nonfinite(&doc(&key)).unwrap();
    assert_eq!(value["~/🦀"][10].get(&key), Some(&Value::Null));
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, format!("{prefix}{key}"));
    assert!(listed[0].1.is_nan());
    key.push('k');
    at_limit_error(&doc(&key));
}

#[test]
fn c5_replaced_pointer_still_counts() {
    let _td = TempData::new("r7-c5");
    let key = "k".repeat(LISTED_BYTES_MAX / 2 - 1);
    let doc = |key: &str| format!(r#"{{"{key}":NaN,"{key}":-Infinity}}"#);
    let (value, listed) = loads_listing_nonfinite(&doc(&key)).unwrap();
    assert_eq!(value.get(&key), Some(&Value::Null));
    assert_eq!(listed, [(format!("/{key}"), f64::NEG_INFINITY)]);
    at_limit_error(&doc(&(key + "k")));
}

#[test]
fn c5_r2b_oversized_duplicate_prefix_keeps_listed_limit_error() {
    let _td = TempData::new("r7-c5-r2b-duplicate");
    let key = "k".repeat(LISTED_BYTES_MAX);
    let doc = format!(r#"{{"{key}":0,"{key}":NaN}}"#);
    run_within(move || at_limit_error(&doc), Duration::from_secs(5), None);
}

#[test]
fn c6_count_at_cap_and_one_over() {
    let _td = TempData::new("r7-c6");
    // A repeated short key keeps pointer bytes below their independent cap.
    let mut doc = String::from("{");
    doc.push_str(&r#""x":NaN,"#.repeat(LISTED_COUNT_MAX - 1));
    doc.push_str(r#""x":Infinity}"#);
    let (value, listed) = loads_listing_nonfinite(&doc).unwrap();
    assert_eq!(value.get("x"), Some(&Value::Null));
    assert_eq!(listed, [("/x".into(), f64::INFINITY)]);
    doc.pop();
    doc.push_str(r#","x":NaN}"#);
    at_limit_error(&doc);
}
