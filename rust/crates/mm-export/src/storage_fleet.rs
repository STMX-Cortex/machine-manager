// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_fleet.py`: fleet storage snapshots: the local `storage.json`, the peer caches under
//! `fleet-storage/`, and their bounded readers (STORAGE.md, Fleet storage export).
//!
//! Only `mm storage record` writes the local snapshot and only `mm collect` fetches peers; serve/export read files
//! only. A failed or invalid read never revives an earlier good snapshot; stale snapshots are returned as not fresh.
//! [`worker_main`] is the peer fetch worker: HTTP read, parse and full validation in one process under the
//! collector's wall timeout, printing only the canonical snapshot.

use std::collections::VecDeque;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mm_base::{MmError, pyjson, text};
use mm_storage::num::Num;
use rustix::fs::{CWD, FileType, Mode, OFlags};
use serde_json::{Map, Value, json};

use crate::fleet::{self, FleetError, MachineConfig};
use crate::json;
use crate::prometheus::{StorageEntry, as_f64, num};

/// One serialized snapshot (ASCII JSON plus newline: the file and the HTTP body).
pub const SNAPSHOT_BYTES: usize = 8 << 20;
/// One peer cache file: a snapshot plus its small envelope.
pub const CACHE_BYTES: usize = SNAPSHOT_BYTES + 4096;
/// The local snapshot's age limit; peers use storage_stale_after_s (default 300).
pub const STORAGE_FRESH_S: f64 = 300.0;
/// The local snapshot file in the data folder.
pub const FILE: &str = "storage.json";
/// The peer cache folder in the data folder.
pub const PEER_DIR: &str = "fleet-storage";
/// The error text of a failed peer.
pub const PEER_ERROR: &str = "storage unavailable or invalid";
/// The keys of a snapshot.
pub const KEYS: [&str; 6] = [
    "kind",
    "schema_version",
    "machine_id",
    "time",
    "capacity",
    "io",
];
/// The keys of a peer cache file.
pub const PEER_KEYS: [&str; 7] = [
    "kind",
    "schema_version",
    "machine_id",
    "id",
    "collected_at",
    "snapshot",
    "error",
];
/// The attempt marker (data folder, outside PEER_DIR): the start time of the latest storage collection.
pub const ATTEMPT: &str = "fleet-storage-attempt.json";
/// The keys of the attempt marker.
pub const ATTEMPT_KEYS: [&str; 4] = ["kind", "schema_version", "machine_id", "time"];
/// Total file bytes of reused checked documents; the oldest entries leave first.
pub const CHECK_CACHE_BYTES: u64 = 64 << 20;
/// The most reused checked documents.
pub const CHECK_CACHE_ENTRIES: usize = 64;
/// Soft: no new peer check starts after it; a check already running finishes.
pub const READ_DEADLINE_S: f64 = 2.0;

/// The monotonic clock of the snapshot reader, in seconds (`time.monotonic`).
pub type Clock = std::sync::Arc<dyn Fn() -> f64 + Send + Sync>;

/// Test seams: the module values the Python tests patch (`SNAPSHOT_BYTES`, `READ_DEADLINE_S`, `time.monotonic`),
/// passed as an argument so that tests running in parallel never share them. [`Knobs::default`] is the crate's
/// constants and the real clock; [`build`], [`collect`] and [`exported_snapshots`] use it.
#[doc(hidden)]
#[derive(Clone)]
pub struct Knobs {
    /// `SNAPSHOT_BYTES` of [`build_with`], [`collect_with`] (the fetched body) and the local snapshot read of
    /// [`exported_snapshots_with`]. CACHE_BYTES stays fixed (Python computes it once, at import).
    pub snapshot_bytes: usize,
    /// `READ_DEADLINE_S` of [`exported_snapshots_with`].
    pub read_deadline_s: f64,
    /// `time.monotonic` of [`exported_snapshots_with`]; None is the real clock.
    pub monotonic: Option<Clock>,
}

