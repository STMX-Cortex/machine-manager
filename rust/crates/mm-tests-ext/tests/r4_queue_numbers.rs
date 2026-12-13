// SPDX-License-Identifier: Apache-2.0
//! R4-fix item 5 (T7): the fifo-gates queue adapter (mm-adapters queue_fifo) never turns a non-finite number into
//! JSON null. A history row whose wait= or run= is nan/inf (or overflows to inf), or a sampler line whose number
//! overflows to inf, is invalid, as any other unparsable value of that field. No Python test: Python writes NaN
//! there (a Python bug, noted by the coordinator).
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

use mm_adapters::{parse_history_line, parse_load_line};
use serde_json::{Value, json};

fn row(wait: &str, run: &str) -> String {
    format!(
        "2026-10-14T11:42:01\t4807\tS\twait={wait}\trun={run}\trc=0\tmem=steady\tcwd=/a\tzsh -c x\tzsh -c true"
    )
}

/// No null anywhere in a parsed value's numbers: every number field stays a number.
fn no_null_number(v: &Value, keys: &[&str]) {
    for k in keys {
        assert!(v[*k].is_number(), "{k} must stay a number: {v}");
    }
}

#[test]
fn r4_5_history_row_with_a_non_finite_number_is_invalid() {
    let ok = parse_history_line(&row("7", "134")).unwrap().to_value();
    assert_eq!(
        (ok["wait"].as_f64(), ok["run"].as_f64()),
        (Some(7.0), Some(134.0))
    );
    let big = format!("1{}", "0".repeat(400));
    for bad in [
        "nan",
        "NaN",
        "inf",
        "-inf",
        "Infinity",
        "-nan",
        "1e400",
        big.as_str(),
    ] {
        for (wait, run) in [("7", bad), (bad, "134")] {
            let line = row(wait, run);
            let got = parse_history_line(&line);
            assert!(
                got.is_none(),
                "wait={wait} run={run}: an invalid row, not {:?}",
                got.map(|r| r.to_value())
            );
        }
    }
}

#[test]
fn r4_5_load_sample_with_a_non_finite_number_is_invalid() {
    let good = "10-10 20:21 load 19.16 11.18 8.54 free 33% swap 17.2G comp 7.8G sys 23.64% fsev 5M slots 4/4 waiting 1";
    let s = parse_load_line(Some(good), 2026).unwrap().to_value();
    no_null_number(
        &s,
        &[
            "t",
            "load1",
            "load5",
            "load15",
            "free_pct",
            "swap_used_mb",
            "comp_mb",
            "sys_pct",
            "fsev_mb",
        ],
    );
    assert_eq!(s["load1"], json!(19.16));
    // 400 digits: Python's float() gives inf, json! would give null
    let big = format!("1{}", "0".repeat(400));
    let lines = [
        format!(
            "10-10 20:21 load {big} 11.18 8.54 free 33% swap 17.2G comp 7.8G sys 23.64% fsev 5M slots 4/4 waiting 1"
        ),
        format!(
            "10-10 20:21 load 19.16 {big} 8.54 free 33% swap 17.2G comp 7.8G sys 23.64% fsev 5M slots 4/4 waiting 1"
        ),
        format!(
            "10-10 20:21 load 19.16 11.18 {big} free 33% swap 17.2G comp 7.8G sys 23.64% fsev 5M slots 4/4 waiting 1"
        ),
        format!(
            "10-10 20:21 load 19.16 11.18 8.54 free 33% swap {big}G comp 7.8G sys 23.64% fsev 5M slots 4/4 waiting 1"
        ),
        format!(
            "10-10 20:21 load 19.16 11.18 8.54 free 33% swap 17.2G comp {big}K sys 23.64% fsev 5M slots 4/4 waiting 1"
        ),
        format!(
            "10-10 20:21 load 19.16 11.18 8.54 free 33% swap 17.2G comp 7.8G sys {big}% fsev 5M slots 4/4 waiting 1"
        ),
        format!(
            "10-10 20:21 load 19.16 11.18 8.54 free 33% swap 17.2G comp 7.8G sys 23.64% fsev {big}M slots 4/4 waiting 1"
        ),
    ];
    for line in &lines {
        let got = parse_load_line(Some(line), 2026);
        assert!(
            got.is_none(),
            "an invalid sample, not {:?}",
            got.map(|x| x.to_value())
        );
    }
}
