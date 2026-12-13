// SPDX-License-Identifier: Apache-2.0
//! The helpers that the Python collectors share from `mmstorage_linux` (imported there as `common`): the strict
//! worker JSON, the envelope, the automount tree, bounded metadata reads and udev-style properties.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use indexmap::IndexMap;
use rustix::fs::{Mode, OFlags};
use serde_json::{Value, json};

use crate::fail::{Fail, Res};
use crate::model;

/// `_envelope(machine_id, now, reason)`: an empty observation; `UNKNOWN` with a reason, else `OK`.
pub fn envelope(machine_id: &str, now: f64, reason: Option<&str>) -> Value {
    json!({"schema_version": 1, "machine_id": machine_id, "time": now,
           "state": if reason.is_some() { "UNKNOWN" } else { "OK" }, "reason": reason,
           "devices": [], "filesystems": []})
}

/// `_json(raw)` of worker output bytes: `json.loads(raw)` decodes bytes as UTF-8 (a leading UTF-8 BOM is
/// dropped, as Python's encoding detection does), then [`strict_text`].
pub fn strict_json(raw: &[u8]) -> Res<Value> {
    let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    let text = std::str::from_utf8(raw).map_err(|_| Fail::Invalid("invalid worker text"))?;
    strict_text(text)
}

/// `_json(text)`: JSON with no repeated key, no NaN or Infinity, and containers less than 8 levels deep
/// (`mm_base::pyjson::loads_strict`, with mmstorage_linux's error texts).
pub fn strict_text(text: &str) -> Res<Value> {
    let doc = mm_base::pyjson::loads_strict(text).map_err(|e| {
        Fail::Invalid(match e.code.as_str() {
            "E_JSON_DUPLICATE" => "duplicate key",
            "E_JSON_CONSTANT" => "nonfinite JSON",
            _ => "invalid worker JSON",
        })
    })?;
    let mut stack: Vec<(&Value, usize)> = vec![(&doc, 0)];
    while let Some((node, depth)) = stack.pop() {
        let children: Vec<&Value> = match node {
            Value::Object(m) => m.values().collect(),
            Value::Array(v) => v.iter().collect(),
            _ => continue,
        };
        if depth >= 8 {
            return Err(Fail::Invalid("deep worker JSON"));
        }
        stack.extend(children.into_iter().map(|v| (v, depth.saturating_add(1))));
    }
    Ok(doc)
}

/// The worker's output line: `json.dumps(value, ensure_ascii=True, allow_nan=False, separators=(",", ":"))`.
pub fn worker_line(value: &Value) -> String {
    mm_base::pyjson::dumps(value, &mm_base::pyjson::DumpOpts::compact())
}

/// The automount tree of `_automount_tree(rows)`: the path parts of every `autofs` mount.
#[derive(Debug, Default)]
pub struct AutoTree {
    end: bool,
    children: BTreeMap<String, AutoTree>,
}

fn parts(path: &str) -> Vec<&str> {
    if path == "/" {
        Vec::new()
    } else {
        path.trim_matches('/').split('/').collect()
    }
}

/// `_automount_tree(rows)` from `(fs_type, mount)` pairs.
pub fn automount_tree<'a, I: IntoIterator<Item = (&'a str, &'a str)>>(rows: I) -> AutoTree {
    let mut tree = AutoTree::default();
    for (fs_type, mount) in rows {
        if fs_type != "autofs" {
            continue;
        }
        let mut node = &mut tree;
        for part in parts(mount) {
            node = node.children.entry(part.to_string()).or_default();
        }
        node.end = true;
    }
    tree
}

/// `_under_automount(tree, path)`: the path is an automount or below one.
pub fn under_automount(tree: &AutoTree, path: &str) -> bool {
    let mut node = tree;
    for part in parts(path) {
        if node.end {
            return true;
        }
        match node.children.get(part) {
            Some(next) => node = next,
            None => return false,
        }
    }
    node.end
}

/// `mmstorage_linux._read(path, limit)`: a bounded read of a metadata file that never follows a final symlink;
/// `Cut` above `limit` bytes. The text decodes as `utf-8`/`surrogateescape` would for the later checks.
pub fn read_bounded(path: &Path, limit: usize) -> Res<String> {
    read_raw(path, limit).map(|raw| mm_base::py::decode_surrogateescape(&raw))
}

/// `read_bounded` without decoding: the raw bytes.
pub fn read_raw(path: &Path, limit: usize) -> Res<Vec<u8>> {
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let mut file = std::fs::File::from(fd);
    let mut raw = Vec::new();
    let mut buf = vec![0u8; 65536];
    while raw.len() <= limit {
        let want = limit
            .saturating_add(1)
            .saturating_sub(raw.len())
            .min(buf.len());
        let chunk = buf.get_mut(..want).ok_or(Fail::Invalid("read buffer"))?;
        match file.read(chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(chunk.get(..n).unwrap_or(&[])),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Fail::Os(e)),
        }
    }
    if raw.len() > limit {
        return Err(Fail::Cut("metadata too large"));
    }
    Ok(raw)
}

