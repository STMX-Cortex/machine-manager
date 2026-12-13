// SPDX-License-Identifier: Apache-2.0
//! U5 settings: `user_yield.count_own_user` (contract 6.1, tests 6.4.1 and the settings part of 6.4.5) and U5b
//! `user_yield.headless_remote_only` (contract 7.1, test 7.5.1). Each key defaults to `false`, is a known `bool` in
//! the code schema and in schemas/settings.schema.json, `true` and `false` load, a non-bool value (`"yes"`, `1`,
//! `"true"`) is refused naming the key (as `user_yield.enabled` is). The shipped lines come right after
//! `ignore_users`, in the order count_own_user, headless_remote_only, and every other default is the one of main
//! d586153 (fixture `data/u5_main_settings.default.toml`, a copy of that commit's settings.default.toml).
//!
//! Black-box through the existing loader (`settings::defaults`, `merge`, `validate`, `schema_entry`, `parse_toml`,
//! `flatten`, `settings_json_schema`, `DEFAULT_SETTINGS_TOML`): no new API, so this file compiles on main.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use std::path::Path;

use mm_base::settings;
use serde_json::{Map, Value, json};

/// The new keys in shipped order: (flat key, line name, the contract comment).
const NEW: [(&str, &str, &str); 2] = [
    (
        "user_yield.count_own_user",
        "count_own_user",
        "# bool; Linux: true = sessions of the user mm runs as count as a person",
    ),
    (
        "user_yield.headless_remote_only",
        "headless_remote_only",
        "# bool; Linux: true = with no awake monitor only remote (Remote=yes) sessions count",
    ),
];

/// settings.default.toml as it is on main d586153 (before U5).
const MAIN_TOML: &str = include_str!("data/u5_main_settings.default.toml");

fn problems_with(over: &[(&str, Value)]) -> Vec<String> {
    let mut flat = settings::defaults();
    for (k, v) in over {
        flat.insert((*k).to_string(), v.clone());
    }
    settings::validate(&flat, None)
}

/// The `[user_yield]` section of a settings.default.toml text, up to (not including) the next section header.
fn user_yield_section(text: &str) -> &str {
    let start = text
        .find("\n[user_yield]\n")
        .expect("a [user_yield] section")
        + 1;
    let rest = &text[start..];
    let end = rest[1..].find("\n[").map_or(rest.len(), |i| i + 2);
    &rest[..end]
}

/// Flat settings from a settings.toml text (what a data folder's file gives `merge`).
fn flat_toml(text: &str) -> Map<String, Value> {
    settings::flatten(&settings::parse_toml(text).unwrap())
}

/// True when `line` is the TOML line of `name` (`name = ...`, not a longer key that starts with it).
fn is_line_of(line: &str, name: &str) -> bool {
    line.strip_prefix(name)
        .is_some_and(|r| r.trim_start().starts_with('='))
}

#[test]
fn u5_set1_defaults_are_false_and_the_shipped_lines_follow_ignore_users_in_order() {
    let flat = settings::defaults();
    for (key, _, _) in NEW {
        assert_eq!(flat.get(key), Some(&json!(false)), "{key} default is false");
    }
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());

    let section = user_yield_section(settings::DEFAULT_SETTINGS_TOML);
    let lines: Vec<&str> = section.lines().collect();
    let mut prev = "ignore_users";
    for (_, name, comment) in NEW {
        let at = lines
            .iter()
            .position(|l| is_line_of(l, name))
            .unwrap_or_else(|| {
                panic!("settings.default.toml [user_yield] lacks {name}:\n{section}")
            });
        let line = lines[at];
        let (value, got_comment) = line.split_once('#').expect("the line has a comment");
        assert_eq!(value.trim(), format!("{name} = false"), "{line}");
        assert_eq!(
            format!("#{got_comment}"),
            comment,
            "the contract comment of {name}"
        );
        assert!(
            at > 0 && is_line_of(lines[at - 1], prev),
            "{name} comes right after {prev}: {lines:?}"
        );
        assert_eq!(
            lines.iter().filter(|l| is_line_of(l, name)).count(),
            1,
            "exactly one {name} line"
        );
        prev = name;
    }
}

