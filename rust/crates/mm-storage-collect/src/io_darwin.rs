// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_io_darwin.py`: worker-only IOKit storage driver counters. No per-APFS-volume traffic attribution.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::darwin;
use crate::fail::{Fail, Res};
use crate::model;

/// `-l` is required: without it ioreg prints properties only for the matched drivers, never the child IOMedia's
/// BSD Name/Whole, so no whole-media mapping could be proven on a real host.
pub const IOREG: [&str; 8] = [
    "/usr/sbin/ioreg",
    "-a",
    "-l",
    "-r",
    "-c",
    "IOBlockStorageDriver",
    "-d",
    "2",
];
/// The deepest registry tree.
pub const REGISTRY_DEPTH: usize = 32;
/// The whitelisted statistics, in counter order.
pub const STAT_KEYS: [&str; 4] = [
    "Bytes (Read)",
    "Bytes (Write)",
    "Operations (Read)",
    "Operations (Write)",
];

fn entry_id(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(model::int_of)
        .filter(|&n| n > 0 && n <= i128::from(model::MAX_COUNTER))
        .and_then(|n| u64::try_from(n).ok())
}

/// Python `list(value)` for the children of a driver: a list, or the keys/characters of an empty dict/string.
fn children_list(value: Option<&Value>) -> Res<Vec<&Value>> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.iter().collect()),
        Some(Value::Object(map)) if map.is_empty() => Ok(Vec::new()),
        Some(Value::String(s)) if s.is_empty() => Ok(Vec::new()),
        // the keys of a dict or the characters of a string are not dicts: ValueError; other values: TypeError
        Some(_) => Err(Fail::Invalid("invalid media metadata")),
    }
}

fn whole_name(name: &str) -> bool {
    name.strip_prefix("disk")
        .is_some_and(|d| (1..=6).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

/// `_media(driver)`: the one whole IOMedia under a driver (`/dev/diskN`, its registry ID), else the driver itself.
fn media(driver: &Value) -> Res<(String, Option<u64>)> {
    let mut pending = children_list(darwin::dict_get(driver, "IORegistryEntryChildren")?)?;
    let mut names: HashSet<(String, u64)> = HashSet::new();
    while let Some(node) = pending.pop() {
        let Value::Object(map) = node else {
            return Err(Fail::Invalid("invalid media metadata"));
        };
        if map.get("IOObjectClass").and_then(Value::as_str) == Some("IOBlockStorageDriver") {
            continue;
        }
        if map.get("Whole") == Some(&Value::Bool(true))
            && let Some(name) = map
                .get("BSD Name")
                .and_then(Value::as_str)
                .filter(|n| whole_name(n))
            && let Some(entry) = entry_id(map.get("IORegistryEntryID"))
        {
            names.insert((name.to_string(), entry));
        }
        match map.get("IORegistryEntryChildren") {
            None => {}
            Some(Value::Array(children)) => pending.extend(children.iter()),
            Some(_) => return Err(Fail::Invalid("invalid media children")),
        }
    }
    if names.len() == 1
        && let Some((name, entry)) = names.into_iter().next()
    {
        return Ok((format!("/dev/{name}"), Some(entry)));
    }
    Ok(("IOBlockStorageDriver".to_string(), None))
}

fn driver_row(driver: &Value, seen: &mut HashSet<u64>) -> Res<Value> {
    let entry = entry_id(darwin::dict_get(driver, "IORegistryEntryID")?)
        .filter(|e| !seen.contains(e))
        .ok_or(Fail::Invalid("invalid registry identity"))?;
    seen.insert(entry);
    let (count, reason) = match darwin::dict_get(driver, "Statistics")? {
        Some(stats @ Value::Object(_)) => {
            let values = STAT_KEYS.map(|k| stats.get(k).unwrap_or(&Value::Null));
            match model::counters_values(values) {
                Ok(count) => {
                    let missing = count
                        .as_object()
                        .is_some_and(|m| m.values().any(Value::is_null));
                    (count, missing.then_some("unsupported"))
                }
                Err(_) => (model::counters([None; 4]), Some("invalid_data")),
            }
        }
        _ => (model::counters([None; 4]), Some("unsupported")),
    };
    let (name, media_id) = media(driver)?;
    let generation = model::token(&[json!(entry), json!(media_id)])?;
    let scope = if name.starts_with("/dev/") {
        "whole_device"
    } else {
        "driver"
    };
    Ok(
        json!({"key": entry.to_string(), "generation": generation, "name": name, "scope": scope,
              "counters": count, "reason": reason}),
    )
}

/// Python `str(value)` where it can equal a row key (a decimal int): an int or a string; `None` otherwise.
fn key_text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) if mm_base::pyjson::is_int(n) => {
            Some(mm_base::pyjson::number_text(n))
        }
        Some(_) => None,
        None => None,
    }
}

