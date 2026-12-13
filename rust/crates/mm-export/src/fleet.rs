// SPDX-License-Identifier: Apache-2.0
//! `core/mmfleet.py`: read-only fleet collection. Only `mm collect` performs network work; consumers read
//! fleet.json.
//!
//! Every peer keeps its own supervisor and safety decisions. URLs and response errors never choose commands:
//! placement prints only start_argv from the owner's local profile. Failed reads replace the peer with UNKNOWN.

use std::fmt;
use std::path::Path;

use mm_base::{MmError, Settings, py, pyjson, text};
use mm_storage::num::Num;
use serde_json::{Map, Value, json};

use crate::prometheus::{as_f64, num};
use crate::{http, json, schema, url};

/// The largest status response.
pub const MAX_BYTES: usize = 1 << 20;
/// The largest per-request byte limit a caller may ask the fetch worker for (storage snapshots).
pub const FETCH_MAX: usize = 8 << 20;
/// The deepest nesting of a status.
pub const MAX_DEPTH: usize = 32;
/// The most peers a profile may list.
pub const MAX_PEERS: usize = 32;
/// The largest fleet.json.
pub const CACHE_BYTES: usize = MAX_PEERS * (MAX_BYTES + 4096);
/// The longest URL.
pub const MAX_URL: usize = 4096;
/// How far in the future a source time may be.
pub const FUTURE_SKEW_S: f64 = 5.0;
/// The placement request fields a start_argv placeholder may name.
pub const FIELDS: [&str; 8] = [
    "kind",
    "shards",
    "packages",
    "branch",
    "sha",
    "crate",
    "diff_base",
    "race",
];
/// The error text of a failed collection row.
pub const ROW_ERROR: &str = "status unavailable or invalid";

/// Python `FleetError` (a `ValueError`): the text never holds a URL or a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetError(pub String);

impl FleetError {
    pub fn new(text: &str) -> FleetError {
        FleetError(text.to_string())
    }
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FleetError {}

/// An error of `mm collect`: a profile error, or a failed write of fleet.json (Python lets the OSError rise).
#[derive(Debug)]
pub enum CollectError {
    Profile(MmError),
    Io(std::io::Error),
}

impl fmt::Display for CollectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CollectError::Profile(e) => e.fmt(f),
            CollectError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for CollectError {}

impl From<MmError> for CollectError {
    fn from(e: MmError) -> CollectError {
        CollectError::Profile(e)
    }
}

/// One validated `[[machines]]` entry, with the Python defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineConfig {
    pub id: String,
    pub status_url: String,
    pub storage_url: Option<String>,
    pub timeout_s: Num,
    pub stale_after_s: Num,
    pub storage_stale_after_s: Num,
    pub job_minutes: Num,
    /// kind -> the largest shard count (ints 1..1024), in profile order.
    pub kinds: Map<String, Value>,
    pub start_argv: Vec<String>,
    pub ssh_argv: Option<Vec<String>>,
}

impl MachineConfig {
    /// A config for [`validate_status`] alone (as `mmserve.public_status` builds one): id, URL and staleness.
    pub fn for_status(id: &str, status_url: &str, stale_after_s: Num) -> MachineConfig {
        MachineConfig {
            id: id.to_string(),
            status_url: status_url.to_string(),
            storage_url: None,
            timeout_s: Num::Int(5),
            stale_after_s,
            storage_stale_after_s: Num::Int(300),
            job_minutes: Num::Int(40),
            kinds: Map::new(),
            start_argv: Vec::new(),
            ssh_argv: None,
        }
    }
}

fn number(value: &Value) -> bool {
    crate::prometheus::number(value)
}

/// `_url(value)`: an HTTP(S) URL without credentials or fragment, at most [`MAX_URL`] characters, clean text.
pub fn check_url(value: &str) -> Result<(), FleetError> {
    if value.is_empty() || py::str_len(value) > MAX_URL || text::clean(value, "") != value {
        return Err(FleetError::new("invalid status URL"));
    }
    let parsed = url::split(value).map_err(|_| FleetError::new("invalid status URL"))?;
    if !matches!(parsed.scheme.as_str(), "https" | "http")
        || parsed.hostname().is_none()
        || !parsed.fragment.is_empty()
        || parsed.has_userinfo()
    {
        return Err(FleetError::new(
            "status URL must be HTTP(S), without credentials or fragment",
        ));
    }
    // validate the port without putting its potentially sensitive text in an error
    parsed
        .port()
        .map_err(|_| FleetError::new("invalid status URL"))?;
    Ok(())
}

