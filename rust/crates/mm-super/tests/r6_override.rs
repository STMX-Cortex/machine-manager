// SPDX-License-Identifier: Apache-2.0
//! R6 review B3: an override.json whose number the port's JSON rule refuses (1e999, NaN) is an invalid pin, as in
//! Python d0fe3fe (`slot_pin`: "until not finite", "slots not an integer"); invalid JSON is no pin. The tick goes
//! on: the ceiling and the floor still apply, SLOT_STATE:pin is raised, status.json is written. Fix 3: an int of
//! any size is an int (10**400 clamps to 16), and one of more than 4300 digits is no override (Python's ValueError).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
#![allow(clippy::arithmetic_side_effects)]

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use mm_base::MmError;
use mm_super::{Options, Sampler, Supervisor};
use serde_json::json;

fn sampler(red: bool) -> Sampler {
    Box::new(move |now, ticks| {
        let mut d = calm_sample(now);
        if red {
            for (k, v) in obj(json!({"free_pct": 30})) {
                d.insert(k, v);
            }
        }
        Ok::<_, MmError>((d, ticks))
    })
}

/// Act mode, slots file at 13, ceiling 10, floor 3, override.json = `doc`; one tick. Returns the data folder and
/// the slot file's text after the tick.
fn tick_with(doc: &str, red: bool) -> (TempData, String) {
    let d = TempData::new();
    let f = Fakes::new(Some(FakeQueue::new(&d.file(&["queue"]), 13)));
    std::fs::write(d.file(&["override.json"]), doc).unwrap();
    let test_slots = d.root.join("test-slots");
    std::fs::write(&test_slots, "13\n").unwrap();
    let p = format!("{:?}", test_slots.to_str().unwrap());
    d.settings(&[
        ("slots.cores", "16"),
        ("slots.floor", "3"),
        ("slots.ceiling", "10"),
        ("mode.observe", "false"),
        ("mode.slot_writes", "\"test\""),
        ("mode.slots_file", &p),
    ]);
    let now = Arc::new(Mutex::new(mm_base::time::now()));
    let tc = Arc::clone(&now);
    let o = Options {
        kernel: false,
        sizes: false,
        slow_jobs: false,
        check_readings: false,
        sampler: Some(sampler(red)),
        clock: Some(Arc::new(move || *tc.lock().unwrap())),
        ..Options::default()
    };
    let mut s = Supervisor::new(profile(json!({})), o, f.deps()).unwrap();
    s.tick().unwrap();
    let after = std::fs::read_to_string(&test_slots).unwrap();
    (d, after)
}

fn pin_alert(d: &TempData) -> Option<String> {
    d.pushed()
        .into_iter()
        .find(|r| r["key"] == json!("SLOT_STATE:pin"))
        .map(|r| r["text"].as_str().unwrap().to_string())
}

