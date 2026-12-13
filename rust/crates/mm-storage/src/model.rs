// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage.py`: the pure storage contract (STORAGE.md, `schemas/storage.schema.json`).

use std::collections::BTreeSet;

use mm_base::py;
use mm_base::pyjson::{self, DumpOpts};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::StorageError;
use crate::num::{self, Num, SAFE_INT_MAX};

/// Devices and filesystems, independently.
pub const RECORDS_MAX: usize = 128;
/// Aliases per filesystem.
pub const MOUNTS_MAX: usize = 32;
/// Exact paths in either selection list.
pub const POLICY_MAX: usize = 256;
/// Default text limit (code points).
pub const TEXT_MAX: usize = 1024;
/// 2**63 - 1.
pub const BYTES_MAX: u64 = 9_223_372_036_854_775_807;
pub const CATEGORIES: [&str; 6] = ["local", "network", "memory", "pseudo", "overlay", "unknown"];
pub const REASONS: [&str; 6] = [
    "unsupported",
    "permission_denied",
    "timeout",
    "read_failed",
    "invalid_data",
    "truncated",
];
pub const CAPACITY_KEYS: [&str; 4] = ["total_bytes", "free_bytes", "available_bytes", "used_bytes"];
pub const ID_KINDS: [&str; 3] = ["device", "filesystem", "capacity"];
pub const ID_BASES: [&str; 4] = ["uuid", "wwn", "native", "session"];

/// True for a character `_text` refuses: categories Cc, Cf, Zl, Zp (Cs cannot occur in a Rust string) or `|`.
pub fn bad_char(c: char) -> bool {
    c == '|' || py::is_bad_category(c)
}

/// One item of a token list: the Python types `mmstorage_linux._token` receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tok<'a> {
    /// A `str`.
    Str(&'a str),
    /// An `int`.
    Int(i128),
    /// A `bool`.
    Bool(bool),
    /// `None`.
    Null,
}

impl Tok<'_> {
    /// `json.dumps(item, ensure_ascii=True)` of one item; an int is its exact decimal text (any size).
    fn json_text(self) -> String {
        let compact = DumpOpts::compact();
        match self {
            Tok::Str(s) => pyjson::dumps(&Value::from(s), &compact),
            Tok::Int(i) => i.to_string(),
            Tok::Bool(b) => pyjson::dumps(&Value::from(b), &compact),
            Tok::Null => pyjson::dumps(&Value::Null, &compact),
        }
    }
}

/// Python `mmstorage_linux._token(*values)`: `json.dumps(values, ensure_ascii=True, separators=(",", ":"))`,
/// which is `"[" + ",".join(json.dumps(v) for v in values) + "]"`. An int is written exactly (any i128).
pub fn token(values: &[Tok<'_>]) -> String {
    let items: Vec<String> = values.iter().map(|t| t.json_text()).collect();
    format!("[{}]", items.join(","))
}

/// Python `_text(value, limit)` for a string: 1 to `limit` code points, no bad character.
pub fn text_ok(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.chars().count() <= limit && !value.chars().any(bad_char)
}

/// Python `_text(value, limit)` for any JSON value (a non-string is false).
pub fn text_value(value: &Value, limit: usize) -> bool {
    value.as_str().is_some_and(|s| text_ok(s, limit))
}

/// Python `storage_id(kind, basis, value)`: `"<kind>:<basis>:<sha256 hex>"` of the JSON token
/// `[kind, basis, value]`; a `uuid` value is first made canonical (`str(uuid.UUID(value))`).
pub fn storage_id(kind: &str, basis: &str, value: &str) -> Result<String, StorageError> {
    if !ID_KINDS.contains(&kind) || !ID_BASES.contains(&basis) {
        return Err(StorageError("invalid storage identity kind or basis"));
    }
    if !text_ok(value, TEXT_MAX) {
        return Err(StorageError("invalid storage identity value"));
    }
    let canon;
    let value = if basis == "uuid" {
        canon = crate::uuid::canonical(value)
            .ok_or(StorageError("badly formed hexadecimal UUID string"))?;
        canon.as_str()
    } else {
        value
    };
    let raw = token(&[Tok::Str(kind), Tok::Str(basis), Tok::Str(value)]);
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = format!("{kind}:{basis}:");
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// Python `_bytes(value)` for a JSON value: `None`, or an int in `0..=BYTES_MAX`. `Some(None)` is a valid
/// `None`; the outer `None` is invalid.
pub fn bytes_value(value: &Value) -> Option<Option<u64>> {
    if value.is_null() {
        return Some(None);
    }
    num::int_in(value, 0, i128::from(BYTES_MAX))
        .and_then(|i| u64::try_from(i).ok())
        .map(Some)
}

/// The capacity block of a filesystem: exact byte counts; `used = total - free` (reserved bytes are not used).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capacity {
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
}

impl Capacity {
    /// The Python dict, keys in [`CAPACITY_KEYS`] order.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in CAPACITY_KEYS.iter().zip([
            self.total_bytes,
            self.free_bytes,
            self.available_bytes,
            self.used_bytes,
        ]) {
            m.insert((*k).to_owned(), v.map_or(Value::Null, Value::from));
        }
        Value::Object(m)
    }
}