fn profile_error(what: &str, fix: &str) -> MmError {
    MmError::new("E_PROFILE", what, fix)
}

/// Python `str.casefold()` for the id comparisons.
fn casefold(s: &str) -> String {
    py::casefold(s)
}

fn basename(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, b)| b)
}

/// The `{name}` placeholders of a word (`re.findall(r"\{([^{}]+)\}", word)`) and the word without them.
fn placeholders(word: &str) -> (Vec<&str>, String) {
    let mut names = Vec::new();
    let mut rest = String::new();
    let mut i = 0usize;
    while i < word.len() {
        let tail = word.get(i..).unwrap_or("");
        if tail.starts_with('{') {
            let inner = tail.get(1..).unwrap_or("");
            if let Some(e) = inner.find(['{', '}'])
                && e > 0
                && inner.get(e..).is_some_and(|t| t.starts_with('}'))
            {
                names.push(inner.get(..e).unwrap_or(""));
                i = i.saturating_add(e).saturating_add(2);
                continue;
            }
        }
        let c = tail.chars().next().unwrap_or('\0');
        rest.push(c);
        i = i.saturating_add(c.len_utf8());
    }
    (names, rest)
}

fn str_list(v: Option<&Value>) -> Option<Vec<String>> {
    match v {
        Some(Value::Array(a)) => a.iter().map(|x| x.as_str().map(str::to_string)).collect(),
        _ => None,
    }
}