#[test]
fn a_non_finite_pin_is_an_invalid_pin_and_the_ceiling_applies() {
    for (doc, reason) in [
        (
            r#"{"slots": 13, "until": 1e999, "reason": "r"}"#,
            "until not finite",
        ),
        (r#"{"slots": 13, "until": -Infinity}"#, "until not finite"),
        (r#"{"slots": 13, "until": NaN}"#, "until not finite"),
        (
            r#"{"slots": NaN, "until": 99999999999}"#,
            "slots not an integer",
        ),
        (
            r#"{"slots": 1e999, "until": 99999999999}"#,
            "slots not an integer",
        ),
    ] {
        let (d, after) = tick_with(doc, false);
        assert_eq!(after, "10\n", "{doc}: down to the ceiling");
        let text = pin_alert(&d).unwrap_or_default();
        assert!(
            text.starts_with(&format!("slot pin invalid: {reason}; ")),
            "{doc}: {text:?}"
        );
        assert!(d.file(&["status.json"]).exists(), "{doc}: status written");
        drop(d);
    }
}

#[test]
fn a_non_finite_pin_at_red_goes_to_the_floor() {
    let (d, after) = tick_with(r#"{"slots": 13, "until": 1e999}"#, true);
    assert_eq!(after, "3\n");
    assert!(pin_alert(&d).is_some());
}

#[test]
fn an_override_that_is_not_json_is_no_pin() {
    let (d, after) = tick_with("{", false);
    assert_eq!(after, "10\n");
    assert_eq!(pin_alert(&d), None, "Python read_json: None, no reason");
}

/// Fix 3: a JSON int of any size up to 4300 digits is an int for slot_pin (Python d0fe3fe): the pin is active and
/// clamps to 1..16; a pin above the ceiling is kept.
#[test]
fn a_huge_integer_pin_clamps_at_both_ends() {
    let huge = format!("1{}", "0".repeat(400));
    for (slots, want) in [(huge.clone(), "16\n"), (format!("-{huge}"), "1\n")] {
        let doc = format!(r#"{{"slots": {slots}, "until": 99999999999, "reason": "r"}}"#);
        let (d, after) = tick_with(&doc, false);
        assert_eq!(after, want, "slots of {} chars", slots.len());
        assert_eq!(pin_alert(&d), None, "an active pin is valid");
    }
    // float(10**400) is Python's OverflowError: "until not finite"
    let (d, after) = tick_with(&format!(r#"{{"slots": 13, "until": {huge}}}"#), false);
    assert_eq!(after, "10\n");
    let text = pin_alert(&d).unwrap_or_default();
    assert!(
        text.starts_with("slot pin invalid: until not finite; "),
        "{text:?}"
    );
}

/// Fix 3: Python's json.loads raises ValueError for an int of more than 4300 digits, so read_json gives None: no
/// pin, no reason, the tick goes on (the ceiling applies).
#[test]
fn an_integer_of_more_than_4300_digits_is_no_override() {
    let long = "9".repeat(4301);
    for doc in [
        format!(r#"{{"slots": {long}, "until": 99999999999}}"#),
        format!(r#"{{"slots": -{long}, "until": 99999999999}}"#),
        format!(r#"{{"slots": 13, "until": {long}}}"#),
        format!(r#"{{"slots": 13, "until": NaN, "x": [{long}]}}"#),
    ] {
        let (d, after) = tick_with(&doc, false);
        assert_eq!(after, "10\n", "a doc of {} chars", doc.len());
        assert_eq!(pin_alert(&d), None, "no override: no reason");
        assert!(d.file(&["status.json"]).exists(), "the tick went on");
    }
}

/// Fix 4 item 3: an int of more than 4300 digits fails Python's json.loads wherever it is, also in a field that
/// slot_pin ignores and in a value that a later repeated key replaces: no override, no reason, the tick goes on.
#[test]
fn a_long_integer_in_an_ignored_or_replaced_field_is_no_override() {
    let long = "9".repeat(4301);
    for doc in [
        format!(r#"{{"slots": 13, "until": 99999999999, "note": {long}}}"#),
        format!(r#"{{"slots": {long}, "slots": 13, "until": 99999999999}}"#),
    ] {
        let (d, after) = tick_with(&doc, false);
        assert_eq!(after, "10\n", "a doc of {} chars", doc.len());
        assert_eq!(pin_alert(&d), None);
        assert!(d.file(&["status.json"]).exists());
    }
}

/// Fix 4 item 8 (Python d0fe3fe probes): a document that is a non-finite float is "not an object"; a non-finite
/// reason of a valid pin is Python's str() of it, the text after "pin: ".
#[test]
fn non_finite_documents_and_reasons_read_as_python() {
    for doc in ["Infinity", "-Infinity", "NaN", "1e400", "[NaN]"] {
        let (d, after) = tick_with(doc, false);
        assert_eq!(after, "10\n", "{doc}");
        let text = pin_alert(&d).unwrap_or_default();
        assert!(
            text.starts_with("slot pin invalid: not an object; "),
            "{doc}: {text:?}"
        );
    }
    let dir = std::env::temp_dir().join(format!("mm-r6-reason-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("override.json");
    for (reason, want) in [
        ("NaN", "nan"),
        ("-Infinity", "-inf"),
        ("1e400", "inf"),
        ("[NaN, 1, \"a\"]", "[nan, 1, 'a']"),
        ("{\"a\": Infinity}", "{'a': inf}"),
        ("\"plain\"", "plain"),
    ] {
        std::fs::write(
            &f,
            format!(r#"{{"slots": 12, "until": 99999999999, "reason": {reason}}}"#),
        )
        .unwrap();
        let v = mm_super::files::read_override(&f).unwrap();
        assert_eq!(mm_base::py::str_of(&v["reason"]), want, "{reason}");
        assert_eq!(v["slots"], json!(12), "{reason}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    // a valid pin with a non-finite reason is active: 13 -> 12, no pin alert
    let (d, after) = tick_with(
        r#"{"slots": 12, "until": 99999999999, "reason": NaN}"#,
        false,
    );
    assert_eq!(after, "12\n");
    assert_eq!(pin_alert(&d), None);
}

/// Fix 5 item 4: a nested repeated key inside a repeated "reason" (Python d0fe3fe: "pin: {'x': nan}").
#[test]
fn a_nested_repeated_key_keeps_the_reason_as_python() {
    let dir = std::env::temp_dir().join(format!("mm-r6-dup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("override.json");
    std::fs::write(
        &f,
        r#"{"slots": 12, "until": 99999999999, "reason": {"x": Infinity}, "reason": {"x": 0, "x": NaN}}"#,
    )
    .unwrap();
    let v = mm_super::files::read_override(&f).unwrap();
    assert_eq!(mm_base::py::str_of(&v["reason"]), "{'x': nan}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Fix 5 item 3: 100,000 NaN in a field that no reader uses (and 10,000 in the reason) are read in one go: the
/// listed pointers are indexed (a loose bound, far above the time it takes).
#[test]
fn many_non_finite_numbers_are_read_fast() {
    let dir = std::env::temp_dir().join(format!("mm-r6-many-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("override.json");
    let many = vec!["NaN"; 100_000].join(", ");
    let some = vec!["Infinity"; 10_000].join(", ");
    std::fs::write(
        &f,
        format!(r#"{{"slots": 12, "until": 99999999999, "x": [{many}], "reason": [{some}]}}"#),
    )
    .unwrap();
    let t0 = std::time::Instant::now();
    let v = mm_super::files::read_override(&f).unwrap();
    let took = t0.elapsed();
    assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    assert_eq!(v["slots"], json!(12));
    let r = mm_base::py::str_of(&v["reason"]);
    assert!(
        r.starts_with("[inf, inf, ") && r.ends_with(", inf]"),
        "{}",
        r.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Fix 6 item 5: a document whose non-finite numbers need more memory than this port keeps (a 32 KiB key over
/// 32,768 NaN) is an invalid pin: no pin, the tick goes on, the ceiling applies, SLOT_STATE:pin says why.
#[test]
fn an_override_over_the_bound_is_an_invalid_pin() {
    let key = "k".repeat(32 * 1024);
    let many = vec!["NaN"; 32_768].join(", ");
    let doc = format!(r#"{{"slots": 13, "until": 99999999999, "{key}": [{many}]}}"#);
    let (d, after) = tick_with(&doc, false);
    assert_eq!(after, "10\n");
    let text = pin_alert(&d).unwrap_or_default();
    assert!(
        text.starts_with("slot pin invalid: override.json more than 200000 non-finite numbers or 1 MiB of their places; "),
        "{text:?}"
    );
    assert!(d.file(&["status.json"]).exists());
}