/// Python `capacity(total_bytes, free_bytes, available_bytes)`. Missing operands stay `None`; a count above
/// [`BYTES_MAX`] or `free > total`, `available > total`, `available > free` is an error.
pub fn capacity(
    total: Option<u64>,
    free: Option<u64>,
    available: Option<u64>,
) -> Result<Capacity, StorageError> {
    if [total, free, available]
        .iter()
        .any(|v| v.is_some_and(|b| b > BYTES_MAX))
    {
        return Err(StorageError("invalid storage capacity"));
    }
    for (smaller, larger) in [(free, total), (available, total), (available, free)] {
        if let (Some(s), Some(l)) = (smaller, larger)
            && s > l
        {
            return Err(StorageError("inconsistent storage capacity"));
        }
    }
    let used = match (total, free) {
        (Some(t), Some(f)) => Some(
            t.checked_sub(f)
                .ok_or(StorageError("inconsistent storage capacity"))?,
        ),
        _ => None,
    };
    Ok(Capacity {
        total_bytes: total,
        free_bytes: free,
        available_bytes: available,
        used_bytes: used,
    })
}

/// [`capacity`] from JSON values, as Python receives them: each must be `null` or an int in range.
pub fn capacity_value(
    total: &Value,
    free: &Value,
    available: &Value,
) -> Result<Capacity, StorageError> {
    let get = |v: &Value| bytes_value(v).ok_or(StorageError("invalid storage capacity"));
    capacity(get(total)?, get(free)?, get(available)?)
}

/// Python `_path(path)`: an absolute, normal path (no empty, `.` or `..` part), valid text.
pub fn path_ok(path: &str) -> bool {
    text_ok(path, TEXT_MAX)
        && path.starts_with('/')
        && (path == "/"
            || path.get(1..).is_some_and(|rest| {
                rest.split('/')
                    .all(|p| !p.is_empty() && p != "." && p != "..")
            }))
}

/// Python `_paths(values, limit)` for typed values.
pub fn paths_ok<S: AsRef<str>>(values: &[S], limit: usize) -> bool {
    values.len() <= limit && values.iter().all(|p| path_ok(p.as_ref()))
}

/// Python `_paths(values, limit)` for a JSON value: the strings, or `None` when invalid.
pub fn paths_value(values: &Value, limit: usize) -> Option<Vec<&str>> {
    let list = values.as_array()?;
    if list.len() > limit {
        return None;
    }
    list.iter()
        .map(|v| v.as_str().filter(|p| path_ok(p)))
        .collect()
}

/// Python `select_mounts(category, mounts, include, exclude)`: sorted unique exact paths; local mounts and the
/// container overlay root by default, an exact include opts any other in, an exact exclude always wins.
pub fn select_mounts<M, I, E>(
    category: &str,
    mounts: &[M],
    include: &[I],
    exclude: &[E],
) -> Result<Vec<String>, StorageError>
where
    M: AsRef<str>,
    I: AsRef<str>,
    E: AsRef<str>,
{
    if !CATEGORIES.contains(&category) || !paths_ok(mounts, MOUNTS_MAX) {
        return Err(StorageError("invalid storage mounts"));
    }
    if !paths_ok(include, POLICY_MAX) || !paths_ok(exclude, POLICY_MAX) {
        return Err(StorageError("invalid storage selection"));
    }
    let wanted: BTreeSet<&str> = include.iter().map(AsRef::as_ref).collect();
    let denied: BTreeSet<&str> = exclude.iter().map(AsRef::as_ref).collect();
    // A BTreeSet of &str sorts by code point, as Python sorts str.
    let unique: BTreeSet<&str> = mounts.iter().map(AsRef::as_ref).collect();
    Ok(unique
        .into_iter()
        .filter(|p| {
            !denied.contains(p)
                && (category == "local"
                    || (category == "overlay" && *p == "/")
                    || wanted.contains(p))
        })
        .map(str::to_owned)
        .collect())
}

