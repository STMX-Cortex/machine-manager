// SPDX-License-Identifier: Apache-2.0
//! The settings part against Python (tests/data/settings_cases.json from tests/gen/gen_settings.py) and the
//! settings file's behaviour in a temporary folder.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)] // test code (PORT.md)

use std::path::{Path, PathBuf};

use mm_base::pyjson;
use mm_base::settings::{self, SettingsFile};
use serde_json::{Map, Value, json};

fn data() -> Value {
    serde_json::from_str(include_str!("data/settings_cases.json")).unwrap()
}

fn pairs(v: &Value) -> Vec<(String, Value)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_str().unwrap().to_string(), p[1].clone()))
        .collect()
}

#[test]
fn defaults_match_python_in_order() {
    let want = pairs(&data()["defaults"]);
    let got: Vec<(String, Value)> = settings::defaults()
        .into_iter()
        .filter(|(k, _)| {
            !k.starts_with("user_yield.")
                && !k.starts_with("capacity.")
                && !k.starts_with("transport.")
        })
        .collect();
    assert_eq!(got, want);
}

#[test]
fn validate_matches_python() {
    let d = data();
    let mut n = 0;
    for c in d["validate"].as_array().unwrap() {
        let mut flat = settings::defaults();
        for (k, v) in c["set"].as_object().unwrap() {
            flat.insert(k.clone(), v.clone());
        }
        for k in c["drop"].as_array().unwrap() {
            flat.shift_remove(k.as_str().unwrap());
        }
        let got = json!(settings::validate(&flat, None));
        assert_eq!(got, c["bad"], "case {c}");
        n += 1;
    }
    assert!(n > 1000, "{n}");
}

#[test]
fn merge_matches_python() {
    for c in data()["merge"].as_array().unwrap() {
        let over: Map<String, Value> = c["over"].as_object().unwrap().clone();
        let (flat, unknown) = settings::merge(&over);
        let got: Vec<(String, Value)> = flat
            .into_iter()
            .filter(|(k, _)| {
                !k.starts_with("user_yield.")
                    && !k.starts_with("capacity.")
                    && !k.starts_with("transport.")
            })
            .collect();
        assert_eq!(got, pairs(&c["flat"]));
        assert_eq!(json!(unknown), c["unknown"]);
    }
}

#[test]
fn json_schema_is_the_file() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../schemas/settings.schema.json");
    let want = std::fs::read_to_string(file).unwrap();
    let got = pyjson::dumps(
        &settings::settings_json_schema(),
        &pyjson::DumpOpts::indented(1),
    ) + "\n";
    assert_eq!(got, want);
}

#[test]
fn embedded_defaults_are_the_file() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../settings.default.toml");
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        settings::DEFAULT_SETTINGS_TOML
    );
}

fn temp(tag: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!("mm-c0-settings-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn file_in(dir: &Path) -> SettingsFile {
    SettingsFile {
        file: dir.join("settings.toml"),
        real_slots: None,
        last_good_file: dir.join("state").join("settings.lastgood.json"),
        values: None,
        flat: None,
        problem: None,
        mtime: None,
    }
}

#[test]
fn settings_file_load_and_last_good() {
    let dir = temp("load");
    let mut s = file_in(&dir);
    // no file: the defaults, and the last good copy written (sort_keys)
    let v = s.load(true).unwrap().clone();
    assert_eq!(v.int("slots.floor").unwrap(), 2);
    assert!(v.int("slots.cores").unwrap() >= 1);
    assert_eq!(s.flat.as_ref().unwrap()["slots.cores"], json!(0));
    let saved = std::fs::read_to_string(&s.last_good_file).unwrap();
    assert_eq!(
        saved,
        pyjson::dumps_sorted(&Value::Object(settings::defaults()))
    );
    assert!(s.problem.is_none());

    // a change
    std::fs::write(&s.file, "[slots]\nfloor = 3\n").unwrap();
    assert_eq!(s.load(true).unwrap().int("slots.floor").unwrap(), 3);

    // a bad value: the last good values stay, the problem says why
    std::fs::write(&s.file, "[slots]\nfloor = 99\n[x]\ny = 1\n").unwrap();
    s.mtime = None; // the test may write within one mtime tick
    assert_eq!(s.load(true).unwrap().int("slots.floor").unwrap(), 3);
    assert_eq!(
        s.problem.as_deref(),
        Some("x.y: unknown setting; slots.floor: 99 is not int in 1..16")
    );

    // a new reader with the bad file: the values from the last good copy
    let mut fresh = file_in(&dir);
    assert_eq!(fresh.peek().unwrap().int("slots.floor").unwrap(), 3);
    assert!(fresh.problem.is_some());

    // a broken TOML file is a problem too
    std::fs::write(&s.file, "[slots\n").unwrap();
    let mut broken = file_in(&dir);
    assert!(broken.peek().is_some());
    assert!(
        broken.problem.as_deref().unwrap().contains("line 1"),
        "{:?}",
        broken.problem
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_file_without_last_good_has_no_values() {
    let dir = temp("none");
    std::fs::write(dir.join("settings.toml"), "[slots]\nfloor = 0\n").unwrap();
    let mut s = file_in(&dir);
    assert!(s.load(true).is_none());
    assert_eq!(
        s.problem.as_deref(),
        Some("slots.floor: 0 is not int in 1..16")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