impl Default for Knobs {
    fn default() -> Knobs {
        Knobs {
            snapshot_bytes: SNAPSHOT_BYTES,
            read_deadline_s: READ_DEADLINE_S,
            monotonic: None,
        }
    }
}

impl std::fmt::Debug for Knobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Knobs")
            .field("snapshot_bytes", &self.snapshot_bytes)
            .field("read_deadline_s", &self.read_deadline_s)
            .field("monotonic", &self.monotonic.is_some())
            .finish()
    }
}

fn number(v: Option<&Value>) -> Option<Num> {
    num(v)
}

/// `float(v)` of a `_number(v)` (an int of any size within the float range included).
fn float(v: Option<&Value>) -> Option<f64> {
    v.and_then(crate::json::float_of)
}

fn keys_are(m: &Map<String, Value>, keys: &[&str]) -> bool {
    m.len() == keys.len() && keys.iter().all(|k| m.contains_key(*k))
}

fn is_version_1(v: Option<&Value>) -> bool {
    matches!(v.and_then(crate::json::number), Some(Num::Int(1)))
}

/// `dumps(doc)`: compact, sorted, ASCII, one trailing newline (the local file and the HTTP body).
pub fn dumps(doc: &Value) -> String {
    let opts = pyjson::DumpOpts {
        sort_keys: true,
        ..pyjson::DumpOpts::compact()
    };
    let mut out = pyjson::dumps(doc, &opts);
    out.push('\n');
    out
}

/// `valid(doc)`: envelope, exact keys, both sub-records by their own validators, one machine_id, time = the
/// smaller sub-record time. Structure only, not freshness.
pub fn valid(doc: &Value) -> bool {
    let Value::Object(m) = doc else { return false };
    if !keys_are(m, &KEYS)
        || m.get("kind").and_then(Value::as_str) != Some("storage_snapshot")
        || !is_version_1(m.get("schema_version"))
    {
        return false;
    }
    let (Some(capacity), Some(io)) = (m.get("capacity"), m.get("io")) else {
        return false;
    };
    if !mm_storage::model::valid(capacity) || !mm_storage::io::valid(io) {
        return false;
    }
    let Some(ident) = m.get("machine_id").and_then(Value::as_str) else {
        return false;
    };
    if capacity.get("machine_id").and_then(Value::as_str) != Some(ident)
        || io.get("machine_id").and_then(Value::as_str) != Some(ident)
    {
        return false;
    }
    let (Some(t), Some(ct), Some(it)) = (
        number(m.get("time")),
        number(capacity.get("time")),
        number(io.get("time")),
    ) else {
        return false;
    };
    let low = if matches!(it.cmp_exact(ct), Some(std::cmp::Ordering::Less)) {
        it
    } else {
        ct
    };
    matches!(t.cmp_exact(low), Some(std::cmp::Ordering::Equal))
}

/// `fresh(doc, now, limit)`: `-FUTURE_SKEW_S <= now - time < limit`.
pub fn fresh(doc: &Value, now: f64, limit: f64) -> bool {
    float(doc.get("time")).is_some_and(|t| {
        let age = now - t;
        -fleet::FUTURE_SKEW_S <= age && age < limit
    })
}

/// `read(path, limit, dir_fd)`: strict bounded JSON from a regular file (no links, FIFOs, repeated keys,
/// nonfinite numbers or depth > 32); `path` is relative to `dir` when given.
pub fn read(path: &Path, limit: usize, dir: Option<&OwnedFd>) -> Option<Value> {
    let raw = json::read_regular(path, limit, dir).ok()??;
    fleet::strict_json(&raw, limit).ok()
}

/// What identifies one checked document in the per-process cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckKey {
    Local { path: String, ident: String },
    Peer { central: String, id: String },
}

type FileIdent = (u64, u64, i64, i64, i64, i64, i64);

#[derive(Debug)]
struct Checked {
    entries: VecDeque<(CheckKey, FileIdent, u64, Option<Value>)>,
}