/// Python `_ident(value, kind)`: a storage id of that kind (`kind:basis:` and 64 lower-case hex digits).
pub fn ident_ok(value: &str, kind: &str) -> bool {
    // ID = (device|filesystem|capacity):(uuid|wwn|native|session):[0-9a-f]{64}, fullmatch.
    let mut parts = value.splitn(3, ':');
    let (Some(k), Some(b), Some(h)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    value.len() <= 96
        && k == kind
        && ID_KINDS.contains(&k)
        && ID_BASES.contains(&b)
        && h.len() == 64
        && h.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// [`ident_ok`] for a JSON value.
pub fn ident_value(value: &Value, kind: &str) -> bool {
    value.as_str().is_some_and(|s| ident_ok(s, kind))
}

/// True when `obj` is an object with exactly these keys.
pub(crate) fn has_keys<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let m = value.as_object()?;
    (m.len() == keys.len() && keys.iter().all(|k| m.contains_key(*k))).then_some(m)
}

/// A field of an object already checked by [`has_keys`].
pub(crate) fn field<'a>(m: &'a Map<String, Value>, key: &str) -> &'a Value {
    m.get(key).unwrap_or(&Value::Null)
}

/// `value in options` for a JSON value and string options.
pub(crate) fn one_of(value: &Value, options: &[&str]) -> bool {
    value.as_str().is_some_and(|s| options.contains(&s))
}

/// `values == sorted(set(values))`: strictly increasing.
pub(crate) fn sorted_unique(values: &[&str]) -> bool {
    values.windows(2).all(|w| matches!(w, [a, b] if a < b))
}

fn device_ok(row: &Value) -> bool {
    let Some(m) = has_keys(row, &["id", "name", "kind", "size_bytes"]) else {
        return false;
    };
    ident_value(field(m, "id"), "device")
        && text_value(field(m, "name"), TEXT_MAX)
        && one_of(field(m, "kind"), &["block", "virtual", "unknown"])
        && bytes_value(field(m, "size_bytes")).is_some()
}

fn filesystem_ok(row: &Value, devices: &BTreeSet<&str>) -> bool {
    let keys = [
        "id",
        "fs_type",
        "category",
        "mounts",
        "read_only",
        "device_ids",
        "capacity_group",
        "capacity",
        "capacity_reason",
    ];
    let Some(m) = has_keys(row, &keys) else {
        return false;
    };
    let mounts = paths_value(field(m, "mounts"), MOUNTS_MAX);
    let read_only = field(m, "read_only");
    if !(ident_value(field(m, "id"), "filesystem")
        && text_value(field(m, "fs_type"), 64)
        && one_of(field(m, "category"), &CATEGORIES)
        && mounts
            .as_ref()
            .is_some_and(|p| !p.is_empty() && sorted_unique(p))
        && (read_only.is_null() || read_only.is_boolean()))
    {
        return false;
    }
    let Some(refs) = field(m, "device_ids").as_array() else {
        return false;
    };
    if refs.len() > RECORDS_MAX || !refs.iter().all(|r| ident_value(r, "device")) {
        return false;
    }
    let refs: Vec<&str> = refs.iter().filter_map(Value::as_str).collect();
    if !sorted_unique(&refs) || !refs.iter().all(|r| devices.contains(r)) {
        return false;
    }
    let group = field(m, "capacity_group");
    if !group.is_null() && !ident_value(group, "capacity") {
        return false;
    }
    let Some(cap) = has_keys(field(m, "capacity"), &CAPACITY_KEYS) else {
        return false;
    };
    let Ok(expected) = capacity_value(
        field(cap, "total_bytes"),
        field(cap, "free_bytes"),
        field(cap, "available_bytes"),
    ) else {
        return false;
    };
    match bytes_value(field(cap, "used_bytes")) {
        Some(used) if used == expected.used_bytes => {}
        _ => return false,
    }
    let missing = cap.values().any(Value::is_null);
    let reason = field(m, "capacity_reason");
    if missing {
        one_of(reason, &REASONS)
    } else {
        reason.is_null()
    }
}

