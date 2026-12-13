// SPDX-License-Identifier: Apache-2.0
//! Compare mm-storage with the reference Python on the cases in tests/data/python_cases.json
//! (written by tests/gen/cases.py). The comparison is strict: int and float apart, floats by bits, key order.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used,
    clippy::arithmetic_side_effects
)]

use mm_storage::num::Num;
use mm_storage::{io, model, vector_value};
use serde_json::Value;

/// True: `io::safe` uses `mm_base::text::mask`, so the cases whose text the mask changes run too.
const MASK_WIRED: bool = true;

fn cases() -> Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/python_cases.json");
    let text = std::fs::read_to_string(path).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn list<'a>(all: &'a Value, key: &str) -> &'a Vec<Value> {
    all[key].as_array().unwrap()
}

fn skip(case: &Value) -> bool {
    !MASK_WIRED && case["mask"].as_bool().unwrap_or(false)
}

/// Strict JSON equality: the same types (int vs float), float bits, object key order.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_f64() != y.is_f64() {
                return false;
            }
            if x.is_f64() {
                x.as_f64().unwrap().to_bits() == y.as_f64().unwrap().to_bits()
            } else {
                x.as_i128() == y.as_i128()
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((ka, va), (kb, vb))| ka == kb && same(va, vb))
        }
        _ => a == b,
    }
}

fn result(r: Result<Value, mm_storage::StorageError>) -> Value {
    r.unwrap_or(Value::Null)
}

fn check(name: &str, n: usize, got: &Value, want: &Value, input: &Value) {
    assert!(
        same(got, want),
        "{name} #{n}: input {input}\n  want {want}\n  got  {got}"
    );
}

#[test]
fn storage_id_matches_python() {
    let all = cases();
    for (n, c) in list(&all, "storage_id").iter().enumerate() {
        let (k, b, v) = (
            c["kind"].as_str().unwrap(),
            c["basis"].as_str().unwrap(),
            c["value"].as_str().unwrap(),
        );
        check(
            "storage_id",
            n,
            &result(model::storage_id(k, b, v).map(Value::from)),
            &c["expected"],
            c,
        );
        let input = serde_json::json!({"kind": k, "basis": b, "value": v});
        check(
            "storage_id vector",
            n,
            &result(vector_value("storage_id", &input).unwrap()),
            &c["expected"],
            c,
        );
    }
}

#[test]
fn capacity_matches_python() {
    let all = cases();
    for (n, c) in list(&all, "capacity").iter().enumerate() {
        let got = result(vector_value("storage_capacity", &c["input"]).unwrap());
        check("capacity", n, &got, &c["expected"], &c["input"]);
    }
}

#[test]
fn select_mounts_matches_python() {
    let all = cases();
    for (n, c) in list(&all, "select_mounts").iter().enumerate() {
        let got = result(vector_value("storage_mounts", &c["input"]).unwrap());
        check("select_mounts", n, &got, &c["expected"], &c["input"]);
    }
}

#[test]
fn rates_match_python() {
    let all = cases();
    let mut available = 0;
    for (n, c) in list(&all, "rates").iter().enumerate() {
        let got = result(vector_value("storage_io_rates", &c["input"]).unwrap());
        check("rates", n, &got, &c["expected"], &c["input"]);
        available += usize::from(got["reason"].is_null() && !got.is_null());
    }
    assert!(available > 100, "too few cases with rates: {available}");
}

/// Apply one mutation `[path, op, value, ...]` of tests/gen/cases.py to a copy of `base`.
fn mutate(base: &Value, path: &[Value], op: &str, value: &Value) -> Value {
    let mut doc = base.clone();
    let (last, parents) = path.split_last().unwrap();
    let mut parent = &mut doc;
    for p in parents {
        parent = match p {
            Value::String(k) => &mut parent[k.as_str()],
            _ => &mut parent[p.as_u64().unwrap() as usize],
        };
    }
    match (op, last, parent) {
        ("set", Value::String(k), Value::Object(m)) => {
            m.insert(k.clone(), value.clone());
        }
        ("set", i, Value::Array(a)) => a[i.as_u64().unwrap() as usize] = value.clone(),
        ("drop", Value::String(k), Value::Object(m)) => {
            m.shift_remove(k);
        }
        ("drop", i, Value::Array(a)) => {
            a.remove(i.as_u64().unwrap() as usize);
        }
        ("extra", last, parent) => {
            let target = match last {
                Value::String(k) => &mut parent[k.as_str()],
                i => &mut parent[i.as_u64().unwrap() as usize],
            };
            match target {
                Value::Object(m) => {
                    m.insert("extra".into(), Value::from(1));
                }
                Value::Array(a) => {
                    let item = a.first().cloned().unwrap_or(Value::from("x"));
                    a.push(item);
                }
                _ => panic!("extra on a leaf"),
            }
        }
        ("dup", i, Value::Array(a)) => {
            let i = i.as_u64().unwrap() as usize;
            let item = a[i].clone();
            a.insert(i, item);
        }
        other => panic!("unknown mutation {other:?}"),
    }
    doc
}