static CHECKED: Mutex<Checked> = Mutex::new(Checked {
    entries: VecDeque::new(),
});
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn with_checked<R>(f: impl FnOnce(&mut Checked) -> R) -> R {
    match CHECKED.lock() {
        Ok(mut guard) => f(&mut guard),
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

impl Checked {
    fn pop(&mut self, key: &CheckKey) {
        self.entries.retain(|(k, ..)| k != key);
    }

    fn get(&self, key: &CheckKey, ident: &FileIdent) -> Option<Option<Value>> {
        self.entries
            .iter()
            .find(|(k, i, ..)| k == key && i == ident)
            .map(|(.., doc)| doc.clone())
    }

    fn remember(&mut self, key: CheckKey, ident: FileIdent, size: u64, doc: Option<Value>) {
        self.pop(&key);
        if size > CHECK_CACHE_BYTES {
            return;
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= CHECK_CACHE_ENTRIES
                || self
                    .entries
                    .iter()
                    .map(|e| e.2)
                    .sum::<u64>()
                    .saturating_add(size)
                    > CHECK_CACHE_BYTES)
        {
            self.entries.pop_front();
        }
        self.entries.push_back((key, ident, size, doc));
    }
}

/// Forget every checked document and start the next peer scan at the first peer (tests).
pub fn reset_cache() {
    with_checked(|c| c.entries.clear());
    NEXT.store(0, Ordering::SeqCst);
}

/// `_read_checked(key, path, limit, check, dir_fd)`: [`read`] plus an expensive check, reused while the file
/// identity (device, inode, size, times) is unchanged. Nothing is remembered after an I/O failure.
fn read_checked(
    key: CheckKey,
    path: &Path,
    limit: usize,
    check: &dyn Fn(&Value) -> bool,
    dir: Option<&OwnedFd>,
) -> Option<Value> {
    use std::io::Read;
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let opened = match dir {
        Some(d) => rustix::fs::openat(d.as_fd(), path, flags, Mode::empty()),
        None => rustix::fs::openat(CWD, path, flags, Mode::empty()),
    };
    let Ok(fd) = opened else {
        with_checked(|c| c.pop(&key));
        return None;
    };
    let Ok(st) = rustix::fs::fstat(&fd) else {
        with_checked(|c| c.pop(&key));
        return None;
    };
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        with_checked(|c| c.pop(&key));
        return None;
    }
    let size = u64::try_from(st.st_size).unwrap_or(0);
    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
    let ident: FileIdent = (
        st.st_dev as u64,
        st.st_ino as u64,
        st.st_size as i64,
        st.st_mtime as i64,
        st.st_mtime_nsec as i64,
        st.st_ctime as i64,
        st.st_ctime_nsec as i64,
    );
    if let Some(hit) = with_checked(|c| c.get(&key, &ident)) {
        return hit;
    }
    let mut raw = Vec::new();
    let mut file = std::fs::File::from(fd);
    if Read::by_ref(&mut file)
        .take(u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut raw)
        .is_err()
    {
        with_checked(|c| c.pop(&key));
        return None;
    }
    let doc = fleet::strict_json(&raw, limit).ok().filter(|d| check(d));
    with_checked(|c| c.remember(key, ident, size, doc.clone()));
    doc
}

fn capacity_unknown(rec: &Value, reason: &str) -> Value {
    json!({"schema_version": 1, "machine_id": rec.get("machine_id").cloned().unwrap_or(Value::Null),
        "time": rec.get("time").cloned().unwrap_or(Value::Null), "state": "UNKNOWN", "reason": reason,
        "devices": [], "filesystems": []})
}

fn io_unknown(rec: &Value, reason: &str) -> Value {
    let ident = rec.get("machine_id").and_then(Value::as_str).unwrap_or("");
    let time = rec
        .get("time")
        .and_then(crate::json::number)
        .unwrap_or(Num::Int(0));
    let interval = rec
        .get("requested_interval_s")
        .and_then(crate::json::number)
        .unwrap_or(Num::Int(0));
    // A valid record has finite numbers; a non-finite one has no JSON value, and build() refuses the null.
    mm_storage::io::try_envelope(ident, time, interval, Some(reason)).unwrap_or(Value::Null)
}

/// Python `ValueError` of [`build`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildError(pub &'static str);

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for BuildError {}

/// `build(machine_id, capacity, io)`: the snapshot from one capacity and one I/O observation. Text is
/// masked/cleaned like `mm storage`; a sub-record that masking would make invalid becomes UNKNOWN/invalid_data.
/// Over SNAPSHOT_BYTES, the largest sub-record (then the other) becomes UNKNOWN/truncated.
pub fn build(machine_id: &str, capacity: &Value, io: &Value) -> Result<Value, BuildError> {
    build_with(machine_id, capacity, io, &Knobs::default())
}

/// [`build`] with the test seams ([`Knobs::snapshot_bytes`]).
#[doc(hidden)]
pub fn build_with(
    machine_id: &str,
    capacity: &Value,
    io: &Value,
    knobs: &Knobs,
) -> Result<Value, BuildError> {
    let limit = knobs.snapshot_bytes;
    let same = |r: &Value| r.get("machine_id").and_then(Value::as_str) == Some(machine_id);
    if !mm_storage::model::valid(capacity)
        || !mm_storage::io::valid(io)
        || !same(capacity)
        || !same(io)
    {
        return Err(BuildError("invalid storage observation"));
    }
    let masked = |rec: &Value, check: fn(&Value) -> bool, unknown: fn(&Value, &str) -> Value| {
        let m = text::clean_obj(&text::mask_obj(rec));
        if check(&m) && same(&m) {
            m
        } else {
            unknown(rec, "invalid_data")
        }
    };
    let mut cap = masked(capacity, mm_storage::model::valid, capacity_unknown);
    let mut iop = masked(io, mm_storage::io::valid, io_unknown);
    let snapshot = |cap: &Value, iop: &Value| -> Value {
        let ct = cap.get("time").and_then(crate::json::number);
        let it = iop.get("time").and_then(crate::json::number);
        let time = match (ct, it) {
            (Some(c), Some(i)) if matches!(i.cmp_exact(c), Some(std::cmp::Ordering::Less)) => {
                crate::json::number_value(i)
            }
            (Some(c), _) => crate::json::number_value(c),
            _ => Value::Null,
        };
        json!({"kind": "storage_snapshot", "schema_version": 1, "machine_id": machine_id, "time": time,
            "capacity": cap, "io": iop})
    };
    let mut doc = snapshot(&cap, &iop);
    let io_first = dumps(&iop).len() > dumps(&cap).len();
    let order = if io_first {
        ["io", "capacity"]
    } else {
        ["capacity", "io"]
    };
    for key in order {
        if dumps(&doc).len() <= limit {
            break;
        }
        if key == "capacity" {
            cap = capacity_unknown(&cap, "truncated");
        } else {
            iop = io_unknown(&iop, "truncated");
        }
        doc = snapshot(&cap, &iop);
    }
    if dumps(&doc).len() > limit || !valid(&doc) {
        return Err(BuildError("invalid storage snapshot"));
    }
    Ok(doc)
}

/// `complete(doc)`: both inventories OK, every capacity and every rate known (the exit-0 condition of
/// `mm storage record`).
pub fn complete(doc: &Value) -> bool {
    let state = |k: &str| {
        doc.get(k)
            .and_then(|r| r.get("state"))
            .and_then(Value::as_str)
    };
    let all_null = |k: &str, list: &str, field: &str| match doc.get(k).and_then(|r| r.get(list)) {
        Some(Value::Array(a)) => a.iter().all(|x| x.get(field).is_some_and(Value::is_null)),
        _ => false,
    };
    state("capacity") == Some("OK")
        && state("io") == Some("OK")
        && all_null("capacity", "filesystems", "capacity_reason")
        && all_null("io", "devices", "rate_reason")
}

/// `write_local(doc)`: data/storage.json, atomically, mode 0600.
pub fn write_local(data: &Path, doc: &Value) -> std::io::Result<()> {
    mm_base::fs::write_atomic_mode(&data.join(FILE), &dumps(doc), 0o600)
}

/// `local(profile, now)`: the local snapshot when valid, of this machine and fresh (for /storage.json).
pub fn local(profile: &Map<String, Value>, data: &Path, now: f64) -> Option<Value> {
    let doc = read(&data.join(FILE), SNAPSHOT_BYTES, None)?;
    let ident = mm_base::profile::machine_id(Some(profile));
    let ok = valid(&doc)
        && doc.get("machine_id").and_then(Value::as_str) == Some(ident.as_str())
        && fresh(&doc, now, STORAGE_FRESH_S);
    ok.then_some(doc)
}

/// `_clean_text(node)`: true when no string (or key) would change under masking/cleaning.
pub fn clean_text(node: &Value) -> bool {
    let ok = |s: &str| text::clean(&text::mask_keep_quotes(s), "") == s;
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        match node {
            Value::Object(m) => {
                if !m.keys().all(|k| ok(k)) {
                    return false;
                }
                stack.extend(m.values());
            }
            Value::Array(a) => stack.extend(a.iter()),
            Value::String(s) if !ok(s) => return false,
            _ => {}
        }
    }
    true
}

