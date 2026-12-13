// SPDX-License-Identifier: Apache-2.0
//! U2 `[capacity]` settings: defaults, each key's range, pair strings, one CPU in two pairs, tags, host_name (C1).
//!
//! Every check goes through the existing entry points (`settings::defaults`, `settings::merge`,
//! `settings::validate`), so this file needs no guessed program names.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use mm_base::settings;
use serde_json::{Map, Value, json};

/// The defaults with `[capacity]` keys over them (as a settings.toml would set them).
fn flat_with(over: &[(&str, Value)]) -> Map<String, Value> {
    let mut flat = settings::defaults();
    for (k, v) in over {
        flat.insert((*k).to_string(), v.clone());
    }
    flat
}

/// The problems for `over`; at least one must name `key` (and `value_text`, when given).
fn assert_refused(over: &[(&str, Value)], key: &str, value_text: Option<&str>) {
    let bad = settings::validate(&flat_with(over), None);
    assert!(
        bad.iter()
            .any(|m| m.contains(key) && value_text.is_none_or(|t| m.contains(t))),
        "{over:?} must be refused naming {key} (value {value_text:?}); got {bad:?}"
    );
}

fn assert_accepted(over: &[(&str, Value)]) {
    assert_eq!(
        settings::validate(&flat_with(over), None),
        Vec::<String>::new(),
        "{over:?} must be accepted"
    );
}

/// Pairs "2i,2i+1" for i in 0..n: no CPU number twice.
fn distinct_pairs(n: usize, start: usize) -> Value {
    Value::Array(
        (0..n)
            .map(|i| json!(format!("{},{}", start + 2 * i, start + 2 * i + 1)))
            .collect(),
    )
}

// ------------------------------------------------------------------------------------------------ defaults

#[test]
fn c1_defaults_have_every_capacity_key_and_validate_clean() {
    let flat = settings::defaults();
    let expected: [(&str, Value); 8] = [
        ("capacity.enabled", json!(false)),
        ("capacity.host_name", json!("")),
        ("capacity.p_pairs", json!([])),
        ("capacity.e_pairs", json!([])),
        ("capacity.max_fsync_slots", json!(1)),
        ("capacity.tags", json!([])),
        ("capacity.per_slot_gb", json!(0)),
        ("capacity.ram_reserve_gb", json!(4)),
    ];
    for (key, want) in &expected {
        let got = flat
            .get(*key)
            .unwrap_or_else(|| panic!("settings.default.toml has no {key}"));
        // a number may be written 0 or 0.0 in the TOML: compare numbers by value
        match (got, want) {
            (Value::Number(g), Value::Number(w)) => assert_eq!(
                g.as_f64(),
                w.as_f64(),
                "default for {key}: got {got}, want {want}"
            ),
            _ => assert_eq!(got, want, "default for {key}"),
        }
    }
    assert_eq!(
        settings::validate(&flat, None),
        Vec::<String>::new(),
        "default settings must validate cleanly"
    );
}

#[test]
fn c1_capacity_keys_are_known_to_merge() {
    // A settings.toml that sets every [capacity] key must not report them as unknown keys.
    let mut over = Map::new();
    over.insert("capacity.enabled".into(), json!(true));
    over.insert("capacity.host_name".into(), json!("build-host-1"));
    over.insert("capacity.p_pairs".into(), json!(["0,1", "2,3"]));
    over.insert("capacity.e_pairs".into(), json!(["4,5"]));
    over.insert("capacity.max_fsync_slots".into(), json!(2));
    over.insert("capacity.tags".into(), json!(["ext4"]));
    over.insert("capacity.per_slot_gb".into(), json!(2.5));
    over.insert("capacity.ram_reserve_gb".into(), json!(8));
    let (flat, unknown) = settings::merge(&over);
    assert_eq!(unknown, Vec::<String>::new(), "capacity keys must be known");
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
}

#[test]
fn c1_toml_lists_parse_and_validate() {
    let doc = settings::parse_toml(
        "[capacity]\nenabled = true\nhost_name = \"build-host-1\"\np_pairs = [\"0,1\", \"2,3\"]\n\
         e_pairs = [\"4,5\"]\ntags = [\"ext4\", \"zfs\"]\n",
    )
    .unwrap();
    let (flat, unknown) = settings::merge(&settings::flatten(&doc));
    assert_eq!(unknown, Vec::<String>::new());
    assert_eq!(flat.get("capacity.p_pairs"), Some(&json!(["0,1", "2,3"])));
    assert_eq!(flat.get("capacity.tags"), Some(&json!(["ext4", "zfs"])));
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
}

// ------------------------------------------------------------------------------------------------ ranges and types

#[test]
fn c1_scalar_ranges_and_types() {
    let refused: [(&str, Value); 14] = [
        ("capacity.enabled", json!("yes")),
        ("capacity.enabled", json!(1)),
        ("capacity.host_name", json!(5)),
        ("capacity.max_fsync_slots", json!(-1)),
        ("capacity.max_fsync_slots", json!(65)),
        ("capacity.max_fsync_slots", json!(1.5)),
        ("capacity.max_fsync_slots", json!("1")),
        ("capacity.per_slot_gb", json!(-0.1)),
        ("capacity.per_slot_gb", json!(1024.5)),
        ("capacity.per_slot_gb", json!("2")),
        ("capacity.ram_reserve_gb", json!(-1)),
        ("capacity.ram_reserve_gb", json!(1025)),
        ("capacity.ram_reserve_gb", json!(true)),
        ("capacity.ram_reserve_gb", json!(null)),
    ];
    for (key, val) in refused {
        assert_refused(&[(key, val)], key, None);
    }
    let accepted: [(&str, Value); 8] = [
        ("capacity.max_fsync_slots", json!(0)),
        ("capacity.max_fsync_slots", json!(64)),
        ("capacity.per_slot_gb", json!(0)),
        ("capacity.per_slot_gb", json!(0.5)),
        ("capacity.per_slot_gb", json!(1024)),
        ("capacity.ram_reserve_gb", json!(0)),
        ("capacity.ram_reserve_gb", json!(1024)),
        ("capacity.ram_reserve_gb", json!(2.5)),
    ];
    for (key, val) in accepted {
        assert_accepted(&[(key, val)]);
    }
}

