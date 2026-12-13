// SPDX-License-Identifier: Apache-2.0
//! `py::parse_float`, `py::int_parse`, `py::casefold` and `py::decode_surrogateescape` against the real Python
//! results in tests/data/parse_cases.json (written by tests/gen/gen_parse.py).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)] // test code (PORT.md)

use mm_base::{py, pyjson};
use serde_json::Value;

fn cases() -> Value {
    serde_json::from_str(include_str!("data/parse_cases.json")).unwrap()
}

#[test]
fn parse_float_matches_python() {
    let all = cases();
    let rows = all["float"].as_array().unwrap();
    let mut bad = Vec::new();
    for row in rows {
        let s = row["in"].as_str().unwrap();
        let got = py::parse_float(s).map(py::float_repr);
        let want = row["out"].as_str().map(str::to_string);
        if got != want {
            bad.push(format!("{s:?}: got {got:?}, Python {want:?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        rows.len(),
        bad.join("\n")
    );
}

#[test]
fn int_parse_matches_python() {
    let all = cases();
    let rows = all["int"].as_array().unwrap();
    let mut bad = Vec::new();
    for row in rows {
        let s = row["in"].as_str().unwrap();
        let base = u32::try_from(row["base"].as_u64().unwrap()).unwrap();
        let got = py::int_parse(s, base);
        if let Some(v) = &got {
            assert!(pyjson::value_is_int(v), "{s:?}");
        }
        let got = got.map(|v| pyjson::number_text(v.as_number().unwrap()));
        let want = row["out"].as_str().map(str::to_string);
        if got != want {
            let short =
                |t: &Option<String>| t.as_ref().map(|t| t.chars().take(40).collect::<String>());
            bad.push(format!(
                "{:?} base {base}: got {:?}, Python {:?}",
                s.chars().take(40).collect::<String>(),
                short(&got),
                short(&want)
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {}:\n{}",
        bad.len(),
        rows.len(),
        bad.join("\n")
    );
    assert_eq!(py::int_parse("10", 0), None);
    assert_eq!(py::int_parse("10", 37), None);
}

#[test]
fn casefold_matches_python() {
    let all = cases();
    for row in all["casefold"].as_array().unwrap() {
        let s = row["in"].as_str().unwrap();
        assert_eq!(py::casefold(s), row["out"].as_str().unwrap(), "{s:?}");
    }
    assert_eq!(py::casefold("Straße"), "strasse");
}

#[test]
fn surrogateescape_matches_python() {
    let all = cases();
    for row in all["surrogateescape"].as_array().unwrap() {
        let raw: Vec<u8> = row["in"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| u8::try_from(b.as_u64().unwrap()).unwrap())
            .collect();
        let got = py::decode_surrogateescape(&raw);
        assert_eq!(got, row["out"].as_str().unwrap(), "{raw:?}");
        assert_eq!(
            got.chars().count(),
            usize::try_from(row["len"].as_u64().unwrap()).unwrap()
        );
        let escaped = row["escaped"].as_u64().unwrap();
        assert_eq!(std::str::from_utf8(&raw).is_err(), escaped > 0, "{raw:?}");
    }
    let shown = py::decode_surrogateescape(b"a\xffb");
    assert!(!py::isprintable(&shown) && !py::is_space(py::SURROGATE_STAND_IN));
}
