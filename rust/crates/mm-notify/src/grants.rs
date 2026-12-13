// SPDX-License-Identifier: Apache-2.0
//! Agent grants and keys (`mmnotify.grant`, `revoke`, `list_grants`, `read_grants`, `find_grant`): grants.json holds
//! only each key's sha256; keys/<name>.key holds the key (mode 0600).

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::LazyLock;

use mm_base::MmError;
use regex::Regex;
use rustix::fs::{FileType, Mode, OFlags};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::config::py_int;
use crate::secret::{full, re};
use crate::state::{Lock, Num, folder, read_doc, state_error, write_doc};
use crate::{GRANT_PER_HOUR, GRANTS_MAX, KEY_FILE_MAX, MSG_LEVELS, RESERVED_NAMES};

static NAME: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[a-z0-9][a-z0-9-]{0,39}"));
static KEY: LazyLock<Option<Regex>> = LazyLock::new(|| re(r"[0-9a-f]{64}"));

/// One grant as grants.json holds it (other keys of a valid entry are kept as they are).
pub type Grant = Map<String, Value>;

/// Lower-case hex of bytes.
pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `secrets.token_hex(n)`.
pub(crate) fn token_hex(n: usize) -> Result<String, MmError> {
    let mut buf = vec![0u8; n];
    getrandom::fill(&mut buf).map_err(|_| {
        MmError::new(
            "E_NOTIFY_STATE",
            "no random bytes for a new key",
            "try again",
        )
    })?;
    Ok(hex(&buf))
}

