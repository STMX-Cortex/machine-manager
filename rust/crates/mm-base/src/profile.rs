// SPDX-License-Identifier: Apache-2.0
//! The profile part of `core/mmcore.py`: PROFILE_DEFAULTS, load_profile, take_data_arg, machine_id, stamp.

use std::path::Path;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use crate::settings::{TomlError, load_toml};
use crate::{DEFAULT_LABEL_PREFIX, MmError, SCHEMA_VERSION, paths, py, text};

/// The profile: only `name` is required; every other value has this default.
pub static PROFILE_DEFAULTS: LazyLock<Map<String, Value>> = LazyLock::new(|| {
    let v = json!({
        "machine_id": "",
        "names": {"owner": "the owner", "recipient": "the recipient", "trim_command": "", "disk_command": "",
                  "jobs_file": "the job file"},
        "service": {"label_prefix": DEFAULT_LABEL_PREFIX},
        "sizes": {},
        "live_tools": {"names": [], "suffixes": [], "path_regexes": []},
        "memory_guard": {},
        "queue": {},
        "kinds": {"wide": "", "machine_only": {"other": "kind 'other' runs on the machine"}, "pool": {}},
        "ci": {},
        "delivery": {},
        "trim": {},
        "deletes": {"forbidden_parts": [".ssh"], "protected_roots": [], "rules": [], "cleanup": []},
        "recovery": {"expected_jobs": []},
        "text_line_max": text::TEXT_LINE_MAX_DEFAULT,
        // one JSON file per owner of ready work (mm-super ready); "" = IDLE_WITH_WORK off
        "ready_work_dir": "",
        // owners whose <name>.json must be there (a missing one is READY_WORK_STALE); [] = none
        "ready_work_owners": [],
    });
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
});

/// text_line_max's range.
pub const TEXT_LINE_MAX_RANGE: (i64, i64) = (256, 1 << 20);

/// `mmcore.READY_OWNERS_MAX`: at most this many names in ready_work_owners.
pub const READY_OWNERS_MAX: usize = 64;

/// `mmcore.READY_OWNER_NAME.fullmatch(name)`: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}` (ASCII only).
pub fn ready_owner_name_ok(name: &str) -> bool {
    let b = name.as_bytes();
    match b.split_first() {
        Some((first, rest)) => {
            first.is_ascii_alphanumeric()
                && rest.len() <= 63
                && rest
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        }
        None => false,
    }
}