/// `configs(profile)`: the validated `[[machines]]` entries, with bounded defaults. Peer ids also cannot collide
/// with pools or this machine. Errors are `E_PROFILE` with the Python texts.
pub fn configs(profile: &Map<String, Value>) -> Result<Vec<MachineConfig>, MmError> {
    let raw = match profile.get("machines") {
        None => return Ok(Vec::new()),
        Some(Value::Array(a)) if a.len() <= MAX_PEERS => a,
        Some(_) => {
            return Err(profile_error(
                &format!("machines must be a list of at most {MAX_PEERS} peers"),
                "correct [[machines]]",
            ));
        }
    };
    let mut reserved: Vec<String> = vec![casefold(&mm_base::profile::machine_id(Some(profile)))];
    // Keep adapter loading out of this path: validating profile ids does not start a pool or run a command.
    if let Some(Value::Array(pools)) = profile.get("pools") {
        for cfg in pools {
            if let Some(id) = cfg.get("id").and_then(Value::as_str) {
                reserved.push(casefold(id));
            }
        }
    }
    if let Some(id) = profile
        .get("ci")
        .and_then(|c| c.get("pool_id"))
        .and_then(Value::as_str)
    {
        reserved.push(casefold(id));
    }
    let mut out = Vec::new();
    if raw.is_empty() {
        return Ok(out);
    }
    let item_schema = schema::machine_item()?;
    for row in raw {
        if !schema::validate(row, &item_schema)?.is_empty() {
            return Err(profile_error(
                "invalid machine profile entry",
                "correct [[machines]]; mm check",
            ));
        }
        let Value::Object(row) = row else {
            return Err(profile_error(
                "invalid machine profile entry",
                "correct [[machines]]; mm check",
            ));
        };
        let mut cfg: Map<String, Value> = Map::new();
        cfg.insert("stale_after_s".into(), json!(60));
        cfg.insert("timeout_s".into(), json!(5));
        cfg.insert("job_minutes".into(), json!(40));
        for (k, v) in row {
            cfg.insert(k.clone(), v.clone());
        }
        let bad_entry = || {
            profile_error(
                "invalid machine profile entry",
                "correct [[machines]]; mm check",
            )
        };
        let ident = cfg
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(bad_entry)?
            .to_string();
        if !crate::ident_ok(&ident) || reserved.contains(&casefold(&ident)) {
            return Err(profile_error(
                "machine ids must be unique across machines and pools",
                "correct [[machines]].id",
            ));
        }
        reserved.push(casefold(&ident));
        let status_url = cfg
            .get("status_url")
            .and_then(Value::as_str)
            .ok_or_else(bad_entry)?
            .to_string();
        if check_url(&status_url).is_err() {
            return Err(profile_error(
                "invalid machine status URL",
                "use HTTP(S), without URL credentials or fragment",
            ));
        }
        let storage_url = match cfg.get("storage_url") {
            None => None,
            Some(v) => {
                let u = v.as_str().ok_or_else(bad_entry)?;
                if check_url(u).is_err() {
                    return Err(profile_error(
                        "invalid machine storage URL",
                        "use HTTP(S), without URL credentials or fragment",
                    ));
                }
                if u.contains('?') {
                    // no query tokens; the private transport supplies access control
                    return Err(profile_error(
                        "storage URL must not contain a query string",
                        "remove the ?query; use a private tunnel or proxy for access control",
                    ));
                }
                Some(u.to_string())
            }
        };
        if !cfg.contains_key("storage_stale_after_s") {
            cfg.insert("storage_stale_after_s".into(), json!(300));
        }
        let mut nums = Vec::new();
        for (key, low, high) in [
            ("timeout_s", 0.1, 30.0),
            ("stale_after_s", 1.0, 3600.0),
            ("job_minutes", 0.01, 1440.0),
            ("storage_stale_after_s", 1.0, 3600.0),
        ] {
            let n = num(cfg.get(key)).filter(|n| {
                matches!(n.cmp_exact(Num::Float(low)), Some(o) if o.is_ge())
                    && matches!(n.cmp_exact(Num::Float(high)), Some(o) if o.is_le())
            });
            match n {
                Some(n) => nums.push(n),
                None => {
                    return Err(profile_error(
                        &format!("invalid machine {key}"),
                        "correct [[machines]]",
                    ));
                }
            }
        }
        let (timeout_s, stale_after_s, job_minutes, storage_stale_after_s) = match nums.as_slice() {
            [a, b, c, d] => (*a, *b, *c, *d),
            _ => return Err(bad_entry()),
        };
        let kinds = match cfg.get("kinds") {
            Some(Value::Object(k)) => k.clone(),
            _ => return Err(bad_entry()),
        };
        let kinds_bad = kinds.is_empty()
            || kinds.len() > 128
            || kinds.iter().any(|(k, v)| {
                k.is_empty()
                    || py::str_len(k) > 120
                    || text::clean(k, "") != *k
                    || !matches!(crate::json::number(v), Some(Num::Int(1..=1024)))
            });
        if kinds_bad {
            return Err(profile_error(
                "invalid machine kinds",
                "list supported kinds and positive shard limits",
            ));
        }
        let start_argv = str_list(cfg.get("start_argv")).ok_or_else(bad_entry)?;
        if start_argv.is_empty() || start_argv.len() > 64 {
            return Err(profile_error(
                "machine start_argv is empty or too long",
                "set the command to print for this machine",
            ));
        }
        let first = start_argv.first().map(String::as_str).unwrap_or("");
        if first.is_empty() || first.contains('{') || first.contains('}') {
            return Err(profile_error(
                "machine executable must be literal",
                "put request placeholders only in arguments",
            ));
        }
        for word in &start_argv {
            if py::str_len(word) > 4096 || text::clean(word, "") != *word {
                return Err(profile_error(
                    "invalid machine start_argv word",
                    "use plain argument words",
                ));
            }
            let (names, rest) = placeholders(word);
            if names.iter().any(|n| !FIELDS.contains(n)) || rest.contains('{') || rest.contains('}')
            {
                return Err(profile_error(
                    "unknown machine command placeholder",
                    "use the documented placement request fields",
                ));
            }
        }
        let executable = basename(first);
        let shell_c = ["sh", "bash", "dash", "zsh", "ksh"].contains(&executable)
            && start_argv
                .iter()
                .skip(1)
                .any(|w| w.strip_prefix('-').is_some_and(|tail| tail.contains('c')));
        if executable == "ssh" || shell_c {
            return Err(profile_error(
                "machine command cannot embed an SSH or shell command parser",
                "use ssh_argv for SSH transport, or a local argv-preserving launcher",
            ));
        }
        let ssh_argv = match cfg.get("ssh_argv") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let t = str_list(Some(v)).ok_or_else(bad_entry)?;
                let bad = !(2..=64).contains(&t.len())
                    || t.first().is_none_or(|w| basename(w) != "ssh")
                    || t.iter().any(|w| {
                        w.is_empty()
                            || py::str_len(w) > 4096
                            || text::clean(w, "") != *w
                            || w.contains('{')
                            || w.contains('}')
                    });
                if bad {
                    return Err(profile_error(
                        "invalid machine ssh_argv",
                        "use fixed SSH arguments ending in the destination",
                    ));
                }
                Some(t)
            }
        };
        out.push(MachineConfig {
            id: ident,
            status_url,
            storage_url,
            timeout_s,
            stale_after_s,
            storage_stale_after_s,
            job_minutes,
            kinds,
            start_argv,
            ssh_argv,
        });
    }
    Ok(out)
}