/// `parse_ioreg(doc)`: whitelisted driver counters only. Device serials, user labels and other properties are
/// discarded. Returns `{"devices": [...], "reason": ...}`.
pub fn parse_ioreg(doc: &Value) -> Res<Value> {
    parse_ioreg_with(doc, model::RECORDS_MAX, darwin::NODES_MAX)
}

/// `parse_ioreg` with explicit bounds.
pub fn parse_ioreg_with(doc: &Value, records_max: usize, nodes_max: usize) -> Res<Value> {
    darwin::bounded_tree(doc, REGISTRY_DEPTH, nodes_max)?;
    let Value::Array(drivers) = doc else {
        return Err(Fail::Invalid("invalid registry inventory"));
    };
    let (mut rows, mut seen) = (Vec::<Value>::new(), HashSet::new());
    let mut problem: Option<&'static str> = None;
    for driver in drivers {
        if rows.len() >= records_max {
            problem = Some("truncated");
            break;
        }
        match driver_row(driver, &mut seen) {
            Ok(row) => rows.push(row),
            Err(_) => problem = problem.or(Some("invalid_data")),
        }
    }
    // Duplicate registry IDs invalidate every claimant; never merge or retain arbitrary counters.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for d in drivers.iter().filter_map(Value::as_object) {
        if let Some(k) = key_text(d.get("IORegistryEntryID")) {
            let n = counts.entry(k).or_default();
            *n = n.saturating_add(1);
        }
    }
    let duplicates: HashSet<&String> = counts
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(k, _)| k)
        .collect();
    if !duplicates.is_empty() {
        rows.retain(|r| {
            r.get("key")
                .and_then(Value::as_str)
                .is_none_or(|k| !duplicates.contains(&k.to_string()))
        });
        problem = problem.or(Some("invalid_data"));
    }
    rows.sort_by_key(|r| {
        r.get("key")
            .and_then(Value::as_str)
            .and_then(|k| k.parse::<u64>().ok())
            .unwrap_or(u64::MAX)
    });
    Ok(json!({"devices": rows, "reason": problem}))
}

// ---------------------------------------------------------------- the sampler (worker side)

/// `_boot()`: `kern.bootsessionuuid` as canonical UUID text.
pub fn boot() -> Res<String> {
    let raw = mm_sys::boot_session_uuid()?;
    if !raw.is_ascii() {
        return Err(Fail::Invalid("invalid boot identity")); // UnicodeDecodeError
    }
    let text: String = raw.iter().map(|&b| char::from(b)).collect();
    model::uuid_canon(&text).ok_or(Fail::Invalid("invalid boot identity"))
}

/// `_registry()`: the fixed `ioreg` query, at most `PLIST_BYTES` of output, as a plist of depth `REGISTRY_DEPTH`.
pub fn registry() -> Res<Value> {
    registry_with(&IOREG)
}

/// `_registry` with another command. The child stays in the worker's process group (no new session): the outer
/// bounded worker's timeout kills it too. It gets the environment overrides of `mm_base::paths::set_env`, as the
/// Python child inherits `os.environ`.
pub fn registry_with<S: AsRef<std::ffi::OsStr>>(argv: &[S]) -> Res<Value> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let (program, args) = argv.split_first().ok_or(Fail::Invalid("empty command"))?;
    let mut child = Command::new(program)
        .args(args)
        .envs(mm_base::paths::env_overrides())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut raw = Vec::new();
    let read = match child.stdout.take() {
        Some(out) => out
            .take(
                u64::try_from(darwin::PLIST_BYTES)
                    .unwrap_or(u64::MAX)
                    .saturating_add(1),
            )
            .read_to_end(&mut raw)
            .map(|_| ()),
        None => Err(std::io::Error::other("registry output unavailable")),
    };
    let result = match read {
        Err(e) => Err(Fail::Os(e)),
        Ok(()) if raw.len() > darwin::PLIST_BYTES => Err(Fail::Cut("registry output limit")),
        Ok(()) => match child.wait() {
            Ok(status) if status.success() => darwin::plist(&raw, REGISTRY_DEPTH),
            Ok(_) => Err(Fail::Os(std::io::Error::other("registry unavailable"))),
            Err(e) => Err(Fail::Os(e)),
        },
    };
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