/// `mmcore.ready_owners_problem(v)`: why a profile's ready_work_owners is not valid, or None: a list of at most
/// READY_OWNERS_MAX unique names, each matching READY_OWNER_NAME.
pub fn ready_owners_problem(v: &Value) -> Option<String> {
    let Value::Array(a) = v else {
        return Some("must be a list of owner names".into());
    };
    if a.len() > READY_OWNERS_MAX {
        return Some(format!("has over {READY_OWNERS_MAX} names"));
    }
    for n in a {
        if !matches!(n, Value::String(t) if ready_owner_name_ok(t)) {
            return Some(format!(
                "names must match [A-Za-z0-9][A-Za-z0-9._-]* (at most 64 characters): {}",
                text::quoted(py::slice(&py::str_of(n), None, Some(80)))
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    if !a.iter().filter_map(Value::as_str).all(|t| seen.insert(t)) {
        return Some("has a name twice".into());
    }
    None
}

/// `_deep(base, over)`: over on top of base; a dict meets a non-empty dict recursively.
pub fn deep_merge(base: &Map<String, Value>, over: &Map<String, Value>) -> Map<String, Value> {
    let mut out = base.clone();
    for (k, v) in over {
        let merged = match (v, base.get(k)) {
            (Value::Object(o), Some(Value::Object(b))) if !b.is_empty() => {
                Value::Object(deep_merge(b, o))
            }
            _ => v.clone(),
        };
        out.insert(k.clone(), merged);
    }
    out
}

/// The profile (TOML) on top of PROFILE_DEFAULTS, with `_file`. E_PROFILE when it is missing or broken. It sets
/// mmtext's TEXT_LINE_MAX from text_line_max.
pub fn load_profile(file: Option<&Path>) -> Result<Map<String, Value>, MmError> {
    let f = match file {
        Some(f) => f.to_path_buf(),
        None => paths::profile_file()?,
    };
    let fs = f.to_string_lossy().into_owned();
    let prof = match load_toml(&f) {
        Ok(p) => p,
        Err(e) if e.is_not_found() => {
            return Err(MmError::new(
                "E_PROFILE",
                format!("profile not found: {fs}"),
                "mm init --profile <name>",
            ));
        }
        Err(e) => {
            let msg = match &e {
                TomlError::Io(io) => py::oserror_text(io, Some(&fs)),
                TomlError::Parse(m) => m.clone(),
            };
            return Err(MmError::new(
                "E_PROFILE",
                format!(
                    "profile unreadable: {fs}: {}",
                    py::slice(&msg, None, Some(120))
                ),
                "correct the TOML; mm check",
            ));
        }
    };
    if !prof
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|n| !n.is_empty())
    {
        return Err(MmError::new(
            "E_PROFILE",
            format!("profile has no name: {fs}"),
            "add name = \"<project>\"",
        ));
    }
    let mut out = deep_merge(&PROFILE_DEFAULTS, &prof);
    let n = match out.get("text_line_max") {
        Some(Value::Number(n)) => n.as_i64(),
        _ => None,
    };
    let (lo, hi) = TEXT_LINE_MAX_RANGE;
    let Some(n) = n.filter(|n| (lo..=hi).contains(n)) else {
        return Err(MmError::new(
            "E_PROFILE",
            format!("text_line_max must be a whole number from {lo} to {hi}: {fs}"),
            "correct text_line_max in the profile; mm check",
        ));
    };
    if !matches!(out.get("ready_work_dir"), Some(Value::String(_))) {
        return Err(MmError::new(
            "E_PROFILE",
            format!("ready_work_dir must be a string path: {fs}"),
            "correct ready_work_dir in the profile (or \"\" for off); mm check",
        ));
    }
    if let Some(why) = ready_owners_problem(out.get("ready_work_owners").unwrap_or(&Value::Null)) {
        return Err(MmError::new(
            "E_PROFILE",
            format!("ready_work_owners {why}: {fs}"),
            "correct ready_work_owners in the profile (or [] for none); mm check",
        ));
    }
    if let Some(first) = crate::hygiene::hygiene_problems(&out).first() {
        return Err(MmError::new(
            "E_PROFILE",
            format!("{first}: {fs}"),
            crate::hygiene::HYGIENE_FIX,
        ));
    }
    text::set_text_line_max(usize::try_from(n).unwrap_or(text::TEXT_LINE_MAX_DEFAULT));
    out.insert("_file".to_string(), Value::String(fs));
    Ok(out)
}

/// Entry points accept --data DIR and --profile P anywhere; they set MM_DATA and MM_PROFILE (by
/// [`paths::set_env`]). The other arguments come back.
pub fn take_data_arg(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while let Some(a) = argv.get(i) {
        if (a == "--data" || a == "--profile")
            && let Some(v) = argv.get(i.saturating_add(1))
        {
            paths::set_env(
                if a == "--data" {
                    "MM_DATA"
                } else {
                    "MM_PROFILE"
                },
                v,
            );
            i = i.saturating_add(2);
            continue;
        }
        out.push(a.clone());
        i = i.saturating_add(1);
    }
    out
}

/// The host name without its domain (`socket.gethostname().split(".")[0]`).
pub fn host_name() -> String {
    let u = rustix::system::uname();
    let n = u.nodename().to_string_lossy().into_owned();
    n.split('.').next().unwrap_or("").to_string()
}

/// The profile's machine_id, else the host name without its domain.
pub fn machine_id(profile: Option<&Map<String, Value>>) -> String {
    match profile.and_then(|p| p.get("machine_id")) {
        Some(v) if py::truthy(v) => py::str_of(v),
        _ => host_name(),
    }
}

/// The profile's machine_id value as Python returns it (`profile.get("machine_id")` when truthy, of any type),
/// else the host name as a string.
pub fn machine_id_value(profile: Option<&Map<String, Value>>) -> Value {
    match profile.and_then(|p| p.get("machine_id")) {
        Some(v) if py::truthy(v) => v.clone(),
        _ => Value::String(host_name()),
    }
}

/// Every record carries machine_id and schema_version (kept when the record has them). The profile's
/// machine_id keeps its own type (a TOML number stays a number), as Python's `stamp` keeps it.
pub fn stamp(
    record: &Map<String, Value>,
    profile: Option<&Map<String, Value>>,
    mid: Option<&str>,
) -> Map<String, Value> {
    let mut out = record.clone();
    if !out.contains_key("machine_id") {
        let m = match mid {
            Some(m) if !m.is_empty() => Value::String(m.to_string()),
            _ => machine_id_value(profile),
        };
        out.insert("machine_id".to_string(), m);
    }
    if !out.contains_key("schema_version") {
        out.insert(
            "schema_version".to_string(),
            Value::Number(SCHEMA_VERSION.into()),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep() {
        let base = json!({"a": {"x": 1, "y": 2}, "b": {}, "c": 1});
        let over = json!({"a": {"y": 3}, "b": {"z": 1}, "d": 4});
        let (Value::Object(b), Value::Object(o)) = (base, over) else {
            panic!()
        };
        assert_eq!(
            Value::Object(deep_merge(&b, &o)),
            json!({"a": {"x": 1, "y": 3}, "b": {"z": 1}, "c": 1, "d": 4})
        );
    }

    #[test]
    fn stamps() {
        let r = stamp(&Map::new(), None, Some("m1"));
        assert_eq!(
            Value::Object(r),
            json!({"machine_id": "m1", "schema_version": 1})
        );
        let mut p = Map::new();
        p.insert("machine_id".into(), json!("box"));
        assert_eq!(machine_id(Some(&p)), "box");
        assert!(!machine_id(None).contains('.'));
        let mut n = Map::new();
        n.insert("machine_id".into(), json!(123));
        assert_eq!(
            Value::Object(stamp(&Map::new(), Some(&n), None)),
            json!({"machine_id": 123, "schema_version": 1})
        );
        assert_eq!(machine_id(Some(&n)), "123");
    }
}
