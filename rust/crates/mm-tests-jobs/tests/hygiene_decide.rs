// SPDX-License-Identifier: Apache-2.0
//! Worktree and cache hygiene, the pure decisions (contract H1 section 3, H2 section 14.2), from
//! tests/test_hygiene_decide.py: T1 `worktree_stale` in each state and in its order (pinned, locked, dirty,
//! superseded, unknown age, stale, fresh); T2 `cache_bloat` at, under and over its limit and with an unknown size.
//! Also the refusal order (`REFUSAL_ORDER`, section 9) and the shared vectors of the three pure functions
//! (vectors/worktree_stale, vectors/cache_bloat, vectors/reclaim_refusal), replayed here straight through mm-decide
//! (mm-conformance runs them too). No file but the vectors, no process, no clock: every value is given.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_tests_jobs::api::hygiene as h;
use mm_tests_jobs::code_dir;
use mm_tests_jobs::hygiene::same;
use serde_json::{Map, Value, json};
use std::fs;

const NOW: f64 = 1_800_000_000.0;
const H: f64 = 3600.0;

/// `facts(**over)`: a clean, unpinned, unlocked, not superseded tree whose newest file is 30 days old; stale after
/// 24 h. A Null value is the Python `None`.
fn facts(over: &[(&str, Value)]) -> Map<String, Value> {
    let mut f = Map::new();
    f.insert("pinned".into(), json!(false));
    f.insert("pin_unknown".into(), json!(false));
    f.insert("locked".into(), json!(false));
    f.insert("clean".into(), json!(true));
    f.insert("superseded".into(), json!(false));
    f.insert("newest_mtime".into(), json!(NOW - 30.0 * 24.0 * H));
    f.insert("stale_hours".into(), json!(24.0));
    for (k, v) in over {
        f.insert((*k).to_string(), v.clone());
    }
    f
}

/// `T1WorktreeStale.decide(**over)`: the answer has exactly state, why (a non-empty text) and immediate (a bool);
/// the same facts give the same answer; the facts are not changed.
fn decide(over: &[(&str, Value)]) -> Map<String, Value> {
    let f = facts(over);
    let before = f.clone();
    let got = h::worktree_stale(&f, NOW);
    assert_eq!(f, before, "the decision is pure: its facts are not changed");
    let mut keys: Vec<&str> = got.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["immediate", "state", "why"], "{got:?}");
    assert!(
        got["why"].as_str().is_some_and(|w| !w.is_empty()),
        "every state names why: {got:?}"
    );
    assert!(got["immediate"].is_boolean(), "{got:?}");
    assert_eq!(
        h::worktree_stale(&f.clone(), NOW),
        got,
        "the same facts give the same answer"
    );
    got
}

fn state_imm(got: &Map<String, Value>) -> (String, bool) {
    (
        got["state"].as_str().unwrap().to_string(),
        got["immediate"].as_bool().unwrap(),
    )
}

