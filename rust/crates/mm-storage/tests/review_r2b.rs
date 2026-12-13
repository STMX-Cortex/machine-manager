// SPDX-License-Identifier: Apache-2.0
//! Review R2b, finding B8: exact integer rates through RATE_MAX. The expected results come from the reference
//! Python (`mmstorage_io.valid`, `envelope`, `json.dumps`) on the same input.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used
)]

use mm_base::pyjson::{self, DumpOpts};
use mm_storage::io;
use mm_storage::num::Num;
use serde_json::Value;

/// An OK storage_io record with one device, zero counters, interval_s=1, no reasons, every rate `rate`.
fn record(rate: &str) -> Value {
    let id = format!("device:session:{}", "0".repeat(64));
    let text = format!(
        r#"{{"schema_version": 1, "kind": "storage_io", "machine_id": "m", "time": 5, "state": "OK", "reason": null,
        "requested_interval_s": 1, "devices": [{{"id": "{id}", "name": "sda", "scope": "whole_device", "time": 5,
        "counters": {{"read_bytes": 0, "write_bytes": 0, "read_ops": 0, "write_ops": 0}}, "counter_reason": null,
        "interval_s": 1, "rates": {{"read_bytes_per_s": {rate}, "write_bytes_per_s": {rate},
        "read_ops_per_s": {rate}, "write_ops_per_s": {rate}}}, "rate_reason": null}}], "removed_ids": []}}"#
    );
    pyjson::loads_strict(&text).unwrap()
}

#[test]
fn b8_exact_integer_rates_through_rate_max() {
    // Python 3.14: valid(json.loads(json.dumps(record(v)))) for each v.
    let cases = [
        ("18446744073709551615000", true), // RATE_MAX, the R2b input
        ("18446744073709551615001", false),
        ("18446744073709551614999", true),
        ("18446744073709551616", true), // 2**64
        ("18446744073709551615", true),
        ("1.8446744073709552e+22", false), // float(RATE_MAX) rounds above it
        ("170141183460469231731687303715884105728", false), // 2**127, beyond i128
        (
            "1606938044258990275541962092341162602522202993782792835301376",
            false,
        ), // 2**200
        ("-1", false),
        ("0", true),
    ];
    for (rate, want) in cases {
        assert_eq!(io::valid(&record(rate)), want, "rate {rate}");
    }
}

#[test]
fn b8_ints_stay_ints_both_ways() {
    let rate_max: Value = pyjson::loads_strict("18446744073709551615000").unwrap();
    assert_eq!(Num::from_value(&rate_max), Some(io::RATE_MAX));
    let back = io::RATE_MAX.to_value().unwrap();
    assert!(pyjson::value_is_int(&back));
    assert_eq!(
        pyjson::dumps(&back, &DumpOpts::default()),
        "18446744073709551615000"
    );
    // An int beyond i128 is never valid here, and never a float.
    let huge: Value = pyjson::loads_strict("170141183460469231731687303715884105728").unwrap();
    assert_eq!(Num::from_value(&huge), None);
    // A float stays a float; a non-finite float is an error, never null.
    assert_eq!(
        Num::from_value(&pyjson::loads_strict("1.0").unwrap()),
        Some(Num::Float(1.0))
    );
    assert!(Num::Float(f64::NAN).to_value().is_err());
    assert!(Num::Float(f64::INFINITY).to_value().is_err());
}

#[test]
fn b8_envelope_keeps_a_large_int_exact() {
    // json.dumps(mmstorage_io.envelope("m", 2**70, 1))
    let got = io::try_envelope("m", Num::Int(1 << 70), Num::Int(1), None).unwrap();
    assert_eq!(
        pyjson::dumps(&got, &DumpOpts::default()),
        r#"{"schema_version": 1, "kind": "storage_io", "machine_id": "m", "time": 1180591620717411303424, "state": "OK", "reason": null, "requested_interval_s": 1, "devices": [], "removed_ids": []}"#
    );
    assert_eq!(io::envelope("m", Num::Int(1 << 70), Num::Int(1), None), got);
    assert!(io::try_envelope("m", Num::Float(f64::NAN), Num::Int(1), None).is_err());
}

#[test]
fn rate_values_are_never_null_in_place_of_a_number() {
    // A rate outside 0..=RATE_MAX (here NaN and a negative) is reported as Python's rates() reports it.
    for bad in [f64::NAN, f64::INFINITY, -1.0, 1e30] {
        let r = io::RateResult {
            rates: Some(io::Rates {
                read_bytes_per_s: 1.0,
                write_bytes_per_s: bad,
                read_ops_per_s: 0.0,
                write_ops_per_s: 0.0,
            }),
            reason: None,
        };
        let v = r.to_value();
        assert_eq!(v["reason"], "invalid_data", "{bad}");
        assert!(
            v["rates"].as_object().unwrap().values().all(Value::is_null),
            "{bad}"
        );
    }
    let ok = io::rates(
        Some(&io::Counters::new(Some(0), Some(0), Some(0), Some(0))),
        &io::Counters::new(Some(u64::MAX), Some(1), Some(2), Some(3)),
        Num::Int(1),
    );
    let v = ok.to_value();
    assert!(v["reason"].is_null());
    // u64::MAX / 1 as Python's int / int: 1.8446744073709552e+19
    assert_eq!(
        pyjson::dumps(&v["rates"], &DumpOpts::default()),
        r#"{"read_bytes_per_s": 1.8446744073709552e+19, "write_bytes_per_s": 1.0, "read_ops_per_s": 2.0, "write_ops_per_s": 3.0}"#
    );
}
