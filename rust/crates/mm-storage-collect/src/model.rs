// SPDX-License-Identifier: Apache-2.0
//! The storage-model calls of the collectors (`core/mmstorage.py`, `core/mmstorage_io.py`): thin adapters over
//! the `mm-storage` crate (C4) that return this crate's `Fail` and the JSON shapes the collectors build.

use serde_json::{Map, Value};

pub use mm_storage::io::{COUNTERS, MAX_COUNTER};
pub use mm_storage::model::{
    BYTES_MAX, CATEGORIES, MOUNTS_MAX, POLICY_MAX, REASONS, RECORDS_MAX, TEXT_MAX,
};

use crate::fail::{Fail, Res};

fn fail(e: mm_storage::StorageError) -> Fail {
    Fail::Invalid(e.0)
}

/// `mmstorage._text(value, limit)` for a string.
pub fn text(value: &str, limit: usize) -> bool {
    mm_storage::model::text_ok(value, limit)
}

/// `mmstorage._path(path)`.
pub fn path(p: &str) -> bool {
    mm_storage::model::path_ok(p)
}

/// `type(value) is int` for a JSON value (`pyjson::value_is_int`: never a bool or a float), and its value when it
/// fits in an i128 (every caller bounds it far below; a larger int fails those bounds as in Python).
pub fn int_of(value: &Value) -> Option<i128> {
    match value {
        Value::Number(n) if mm_base::pyjson::is_int(n) => {
            mm_base::pyjson::number_text(n).parse::<i128>().ok()
        }
        _ => None,
    }
}

/// `mmstorage._bytes(value)`: `None`, or an int in `0..=BYTES_MAX`.
pub fn bytes_ok(value: &Value) -> bool {
    mm_storage::model::bytes_value(value).is_some()
}

/// `mmstorage.storage_id(kind, basis, value)`; `Err` where Python raises `ValueError`.
pub fn storage_id(kind: &str, basis: &str, value: &str) -> Res<String> {
    mm_storage::model::storage_id(kind, basis, value).map_err(fail)
}

/// `str(uuid.UUID(value))`, or `None` where Python raises `ValueError`.
pub fn uuid_canon(value: &str) -> Option<String> {
    mm_storage::uuid::canonical(value)
}

/// `mmstorage.capacity(total, free, available)` as the Python dict.
pub fn capacity(total: Option<u64>, free: Option<u64>, available: Option<u64>) -> Res<Value> {
    mm_storage::model::capacity(total, free, available)
        .map(|c| c.to_value())
        .map_err(fail)
}

/// `mmstorage.capacity()` with no operands.
pub fn capacity_none() -> Value {
    mm_storage::model::Capacity::default().to_value()
}

/// `mmstorage.capacity(*values)` with Python ints of any size; `Err` for a value outside `0..=BYTES_MAX`.
pub fn capacity_wide(
    total: Option<u128>,
    free: Option<u128>,
    available: Option<u128>,
) -> Res<Value> {
    let narrow = |v: Option<u128>| -> Res<Option<u64>> {
        match v {
            None => Ok(None),
            Some(n) => u64::try_from(n)
                .map(Some)
                .map_err(|_| Fail::Invalid("invalid storage capacity")),
        }
    };
    capacity(narrow(total)?, narrow(free)?, narrow(available)?)
}

/// `mmstorage_io.counters(*values)` for JSON values: each is `None` or an int in `0..=MAX_COUNTER`.
pub fn counters_values(values: [&Value; 4]) -> Res<Value> {
    let mut m = Map::new();
    for (name, v) in COUNTERS.iter().zip(values) {
        m.insert((*name).to_string(), v.clone());
    }
    mm_storage::io::Counters::from_value(&Value::Object(m))
        .map(|c| c.to_value())
        .ok_or(Fail::Invalid("invalid I/O counters"))
}

/// `mmstorage_io.counters(...)` from native counters.
pub fn counters(values: [Option<u64>; 4]) -> Value {
    let [a, b, c, d] = values;
    mm_storage::io::Counters::new(a, b, c, d).to_value()
}

/// `mmstorage_linux._token(*values)`: `json.dumps(values, ensure_ascii=True, separators=(",", ":"))`; ints of any
/// size stay exact.
pub fn token(values: &[Value]) -> Res<String> {
    Ok(mm_base::pyjson::dumps(
        &Value::Array(values.to_vec()),
        &mm_base::pyjson::DumpOpts::compact(),
    ))
}

/// `mmstorage.valid(record)`.
pub fn valid(record: &Value) -> bool {
    mm_storage::model::valid(record)
}

/// `mmstorage.select_mounts(category, mounts, include, exclude)`.
pub fn select_mounts(
    category: &str,
    mounts: &[&str],
    include: &[String],
    exclude: &[String],
) -> Res<Vec<String>> {
    mm_storage::model::select_mounts(category, mounts, include, exclude).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn adapters_keep_python_types() {
        assert!(bytes_ok(&json!(null)) && bytes_ok(&json!(0)));
        assert!(!bytes_ok(&json!(-1)) && !bytes_ok(&json!(1.0)) && !bytes_ok(&json!(true)));
        assert!(!bytes_ok(&json!(BYTES_MAX + 1)));
        assert_eq!(
            token(&[json!("a"), json!(7), Value::Null]).unwrap(),
            "[\"a\",7,null]"
        );
        // Python's json.dumps: a float token is fine, and an int of any size stays exact
        assert_eq!(token(&[json!(1.5)]).unwrap(), "[1.5]");
        let big = mm_base::pyjson::int_value_from_text("123456789012345678901234567890").unwrap();
        assert_eq!(
            token(std::slice::from_ref(&big)).unwrap(),
            "[123456789012345678901234567890]"
        );
        assert!(mm_base::pyjson::value_is_int(&big) && int_of(&big).is_some());
        assert!(int_of(&json!(1.0)).is_none() && int_of(&json!(true)).is_none());
        assert!(counters_values([&json!(1), &json!(null), &json!(2), &json!(3)]).is_ok());
        assert!(counters_values([&json!(-1), &json!(null), &json!(2), &json!(3)]).is_err());
        assert!(capacity_wide(Some(u128::from(u64::MAX)), None, None).is_err());
        assert_eq!(capacity(None, None, None).unwrap(), capacity_none());
    }
}