/// `_optional(path, limit)`: the stripped text, or `None` on any read failure.
pub fn optional(path: &Path, limit: usize) -> Option<String> {
    read_bounded(path, limit)
        .ok()
        .map(|s| mm_base::py::strip(&s, None).to_string())
}

/// `_properties(text, prefix)`: `KEY=value` lines after `prefix`; a value must be valid text; a repeated key
/// becomes `None`.
pub fn properties(text: Option<&str>, prefix: &str) -> IndexMap<String, Option<String>> {
    let mut out: IndexMap<String, Option<String>> = IndexMap::new();
    for line in text.unwrap_or("").split('\n') {
        let Some(rest) = line.strip_prefix(prefix) else {
            continue;
        };
        if let Some((key, value)) = rest.split_once('=')
            && model::text(value, model::TEXT_MAX)
        {
            let v = if out.contains_key(key) {
                None
            } else {
                Some(value.to_string())
            };
            out.insert(key.to_string(), v);
        }
    }
    out
}

/// A property value, `None` when missing or repeated (`props.get(key)`).
pub fn prop<'a>(props: &'a IndexMap<String, Option<String>>, key: &str) -> Option<&'a str> {
    props.get(key).and_then(|v| v.as_deref())
}

/// Python's `isinstance(doc, dict) and doc.get("error") in model.REASONS`.
pub fn worker_error(doc: &Value) -> Option<&'static str> {
    let e = doc.as_object()?.get("error")?.as_str()?;
    model::REASONS.iter().find(|r| **r == e).copied()
}

/// The `REASONS` entry equal to `reason`.
pub fn reason_of(reason: &str) -> Option<&'static str> {
    model::REASONS.iter().find(|r| **r == reason).copied()
}

/// Python `collections.Counter` of hashable texts.
pub fn counter<I: IntoIterator<Item = String>>(
    items: I,
) -> std::collections::HashMap<String, usize> {
    let mut out = std::collections::HashMap::new();
    for k in items {
        let n: &mut usize = out.entry(k).or_default();
        *n = n.saturating_add(1);
    }
    out
}

/// What a collector reads from its host, so that tests can replace it (the Python tests patch `sys.platform`,
/// `time.time`, `time.monotonic` and the module's `_work`).
pub trait Env {
    /// Python `sys.platform` (`linux`, `darwin`, ...).
    fn platform(&self) -> &str;
    /// `time.time()`.
    fn time(&mut self) -> f64;
    /// `time.monotonic()`.
    fn monotonic(&mut self) -> f64;
    /// `_work(mode, payload, timeout)`: one bounded worker or command; `(doc, None)` or `(None, reason)`.
    fn work(
        &mut self,
        mode: &str,
        payload: Option<&Value>,
        timeout: f64,
    ) -> (Option<Value>, Option<&'static str>);
}

/// Python `sys.platform` of this build.
pub fn host_platform() -> &'static str {
    if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    }
}

/// `time.time()`.
pub fn wall_time() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// `time.monotonic()` (seconds since the first call in this process; only differences are used).
pub fn monotonic() -> f64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// `time.monotonic_ns()`: `mm_sys::monotonic_raw_ns`, Python's clock (macOS `CLOCK_UPTIME_RAW`, which stops while
/// the Mac sleeps; elsewhere `CLOCK_MONOTONIC`), so that samples of two worker processes compare. `Err` (an
/// `OSError`, reason `read_failed`) when the clock cannot be read: never a made-up time.
pub fn monotonic_ns() -> Res<u64> {
    mm_sys::monotonic_raw_ns()
        .ok_or_else(|| Fail::Os(std::io::Error::other("monotonic clock unavailable")))
}

/// The hidden verb under which the `mm` binary runs a collector worker: `mm __storage-worker <module> <args>`.
/// The binary routes it to `linux::worker_main`, `darwin::worker_main` or `io_collect::worker_main`.
pub const WORKER_VERB: &str = "__storage-worker";

/// The worker argv prefix of this process: `[current_exe, WORKER_VERB, module]` (Python: `[sys.executable, "-I",
/// module file]`).
pub fn worker_argv(module: &str) -> Res<Vec<String>> {
    let exe = std::env::current_exe().map_err(Fail::Os)?;
    // mm_read::run_bounded takes text arguments: an executable path that is not UTF-8 cannot start a worker.
    let exe = exe
        .into_os_string()
        .into_string()
        .map_err(|_| Fail::Invalid("worker path is not text"))?;
    Ok(vec![exe, WORKER_VERB.into(), module.into()])
}