/// `_structure(value)`: bounded nesting (status JSON too deep). Every number of a decoded value is finite already.
pub fn structure(value: &Value) -> Result<(), FleetError> {
    if json::depth_ok(value, MAX_DEPTH) {
        Ok(())
    } else {
        Err(FleetError::new("status JSON too deep"))
    }
}

/// `_strict_json(raw, limit)`: UTF-8 JSON of at most `limit` bytes, no repeated key, no nonfinite number, bounded
/// nesting.
pub fn strict_json(raw: &[u8], limit: usize) -> Result<Value, FleetError> {
    if raw.len() > limit {
        return Err(FleetError::new("status response too large"));
    }
    let text = std::str::from_utf8(raw).map_err(|_| FleetError::new("invalid status JSON"))?;
    let value = json::loads_strict(text).map_err(|_| FleetError::new("invalid status JSON"))?;
    structure(&value).map_err(|_| FleetError::new("invalid status JSON"))?;
    Ok(value)
}

/// Every endpoint secret a peer might echo back: the URL, its query, and each query value.
fn endpoint_secrets(status_url: &str) -> Vec<String> {
    let query = url::split(status_url).map(|s| s.query).unwrap_or_default();
    let mut secrets = vec![status_url.to_string(), query.clone()];
    secrets.extend(url::query_values(&query));
    for part in query.split('&') {
        if let Some((_, v)) = part.split_once('=')
            && !v.is_empty()
        {
            secrets.push(v.to_string());
        }
    }
    secrets
}

fn scrub(node: &Value, key: Option<&str>, secrets: &[String]) -> Value {
    match node {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), scrub(v, Some(k), secrets)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(|v| scrub(v, None, secrets)).collect()),
        Value::String(s) if !matches!(key, Some("kind" | "state" | "mode" | "machine_id")) => {
            let mut s = s.clone();
            for secret in secrets.iter().filter(|x| !x.is_empty()) {
                s = s.replace(secret.as_str(), "[endpoint]");
            }
            Value::String(s)
        }
        other => other.clone(),
    }
}

const READING_KEYS: [&str; 12] = [
    "free_pct",
    "swap_used_mb",
    "swap_total_mb",
    "comp_mb",
    "pressure",
    "seg_pct",
    "load1",
    "load5",
    "sys_pct",
    "cpu_pct",
    "psi_some_pct",
    "psi_full_pct",
];

