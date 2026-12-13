// SPDX-License-Identifier: Apache-2.0
//! `mmalerts._ready_work` (tests/test_idle_work.py test_evaluate_boundary_and_text, and the folder texts).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeSet;

use mm_base::Settings;
use serde_json::{Map, Value, json};

fn s() -> Settings {
    Settings::from_flat(mm_base::settings::defaults()).unwrap()
}

fn eval(rw: &Value) -> Vec<(String, String, String)> {
    let mut snap = Map::new();
    snap.insert("ready_work".into(), rw.clone());
    mm_alerts::evaluate(&snap, &s(), 1.8e9, &BTreeSet::new(), None)
        .unwrap()
        .into_iter()
        .map(|c| (c.key.clone(), c.level.clone(), c.text.clone()))
        .collect()
}

fn base() -> Value {
    json!({"free": 3, "ready": 140, "idle_minutes": 15.0, "not_folder": false, "folder": "/f", "more": 0,
           "state_error": null,
           "owners": [{"file": "beta.json", "stem": "beta", "owner": "beta", "units": 20, "age_min": 1.0,
                       "state": "ok", "why": null, "next": "beta next"},
                      {"file": "alpha.json", "stem": "alpha", "owner": "alpha", "units": 120, "age_min": 1.0,
                       "state": "stale", "why": null, "next": "alpha next"}]})
}

fn with(over: Value) -> Value {
    let mut v = base();
    for (k, x) in over.as_object().unwrap() {
        v[k] = x.clone();
    }
    v
}

#[test]
fn boundary_and_text() {
    let idle = |rw: &Value| -> Vec<String> {
        eval(rw)
            .into_iter()
            .filter(|c| c.0 == "IDLE_WITH_WORK")
            .map(|c| c.2)
            .collect()
    };
    assert!(idle(&base()).is_empty(), "15.0 min is not more than 15");
    assert_eq!(
        idle(&with(json!({"idle_minutes": 17.0}))),
        [
            "3 free slots while 140 ready units wait for 17 min: alpha 120, beta 20 (next: \"alpha next\")"
        ]
    );
    assert!(idle(&with(json!({"idle_minutes": 17.0, "free": 0}))).is_empty());
    assert!(idle(&with(json!({"idle_minutes": 17.0, "ready": 0}))).is_empty());
    let one = with(json!({"idle_minutes": 17.0, "free": 1, "owners": [
        {"file": "a.json", "stem": "a", "owner": "a", "units": 1, "age_min": 1.0, "state": "ok", "why": null,
         "next": ""}]}));
    assert_eq!(
        idle(&one),
        ["1 free slot while 140 ready units wait for 17 min: a 1"]
    );
    let owners: Vec<Value> = (0..7)
        .map(|i| {
            json!({"file": format!("o{i}.json"), "stem": format!("o{i}"), "owner": format!("o{i}"),
                         "units": 10, "age_min": 1.0, "state": "ok", "why": null, "next": ""})
        })
        .collect();
    assert_eq!(
        idle(&with(json!({"idle_minutes": 17.0, "owners": owners}))),
        [
            "3 free slots while 140 ready units wait for 17 min: o0 10, o1 10, o2 10, o3 10, o4 10, and 2 more"
        ]
    );
}

#[test]
fn folder_more_and_state_texts() {
    let got = eval(&with(
        json!({"not_folder": true, "folder_why": "is a link (links are not followed)",
                                 "folder": "/r w", "owners": [], "more": 0}),
    ));
    assert_eq!(
        got,
        [(
            "READY_STALE:_folder".to_string(),
            "ATTENTION".to_string(),
            "ready_work_dir is a link (links are not followed): \"/r w\"".to_string()
        )]
    );
    let got = eval(&with(
        json!({"more": 2, "truncated": true, "state_error": "state/ready-work.json x",
        "owners": [{"file": ".", "stem": "_list", "owner": "the folder", "units": 0, "age_min": null,
                    "state": "bad", "why": "the folder cannot be listed (x)", "next": ""}]}),
    ));
    let texts: Vec<&str> = got.iter().map(|c| c.2.as_str()).collect();
    assert_eq!(
        texts,
        [
            "ready-work file . is bad: the folder cannot be listed (x); its units count as 0",
            "the folder listing stopped after 4096 entries: files past them are not read; 0 read (the first 64 by \
             name, and every listed owner), 2 more seen not counted",
            "the idle timer record cannot be read (state/ready-work.json x); the timer runs in memory from this \
             start; move the file away",
        ]
    );
}
