// SPDX-License-Identifier: Apache-2.0
//! Run the repository vectors of this crate's functions (vectors/<function>/<case>.json). Numbers compare by
//! value, as the vector runner compares them after a JSON round trip.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used,
    clippy::arithmetic_side_effects
)]

use mm_base::settings::Settings;
use mm_storage::{vector, vector_value};
use serde_json::Value;

const FUNCTIONS: [&str; 4] = [
    "storage_id",
    "storage_capacity",
    "storage_mounts",
    "storage_io_rates",
];

fn by_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i128(), y.as_i128()) {
            (Some(p), Some(q)) => p == q,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| by_value(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| by_value(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn every_vector_passes() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../vectors");
    let base: Value = serde_json::from_str(
        &std::fs::read_to_string(format!("{root}/_settings/base.json")).unwrap(),
    )
    .unwrap();
    let mut total = 0;
    for function in FUNCTIONS {
        let mut names: Vec<_> = std::fs::read_dir(format!("{root}/{function}"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        names.sort();
        assert!(!names.is_empty(), "no vectors for {function}");
        for path in names {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(v["function"], function);
            let mut flat = base.as_object().unwrap().clone();
            for (k, x) in v["settings_over"].as_object().into_iter().flatten() {
                flat.insert(k.clone(), x.clone());
            }
            let settings = Settings::from_flat(flat).unwrap();
            let got = match vector(function, &v["input"], &settings).unwrap() {
                Ok(x) => x,
                Err(e) => Value::from(format!("EXCEPTION {e}")),
            };
            assert!(
                by_value(&got, &v["expected"]),
                "{}: want {} got {got}",
                path.display(),
                v["expected"]
            );
            total += 1;
        }
    }
    println!("vectors={total}");
    assert_eq!(vector_value("parse_history_line", &Value::Null), None);
    let err = vector_value(
        "storage_id",
        &serde_json::json!({"kind": "disk", "basis": "uuid", "value": "x"}),
    )
    .unwrap();
    assert!(err.is_err());
}