/// `validate_status(value, cfg, now)`: a peer status that passes the status schema, of this peer, version 1,
/// fresh, with valid queue counts; returned masked, cleaned, without capacity/load and endpoint text, at most
/// 16 reasons of 200 characters.
pub fn validate_status(value: &Value, cfg: &MachineConfig, now: f64) -> Result<Value, FleetError> {
    structure(value)?;
    let Value::Object(doc) = value else {
        return Err(FleetError::new("invalid machine status schema"));
    };
    let status_schema =
        schema::load("status").map_err(|_| FleetError::new("invalid machine status schema"))?;
    if !schema::validate(value, &status_schema)
        .map_err(|_| FleetError::new("invalid machine status schema"))?
        .is_empty()
    {
        return Err(FleetError::new("invalid machine status schema"));
    }
    if doc.get("kind").and_then(Value::as_str) != Some("machine")
        || !matches!(
            doc.get("schema_version").and_then(crate::json::number),
            Some(Num::Int(1))
        )
        || doc.get("machine_id").and_then(Value::as_str) != Some(cfg.id.as_str())
    {
        return Err(FleetError::new("machine status identity/version mismatch"));
    }
    let source_time = doc.get("time").and_then(crate::json::float_of);
    let Some(source_time) = source_time.filter(|t| *t <= now + FUTURE_SKEW_S) else {
        return Err(FleetError::new("invalid machine status timestamp"));
    };
    if now - source_time >= as_f64(cfg.stale_after_s) {
        return Err(FleetError::new("source status stale"));
    }
    for key in ["slots", "busy", "waiting"] {
        // Null slots means the source supervisor cannot read a queue (status.schema.json), for example an
        // observe-only machine. Publish and collect it as unknown; views() never makes such a machine eligible.
        if key == "slots" && matches!(doc.get("slots"), Some(Value::Null)) {
            continue; // an explicit null only; a missing field still fails
        }
        let high = if key == "slots" { 1024 } else { 1_000_000 };
        if !matches!(doc.get(key).and_then(crate::json::number), Some(Num::Int(n)) if (0..=high).contains(&n))
        {
            return Err(FleetError::new("machine status lacks valid queue counts"));
        }
    }
    let readings = doc.get("readings").filter(|r| py::truthy(r));
    if let Some(free) = readings
        .and_then(|r| r.get("free_pct"))
        .filter(|v| !v.is_null())
    {
        let ok = num(Some(free)).is_some_and(|f| (0.0..=100.0).contains(&as_f64(f)));
        if !ok {
            return Err(FleetError::new("invalid machine available memory"));
        }
    }
    // Keep the cached status bounded even when remote reason strings are much larger than displayed output.
    let secrets = endpoint_secrets(&cfg.status_url);
    // Machine collection needs no arbitrary capacity/load/transport dictionaries or custom reading names.
    let mut selected: Map<String, Value> = doc
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "capacity" | "load" | "transport"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut kept = Map::new();
    if let Some(Value::Object(r)) = readings {
        for (k, v) in r {
            if READING_KEYS.contains(&k.as_str()) {
                kept.insert(k.clone(), v.clone());
            }
        }
    }
    selected.insert("readings".into(), Value::Object(kept));
    if let Some(Value::Object(hb)) = selected.get("heartbeat") {
        let hb: Map<String, Value> = hb
            .iter()
            .filter(|(k, _)| matches!(k.as_str(), "pid" | "tick" | "note"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        selected.insert("heartbeat".into(), Value::Object(hb));
    }
    let status = text::clean_obj(&text::mask_obj(&scrub(
        &Value::Object(selected),
        None,
        &secrets,
    )));
    let Value::Object(mut status) = status else {
        return Err(FleetError::new("invalid machine status schema"));
    };
    status.insert("machine_id".into(), Value::from(cfg.id.as_str()));
    let reasons: Vec<Value> = match status.get("reasons") {
        Some(Value::Array(a)) => a
            .iter()
            .take(16)
            .map(|x| match x {
                Value::String(s) => Value::from(py::slice(s, None, Some(200))),
                other => other.clone(),
            })
            .collect(),
        _ => Vec::new(),
    };
    status.insert("reasons".into(), Value::Array(reasons));
    Ok(Value::Object(status))
}

/// `_http(url, timeout, limit)`: one plain GET; no redirects, credentials or decompression; at most `limit` bytes.
pub fn http_get(target: &str, timeout_s: f64, limit: usize) -> Result<Vec<u8>, FleetError> {
    check_url(target)?;
    if !(1..=FETCH_MAX).contains(&limit) {
        return Err(FleetError::new("invalid response limit"));
    }
    http::get(target, timeout_s, limit)
}

/// `worker(argv, request, timeout, limit)`: run the fetch worker (`argv`, for example the binary's hidden fetch
/// verb) in its own process under one wall timeout, the request (with its URL) on stdin, never in arguments or
/// error text. Returns at most `limit` bytes of stdout from a zero exit.
///
/// `communicate(request, timeout)` is `mm_read::run_capture` (rule R8: only mmread.run kills a process group).
/// One deadline covers the request write, the exit and both pipes, so a descendant that keeps stdout open makes
/// it "timed out" (R3a S1); on the deadline only the worker itself is killed. The child gets the
/// `--data`/`--profile` overrides (R5 B5). Accepted difference: stderr is captured (Python uses /dev/null).
pub fn worker(
    argv: &[String],
    request: &Value,
    timeout_s: f64,
    limit: usize,
) -> Result<Vec<u8>, FleetError> {
    if argv.is_empty() {
        return Err(FleetError::new("status request failed"));
    }
    let body = pyjson::dumps_default(request).into_bytes();
    let timeout = if timeout_s.is_finite() {
        timeout_s.clamp(0.0, 86_400.0)
    } else {
        0.0
    };
    match mm_read::run_capture(argv, timeout, None, Some(&body)) {
        mm_read::Captured::Done { rc: 0, stdout, .. } if stdout.len() <= limit => Ok(stdout),
        mm_read::Captured::Timeout => Err(FleetError::new("status request timed out")),
        _ => Err(FleetError::new("status request failed")),
    }
}

/// `fetch(cfg)`: the status read through the worker `worker_argv`: raw response bytes (at most MAX_BYTES).
pub fn fetch(cfg: &MachineConfig, worker_argv: &[String]) -> Result<Vec<u8>, FleetError> {
    let request =
        json!({"url": cfg.status_url, "timeout": crate::json::number_value(cfg.timeout_s)});
    worker(worker_argv, &request, as_f64(cfg.timeout_s), MAX_BYTES)
}

/// The worker side of [`fetch`] (`mmfleet.py --fetch`): the request read from stdin (at most `2 * MAX_URL` bytes)
/// to the response body for stdout. Any error means exit status 1, with no output.
pub fn worker_main(request: &[u8]) -> Result<Vec<u8>, FleetError> {
    let request = request.get(..MAX_URL.saturating_mul(2)).unwrap_or(request);
    let text = json::bytes_text(request).ok_or_else(|| FleetError::new("invalid request"))?;
    let args = pyjson::loads(&text).map_err(|_| FleetError::new("invalid request"))?;
    let target = args
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| FleetError::new("invalid request"))?;
    let timeout = args
        .get("timeout")
        .and_then(Value::as_f64)
        .ok_or_else(|| FleetError::new("invalid request"))?;
    http_get(target, timeout, MAX_BYTES)
}

/// The fetcher of [`collect`]: a config to the raw status response.
pub type Fetcher<'a> = dyn Fn(&MachineConfig) -> Result<Vec<u8>, FleetError> + Sync + 'a;

/// Run `one` over `items` on at most 4 threads (`ThreadPoolExecutor(max_workers=min(4, n)).map`), in order.
pub(crate) fn pool_map<T: Sync, R: Send>(items: &[T], one: &(dyn Fn(&T) -> R + Sync)) -> Vec<R> {
    let workers = items.len().clamp(1, 4);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut slots: Vec<Option<R>> = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(item) = items.get(i) else { break };
                        done.push((i, one(item)));
                    }
                    done
                })
            })
            .collect();
        slots = (0..items.len()).map(|_| None).collect();
        for h in handles {
            if let Ok(done) = h.join() {
                for (i, r) in done {
                    if let Some(slot) = slots.get_mut(i) {
                        *slot = Some(r);
                    }
                }
            }
        }
    });
    slots.into_iter().flatten().collect()
}

