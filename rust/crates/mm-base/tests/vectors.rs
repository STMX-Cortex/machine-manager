// SPDX-License-Identifier: Apache-2.0
//! Every vector of this crate's functions (vectors/mask, vectors/parse_delete_line) through `mm_base::vector`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)] // test code (PORT.md)

use std::path::{Path, PathBuf};

use mm_base::{Settings, vector};
use serde_json::{Map, Value};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn settings(case: &Value) -> Settings {
    let base = std::fs::read_to_string(repo().join("vectors/_settings/base.json")).unwrap();
    let mut flat: Map<String, Value> = serde_json::from_str(&base).unwrap();
    if let Some(Value::Object(over)) = case.get("settings_over") {
        for (k, v) in over {
            flat.insert(k.clone(), v.clone());
        }
    }
    Settings::from_flat(flat).unwrap()
}

fn run(function: &str) -> usize {
    let dir = repo().join("vectors").join(function);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no vectors in {}", dir.display());
    for f in &files {
        let case: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
        assert_eq!(case["function"], function);
        let got = vector(function, &case["input"], &settings(&case))
            .expect("mm-base claims the function")
            .unwrap_or_else(|e| panic!("{}: error {e}", f.display()));
        let got: Value = serde_json::from_str(&serde_json::to_string(&got).unwrap()).unwrap();
        assert_eq!(got, case["expected"], "{}", f.display());
    }
    files.len()
}

#[test]
fn mask_vectors() {
    let n = run("mask");
    eprintln!("mask vectors: {n} pass");
    assert_eq!(n, 10);
}

#[test]
fn parse_delete_line_vectors() {
    let n = run("parse_delete_line");
    eprintln!("parse_delete_line vectors: {n} pass");
    assert_eq!(n, 4);
}

#[test]
fn other_functions_are_not_claimed() {
    assert!(vector("classify", &Value::Null, &Settings::default()).is_none());
}