#[test]
fn u5_set2_known_bools_in_the_code_schema_and_the_schema_file() {
    let file_schema = {
        let file =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas/settings.schema.json");
        serde_json::from_str::<Value>(&std::fs::read_to_string(file).unwrap()).unwrap()
    };
    for (key, _, _) in NEW {
        let e = settings::schema_entry(key).unwrap_or_else(|| panic!("no schema entry for {key}"));
        assert_eq!(e.kind, "bool", "{key} kind");
        assert_eq!(e.lo, None, "{key} has no lower bound");
        assert_eq!(e.hi, None, "{key} has no upper bound");

        for (what, schema) in [
            ("code", settings::settings_json_schema()),
            ("file", file_schema.clone()),
        ] {
            assert_eq!(
                schema["properties"].get(key),
                Some(&json!({"type": "boolean"})),
                "{what} schema property {key}"
            );
            let required: Vec<&str> = schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert!(required.contains(&key), "{what} schema requires {key}");
        }
    }
}

#[test]
fn u5_set3_true_and_false_load_from_a_settings_file() {
    for (key, name, _) in NEW {
        for (enabled, value) in [
            (None, true),
            (None, false),
            (Some(true), true),
            (Some(true), false),
        ] {
            let mut text = "[user_yield]\n".to_string();
            if let Some(e) = enabled {
                text.push_str(&format!("enabled = {e}\n"));
            }
            text.push_str(&format!("{name} = {value}\n"));
            let (flat, unknown) = settings::merge(&flat_toml(&text));
            assert_eq!(
                unknown,
                Vec::<String>::new(),
                "{key} must be known: {text:?}"
            );
            assert_eq!(flat.get(key), Some(&json!(value)), "{text:?}");
            assert_eq!(
                settings::validate(&flat, None),
                Vec::<String>::new(),
                "{text:?} is valid"
            );
        }
    }
    // both set together
    let (flat, unknown) = settings::merge(&flat_toml(
        "[user_yield]\nenabled = true\ncount_own_user = true\nheadless_remote_only = true\n",
    ));
    assert_eq!(unknown, Vec::<String>::new());
    assert_eq!(settings::validate(&flat, None), Vec::<String>::new());
    for (key, _, _) in NEW {
        assert_eq!(flat.get(key), Some(&json!(true)), "{key}");
    }
}

#[test]
fn u5_set4_non_bool_values_are_refused_naming_the_key_like_enabled() {
    let bad = [
        json!("yes"),
        json!(1),
        json!("true"),
        json!(0),
        json!("false"),
        json!(""),
        json!(1.0),
        json!([true]),
    ];
    for (key, name, _) in NEW {
        for v in &bad {
            let problems = problems_with(&[(key, v.clone())]);
            assert!(
                problems.iter().any(|m| m.contains(key)),
                "{key}={v} must be refused naming the key; got {problems:?}"
            );
            // the same rule as the master switch
            let enabled = problems_with(&[("user_yield.enabled", v.clone())]);
            assert!(
                enabled.iter().any(|m| m.contains("user_yield.enabled")),
                "control: user_yield.enabled={v} is refused too; got {enabled:?}"
            );
        }
        // refused even while the feature is off, and from settings.toml text
        for text in [
            format!("[user_yield]\nenabled = false\n{name} = \"yes\"\n"),
            format!("[user_yield]\n{name} = 1\n"),
            format!("[user_yield]\n{name} = \"true\"\n"),
        ] {
            let (flat, unknown) = settings::merge(&flat_toml(&text));
            assert_eq!(unknown, Vec::<String>::new());
            let problems = settings::validate(&flat, None);
            assert!(
                problems.iter().any(|m| m.contains(key)),
                "{text:?} must be refused naming {key}; got {problems:?}"
            );
        }
    }
}