/// `peer_snapshot(doc, cfg, now)`: a peer snapshot accepted for the cache: valid, of peer `id`, source time not in
/// the future and younger than `stale_after_s`, and no text that masking would change (rejected, never rewritten).
pub fn peer_snapshot(doc: &Value, id: &str, stale_after_s: f64, now: f64) -> Option<Value> {
    if !valid(doc) || doc.get("machine_id").and_then(Value::as_str) != Some(id) {
        return None;
    }
    let t = as_f64(number(doc.get("time"))?);
    if t > now + fleet::FUTURE_SKEW_S || now - t >= stale_after_s {
        return None;
    }
    clean_text(doc).then(|| doc.clone())
}

/// `worker_output(raw, cfg, now)`: worker side: raw HTTP body to the canonical [`dumps`] bytes of the validated
/// snapshot.
pub fn worker_output(
    raw: &[u8],
    id: &str,
    stale_after_s: f64,
    now: f64,
) -> Result<Vec<u8>, FleetError> {
    let doc = fleet::strict_json(raw, SNAPSHOT_BYTES)?;
    let snapshot = peer_snapshot(&doc, id, stale_after_s, now)
        .ok_or_else(|| FleetError::new("storage snapshot invalid"))?;
    let out = dumps(&snapshot).into_bytes();
    if out.len() > SNAPSHOT_BYTES {
        return Err(FleetError::new("storage snapshot invalid"));
    }
    Ok(out)
}

