// SPDX-License-Identifier: Apache-2.0
//! U4 `[user_yield]` settings (contract 5.1, tests 5.5.3 and 5.5.4): `yield_procs` and `manual_flags` default to ""
//! (off), are known keys in the code schema and in schemas/settings.schema.json, and E_SETTINGS names the key for a
//! relative path or an empty item in `manual_flags` and for a name longer than 64 bytes in `yield_procs`.
//!
//! Black-box through the existing loader (`settings::defaults`, `merge`, `validate`, `schema_entry`,
//! `settings_json_schema`, `DEFAULT_SETTINGS_TOML`): no guessed names, so it needs no `mod api`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use mm_base::settings;
use serde_json::{Map, Value, json};

const PROCS: &str = "user_yield.yield_procs";
const FLAGS: &str = "user_yield.manual_flags";

/// An absolute path in the temp folder (validation never needs the file to exist).
fn abs(name: &str) -> String {
    std::env::temp_dir()
        .join("mm-u4-flags")
        .join(name)
        .to_str()
        .unwrap()
        .to_string()
}

fn problems_with(over: &[(&str, Value)]) -> Vec<String> {
    let mut flat = settings::defaults();
    for (k, v) in over {
        flat.insert((*k).to_string(), v.clone());
    }
    settings::validate(&flat, None)
}

#[test]
fn u4_set1_new_keys_default_to_empty_strings_and_validate_clean() {
    let flat = settings::defaults();
    assert_eq!(
        flat.get(PROCS),
        Some(&json!("")),
        "{PROCS} default is \"\" (off)"
    );
    assert_eq!(
        flat.get(FLAGS),
        Some(&json!("")),
        "{FLAGS} default is \"\" (off)"
    );
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());

    // the shipped settings.default.toml carries both, in the [user_yield] section
    let text = settings::DEFAULT_SETTINGS_TOML;
    let section = &text[text.find("[user_yield]").expect("a [user_yield] section")..];
    let section = section[1..]
        .find("\n[")
        .map_or(section, |end| &section[..=end]);
    for key in ["yield_procs = \"\"", "manual_flags = \"\""] {
        assert!(
            section.contains(key),
            "settings.default.toml [user_yield] lacks `{key}`"
        );
    }
}

#[test]
fn u4_set2_new_keys_are_known_str_entries_in_both_schemas() {
    for key in [PROCS, FLAGS] {
        let e = settings::schema_entry(key).unwrap_or_else(|| panic!("no schema entry for {key}"));
        assert_eq!(e.kind, "str", "{key} kind");
    }

    // a settings.toml that sets them reports no unknown key
    let mut over = Map::new();
    over.insert(PROCS.into(), json!("steam,gamescope"));
    over.insert(FLAGS.into(), json!(abs("away")));
    let (flat, unknown) = settings::merge(&over);
    assert_eq!(unknown, Vec::<String>::new(), "the U4 keys must be known");
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());

    // schemas/settings.schema.json is generated from the code schema: a string property each, required
    let schema = settings::settings_json_schema();
    let props = schema["properties"].as_object().unwrap();
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for key in [PROCS, FLAGS] {
        assert_eq!(
            props.get(key),
            Some(&json!({"type": "string"})),
            "settings schema property {key}"
        );
        assert!(required.contains(&key), "settings schema requires {key}");
    }
}

#[test]
fn u4_set3_manual_flags_relative_path_or_empty_item_is_e_settings_naming_the_key() {
    let refused = [
        "flag".to_string(),
        "./flag".to_string(),
        "../flag".to_string(),
        "tmp/flag".to_string(),
        format!("{},relative/flag", abs("a")),
        format!("{},,{}", abs("a"), abs("b")),
        format!("{},", abs("a")),
        format!(",{}", abs("a")),
        format!("{}, ,{}", abs("a"), abs("b")),
        ",".to_string(),
    ];
    for v in refused {
        let bad = problems_with(&[(FLAGS, json!(v))]);
        assert!(
            bad.iter().any(|m| m.contains(FLAGS)),
            "{FLAGS}={v:?} must be refused naming the key; got {bad:?}"
        );
    }

    // refused even while the feature is off (the value is checked like every other setting)
    let bad = problems_with(&[("user_yield.enabled", json!(false)), (FLAGS, json!("flag"))]);
    assert!(bad.iter().any(|m| m.contains(FLAGS)), "{bad:?}");

    // accepted: "" (off), one absolute path, several absolute paths
    for ok in [
        String::new(),
        abs("a"),
        format!("{},{}", abs("a"), abs("b")),
    ] {
        assert_eq!(
            problems_with(&[(FLAGS, json!(ok))]),
            Vec::<String>::new(),
            "{FLAGS}={ok:?} is valid"
        );
    }
    assert_eq!(
        problems_with(&[
            ("user_yield.enabled", json!(true)),
            (FLAGS, json!(abs("a")))
        ]),
        Vec::<String>::new()
    );
}

#[test]
fn u4_set4_yield_procs_name_longer_than_64_bytes_is_e_settings_naming_the_key() {
    let n64 = "p".repeat(64);
    let n65 = "p".repeat(65);
    for v in [n65.clone(), format!("steam,{n65}"), format!("{n65},steam")] {
        let bad = problems_with(&[(PROCS, json!(v))]);
        assert!(
            bad.iter().any(|m| m.contains(PROCS)),
            "{PROCS}={v:?} must be refused naming the key; got {bad:?}"
        );
    }
    // bytes, not characters: 33 two-byte characters = 66 bytes
    let wide = "é".repeat(33);
    assert_eq!(wide.chars().count(), 33);
    let bad = problems_with(&[(PROCS, json!(wide))]);
    assert!(
        bad.iter().any(|m| m.contains(PROCS)),
        "66 bytes in 33 characters must be refused; got {bad:?}"
    );

    for ok in [
        String::new(),
        "steam".to_string(),
        "steam,gamescope,game-launcher-long-name".to_string(),
        n64,
    ] {
        assert_eq!(
            problems_with(&[(PROCS, json!(ok))]),
            Vec::<String>::new(),
            "{PROCS}={ok:?} is valid"
        );
    }
}

/// At most 32 items per key (review u4 N4): 33 is refused naming the key, 32 is accepted.
#[test]
fn u4_set5_at_most_32_items_per_list() {
    let names = |n: usize| {
        (0..n)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let paths = |n: usize| {
        (0..n)
            .map(|i| abs(&format!("f{i}")))
            .collect::<Vec<_>>()
            .join(",")
    };
    let bad = problems_with(&[(PROCS, json!(names(33)))]);
    assert!(
        bad.iter().any(|m| m.contains(PROCS)),
        "33 names must be refused; got {bad:?}"
    );
    let bad = problems_with(&[(FLAGS, json!(paths(33)))]);
    assert!(
        bad.iter().any(|m| m.contains(FLAGS)),
        "33 paths must be refused; got {bad:?}"
    );
    assert_eq!(
        problems_with(&[(PROCS, json!(names(32)))]),
        Vec::<String>::new()
    );
    assert_eq!(
        problems_with(&[(FLAGS, json!(paths(32)))]),
        Vec::<String>::new()
    );
}