/// `collect(profile, s, now, fetcher)`: fetch every peer (4 at a time), validate, and write fleet.json in `data`
/// (sorted keys, non-ASCII kept). `now` None: the real clock at each step.
pub fn collect(
    profile: &Map<String, Value>,
    data: &Path,
    _s: &Settings,
    now: Option<f64>,
    fetcher: &Fetcher<'_>,
) -> Result<Value, CollectError> {
    let cfgs = configs(profile)?;
    let clock = || now.unwrap_or_else(mm_base::time::now);
    let one = |cfg: &MachineConfig| -> Value {
        let result = fetcher(cfg)
            .and_then(|raw| strict_json(&raw, MAX_BYTES))
            .and_then(|doc| validate_status(&doc, cfg, clock()));
        match result {
            Ok(status) => {
                json!({"id": cfg.id, "collected_at": clock(), "status": status, "error": null})
            }
            Err(_) => {
                json!({"id": cfg.id, "collected_at": clock(), "status": null, "error": ROW_ERROR})
            }
        }
    };
    let rows = pool_map(&cfgs, &one);
    let mut rec = Map::new();
    rec.insert("kind".into(), Value::from("fleet"));
    rec.insert("time".into(), json!(clock()));
    rec.insert("machines".into(), Value::Array(rows));
    let rec = mm_base::profile::stamp(&rec, Some(profile), None);
    let opts = pyjson::DumpOpts {
        ensure_ascii: false,
        sort_keys: true,
        ..pyjson::DumpOpts::default()
    };
    let text = pyjson::dumps(&Value::Object(rec.clone()), &opts);
    mm_base::fs::write_atomic(&data.join("fleet.json"), &text).map_err(CollectError::Io)?;
    Ok(Value::Object(rec))
}

/// One cached peer: its config, its fleet.json row, the validated status (None when unavailable) and why not.
#[derive(Debug, Clone, PartialEq)]
pub struct Cached {
    pub cfg: MachineConfig,
    pub row: Map<String, Value>,
    pub status: Option<Value>,
    pub why: Option<String>,
}