/// `fetch(cfg)`: fetch, parse and validate in the worker `worker_argv`, under the wall timeout timeout_s.
pub fn fetch(cfg: &MachineConfig, worker_argv: &[String]) -> Result<Vec<u8>, FleetError> {
    let storage_url = cfg
        .storage_url
        .as_deref()
        .ok_or_else(|| FleetError::new("no storage URL"))?;
    let request = json!({"url": storage_url, "timeout": crate::json::number_value(cfg.timeout_s), "id": cfg.id,
        "stale_after_s": crate::json::number_value(cfg.storage_stale_after_s)});
    fleet::worker(worker_argv, &request, as_f64(cfg.timeout_s), SNAPSHOT_BYTES)
}

/// `worker_main(request_bytes)` (`mmstorage_fleet.py --fetch`): HTTP read, then the clock (a slow request never
/// makes a current snapshot look future), then [`worker_output`]. Any error means exit status 1, no output.
pub fn worker_main(request: &[u8]) -> Result<Vec<u8>, FleetError> {
    let request = request
        .get(..fleet::MAX_URL.saturating_mul(2))
        .unwrap_or(request);
    let bad = || FleetError::new("invalid request");
    let text = json::bytes_text(request).ok_or_else(bad)?;
    let args = pyjson::loads(&text).map_err(|_| bad())?;
    let id = args.get("id").and_then(Value::as_str).ok_or_else(bad)?;
    let stale = args
        .get("stale_after_s")
        .and_then(Value::as_f64)
        .ok_or_else(bad)?;
    let target = args.get("url").and_then(Value::as_str).ok_or_else(bad)?;
    let timeout = args
        .get("timeout")
        .and_then(Value::as_f64)
        .ok_or_else(bad)?;
    let raw = fleet::http_get(target, timeout, SNAPSHOT_BYTES)?;
    worker_output(&raw, id, stale, mm_base::time::now())
}

