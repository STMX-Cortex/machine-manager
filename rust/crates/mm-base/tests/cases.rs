// SPDX-License-Identifier: Apache-2.0
//! mm-base against the real Python results in tests/data/cases.json (written by tests/gen/gen_cases.py).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)] // test code (PORT.md)

use std::collections::BTreeMap;

use mm_base::pyjson::{self, DumpOpts};
use mm_base::{fs, py, text};
use serde_json::{Value, json};

fn f(v: &Value) -> f64 {
    v.as_str().unwrap().parse().unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn opt_i(v: &Value) -> Option<i64> {
    v.as_i64()
}

fn opts(o: &Value) -> DumpOpts {
    let mut d = DumpOpts::default();
    if let Some(b) = o.get("sort_keys").and_then(Value::as_bool) {
        d.sort_keys = b;
    }
    if let Some(b) = o.get("ensure_ascii").and_then(Value::as_bool) {
        d.ensure_ascii = b;
    }
    if let Some(n) = o.get("indent").and_then(Value::as_u64) {
        d.indent = Some(n as usize);
    }
    if let Some(Value::Array(a)) = o.get("separators") {
        d.separators = Some((s(&a[0]).to_string(), s(&a[1]).to_string()));
    }
    d
}

/// A value with its kinds explicit, as tests/gen/gen_cases.py tags Python's (S2): an int by its exact text, a
/// float by its repr, an object as ordered pairs.
fn tag(v: &Value) -> Value {
    match v {
        Value::Number(n) if pyjson::is_int(n) => json!({"int": pyjson::number_text(n)}),
        Value::Number(n) => json!({"float": pyjson::number_text(n)}),
        Value::Array(a) => Value::Array(a.iter().map(tag).collect()),
        Value::Object(m) => {
            json!({"obj": m.iter().map(|(k, x)| json!([k, tag(x)])).collect::<Vec<_>>()})
        }
        other => other.clone(),
    }
}

fn run(name: &str, i: &Value) -> Value {
    match name {
        "float_repr" => json!(py::float_repr(f(i))),
        "round" => json!(py::float_repr(py::round(
            f(&i[0]),
            i[1].as_i64().unwrap() as i32
        ))),
        "fmt_f" => json!(py::fmt_f(f(&i[0]), i[1].as_u64().unwrap() as usize)),
        "fmt_g" => json!(py::fmt_g(f(i))),
        "fmt_d" => py::fmt_d(f(i)).map_or(Value::Null, |t| json!(t)),
        "fmt_g_prec" => json!(py::fmt_g_prec(f(&i[0]), i[1].as_u64().unwrap() as usize)),
        "float_divmod" => {
            let (a, b) = (f(&i[0]), f(&i[1]));
            match (py::floor_div(a, b), py::modulo(a, b)) {
                (Some(q), Some(m)) => json!([py::float_repr(q), py::float_repr(m)]),
                _ => Value::Null,
            }
        }
        "int_divmod" => {
            let (a, b) = (i[0].as_i64().unwrap(), i[1].as_i64().unwrap());
            match (py::floor_div(a, b), py::modulo(a, b)) {
                (Some(q), Some(m)) => json!([q, m]),
                _ => Value::Null,
            }
        }
        "int_mod" => py::modulo(i[0].as_i64().unwrap(), i[1].as_i64().unwrap())
            .map_or(Value::Null, |m| json!(m)),
        "round_checked" => py::round_checked(f(&i[0]), i[1].as_i64().unwrap() as i32)
            .map_or(Value::Null, |r| json!(py::float_repr(r))),
        "split_ws" => json!(py::split_ws(s(i))),
        "strip" => json!(py::strip(s(&i[0]), i[1].as_str())),
        "lstrip" => json!(py::lstrip(s(&i[0]), i[1].as_str())),
        "rstrip" => json!(py::rstrip(s(&i[0]), i[1].as_str())),
        "isdigit" => json!(py::isdigit(s(i))),
        "isspace" => json!(py::isspace(s(i))),
        "isprintable" => json!(py::isprintable(s(i))),
        "repr_str" => json!(py::repr_str(s(i))),
        "shlex_quote" => json!(py::shlex_quote(s(i))),
        "str_len" => json!(py::str_len(s(i))),
        "parse_int" => py::parse_int(s(i)).map_or(Value::Null, |n| json!(n)),
        "slice" => json!(py::slice(s(&i[0]), opt_i(&i[1]), opt_i(&i[2]))),
        "dumps" => json!(pyjson::dumps(&i[0], &opts(&i[1]))),
        "loads" => match pyjson::loads(s(i)) {
            Ok(v) => json!({"ok": tag(&v), "dumps": pyjson::dumps_default(&v)}),
            Err(e) if mm_base::fs::is_port_restriction(&e) => json!({"reject": e.code}),
            Err(e) => json!({"err": e.what}),
        },
        "mask" => json!(text::mask(s(i))),
        "mask_keep_quotes" => json!(text::mask_keep_quotes(s(i))),
        "clean" => json!(text::clean(s(&i[0]), s(&i[1]))),
        "quoted" => json!(text::quoted(s(i))),
        "has_controls" => json!(text::has_controls(s(i))),
        "too_long" => json!(text::too_long(s(i))),
        "split_lines" => json!(text::split_lines(s(i))),
        "lines" => json!(
            text::lines(s(i))
                .into_iter()
                .map(|(l, e)| json!([l, e]))
                .collect::<Vec<_>>()
        ),
        "log_text" => json!(text::log_text(s(&i[0]), s(&i[1]))),
        "cut" => json!(text::cut(s(i))),
        "log_path" => json!(fs::log_path(s(i))),
        "command_with" => json!(text::command_with(s(&i[0]), &[s(&i[1])])),
        "bounded" => json!(text::bounded(s(&i[0]), i[1].as_i64().unwrap())),
        other => panic!("no case runner for {other}"),
    }
}

#[test]
fn python_cases() {
    let data: BTreeMap<String, Vec<Value>> =
        serde_json::from_str(include_str!("data/cases.json")).expect("cases.json");
    let mut failed = 0usize;
    let mut total = 0usize;
    for (name, cases) in &data {
        let mut shown = 0;
        for c in cases {
            total += 1;
            let got = run(name, &c["in"]);
            if got != c["out"] {
                failed += 1;
                if shown < 8 {
                    shown += 1;
                    eprintln!("FAIL {name}: in={} want={} got={}", c["in"], c["out"], got);
                }
            }
        }
    }
    eprintln!("python cases: {total} run, {failed} failed");
    assert_eq!(failed, 0);
}