/// Safe-off (6.4.5 and 7.1, settings part): the two new keys are the only change to the shipped defaults.
#[test]
fn u5_set5_safe_off_every_main_default_is_unchanged_and_only_the_two_keys_are_new() {
    let main = flat_toml(MAIN_TOML);
    for (key, _, _) in NEW {
        assert!(
            !main.contains_key(key),
            "the fixture is the pre-U5 main file"
        );
    }
    let now = settings::defaults();
    for (k, v) in &main {
        assert_eq!(now.get(k), Some(v), "main default of {k} is unchanged");
    }

    let uy = |m: &Map<String, Value>| -> Vec<String> {
        let mut v: Vec<String> = m
            .keys()
            .filter(|k| k.starts_with("user_yield."))
            .cloned()
            .collect();
        v.sort();
        v
    };
    let mut want = uy(&main);
    want.extend(NEW.iter().map(|(k, _, _)| (*k).to_string()));
    want.sort();
    assert_eq!(
        uy(&now),
        want,
        "[user_yield] = main's keys + count_own_user + headless_remote_only, nothing else"
    );

    // the shipped [user_yield] text is main's with exactly the two new lines added, in order, after ignore_users
    let shipped = user_yield_section(settings::DEFAULT_SETTINGS_TOML);
    let is_new = |l: &str| NEW.iter().any(|(_, n, _)| is_line_of(l, n));
    let without: String = shipped
        .split_inclusive('\n')
        .filter(|l| !is_new(l))
        .collect();
    assert_eq!(
        without,
        user_yield_section(MAIN_TOML),
        "[user_yield] text: main's, plus only the two new lines"
    );
    let added: Vec<&str> = shipped.lines().filter(|l| is_new(l)).collect();
    assert_eq!(added.len(), 2, "exactly two lines are added: {added:?}");
    assert!(
        is_line_of(added[0], "count_own_user") && is_line_of(added[1], "headless_remote_only"),
        "order: count_own_user, then headless_remote_only: {added:?}"
    );

    // the generated JSON schema: every main [user_yield] property unchanged (values of main d586153)
    let schema = settings::settings_json_schema();
    let props = schema["properties"].as_object().unwrap();
    let main_props = json!({
        "user_yield.active_slots": {"type": "integer", "minimum": 0, "maximum": 16},
        "user_yield.banner_file": {"type": "string"},
        "user_yield.drain_eta_default_s": {"type": "integer", "minimum": 0, "maximum": 3600},
        "user_yield.drain_pairs": {"type": "integer", "minimum": 0, "maximum": 8},
        "user_yield.enabled": {"type": "boolean"},
        "user_yield.ignore_users": {"type": "string"},
        "user_yield.mac_idle_s": {"type": "integer", "minimum": 30, "maximum": 3600},
        "user_yield.mac_yield_slots": {"type": "integer", "minimum": 0, "maximum": 8},
        "user_yield.manual_flags": {"type": "string"},
        "user_yield.probe_timeout_s": {"type": "number", "minimum": 0.5, "maximum": 30},
        "user_yield.ramp_up_step_s": {"type": "integer", "minimum": 10, "maximum": 3600},
        "user_yield.yield_procs": {"type": "string"}
    });
    for (k, v) in main_props.as_object().unwrap() {
        assert_eq!(props.get(k), Some(v), "schema property {k} as on main");
    }
    let uy_props: Vec<&String> = props
        .keys()
        .filter(|k| k.starts_with("user_yield."))
        .collect();
    assert_eq!(
        uy_props.len(),
        main_props.as_object().unwrap().len() + 2,
        "two new [user_yield] schema properties: {uy_props:?}"
    );
}