fn read_cache(data: &Path) -> Value {
    let Ok(Some(raw)) = json::read_regular(&data.join("fleet.json"), CACHE_BYTES, None) else {
        return Value::Object(Map::new());
    };
    if raw.len() > CACHE_BYTES {
        return Value::Object(Map::new());
    }
    strict_json(&raw, CACHE_BYTES).unwrap_or_else(|_| Value::Object(Map::new()))
}

/// `_cached(profile, now)`: the bounded cache with each status validated again. A failed read never revives an
/// earlier good snapshot.
pub fn cached(profile: &Map<String, Value>, data: &Path, now: f64) -> Result<Vec<Cached>, MmError> {
    let cfgs = configs(profile)?;
    if cfgs.is_empty() {
        return Ok(Vec::new());
    }
    let doc = read_cache(data);
    let version_ok = matches!(
        doc.get("schema_version").and_then(crate::json::number),
        Some(Num::Int(1))
    );
    let rows: &[Value] = match doc.get("machines") {
        Some(Value::Array(a))
            if doc.get("kind").and_then(Value::as_str) == Some("fleet") && version_ok =>
        {
            a
        }
        _ => &[],
    };
    let mut by_id: Map<String, Value> = Map::new();
    for row in rows.iter().take(MAX_PEERS) {
        if let Some(id) = row.get("id").and_then(Value::as_str) {
            by_id.insert(id.to_string(), row.clone());
        }
    }
    let mut out = Vec::new();
    for cfg in cfgs {
        let row = match by_id.get(&cfg.id) {
            Some(Value::Object(m)) => m.clone(),
            _ => Map::new(),
        };
        let stale = as_f64(cfg.stale_after_s);
        let check = || -> Result<Value, FleetError> {
            let collected = row.get("collected_at").and_then(crate::json::float_of);
            let ok = collected.is_some_and(|c| -FUTURE_SKEW_S <= now - c && now - c < stale);
            if !ok {
                return Err(FleetError::new("collection stale or missing"));
            }
            let status = validate_status(row.get("status").unwrap_or(&Value::Null), &cfg, now)?;
            let t = status
                .get("time")
                .and_then(crate::json::float_of)
                .unwrap_or(f64::NAN);
            if !(-FUTURE_SKEW_S <= now - t && now - t < stale) {
                return Err(FleetError::new("source status stale"));
            }
            Ok(status)
        };
        let (status, why) = match check() {
            Ok(status) => (Some(status), None),
            Err(e) => (None, Some(e.0)),
        };
        out.push(Cached {
            cfg,
            row,
            status,
            why,
        });
    }
    Ok(out)
}

/// `cached_statuses(profile, now)`: configured peer ids and validated snapshots (None when unavailable).
pub fn cached_statuses(
    profile: &Map<String, Value>,
    data: &Path,
    now: f64,
) -> Result<Vec<(String, Option<Value>)>, MmError> {
    Ok(cached(profile, data, now)?
        .into_iter()
        .map(|c| (c.cfg.id, c.status))
        .collect())
}

/// `views(profile, now, s)`: one placement candidate per peer (`{id, state, reasons, eligible, kinds,
/// wait_minutes}`).
pub fn views(
    profile: &Map<String, Value>,
    data: &Path,
    now: f64,
    _s: &Settings,
) -> Result<Vec<Value>, MmError> {
    let mut out = Vec::new();
    for c in cached(profile, data, now)? {
        let status = c
            .status
            .clone()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let g = |k: &str| status.get(k).cloned().unwrap_or(Value::Null);
        let (slots, busy, waiting) = (g("slots"), g("busy"), g("waiting"));
        let mut wait = Value::Null;
        if py::truthy(&slots)
            && !busy.is_null()
            && !waiting.is_null()
            && let (Some(sl), Some(b), Some(w)) = (
                crate::json::number(&slots),
                crate::json::number(&busy),
                crate::json::number(&waiting),
            )
        {
            {
                let idle = matches!(b.cmp_exact(sl), Some(std::cmp::Ordering::Less))
                    && matches!(w.cmp_exact(Num::Int(0)), Some(std::cmp::Ordering::Equal));
                wait = if idle {
                    json!(0)
                } else {
                    json!((as_f64(b) + as_f64(w)) * as_f64(c.cfg.job_minutes) / as_f64(sl))
                };
            }
        }
        let healthy = matches!(g("state").as_str(), Some("GREEN" | "STEADY"))
            && g("mode").as_str() == Some("act")
            && status
                .get("readings")
                .and_then(|r| r.get("free_pct"))
                .is_some_and(number);
        let reasons = match status.get("reasons") {
            Some(r) => r.clone(),
            None => json!([c.why]),
        };
        let eligible = py::truthy(&status) && healthy && py::truthy(&slots) && !wait.is_null();
        out.push(json!({
            "id": c.cfg.id,
            "state": status.get("state").cloned().unwrap_or_else(|| Value::from("UNKNOWN")),
            "reasons": reasons,
            "eligible": eligible,
            "kinds": c.cfg.kinds,
            "wait_minutes": wait,
        }));
    }
    Ok(out)
}