/// `_cache_dir(create)`: the open cache folder, never through a link or a non-folder; None when unavailable.
fn cache_dir(data: &Path, create: bool) -> Option<OwnedFd> {
    let path = data.join(PEER_DIR);
    if create {
        match rustix::fs::mkdir(&path, Mode::from_raw_mode(0o700)) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(_) => return None,
        }
    }
    rustix::fs::open(
        &path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()
}

/// `_write_at(dir_fd, name, text)`: an atomic write inside the open folder: new random temp (O_EXCL), mode 0600,
/// fsync, rename.
fn write_at(dir: &OwnedFd, name: &str, body: &str) -> std::io::Result<()> {
    let mut token = [0u8; 8];
    getrandom::fill(&mut token).map_err(|_| std::io::Error::other("no random bytes"))?;
    let hex: String = token.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = format!(".{name}.{hex}.tmp");
    let fd = rustix::fs::openat(
        dir.as_fd(),
        tmp.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?;
    let result = (|| -> std::io::Result<()> {
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o600))?;
        let mut file = std::fs::File::from(fd);
        file.write_all(body.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        rustix::fs::renameat(dir.as_fd(), tmp.as_str(), dir.as_fd(), name)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = rustix::fs::unlinkat(dir.as_fd(), tmp.as_str(), rustix::fs::AtFlags::empty());
    }
    result
}

/// `collect(profile, now, fetcher)`: after fleet.json, fetch /storage.json for peers with storage_url and write one
/// cache file each; `[(peer id, ok)]` in profile order. The attempt marker comes first: entries older than it are
/// never fresh. Without the marker or a real cache folder nothing is fetched and every storage peer fails.
pub fn collect(
    profile: &Map<String, Value>,
    data: &Path,
    now: Option<f64>,
    fetcher: &fleet::Fetcher<'_>,
) -> Result<Vec<(String, bool)>, MmError> {
    collect_with(profile, data, now, fetcher, &Knobs::default())
}

/// [`collect`] with the test seams ([`Knobs::snapshot_bytes`] bounds each fetched body).
#[doc(hidden)]
pub fn collect_with(
    profile: &Map<String, Value>,
    data: &Path,
    now: Option<f64>,
    fetcher: &fleet::Fetcher<'_>,
    knobs: &Knobs,
) -> Result<Vec<(String, bool)>, MmError> {
    let cfgs: Vec<MachineConfig> = fleet::configs(profile)?
        .into_iter()
        .filter(|c| c.storage_url.is_some())
        .collect();
    if cfgs.is_empty() {
        return Ok(Vec::new());
    }
    let clock = || now.unwrap_or_else(mm_base::time::now);
    let central = mm_base::profile::machine_id(Some(profile));
    let all_failed = || {
        cfgs.iter()
            .map(|c| (c.id.clone(), false))
            .collect::<Vec<_>>()
    };
    // Remove the old marker first (needs no free space): if the new one cannot be written, no earlier cache entry
    // stays fresh. Any unlink failure other than a missing file also stops the collection.
    match std::fs::remove_file(data.join(ATTEMPT)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Ok(all_failed()),
    }
    let marker = json!({"kind": "fleet_storage_attempt", "schema_version": 1, "machine_id": central,
        "time": clock()});
    if mm_base::fs::write_atomic_mode(&data.join(ATTEMPT), &pyjson::dumps_sorted(&marker), 0o600)
        .is_err()
    {
        return Ok(all_failed());
    }
    let Some(dir) = cache_dir(data, true) else {
        return Ok(all_failed());
    };
    let compact = pyjson::DumpOpts {
        ensure_ascii: false,
        sort_keys: true,
        ..pyjson::DumpOpts::compact()
    };
    let one = |cfg: &MachineConfig| -> (String, bool) {
        let name = format!("{}.json", cfg.id);
        let stale = as_f64(cfg.storage_stale_after_s);
        let snapshot = fetcher(cfg)
            .and_then(|raw| fleet::strict_json(&raw, knobs.snapshot_bytes))
            .ok()
            .and_then(|doc| peer_snapshot(&doc, &cfg.id, stale, clock()));
        let mut rec = Map::new();
        rec.insert("kind".into(), Value::from("fleet_storage"));
        rec.insert("schema_version".into(), Value::from(1));
        rec.insert("machine_id".into(), Value::from(central.as_str()));
        rec.insert("id".into(), Value::from(cfg.id.as_str()));
        rec.insert("collected_at".into(), json!(clock()));
        let error = if snapshot.as_ref().is_some_and(mm_base::py::truthy) {
            Value::Null
        } else {
            Value::from(PEER_ERROR)
        };
        rec.insert("snapshot".into(), snapshot.unwrap_or(Value::Null));
        rec.insert("error".into(), error);
        let mut body = pyjson::dumps(&Value::Object(rec.clone()), &compact);
        if body.len() > CACHE_BYTES {
            rec.insert("snapshot".into(), Value::Null);
            rec.insert("error".into(), Value::from(PEER_ERROR));
            body = pyjson::dumps(&Value::Object(rec.clone()), &compact);
        }
        if write_at(&dir, &name, &body).is_err() {
            // the attempt marker already keeps an older entry from being fresh
            let _ = rustix::fs::unlinkat(dir.as_fd(), name.as_str(), rustix::fs::AtFlags::empty());
            return (cfg.id.clone(), false);
        }
        (
            cfg.id.clone(),
            rec.get("snapshot").is_some_and(|s| !s.is_null()),
        )
    };
    Ok(fleet::pool_map(&cfgs, &one))
}

fn attempt_time(data: &Path, central: &str) -> Option<f64> {
    let doc = read(&data.join(ATTEMPT), 4096, None)?;
    let m = doc.as_object()?;
    let ok = keys_are(m, &ATTEMPT_KEYS)
        && m.get("kind").and_then(Value::as_str) == Some("fleet_storage_attempt")
        && is_version_1(m.get("schema_version"))
        && m.get("machine_id").and_then(Value::as_str) == Some(central);
    if !ok {
        return None;
    }
    float(m.get("time"))
}

fn peer_ok(doc: &Value, cfg: &MachineConfig, central: &str) -> bool {
    let Value::Object(m) = doc else { return false };
    let ok = keys_are(m, &PEER_KEYS)
        && m.get("kind").and_then(Value::as_str) == Some("fleet_storage")
        && is_version_1(m.get("schema_version"))
        && m.get("machine_id").and_then(Value::as_str) == Some(central)
        && m.get("id").and_then(Value::as_str) == Some(cfg.id.as_str())
        && float(m.get("collected_at")).is_some();
    if !ok {
        return false;
    }
    let snapshot = m.get("snapshot").unwrap_or(&Value::Null);
    if snapshot.is_null() || !m.get("error").is_some_and(Value::is_null) {
        return false; // error is null exactly when a snapshot is present
    }
    valid(snapshot)
        && snapshot.get("machine_id").and_then(Value::as_str) == Some(cfg.id.as_str())
        && clean_text(snapshot)
}

fn peer(
    cfg: &MachineConfig,
    central: &str,
    now: f64,
    dir: &OwnedFd,
    attempt: f64,
) -> (Option<Value>, bool) {
    let key = CheckKey::Peer {
        central: central.to_string(),
        id: cfg.id.clone(),
    };
    let name = format!("{}.json", cfg.id);
    let check = |d: &Value| peer_ok(d, cfg, central);
    let Some(doc) = read_checked(key, Path::new(&name), CACHE_BYTES, &check, Some(dir)) else {
        return (None, false);
    };
    let snapshot = doc.get("snapshot").cloned().unwrap_or(Value::Null);
    let limit = as_f64(cfg.storage_stale_after_s);
    let collected = float(doc.get("collected_at")).unwrap_or(f64::NAN);
    let is_fresh = collected >= attempt
        && -fleet::FUTURE_SKEW_S <= now - collected
        && now - collected < limit
        && fresh(&snapshot, now, limit);
    (Some(snapshot), is_fresh)
}

/// `exported_snapshots(profile, now)`: the exporter's storage entries, files only. The local machine comes first,
/// only when storage.json exists; then each peer with storage_url, in profile order. Peers need a valid attempt
/// marker and a real cache folder. Checked documents are reused while their file identity is unchanged; no peer
/// check starts after READ_DEADLINE_S, and the next call starts with the first peer not reached.
pub fn exported_snapshots(
    profile: &Map<String, Value>,
    data: &Path,
    now: f64,
) -> Result<Vec<StorageEntry>, MmError> {
    exported_snapshots_with(profile, data, now, &Knobs::default())
}

/// [`exported_snapshots`] with the test seams ([`Knobs::snapshot_bytes`] for the local read, the read deadline
/// and the monotonic clock). The clock is read as Python reads it: once at the start, then before each peer check
/// while the cache folder is open.
#[doc(hidden)]
pub fn exported_snapshots_with(
    profile: &Map<String, Value>,
    data: &Path,
    now: f64,
    knobs: &Knobs,
) -> Result<Vec<StorageEntry>, MmError> {
    let ident = mm_base::profile::machine_id(Some(profile));
    let base = Instant::now();
    let monotonic = || match &knobs.monotonic {
        Some(clock) => clock(),
        None => base.elapsed().as_secs_f64(),
    };
    let started = monotonic();
    let mut out = Vec::new();
    let path = data.join(FILE);
    if std::fs::symlink_metadata(&path).is_ok() {
        let key = CheckKey::Local {
            path: path.to_string_lossy().into_owned(),
            ident: ident.clone(),
        };
        let check = |d: &Value| {
            valid(d) && d.get("machine_id").and_then(Value::as_str) == Some(ident.as_str())
        };
        let doc = read_checked(key, &path, knobs.snapshot_bytes, &check, None);
        let fresh_now = doc.as_ref().is_some_and(|d| fresh(d, now, STORAGE_FRESH_S));
        out.push(StorageEntry {
            machine_id: ident.clone(),
            snapshot: doc,
            fresh: fresh_now,
        });
    }
    let cfgs: Vec<MachineConfig> = fleet::configs(profile)?
        .into_iter()
        .filter(|c| c.storage_url.is_some())
        .collect();
    if cfgs.is_empty() {
        return Ok(out);
    }
    let attempt = attempt_time(data, &ident);
    let dir = attempt.and_then(|_| cache_dir(data, false));
    let n = cfgs.len();
    let start = NEXT.load(Ordering::SeqCst).checked_rem(n).unwrap_or(0);
    let mut results: Vec<Option<(Option<Value>, bool)>> = vec![None; n];
    let mut finished = true;
    for k in 0..n {
        // A scrape never starts storage work after the deadline: peers not reached are unknown this time, and the
        // next scrape starts with the first of them.
        let i = start.saturating_add(k).checked_rem(n).unwrap_or(0);
        if dir.is_some() && monotonic() - started > knobs.read_deadline_s {
            NEXT.store(i, Ordering::SeqCst);
            finished = false;
            break;
        }
        let r = match (&dir, attempt) {
            (Some(d), Some(a)) => cfgs.get(i).map(|cfg| peer(cfg, &ident, now, d, a)),
            _ => Some((None, false)),
        };
        if let Some(slot) = results.get_mut(i) {
            *slot = r;
        }
    }
    if finished {
        NEXT.store(0, Ordering::SeqCst);
    }
    for (cfg, r) in cfgs.iter().zip(results) {
        let (snapshot, fresh) = r.unwrap_or((None, false));
        out.push(StorageEntry {
            machine_id: cfg.id.clone(),
            snapshot,
            fresh,
        });
    }
    Ok(out)
}