/// sha256 hex of text.
pub(crate) fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// `hmac.compare_digest`: equal bytes, in a time that depends only on the lengths.
fn compare_digest(a: &[u8], b: &[u8]) -> bool {
    let mut diff = u8::from(a.len() != b.len());
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// `_grant_ok(name, g)`.
fn grant_ok(name: &str, g: &Value) -> bool {
    let Some(g) = g.as_object() else {
        return false;
    };
    full(&NAME, name)
        && !RESERVED_NAMES.contains(&name)
        && g.get("key_sha256")
            .and_then(Value::as_str)
            .is_some_and(|k| full(&KEY, k))
        && g.get("max_level")
            .and_then(Value::as_str)
            .is_some_and(|l| MSG_LEVELS.contains(&l))
        && g.get("per_hour")
            .and_then(py_int)
            .is_some_and(|n| i128::from(GRANT_PER_HOUR.0) <= n && n <= i128::from(GRANT_PER_HOUR.1))
}

/// `read_grants()`: {name: grant} from grants.json; an invalid entry is left out (and goes at the next write).
pub fn read_grants() -> Result<BTreeMap<String, Grant>, MmError> {
    let doc = read_doc("grants.json")?.unwrap_or_default();
    let Some(Value::Object(raw)) = doc.get("grants") else {
        return Ok(BTreeMap::new());
    };
    Ok(raw
        .iter()
        .filter(|(n, g)| grant_ok(n, g))
        .filter_map(|(n, g)| Some((n.clone(), g.as_object()?.clone())))
        .collect())
}

fn write_grants(grants: &BTreeMap<String, Grant>) -> Result<(), MmError> {
    let g: Map<String, Value> = grants
        .iter()
        .map(|(k, v)| (k.clone(), Value::Object(v.clone())))
        .collect();
    write_doc(
        "grants.json",
        &serde_json::json!({"schema_version": 1, "grants": g}),
    )
}

/// `check_name`: 1 to 40 of a-z 0-9 -, starting with a letter or digit; not a reserved name.
pub fn check_name(name: &str) -> Result<(), MmError> {
    if !full(&NAME, name) {
        return Err(MmError::new(
            "E_USAGE",
            "a grant name is 1 to 40 of a-z 0-9 -, starting with a letter or digit",
            "mm notify grant NAME",
        ));
    }
    if RESERVED_NAMES.contains(&name) {
        return Err(MmError::new(
            "E_USAGE",
            format!("grant name {name} is reserved for machine-manager's own alerts"),
            "choose another name",
        ));
    }
    Ok(())
}

/// keys/<name>.key.
pub fn key_path(name: &str) -> Result<std::path::PathBuf, MmError> {
    folder(&["keys", &format!("{name}.key")])
}

/// `grant(name, max_level, per_hour, now)`: a new key for name (a re-grant replaces the old key). Returns
/// `{"grant", "key_file", "max_level", "per_hour"}` in that order.
pub fn grant(
    name: &str,
    max_level: &str,
    per_hour: i64,
    now: Option<f64>,
) -> Result<Map<String, Value>, MmError> {
    check_name(name)?;
    if !MSG_LEVELS.contains(&max_level) {
        return Err(MmError::new(
            "E_USAGE",
            "--max-level must be quiet, normal or ring",
            "mm notify grant NAME --max-level normal",
        ));
    }
    if !(GRANT_PER_HOUR.0..=GRANT_PER_HOUR.1).contains(&per_hour) {
        return Err(MmError::new(
            "E_RANGE",
            format!(
                "--per-hour must be a whole number from {} to {}",
                GRANT_PER_HOUR.0, GRANT_PER_HOUR.1
            ),
            "mm notify grant NAME --per-hour 5",
        ));
    }
    let now = now.unwrap_or_else(mm_base::time::now);
    let key = token_hex(32)?;
    let path = key_path(name)?;
    {
        let _lock = Lock::acquire()?;
        let mut grants = read_grants()?;
        if !grants.contains_key(name) && grants.len() >= GRANTS_MAX {
            return Err(MmError::new(
                "E_RANGE",
                format!("at most {GRANTS_MAX} grants"),
                "mm notify revoke NAME first",
            ));
        }
        let mut g = Map::new();
        g.insert("key_sha256".into(), Value::String(sha256_hex(&key)));
        g.insert("max_level".into(), Value::String(max_level.to_string()));
        g.insert("per_hour".into(), Value::from(per_hour));
        g.insert("created".into(), Num::round3(now).to_value());
        grants.insert(name.to_string(), g);
        mm_base::fs::write_atomic_mode(&path, &format!("{key}\n"), 0o600)
            .map_err(|_| state_error(&format!("keys/{name}.key")))?;
        write_grants(&grants)?;
    }
    let mut out = Map::new();
    out.insert("grant".into(), Value::String(name.to_string()));
    out.insert(
        "key_file".into(),
        Value::String(path.to_string_lossy().into_owned()),
    );
    out.insert("max_level".into(), Value::String(max_level.to_string()));
    out.insert("per_hour".into(), Value::from(per_hour));
    Ok(out)
}

/// `revoke(name)`: remove the grant and its key file; true when there was one. (Python lets an unlink error other
/// than "missing" escape as a traceback; here it is E_NOTIFY_STATE.)
pub fn revoke(name: &str) -> Result<bool, MmError> {
    check_name(name)?;
    let _lock = Lock::acquire()?;
    let mut grants = read_grants()?;
    let mut had = grants.remove(name).is_some();
    match std::fs::remove_file(key_path(name)?) {
        Ok(()) => had = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(state_error(&format!("keys/{name}.key"))),
    }
    if had {
        write_grants(&grants)?;
    }
    Ok(had)
}

/// `list_grants()`: per grant, sorted by name: `{"grant", "max_level", "per_hour", "created"}` (created as local
/// time, or null). (A text `created` makes Python's `mm notify grants` fail with a traceback; here it is null.)
pub fn list_grants() -> Result<Vec<Map<String, Value>>, MmError> {
    Ok(read_grants()?
        .into_iter()
        .map(|(n, g)| {
            let created = g
                .get("created")
                .and_then(Num::time)
                .map_or(Value::Null, |t| {
                    Value::String(mm_base::time::now_local(Some(t.f())))
                });
            let mut m = Map::new();
            m.insert("grant".into(), Value::String(n));
            m.insert(
                "max_level".into(),
                g.get("max_level").cloned().unwrap_or(Value::Null),
            );
            m.insert(
                "per_hour".into(),
                g.get("per_hour").cloned().unwrap_or(Value::Null),
            );
            m.insert("created".into(), created);
            m
        })
        .collect())
}

/// `_key_from_file(p)`: the 64-hex key in an agent's key file (surrounding white space ignored), or None. The
/// path may be a link (as in Python); the file must be regular.
pub fn key_from_file(p: Option<&str>) -> Option<String> {
    let p = p.filter(|p| !p.is_empty())?;
    let path = mm_base::paths::expanduser(p);
    let fd = rustix::fs::open(
        path.as_str(),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return None;
    }
    let mut raw = Vec::new();
    std::fs::File::from(fd)
        .take(u64::try_from(KEY_FILE_MAX).ok()?.saturating_add(1))
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > KEY_FILE_MAX || !raw.is_ascii() {
        return None;
    }
    let text = std::str::from_utf8(&raw).ok()?;
    let key = mm_base::py::strip(text, None);
    full(&KEY, key).then(|| key.to_string())
}

/// `find_grant(key, grants)`: (name, grant) whose stored sha256 matches the key, compared over every grant.
pub fn find_grant<'a>(
    key: Option<&str>,
    grants: &'a BTreeMap<String, Grant>,
) -> Option<(&'a String, &'a Grant)> {
    let d = key
        .filter(|k| !k.is_empty())
        .map_or_else(|| "-".repeat(64), sha256_hex);
    let mut hit = None;
    for (name, g) in grants {
        let stored = g.get("key_sha256").and_then(Value::as_str).unwrap_or("");
        if compare_digest(d.as_bytes(), stored.as_bytes()) && hit.is_none() {
            hit = Some((name, g));
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(compare_digest(b"abc", b"abc"));
        assert!(!compare_digest(b"abc", b"abd"));
        assert!(!compare_digest(b"abc", b"abcd"));
        assert_eq!(token_hex(6).unwrap().len(), 12);
    }

    #[test]
    fn names() {
        assert!(check_name("ci-bot").is_ok());
        assert_eq!(check_name("mm").unwrap_err().code, "E_USAGE");
        assert_eq!(check_name("-x").unwrap_err().code, "E_USAGE");
        assert_eq!(check_name("Ab").unwrap_err().code, "E_USAGE");
        assert!(check_name(&"a".repeat(40)).is_ok());
        assert!(check_name(&"a".repeat(41)).is_err());
    }
}