/// Run one worker: `argv + [mode] + [json.dumps(payload, ensure_ascii=True)]`, bounded.
pub fn run_worker(
    argv: &[String],
    mode: &str,
    payload: Option<&Value>,
    timeout: f64,
    max_bytes: usize,
) -> crate::run::Bounded {
    let mut full: Vec<String> = argv.to_vec();
    full.push(mode.into());
    if let Some(p) = payload {
        full.push(mm_base::pyjson::dumps_default(p));
    }
    crate::run::run_bounded(&full, timeout, max_bytes)
}

/// `v[key]` of a decoded dict: `Err` where Python raises `TypeError` (not a dict) or `KeyError`.
pub fn get<'a>(v: &'a Value, key: &str) -> Res<&'a Value> {
    v.as_object()
        .and_then(|m| m.get(key))
        .ok_or(Fail::Invalid("missing key"))
}

/// A hashable text for a JSON value (dict keys and tuples of values in the Python).
pub fn hash_key(v: &Value) -> String {
    mm_base::pyjson::dumps_sorted(v)
}

/// Python `a or b` for a reason: `a` when truthy, else `b`.
pub fn or_value(a: Value, b: impl FnOnce() -> Value) -> Value {
    if mm_base::py::truthy(&a) { a } else { b() }
}

/// `mmtext.mask(value) == value`.
pub fn unmasked(value: &str) -> bool {
    mm_base::text::mask(value) == value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_json_is_strict() {
        for raw in [
            &b"not-json"[..],
            b"{\"x\":NaN}",
            b"{\"x\":1,\"x\":2}",
            b"[[[[[[[[[0]]]]]]]]]",
            b"\xff",
        ] {
            assert!(strict_json(raw).is_err(), "{raw:?}");
        }
        assert_eq!(
            strict_json(b"[[[[[[[[0]]]]]]]]").unwrap(),
            json!([[[[[[[[0]]]]]]]])
        );
        let deep = format!("{}0{}", "[".repeat(20), "]".repeat(20));
        assert!(strict_json(deep.as_bytes()).is_err());
        let text = |raw: &[u8]| strict_json(raw).unwrap_err().to_string();
        assert_eq!(text(b"{\"x\":1,\"x\":2}"), "duplicate key");
        assert_eq!(text(b"[NaN]"), "nonfinite JSON");
        assert_eq!(strict_json(b"\xef\xbb\xbf[1]").unwrap(), json!([1]));
        assert!(strict_text("\u{feff}[1]").is_err()); // a str with a BOM: Python's JSONDecodeError
        let big = strict_json(b"[123456789012345678901234567890]").unwrap();
        assert_eq!(worker_line(&big), "[123456789012345678901234567890]");
        assert_eq!(
            strict_json(b" {\"a\": [1, 2.5, null, true]} ").unwrap(),
            json!({"a": [1, 2.5, null, true]})
        );
    }

    #[test]
    fn automounts_cover_their_children() {
        let tree = automount_tree([("autofs", "/auto"), ("nfs4", "/auto/remote"), ("ext4", "/")]);
        assert!(under_automount(&tree, "/auto"));
        assert!(under_automount(&tree, "/auto/remote"));
        assert!(!under_automount(&tree, "/"));
        assert!(!under_automount(&tree, "/autox"));
        let root = automount_tree([("autofs", "/")]);
        assert!(under_automount(&root, "/"));
        assert!(under_automount(&root, "/a/b"));
    }

    #[test]
    fn properties_drop_repeats_and_bad_text() {
        let p = properties(Some("E:A=1\nE:B=2\nE:A=3\nE:C=\nX:D=4\nE:E=a|b\nE:F"), "E:");
        assert_eq!(prop(&p, "A"), None);
        assert!(p.contains_key("A"));
        assert_eq!(prop(&p, "B"), Some("2"));
        assert!(
            !p.contains_key("C")
                && !p.contains_key("D")
                && !p.contains_key("E")
                && !p.contains_key("F")
        );
    }

    #[test]
    fn metadata_reads_refuse_symlinks_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("mm-c6-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("large"), "12345").unwrap();
        assert!(matches!(
            read_bounded(&dir.join("large"), 4),
            Err(Fail::Cut(_))
        ));
        assert_eq!(read_bounded(&dir.join("large"), 5).unwrap(), "12345");
        let _ = std::fs::remove_file(dir.join("link"));
        std::os::unix::fs::symlink(dir.join("large"), dir.join("link")).unwrap();
        assert!(matches!(
            read_bounded(&dir.join("link"), 16384),
            Err(Fail::Os(_))
        ));
        assert_eq!(optional(&dir.join("missing"), 16), None);
        std::fs::remove_file(dir.join("link")).unwrap();
        std::fs::remove_file(dir.join("large")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