// ------------------------------------------------------------------------------------------------ T1

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_pinned
#[test]
fn t1_pinned() {
    assert_eq!(
        state_imm(&decide(&[("pinned", json!(true))])),
        ("PINNED".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_pin_set_unknown_counts_as_pinned
#[test]
fn t1_pin_set_unknown_counts_as_pinned() {
    assert_eq!(
        state_imm(&decide(&[("pin_unknown", json!(true))])),
        ("PINNED".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_pinned_comes_before_every_other_fact
#[test]
fn t1_pinned_comes_before_every_other_fact() {
    for key in ["pinned", "pin_unknown"] {
        let got = decide(&[
            ("locked", json!(true)),
            ("clean", json!(false)),
            ("superseded", json!(true)),
            ("newest_mtime", Value::Null),
            (key, json!(true)),
        ]);
        assert_eq!(got["state"], "PINNED", "{key}");
    }
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_locked
#[test]
fn t1_locked() {
    assert_eq!(
        state_imm(&decide(&[("locked", json!(true))])),
        ("LOCKED".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_locked_comes_before_dirty_and_superseded
#[test]
fn t1_locked_comes_before_dirty_and_superseded() {
    let got = decide(&[
        ("locked", json!(true)),
        ("clean", json!(false)),
        ("superseded", json!(true)),
    ]);
    assert_eq!(got["state"], "LOCKED");
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_dirty
#[test]
fn t1_dirty() {
    assert_eq!(
        state_imm(&decide(&[("clean", json!(false))])),
        ("DIRTY".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_dirty_comes_before_superseded
#[test]
fn t1_dirty_comes_before_superseded() {
    let got = decide(&[("clean", json!(false)), ("superseded", json!(true))]);
    assert_eq!(got["state"], "DIRTY");
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_superseded_is_stale_at_once
#[test]
fn t1_superseded_is_stale_at_once() {
    // fresh, fresh, unknown age, future: superseded wins
    for mtime in [
        json!(NOW),
        json!(NOW - 60.0),
        Value::Null,
        json!(NOW + 3600.0),
    ] {
        let got = decide(&[("superseded", json!(true)), ("newest_mtime", mtime.clone())]);
        assert_eq!(
            state_imm(&got),
            ("STALE".into(), true),
            "newest_mtime {mtime}"
        );
    }
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_unknown_age
#[test]
fn t1_unknown_age() {
    assert_eq!(
        state_imm(&decide(&[("newest_mtime", Value::Null)])),
        ("UNKNOWN".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_stale_at_exactly_stale_hours
#[test]
fn t1_stale_at_exactly_stale_hours() {
    assert_eq!(
        state_imm(&decide(&[("newest_mtime", json!(NOW - 24.0 * H))])),
        ("STALE".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_stale_over_the_limit
#[test]
fn t1_stale_over_the_limit() {
    assert_eq!(state_imm(&decide(&[])), ("STALE".into(), false));
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_fresh_just_under_the_limit
#[test]
fn t1_fresh_just_under_the_limit() {
    assert_eq!(
        state_imm(&decide(&[("newest_mtime", json!(NOW - 24.0 * H + 1.0))])),
        ("FRESH".into(), false)
    );
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_fractional_stale_hours
#[test]
fn t1_fractional_stale_hours() {
    let at = decide(&[
        ("stale_hours", json!(0.5)),
        ("newest_mtime", json!(NOW - 1800.0)),
    ]);
    assert_eq!(at["state"], "STALE");
    let under = decide(&[
        ("stale_hours", json!(0.5)),
        ("newest_mtime", json!(NOW - 1799.0)),
    ]);
    assert_eq!(under["state"], "FRESH");
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_fresh_now
#[test]
fn t1_fresh_now() {
    assert_eq!(decide(&[("newest_mtime", json!(NOW))])["state"], "FRESH");
}

// from tests/test_hygiene_decide.py: T1WorktreeStale.test_future_mtime_is_fresh
#[test]
fn t1_future_mtime_is_fresh() {
    let got = decide(&[("newest_mtime", json!(NOW + 3600.0))]);
    assert_eq!(state_imm(&got), ("FRESH".into(), false));
    assert!(
        got["why"].as_str().unwrap().contains("mtime in the future"),
        "{got:?}"
    );
}

// ------------------------------------------------------------------------------------------------ T2

// from tests/test_hygiene_decide.py: T2CacheBloat.test_under_at_over_and_unknown
#[test]
fn t2_under_at_over_and_unknown() {
    let cases: [(Option<u64>, f64, &str); 7] = [
        (Some(20_000_000_000 - 1), 20.0, "OK"),
        (Some(20_000_000_000), 20.0, "BLOAT"),
        (Some(20_000_000_001), 20.0, "BLOAT"),
        (Some(0), 20.0, "OK"),
        (None, 20.0, "UNKNOWN"),
        (Some(500_000_000 - 1), 0.5, "OK"),
        (Some(500_000_000), 0.5, "BLOAT"),
    ];
    for (nbytes, max_gb, want) in cases {
        assert_eq!(
            h::cache_bloat(nbytes, max_gb),
            want,
            "nbytes {nbytes:?} max_gb {max_gb}"
        );
    }
}

// from tests/test_hygiene_decide.py: T2CacheBloat.test_decimal_gigabytes
#[test]
fn t2_decimal_gigabytes() {
    // GB is 1e9 bytes, not 2**30: 1 GiB is over a 1 GB limit and 1e9 - 1 bytes is under it
    assert_eq!(h::cache_bloat(Some(1 << 30), 1.0), "BLOAT");
    assert_eq!(h::cache_bloat(Some(1_000_000_000 - 1), 1.0), "OK");
}

// ------------------------------------------------------------------------------------------------ refusal order

// contract section 9 (core/mmdecide.py REFUSAL_ORDER): the order in which `mm reclaim` names a refusal
#[test]
fn refusal_order_is_the_contract_order() {
    assert_eq!(
        h::REFUSAL_ORDER,
        [
            "gone",
            "changed",
            "kept",
            "link",
            "protected",
            "walk_unknown",
            "holds_unreadable",
            "held",
            "pinned",
            "locked",
            "dirty",
            "unmerged",
            "fresh",
            "queue_busy",
            "held_command",
            "in_use_unknown",
            "in_use",
        ]
    );
}

// every word is the first hit when it holds, whatever later word holds too; a false value is no refusal
#[test]
fn reclaim_refusal_names_the_first_word_that_holds() {
    let words = h::REFUSAL_ORDER;
    for (k, word) in words.iter().enumerate() {
        let mut f = Map::new();
        for later in &words[k + 1..] {
            f.insert((*later).to_string(), json!(format!("later {later}")));
        }
        f.insert((*word).to_string(), json!(format!("first {word}")));
        for earlier in &words[..k] {
            f.insert((*earlier).to_string(), Value::Null);
        }
        let got = h::reclaim_refusal(&f).unwrap_or_else(|| panic!("no refusal for {word}"));
        assert_eq!(
            Value::Object(got),
            json!({"reason": word, "detail": format!("first {word}")})
        );
    }
    let mut none = Map::new();
    for w in words {
        none.insert(w.to_string(), json!(false));
    }
    assert_eq!(h::reclaim_refusal(&none), None);
    assert_eq!(h::reclaim_refusal(&Map::new()), None);
    let mut t = Map::new();
    t.insert("dirty".into(), json!(true));
    assert_eq!(
        h::reclaim_refusal(&t).map(Value::Object),
        Some(json!({"reason": "dirty", "detail": ""})),
        "True as a detail gives an empty detail"
    );
}

// ------------------------------------------------------------------------------------------------ shared vectors

/// The vectors of one function: (case, input, expected), sorted by file name; at least one.
fn vectors(function: &str) -> Vec<(String, Value, Value)> {
    let dir = code_dir().join("vectors").join(function);
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no vectors in {}", dir.display());
    files
        .iter()
        .map(|p| {
            let v: Value = serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap();
            assert_eq!(v["function"], function, "{}", p.display());
            assert_eq!(v["settings"], "base", "{}", p.display());
            assert_eq!(v["settings_over"], json!({}), "{}", p.display());
            (
                v["case"].as_str().unwrap().to_string(),
                v["input"].clone(),
                v["expected"].clone(),
            )
        })
        .collect()
}

// vectors/worktree_stale: every state, the order, the limit, the texts (%.1f and %g), the missing keys
#[test]
fn vectors_worktree_stale() {
    let mut fails = Vec::new();
    for (case, input, expected) in vectors("worktree_stale") {
        let f = input["f"].as_object().unwrap();
        let now = input["now"].as_f64().unwrap();
        match h::worktree_stale_result(f, now) {
            Ok(got) if same(&Value::Object(got.clone()), &expected) => {}
            Ok(got) => fails.push(format!(
                "{case}: got {} want {expected}",
                Value::Object(got)
            )),
            Err(e) => fails.push(format!("{case}: error {e:?}")),
        }
    }
    assert!(
        fails.is_empty(),
        "{} failed:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

// vectors/cache_bloat: under, at, over, unknown; ints compare exactly with the float limit (above 2**53 too)
#[test]
fn vectors_cache_bloat() {
    let mut fails = Vec::new();
    for (case, input, expected) in vectors("cache_bloat") {
        let nbytes = match &input["nbytes"] {
            Value::Null => None,
            v => Some(v.as_u64().unwrap_or_else(|| panic!("{case}: nbytes {v}"))),
        };
        let max_gb = input["max_gb"].as_f64().unwrap();
        let got = h::cache_bloat(nbytes, max_gb);
        if expected != got {
            fails.push(format!("{case}: got {got} want {expected}"));
        }
    }
    assert!(
        fails.is_empty(),
        "{} failed:\n{}",
        fails.len(),
        fails.join("\n")
    );
}

// vectors/reclaim_refusal: every REFUSAL_ORDER word as the first hit, True and false values, unknown words
#[test]
fn vectors_reclaim_refusal() {
    let mut fails = Vec::new();
    let mut firsts = std::collections::BTreeSet::new();
    for (case, input, expected) in vectors("reclaim_refusal") {
        let got =
            h::reclaim_refusal(input["f"].as_object().unwrap()).map_or(Value::Null, Value::Object);
        if !same(&got, &expected) {
            fails.push(format!("{case}: got {got} want {expected}"));
        }
        if let Some(w) = expected["reason"].as_str() {
            firsts.insert(w.to_string());
        }
    }
    assert!(
        fails.is_empty(),
        "{} failed:\n{}",
        fails.len(),
        fails.join("\n")
    );
    let all: std::collections::BTreeSet<String> =
        h::REFUSAL_ORDER.iter().map(|w| (*w).to_string()).collect();
    assert_eq!(
        firsts, all,
        "every REFUSAL_ORDER word is a first hit in some vector"
    );
}