/// `sample()` on this host.
pub fn sample() -> Res<Value> {
    sample_with(&mut boot, &mut registry)
}

/// `sample()` with replaceable boot and registry reads.
pub fn sample_with(
    read_boot: &mut dyn FnMut() -> Res<String>,
    read_registry: &mut dyn FnMut() -> Res<Value>,
) -> Res<Value> {
    let boot = read_boot()?;
    let start = crate::common::monotonic_ns()?;
    let wall = crate::common::wall_time();
    let mut data = parse_ioreg(&read_registry()?)?;
    let end = crate::common::monotonic_ns()?;
    let elapsed = end.saturating_sub(start);
    #[allow(clippy::cast_precision_loss)] // Python: (end - start) / 2e9, a float
    let time = wall + elapsed as f64 / 2e9;
    let middle = start.saturating_add(elapsed / 2);
    if let Some(Value::Array(rows)) = data.get_mut("devices") {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            row.insert("time".into(), json!(time));
            row.insert("monotonic_ns".into(), json!(middle));
        }
    }
    let reason = data.get("reason").cloned().unwrap_or(Value::Null);
    let devices = data.get("devices").cloned().unwrap_or_else(|| json!([]));
    Ok(
        json!({"boot": boot, "domain": "darwin-iokit-v1", "time": crate::common::wall_time(),
              "monotonic_ns": crate::common::monotonic_ns()?,
              "state": if mm_base::py::truthy(&reason) { "PARTIAL" } else { "OK" }, "reason": reason,
              "devices": devices}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> Value {
        json!({"Bytes (Read)": 1, "Bytes (Write)": 2, "Operations (Read)": 3, "Operations (Write)": 4})
    }

    #[test]
    fn whole_media_is_proven_once() {
        let doc = json!([{"IORegistryEntryID": 100, "Statistics": stats(), "IORegistryEntryChildren": [
            {"IORegistryEntryID": 101, "Whole": true, "BSD Name": "disk0"},
            {"IORegistryEntryID": 102, "Whole": true, "BSD Name": "disk1"}]}]);
        let got = parse_ioreg(&doc).unwrap();
        assert_eq!(got["devices"][0]["name"], "IOBlockStorageDriver");
        assert_eq!(got["devices"][0]["generation"], "[100,null]");
        assert_eq!(got["reason"], Value::Null);
    }

    #[test]
    fn duplicate_ids_remove_every_claimant() {
        let doc = json!([{"IORegistryEntryID": 100, "Statistics": stats()}, {"IORegistryEntryID": "100"},
                         {"IORegistryEntryID": 7, "Statistics": stats()}]);
        let got = parse_ioreg(&doc).unwrap();
        assert_eq!(got["devices"].as_array().unwrap().len(), 1);
        assert_eq!(got["devices"][0]["key"], "7");
        assert_eq!(got["reason"], "invalid_data");
    }

    #[test]
    fn missing_or_bad_statistics_have_reasons() {
        let doc = json!([{"IORegistryEntryID": 1}, {"IORegistryEntryID": 2, "Statistics": {"Bytes (Read)": -1}},
                         {"IORegistryEntryID": 3, "Statistics": {"Bytes (Read)": 5}}]);
        let got = parse_ioreg(&doc).unwrap();
        let reasons: Vec<_> = got["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["reason"].clone())
            .collect();
        assert_eq!(
            reasons,
            [
                json!("unsupported"),
                json!("invalid_data"),
                json!("unsupported")
            ]
        );
        assert_eq!(got["devices"][2]["counters"]["read_bytes"], 5);
    }

    #[test]
    fn bad_drivers_and_limits() {
        let doc = json!([5, {"IORegistryEntryID": 0}, {"IORegistryEntryID": 9, "IORegistryEntryChildren": [3]},
                         {"IORegistryEntryID": 10, "IORegistryEntryChildren": {}}]);
        let got = parse_ioreg(&doc).unwrap();
        assert_eq!(got["devices"].as_array().unwrap().len(), 1);
        assert_eq!(got["reason"], "invalid_data");
        let two = json!([{"IORegistryEntryID": 1}, {"IORegistryEntryID": 2}]);
        let got = parse_ioreg_with(&two, 1, darwin::NODES_MAX).unwrap();
        assert_eq!(got["reason"], "truncated");
        assert!(parse_ioreg(&json!({})).is_err());
    }
}
