// SPDX-License-Identifier: Apache-2.0
//! Every vector of this crate's functions (vectors/<function>/<case>.json), compared as tests/run_vectors.py does:
//! after a JSON round trip, numbers by value.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use mm_adapters::{VECTOR_FUNCTIONS, vector};
use mm_base::Settings;
use serde_json::{Map, Value};
use std::path::PathBuf;

fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../vectors")
}

fn read(p: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// Python `==` after a JSON round trip: numbers by value (1 == 1.0), a bool is no number here.
fn py_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| py_eq(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn all_vectors_pass() {
    let dir = vectors_dir();
    let base = read(&dir.join("_settings/base.json"));
    let mut fails: Vec<String> = Vec::new();
    let mut total = 0usize;
    for f in VECTOR_FUNCTIONS {
        let mut cases: Vec<PathBuf> = std::fs::read_dir(dir.join(f))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        cases.sort();
        assert!(!cases.is_empty(), "no vectors for {f}");
        for case in &cases {
            let v = read(case);
            let mut flat: Map<String, Value> = base.as_object().unwrap().clone();
            if let Some(Value::Object(over)) = v.get("settings_over") {
                for (k, x) in over {
                    flat.insert(k.clone(), x.clone());
                }
            }
            let s = Settings::from_flat(flat).unwrap();
            let name = case.file_name().unwrap().to_string_lossy().into_owned();
            match vector(f, &v["input"], &s).expect("a function of this crate") {
                Ok(g) if py_eq(&g, &v["expected"]) => {}
                Ok(g) => fails.push(format!("{f}/{name}: expected {} got {g}", v["expected"])),
                Err(e) => fails.push(format!("{f}/{name}: error {e}")),
            }
        }
        println!("{f}={}", cases.len());
        total += cases.len();
    }
    println!("total={total} failed={}", fails.len());
    for x in &fails {
        println!("FAIL {x}");
    }
    assert!(fails.is_empty(), "{} vectors fail", fails.len());
}

#[test]
fn not_mine() {
    let s = Settings::default();
    assert!(vector("classify", &Value::Null, &s).is_none());
}
