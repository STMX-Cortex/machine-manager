// SPDX-License-Identifier: Apache-2.0
//! Every vector of this crate's functions (vectors/conditions, vectors/alert_line), compared as
//! tests/run_vectors.py does: after a JSON round trip, numbers by value. Also the replay vectors, which need this
//! crate's evaluator (mm_decide::replay_vector with mm_alerts::evaluate_default).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use mm_alerts::{Settings, VECTOR_FUNCTIONS, evaluate_default, vector};
use mm_decide::py_eq;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../vectors")
}

fn read(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn cases(f: &str) -> Vec<PathBuf> {
    let mut cases: Vec<PathBuf> = std::fs::read_dir(vectors_dir().join(f))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no vectors for {f}");
    cases
}

fn settings(v: &Value) -> Settings {
    let base = read(&vectors_dir().join("_settings/base.json"));
    let mut flat: Map<String, Value> = base.as_object().unwrap().clone();
    if let Some(Value::Object(over)) = v.get("settings_over") {
        for (k, x) in over {
            flat.insert(k.clone(), x.clone());
        }
    }
    Settings::from_flat(flat).unwrap()
}

fn run(
    f: &str,
    call: &dyn Fn(&Value, &Settings) -> Result<Value, mm_alerts::MmError>,
) -> (usize, Vec<String>) {
    let mut fails = Vec::new();
    let cs = cases(f);
    for case in &cs {
        let v = read(case);
        let name = case.file_name().unwrap().to_string_lossy().to_string();
        match call(&v["input"], &settings(&v)) {
            Ok(g) if py_eq(&g, &v["expected"]) => {}
            Ok(g) => fails.push(format!("{f}/{name}: expected {} got {g}", v["expected"])),
            Err(e) => fails.push(format!("{f}/{name}: error {e}")),
        }
    }
    (cs.len(), fails)
}

#[test]
fn all_vectors_pass() {
    let mut total = 0;
    let mut fails = Vec::new();
    for f in VECTOR_FUNCTIONS {
        let (n, mut fl) = run(f, &|i, s| {
            vector(f, i, s).expect("a function of this crate")
        });
        println!("{f}={n}");
        total += n;
        fails.append(&mut fl);
    }
    let (n, mut fl) = run("replay", &|i, s| {
        mm_decide::replay_vector(i, s, &evaluate_default)
    });
    println!("replay={n}");
    total += n;
    fails.append(&mut fl);
    println!("vectors={total} failed={}", fails.len());
    for f in &fails {
        println!("FAIL {f}");
    }
    assert!(
        fails.is_empty(),
        "{} of {total} vectors failed",
        fails.len()
    );
}
