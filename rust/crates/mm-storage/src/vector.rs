// SPDX-License-Identifier: Apache-2.0
//! The conformance vectors of this crate (`tests/vector_functions.py`): storage_id, storage_capacity,
//! storage_mounts, storage_io_rates. Each Python call is `function(**input)`.

use mm_base::MmError;
use mm_base::settings::Settings;
use serde_json::{Map, Value};

use crate::StorageError;
use crate::{io, model};

/// Python's `f(**input)` argument check: an object whose keys are all known and include the required ones.
fn kwargs<'a>(
    input: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, StorageError> {
    let bad = StorageError("unexpected or missing keyword argument");
    let m = input.as_object().ok_or(bad.clone())?;
    if m.keys()
        .any(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
        || required.iter().any(|k| !m.contains_key(*k))
    {
        return Err(bad);
    }
    Ok(m)
}

const NULL: Value = Value::Null;

/// `select_mounts` paths argument: a list of valid paths, else the Python error for that argument.
fn paths<'a>(
    value: Option<&'a Value>,
    limit: usize,
    err: &'static str,
) -> Result<Vec<&'a str>, StorageError> {
    match value {
        None => Ok(Vec::new()),
        Some(v) => model::paths_value(v, limit).ok_or(StorageError(err)),
    }
}

/// One vector call on plain JSON; `None` when the function is not this crate's.
pub fn vector_value(function: &str, input: &Value) -> Option<Result<Value, StorageError>> {
    let run = || -> Result<Value, StorageError> {
        match function {
            "storage_id" => {
                let m = kwargs(input, &["kind", "basis", "value"], &[])?;
                let s = |k: &str| m.get(k).and_then(Value::as_str);
                let (Some(kind), Some(basis)) = (s("kind"), s("basis")) else {
                    return Err(StorageError("invalid storage identity kind or basis"));
                };
                let value = s("value").ok_or(StorageError("invalid storage identity value"))?;
                model::storage_id(kind, basis, value).map(Value::from)
            }
            "storage_capacity" => {
                let m = kwargs(
                    input,
                    &[],
                    &["total_bytes", "free_bytes", "available_bytes"],
                )?;
                let g = |k: &str| m.get(k).unwrap_or(&NULL);
                Ok(
                    model::capacity_value(g("total_bytes"), g("free_bytes"), g("available_bytes"))?
                        .to_value(),
                )
            }
            "storage_mounts" => {
                let m = kwargs(input, &["category", "mounts"], &["include", "exclude"])?;
                let category = m
                    .get("category")
                    .and_then(Value::as_str)
                    .ok_or(StorageError("invalid storage mounts"))?;
                if !model::CATEGORIES.contains(&category) {
                    return Err(StorageError("invalid storage mounts"));
                }
                let mounts = paths(m.get("mounts"), model::MOUNTS_MAX, "invalid storage mounts")?;
                let include = paths(
                    m.get("include"),
                    model::POLICY_MAX,
                    "invalid storage selection",
                )?;
                let exclude = paths(
                    m.get("exclude"),
                    model::POLICY_MAX,
                    "invalid storage selection",
                )?;
                let got = model::select_mounts(category, &mounts, &include, &exclude)?;
                Ok(Value::Array(got.into_iter().map(Value::from).collect()))
            }
            "storage_io_rates" => {
                let m = kwargs(input, &["before", "after", "elapsed_s"], &[])?;
                let g = |k: &str| m.get(k).unwrap_or(&NULL);
                Ok(io::rates_value(g("before"), g("after"), g("elapsed_s"))?.to_value())
            }
            _ => Err(StorageError("not this crate's function")),
        }
    };
    matches!(
        function,
        "storage_id" | "storage_capacity" | "storage_mounts" | "storage_io_rates"
    )
    .then(run)
}

/// The crate's vector entry (PORT.md): [`vector_value`], with a Python `ValueError` as `E_VALUE`.
/// `None` when the function is not this crate's. The settings are not used.
pub fn vector(function: &str, input: &Value, _s: &Settings) -> Option<Result<Value, MmError>> {
    vector_value(function, input)
        .map(|r| r.map_err(|e| MmError::new("E_VALUE", e.0, "give valid storage values")))
}