/// Python `valid(record)`: a decoded storage capacity record, with the relations beyond the JSON Schema.
/// The caller bounds the JSON size and depth before decoding.
pub fn valid(record: &Value) -> bool {
    let keys = [
        "schema_version",
        "machine_id",
        "time",
        "state",
        "reason",
        "devices",
        "filesystems",
    ];
    let Some(m) = has_keys(record, &keys) else {
        return false;
    };
    if !(num::int_in(field(m, "schema_version"), 1, 1).is_some()
        && text_value(field(m, "machine_id"), 120)
        && num::value_in_range(field(m, "time"), Num::Int(0), SAFE_INT_MAX)
        && one_of(field(m, "state"), &["OK", "PARTIAL", "UNKNOWN"]))
    {
        return false;
    }
    let state = field(m, "state").as_str().unwrap_or_default();
    let reason = field(m, "reason");
    if state == "OK" {
        if !reason.is_null() {
            return false;
        }
    } else if !one_of(reason, &REASONS) {
        return false;
    }
    let (Some(devices), Some(filesystems)) = (
        field(m, "devices").as_array(),
        field(m, "filesystems").as_array(),
    ) else {
        return false;
    };
    if devices.len() > RECORDS_MAX || filesystems.len() > RECORDS_MAX {
        return false;
    }
    if state == "UNKNOWN" && (!devices.is_empty() || !filesystems.is_empty()) {
        return false;
    }
    if !devices.iter().all(device_ok) {
        return false;
    }
    let ids: Vec<&str> = devices
        .iter()
        .filter_map(|d| d.get("id").and_then(Value::as_str))
        .collect();
    let id_set: BTreeSet<&str> = ids.iter().copied().collect();
    if !sorted_unique(&ids) || !filesystems.iter().all(|f| filesystem_ok(f, &id_set)) {
        return false;
    }
    let fids: Vec<&str> = filesystems
        .iter()
        .filter_map(|f| f.get("id").and_then(Value::as_str))
        .collect();
    let mounts: Vec<&str> = filesystems
        .iter()
        .filter_map(|f| f.get("mounts").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let unique: BTreeSet<&str> = mounts.iter().copied().collect();
    sorted_unique(&fids) && unique.len() == mounts.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_matches_python() {
        // json.dumps(["a\"b\\", 7, None, True, "é😀\x7f\x01\n"], ensure_ascii=True, separators=(",", ":"))
        let got = token(&[
            Tok::Str("a\"b\\"),
            Tok::Int(7),
            Tok::Null,
            Tok::Bool(true),
            Tok::Str("\u{e9}\u{1f600}\u{7f}\u{1}\n"),
        ]);
        assert_eq!(
            got,
            r#"["a\"b\\",7,null,true,"\u00e9\ud83d\ude00\u007f\u0001\n"]"#
        );
        assert_eq!(token(&[]), "[]");
        assert_eq!(token(&[Tok::Int(-3), Tok::Bool(false)]), "[-3,false]");
        // json.dumps([2**100, -(2**127)], separators=(",", ":")): ints stay exact at any size (R2b B8)
        assert_eq!(
            token(&[Tok::Int(1 << 100), Tok::Int(i128::MIN)]),
            "[1267650600228229401496703205376,-170141183460469231731687303715884105728]"
        );
    }

    #[test]
    fn bad_chars() {
        for c in [
            '|',
            '\u{0}',
            '\n',
            '\u{7f}',
            '\u{85}',
            '\u{200b}',
            '\u{feff}',
            '\u{2028}',
            '\u{2029}',
            '\u{e0001}',
        ] {
            assert!(bad_char(c), "{c:?}");
        }
        for c in ['a', ' ', '\u{a0}', 'é', '\u{3000}', '😀'] {
            assert!(!bad_char(c), "{c:?}");
        }
    }
}