#[test]
fn c1_list_keys_must_be_lists_of_strings() {
    for key in ["capacity.p_pairs", "capacity.e_pairs", "capacity.tags"] {
        for val in [json!("0,1"), json!(1), json!(null), json!({"a": "0,1"})] {
            assert_refused(&[(key, val)], key, None);
        }
    }
    // a list element that is not a string
    assert_refused(
        &[("capacity.p_pairs", json!([1]))],
        "capacity.p_pairs",
        None,
    );
    assert_refused(
        &[("capacity.e_pairs", json!([["0", "1"]]))],
        "capacity.e_pairs",
        None,
    );
    assert_refused(&[("capacity.tags", json!([7]))], "capacity.tags", None);
}

// ------------------------------------------------------------------------------------------------ pair strings

#[test]
fn c1_bad_pair_strings_refused_naming_key_and_value() {
    for key in ["capacity.p_pairs", "capacity.e_pairs"] {
        for bad in [
            "1", "1,1", "a,b", "1,2,3", "", ",", "1,", " 1,2", "1, 2", "12345,1", "-1,2", "1;2",
        ] {
            // the repr of a str is quoted: '1,1'
            let shown = format!("'{bad}'");
            assert_refused(&[(key, json!([bad]))], key, Some(shown.as_str()));
        }
        // 65 pairs (all numbers different) is one too many
        assert_refused(&[(key, distinct_pairs(65, 0))], key, None);
        // 64 is the most
        assert_accepted(&[(key, distinct_pairs(64, 0))]);
        // 4-digit numbers are fine
        assert_accepted(&[(key, json!(["1000,9999"]))]);
    }
}

#[test]
fn c1_one_cpu_in_two_pairs_refused() {
    // inside one list
    assert_refused(
        &[("capacity.p_pairs", json!(["0,1", "1,2"]))],
        "capacity.p_pairs",
        None,
    );
    assert_refused(
        &[("capacity.e_pairs", json!(["8,9", "10,9"]))],
        "capacity.e_pairs",
        None,
    );
    // the same pair twice
    assert_refused(
        &[("capacity.p_pairs", json!(["2,3", "2,3"]))],
        "capacity.p_pairs",
        None,
    );
    // across the two lists: one of the two keys is named
    let flat = flat_with(&[
        ("capacity.p_pairs", json!(["0,1", "2,3"])),
        ("capacity.e_pairs", json!(["4,5", "3,6"])),
    ]);
    let bad = settings::validate(&flat, None);
    assert!(
        bad.iter()
            .any(|m| m.contains("capacity.p_pairs") || m.contains("capacity.e_pairs")),
        "CPU 3 in a P pair and an E pair must be refused; got {bad:?}"
    );
    // all numbers different across both lists: accepted
    assert_accepted(&[
        ("capacity.p_pairs", json!(["0,1", "2,3"])),
        ("capacity.e_pairs", json!(["4,5", "6,7"])),
    ]);
}

// ------------------------------------------------------------------------------------------------ tags

#[test]
fn c1_bad_tags_and_17_tags_refused() {
    let too_long = "a".repeat(33);
    for bad in [
        "Ext4",
        "-x",
        ".x",
        "_x",
        "",
        "a b",
        "a/b",
        "ext4!",
        too_long.as_str(),
    ] {
        let shown = format!("'{bad}'");
        assert_refused(
            &[("capacity.tags", json!([bad]))],
            "capacity.tags",
            Some(shown.as_str()),
        );
    }
    let seventeen: Vec<String> = (0..17).map(|i| format!("t{i}")).collect();
    assert_refused(
        &[("capacity.tags", json!(seventeen))],
        "capacity.tags",
        None,
    );

    let sixteen: Vec<String> = (0..16).map(|i| format!("t{i}")).collect();
    assert_accepted(&[("capacity.tags", json!(sixteen))]);
    let longest = "a".repeat(32);
    assert_accepted(&[(
        "capacity.tags",
        json!(["ext4", "zfs", "linux-x86_64", "a.b_c-d", "0x", longest]),
    )]);
}

// ------------------------------------------------------------------------------------------------ host_name

#[test]
fn c1_bad_host_name_refused_naming_value() {
    let too_long = "a".repeat(64);
    for bad in [
        "-host",
        ".host",
        "_host",
        "a b",
        "a/b",
        "host!",
        "h:st",
        too_long.as_str(),
    ] {
        let shown = format!("'{bad}'");
        assert_refused(
            &[("capacity.host_name", json!(bad))],
            "capacity.host_name",
            Some(shown.as_str()),
        );
    }
    let longest = "a".repeat(63);
    for ok in ["", "build-host-1", "h.ex_1", "0", longest.as_str()] {
        assert_accepted(&[("capacity.host_name", json!(ok))]);
    }
}
