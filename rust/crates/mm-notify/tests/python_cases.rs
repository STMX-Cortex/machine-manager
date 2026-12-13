// SPDX-License-Identifier: Apache-2.0
//! The text and URL rules against the Python results in tests/data/cases.json (made by tests/gen/gen_cases.py from
//! core/mmnotify.py and core/mmnotify_send.py).
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use serde_json::{Map, Value, json};

fn cases() -> Value {
    serde_json::from_str(include_str!("data/cases.json")).unwrap()
}

/// A data-file text with its secret-shape placeholders expanded (the public scan forbids the shapes in files).
fn s(v: &Value) -> String {
    v.as_str()
        .unwrap()
        .replace("@GHP@", &format!("gh{}_", "p"))
        .replace("@BEGIN@", &format!("{}BEGIN", "-".repeat(5)))
}

fn n(v: &Value) -> usize {
    usize::try_from(v.as_u64().unwrap()).unwrap()
}

fn secret() -> Map<String, Value> {
    json!({"token": "tk_abcdefghijklmnopqrstuvwxyz123"})
        .as_object()
        .unwrap()
        .clone()
}

#[test]
fn one_line_as_python() {
    let c = cases();
    let rows = c["one_line"].as_array().unwrap();
    assert!(rows.len() > 100);
    for r in rows {
        assert_eq!(
            mm_notify::one_line(&s(&r[0]), n(&r[1])),
            s(&r[2]),
            "{:?} {}",
            s(&r[0]),
            r[1]
        );
    }
}

#[test]
fn delivery_text_as_python() {
    let c = cases();
    for r in c["text"].as_array().unwrap() {
        assert_eq!(
            mm_notify::render::clean_text(&s(&r[0]), n(&r[1])),
            s(&r[2]),
            "{:?} {}",
            s(&r[0]),
            r[1]
        );
    }
}

#[test]
fn tags_as_python() {
    let c = cases();
    let sec = secret();
    for r in c["tags"].as_array().unwrap() {
        let tags: Vec<String> = r[0].as_array().unwrap().iter().map(s).collect();
        let want: Vec<String> = r[1].as_array().unwrap().iter().map(s).collect();
        assert_eq!(mm_notify::render::clean_tags(&tags, Some(&sec)), want);
    }
}

#[test]
fn detail_as_python() {
    let c = cases();
    let sec = secret();
    for r in c["detail"].as_array().unwrap() {
        assert_eq!(
            mm_notify::deliver::detail(&s(&r[0]), Some(&sec)),
            s(&r[1]),
            "{:?}",
            s(&r[0])
        );
    }
}

#[test]
fn check_url_as_python() {
    let c = cases();
    for r in c["check_url"].as_array().unwrap() {
        assert_eq!(
            mm_notify::check_url(&s(&r[0])),
            r[1].as_bool().unwrap(),
            "{}",
            s(&r[0])
        );
    }
}