/// `resources(profile, now, s)`: one `remote` machine resource record per peer.
pub fn resources(
    profile: &Map<String, Value>,
    data: &Path,
    now: f64,
    s: &Settings,
) -> Result<Vec<Value>, MmError> {
    let mut out = Vec::new();
    for c in cached(profile, data, now)? {
        let status = c.status.clone().unwrap_or(Value::Null);
        let mut rec =
            mm_decide::machine_resource(&status, &Value::from(c.cfg.id.as_str()), now, s)?;
        rec.insert("id".into(), Value::from(c.cfg.id.as_str()));
        rec.insert("location".into(), Value::from("remote"));
        rec.insert("time".into(), json!(now));
        rec.insert(
            "read_time".into(),
            status.get("time").cloned().unwrap_or(Value::Null),
        );
        rec.insert(
            "stale_after_s".into(),
            crate::json::number_value(c.cfg.stale_after_s),
        );
        if c.status.is_none() {
            rec.insert("state".into(), Value::from("UNKNOWN"));
            rec.insert("why".into(), c.why.clone().map_or(Value::Null, Value::from));
        }
        let mode = status.get("mode").cloned().unwrap_or(Value::Null);
        if let Some(Value::Array(values)) = rec.get_mut("values") {
            values.push(json!({"key": "mode", "value": mode}));
        }
        out.push(Value::Object(rec));
    }
    Ok(out)
}

/// `commands(cfg, req)`: the printed start command (one shell-quoted line), through ssh_argv when set; none when a
/// request value is not clean text.
pub fn commands(cfg: &MachineConfig, req: &Value) -> Vec<String> {
    let mut values: Vec<(&str, String)> = FIELDS
        .iter()
        .map(|key| {
            let v = req.get(*key).filter(|v| !v.is_null());
            (*key, v.map(py::str_of).unwrap_or_default())
        })
        .collect();
    let race = req.get("race").is_some_and(py::truthy);
    for (k, v) in &mut values {
        if *k == "race" {
            *v = if race { "true".into() } else { "false".into() };
        }
    }
    if values.iter().any(|(_, v)| text::clean(v, "") != *v) {
        return Vec::new();
    }
    let mut words = Vec::new();
    for word in &cfg.start_argv {
        let (names, _) = placeholders(word);
        if names.iter().any(|n| !FIELDS.contains(n)) {
            return Vec::new();
        }
        words.push(fill(word, &values));
    }
    let quoted = |ws: &[String]| {
        ws.iter()
            .map(|w| py::shlex_quote(w))
            .collect::<Vec<_>>()
            .join(" ")
    };
    match &cfg.ssh_argv {
        Some(ssh) if !ssh.is_empty() => {
            let remote = quoted(&words);
            let mut all = ssh.clone();
            all.push(remote);
            vec![quoted(&all)]
        }
        _ => vec![quoted(&words)],
    }
}

/// `re.sub(r"\{([^{}]+)\}", lambda m: values[m[1]], word)`.
fn fill(word: &str, values: &[(&str, String)]) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    while i < word.len() {
        let tail = word.get(i..).unwrap_or("");
        if tail.starts_with('{') {
            let inner = tail.get(1..).unwrap_or("");
            if let Some(e) = inner.find(['{', '}'])
                && e > 0
                && inner.get(e..).is_some_and(|t| t.starts_with('}'))
            {
                let name = inner.get(..e).unwrap_or("");
                let v = values
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("");
                out.push_str(v);
                i = i.saturating_add(e).saturating_add(2);
                continue;
            }
        }
        let c = tail.chars().next().unwrap_or('\0');
        out.push(c);
        i = i.saturating_add(c.len_utf8());
    }
    out
}
