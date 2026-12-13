// SPDX-License-Identifier: Apache-2.0
//! Every vector of this crate's functions (vectors/<function>/<case>.json), compared as tests/run_vectors.py does:
//! after a JSON round trip, numbers by value. `replay` runs where mm-alerts' evaluator is (see replay_vector).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use mm_decide::{Settings, VECTOR_FUNCTIONS, py_eq, vector};
use serde_json::{Map, Value};
use std::path::PathBuf;

fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../vectors")
}

fn read(p: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[test]
fn all_vectors_pass() {
    let dir = vectors_dir();
    let base = read(&dir.join("_settings/base.json"));
    let mut fails: Vec<String> = Vec::new();
    let mut counts: Vec<(String, usize)> = Vec::new();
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
            let got = vector(f, &v["input"], &s).expect("a function of this crate");
            match got {
                Ok(g) if py_eq(&g, &v["expected"]) => {}
                Ok(g) => fails.push(format!(
                    "{f}/{}: expected {} got {}",
                    case.file_name().unwrap().to_string_lossy(),
                    v["expected"],
                    g
                )),
                Err(e) => fails.push(format!(
                    "{f}/{}: error {e}",
                    case.file_name().unwrap().to_string_lossy()
                )),
            }
        }
        counts.push((f.to_string(), cases.len()));
    }
    for (f, n) in &counts {
        println!("{f}={n}");
    }
    let total: usize = counts.iter().map(|c| c.1).sum();
    println!(
        "vectors={total} functions={} failed={}",
        counts.len(),
        fails.len()
    );
    for f in &fails {
        println!("FAIL {f}");
    }
    assert!(
        fails.is_empty(),
        "{} of {total} vectors failed",
        fails.len()
    );
}