fn sweeps(key: &str, check_fn: fn(&Value) -> bool) -> (usize, usize) {
    let all = cases();
    let (mut ran, mut skipped) = (0, 0);
    for (s, sweep) in list(&all, key).iter().enumerate() {
        let base = &sweep["base"];
        if skip(sweep) {
            skipped += 1;
        } else {
            assert_eq!(
                check_fn(base),
                sweep["expected"].as_bool().unwrap(),
                "{key} sweep {s} base"
            );
            ran += 1;
        }
        for (n, m) in sweep["mutations"].as_array().unwrap().iter().enumerate() {
            let m = m.as_array().unwrap();
            if !MASK_WIRED && m.len() > 4 {
                skipped += 1;
                continue;
            }
            let doc = mutate(
                base,
                m[0].as_array().unwrap(),
                m[1].as_str().unwrap(),
                &m[2],
            );
            let want = m[3].as_bool().unwrap();
            assert_eq!(
                check_fn(&doc),
                want,
                "{key} sweep {s} mutation {n}: {:?} {} {}",
                m[0],
                m[1],
                m[2]
            );
            ran += 1;
        }
    }
    (ran, skipped)
}

#[test]
fn storage_valid_matches_python() {
    let (ran, _) = sweeps("model_valid", model::valid);
    assert!(ran > 1000);
}

#[test]
fn snapshot_valid_matches_python() {
    let (ran, _) = sweeps("snapshot_sweeps", io::snapshot_valid);
    assert!(ran > 1000);
    let all = cases();
    for (n, c) in list(&all, "snapshot_valid").iter().enumerate() {
        if !skip(c) {
            assert_eq!(
                io::snapshot_valid(&c["doc"]),
                c["expected"].as_bool().unwrap(),
                "snapshot_valid #{n}: {}",
                c["doc"]
            );
        }
    }
}

#[test]
fn io_valid_matches_python() {
    let (ran, _) = sweeps("io_sweeps", io::valid);
    assert!(ran > 1000);
    let all = cases();
    for (n, c) in list(&all, "io_valid").iter().enumerate() {
        if !skip(c) {
            assert_eq!(
                io::valid(&c["record"]),
                c["expected"].as_bool().unwrap(),
                "io_valid #{n}"
            );
        }
    }
}

#[test]
fn observation_matches_python() {
    let all = cases();
    let mut ok = 0;
    for (n, c) in list(&all, "observation").iter().enumerate() {
        if skip(c) {
            continue;
        }
        let i = &c["input"];
        let got = match Num::from_value(&i["requested_interval_s"]) {
            // Python: a bool or non-number interval fails _number, so observation raises.
            None => Value::Null,
            Some(r) => {
                let before = (!i["before"].is_null()).then_some(&i["before"]);
                result(io::observation(
                    i["machine_id"].as_str().unwrap(),
                    before,
                    &i["after"],
                    r,
                    i["baseline_error"].as_str(),
                ))
            }
        };
        check("observation", n, &got, &c["expected"], &Value::from(n));
        ok += usize::from(!got.is_null());
    }
    assert!(ok >= 10, "too few observation records: {ok}");
}

#[test]
fn envelope_matches_python() {
    let all = cases();
    for (n, c) in list(&all, "envelope").iter().enumerate() {
        let a = c["input"].as_array().unwrap();
        let got = io::envelope(
            a[0].as_str().unwrap(),
            Num::from_value(&a[1]).unwrap(),
            Num::from_value(&a[2]).unwrap(),
            a[3].as_str(),
        );
        check("envelope", n, &got, &c["expected"], &c["input"]);
    }
}
