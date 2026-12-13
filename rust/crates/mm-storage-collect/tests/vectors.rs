// SPDX-License-Identifier: Apache-2.0
//! Runs every vector of this crate's functions (`vectors/<function>/*.json`), until mm-conformance runs them.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used
)] // test code

use std::path::PathBuf;

use serde_json::Value;

const FUNCTIONS: [&str; 5] = [
    "storage_linux_stat",
    "storage_mac_ioreg",
    "storage_mac_disks",
    "storage_mac_apfs",
    "storage_linux_mounts",
];

fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../vectors")
}

#[test]
fn every_vector_of_this_crate_passes() {
    let mut total = 0;
    let mut failures = Vec::new();
    for function in FUNCTIONS {
        let mut cases: Vec<_> = std::fs::read_dir(vectors_dir().join(function))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        cases.sort();
        assert!(!cases.is_empty(), "no vectors for {function}");
        for path in cases {
            let doc: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(doc["function"], function);
            total += 1;
            match mm_storage_collect::vector_value(function, &doc["input"]) {
                Some(Ok(got)) if got == doc["expected"] => {}
                other => failures.push(format!("{}: {other:?}", path.display())),
            }
        }
    }
    println!(
        "storage collector vectors: {total} run, {} failed",
        failures.len()
    );
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(total, 17);
}
