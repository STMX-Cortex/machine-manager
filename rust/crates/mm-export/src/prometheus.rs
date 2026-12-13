// SPDX-License-Identifier: Apache-2.0
//! `core/mmprometheus.py`: Prometheus text exposition from cached snapshots only; no readers, network, commands or
//! writes (METRICS.md).
//!
//! Unknown and stale measurements are absent, not zero. Freshness/state series remain available for monitoring.
//! Metric names and label keys are fixed; outside text is masked, cleaned, bounded and escaped as label values only.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use mm_base::{MmError, Settings, py, text};
use mm_storage::num::Num;
use serde_json::{Map, Value};

use crate::{fleet, json, prometheus_storage, storage_fleet};

/// The largest status.json the exporter reads.
pub const STATUS_BYTES: usize = 1 << 20;
/// The largest resources.json the exporter reads.
pub const RESOURCE_BYTES: usize = 8 << 20;
/// The deepest nesting a snapshot may have.
pub const DEPTH_MAX: usize = 32;
/// The supervisor modes (one-hot `machine_mode`).
pub const MODES: [&str; 5] = ["act", "observe", "off", "safe", "dry"];

/// `number(value)`: an int or a finite float (never a bool); an int beyond the float range is not one (Python's
/// `math.isfinite` raises OverflowError there, which `number` reads as False).
pub fn number(value: &Value) -> bool {
    Exact::of(value).is_some()
}

/// A Python `number()` held exactly: a [`Num`] (an i128 int or a finite float), or an int beyond i128 within the
/// float range as its decimal text. Python prints any int exactly (`str(value)`), so this never rounds an int.
#[derive(Debug, Clone, PartialEq)]
pub enum Exact {
    /// An i128 int or a finite float.
    Num(Num),
    /// An int beyond i128.
    Big(json::BigInt),
}

impl Exact {
    /// `number(value)` and its exact value; None when it is not a Python `number()`.
    pub fn of(value: &Value) -> Option<Exact> {
        match json::number(value) {
            Some(n) => n.is_finite().then_some(Exact::Num(n)),
            None => json::big_int(value).map(Exact::Big),
        }
    }

    /// `float(value)`.
    pub fn float(&self) -> f64 {
        match self {
            Exact::Num(n) => as_f64(*n),
            Exact::Big(b) => b.float,
        }
    }

    /// `str(value)`.
    pub fn text(&self) -> String {
        match self {
            Exact::Num(n) => num_text(*n),
            Exact::Big(b) => b.text.clone(),
        }
    }

    /// `value <= high` for an int `high`, exactly.
    pub fn at_most(&self, high: i128) -> bool {
        match self {
            Exact::Num(n) => matches!(n.cmp_exact(Num::Int(high)), Some(o) if o.is_le()),
            Exact::Big(b) => b.text.starts_with('-'), // beyond i128: below every i128 only when negative
        }
    }

    /// Python `value * scale`, then `number()` of the product: an int times an int stays an exact int (of any
    /// size); with a float it is `float(value) * scale`. None when the product is not a Python `number()`
    /// (an infinite float, or an int beyond the float range).
    pub fn mul(&self, scale: Num) -> Option<Exact> {
        let (Some(a), Num::Int(b)) = (self.int_text(), scale) else {
            let f = self.float() * as_f64(scale);
            return f.is_finite().then_some(Exact::Num(Num::Float(f)));
        };
        if let Exact::Num(Num::Int(x)) = self
            && let Some(p) = x.checked_mul(b)
        {
            return Some(Exact::Num(Num::Int(p)));
        }
        let negative = a.starts_with('-') != (b < 0);
        let digits = mul_digits(a.trim_start_matches('-'), &b.unsigned_abs().to_string());
        let text = if negative && digits != "0" {
            format!("-{digits}")
        } else {
            digits
        };
        if let Ok(i) = text.parse::<i128>() {
            return Some(Exact::Num(Num::Int(i)));
        }
        let float = text.parse::<f64>().ok().filter(|f| f.is_finite())?;
        Some(Exact::Big(json::BigInt { text, float }))
    }

    fn int_text(&self) -> Option<String> {
        match self {
            Exact::Num(Num::Int(i)) => Some(i.to_string()),
            Exact::Num(Num::Float(_)) => None,
            Exact::Big(b) => Some(b.text.clone()),
        }
    }
}

/// The exact decimal product of two non-negative decimal digit strings (schoolbook; the inputs are bounded by the
/// float range, about 309 digits, so each column sum stays far below u32::MAX).
fn mul_digits(a: &str, b: &str) -> String {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut cols = vec![0u32; a.len().saturating_add(b.len())];
    for (i, x) in a.iter().rev().enumerate() {
        for (j, y) in b.iter().rev().enumerate() {
            if let Some(c) = cols.get_mut(i.saturating_add(j)) {
                *c = c.saturating_add(
                    u32::from(x.saturating_sub(b'0'))
                        .saturating_mul(u32::from(y.saturating_sub(b'0'))),
                );
            }
        }
    }
    let mut out = Vec::with_capacity(cols.len());
    let mut carry = 0u32;
    for c in cols {
        let v = c.saturating_add(carry);
        out.push(b'0'.saturating_add(u8::try_from(v % 10).unwrap_or(0)));
        carry = v / 10;
    }
    while carry > 0 {
        out.push(b'0'.saturating_add(u8::try_from(carry % 10).unwrap_or(0)));
        carry /= 10;
    }
    while out.len() > 1 && out.last() == Some(&b'0') {
        out.pop();
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// The number of a JSON value when `number(value)`.
pub fn num(value: Option<&Value>) -> Option<Num> {
    value
        .and_then(crate::json::number)
        .filter(|n| n.is_finite())
}

/// Python `float(n)`.
pub fn as_f64(n: Num) -> f64 {
    match n {
        #[allow(clippy::cast_precision_loss)]
        Num::Int(i) => i as f64,
        Num::Float(f) => f,
    }
}

/// Python `str(n)` of an int or a float.
pub fn num_text(n: Num) -> String {
    match n {
        Num::Int(i) => i.to_string(),
        Num::Float(f) => py::float_repr(f),
    }
}

/// `read_snapshot(path, limit)`: strict bounded JSON from a regular file, without following links or waiting on a
/// FIFO. None for a missing/unreadable/oversized file, invalid JSON, a repeated key, a nonfinite number or nesting
/// deeper than [`DEPTH_MAX`].
pub fn read_snapshot(path: &Path, limit: usize) -> Option<Value> {
    let raw = json::read_regular(path, limit, None).ok()??;
    if raw.len() > limit {
        return None;
    }
    let doc = json::loads_strict(&json::bytes_text(&raw)?).ok()?;
    json::depth_ok(&doc, DEPTH_MAX).then_some(doc)
}

/// `label(value)`: a text masked, cleaned, cut to 120 characters and escaped for a label value; "" for a non-text.
pub fn label(value: &Value) -> String {
    let Value::String(s) = value else {
        return String::new();
    };
    // Mask before truncating, so cutting a token cannot hide its original secret shape.
    let cleaned = text::clean(&text::mask(s), "");
    let cut = py::slice(&cleaned, None, Some(120));
    cut.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// One label set: `(key, value)` pairs; [`Metrics::sample`] masks, sorts and escapes them.
pub type Labels = Vec<(String, Value)>;

/// `dict(labels, key=value)`: a copy with one more (or a replaced) label.
pub fn with(labels: &Labels, key: &str, value: Value) -> Labels {
    let mut out: Labels = labels.iter().filter(|(k, _)| k != key).cloned().collect();
    out.push((key.to_string(), value));
    out
}

/// A series key: the full metric name and its sorted, escaped labels.
pub type SeriesKey = (String, Vec<(String, String)>);

/// The exposition being built (Python class `Metrics`).
#[derive(Debug, Default, Clone)]
pub struct Metrics {
    /// family name -> (help text, sample lines in order)
    pub families: BTreeMap<String, (String, Vec<String>)>,
    /// Series already exported.
    pub seen: HashSet<SeriesKey>,
}

impl Metrics {
    /// An empty exposition.
    pub fn new() -> Metrics {
        Metrics::default()
    }

    /// `(series key, exposition line)` after masking/cleaning/escaping, or None for an unusable value.
    pub fn sample(name: &str, labels: &Labels, value: Num) -> Option<(SeriesKey, String)> {
        if !value.is_finite() {
            return None;
        }
        Some(Metrics::sample_exact(name, labels, &Exact::Num(value)))
    }

    /// [`Metrics::sample`] of an exact number (an int of any size prints exactly, as Python's `str`).
    pub fn sample_exact(name: &str, labels: &Labels, value: &Exact) -> (SeriesKey, String) {
        let name = format!("machine_manager_{name}");
        let mut pairs: Vec<(String, String)> =
            labels.iter().map(|(k, v)| (k.clone(), label(v))).collect();
        pairs.sort();
        let fields: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
        let line = format!("{name}{{{}}} {}", fields.join(","), value.text());
        ((name, pairs), line)
    }

    /// The `# HELP` and `# TYPE` lines of a family, each ending in a line feed.
    pub fn header(name: &str, help_text: &str) -> String {
        format!("# HELP {name} {help_text}\n# TYPE {name} gauge\n")
    }

    /// Add a prepared sample; false when its series is already there (duplicates never repeat a series).
    pub fn put(&mut self, help_text: &str, sample: (SeriesKey, String)) -> bool {
        let (key, line) = sample;
        if self.seen.contains(&key) {
            return false;
        }
        let family = key.0.clone();
        self.seen.insert(key);
        self.families
            .entry(family)
            .or_insert_with(|| (help_text.to_string(), Vec::new()))
            .1
            .push(line);
        true
    }

    /// Add one sample of a JSON value: nothing for a value that is not a finite number.
    pub fn add(&mut self, name: &str, help_text: &str, labels: &Labels, value: &Value) {
        if let Some(n) = Exact::of(value) {
            self.add_exact(name, help_text, labels, &n);
        }
    }

    /// Add one sample of an exact number.
    pub fn add_exact(&mut self, name: &str, help_text: &str, labels: &Labels, value: &Exact) {
        if let Exact::Num(n) = value
            && !n.is_finite()
        {
            return;
        }
        self.put(help_text, Metrics::sample_exact(name, labels, value));
    }

    /// Add one sample of a number.
    pub fn add_num(&mut self, name: &str, help_text: &str, labels: &Labels, value: Num) {
        if let Some(sample) = Metrics::sample(name, labels, value) {
            self.put(help_text, sample);
        }
    }

    /// The exposition text: families sorted by name, each header then its samples; one final line feed.
    pub fn text(&self) -> String {
        let mut out: Vec<&str> = Vec::new();
        let mut headers = Vec::new();
        for (name, (help_text, _)) in &self.families {
            headers.push(Metrics::header(name, help_text));
        }
        for ((_, (_, samples)), header) in self.families.iter().zip(headers.iter()) {
            out.extend(header.lines());
            out.extend(samples.iter().map(String::as_str));
        }
        let mut text = out.join("\n");
        text.push('\n');
        text
    }
}

fn bool_num(b: bool) -> Num {
    Num::Int(i128::from(b))
}

fn get<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    doc.as_object().and_then(|m| m.get(key))
}

fn is_int(v: Option<&Value>) -> Option<i128> {
    match v.and_then(crate::json::number) {
        Some(Num::Int(i)) => Some(i),
        _ => None,
    }
}

/// `valid_status(doc, ident)`: a machine status.json of this identity, version 1, a known state and a time >= 0.
pub fn valid_status(doc: &Value, ident: &str) -> bool {
    get(doc, "kind").and_then(Value::as_str) == Some("machine")
        && is_int(get(doc, "schema_version")) == Some(1)
        && get(doc, "machine_id").and_then(Value::as_str) == Some(ident)
        && get(doc, "state")
            .and_then(Value::as_str)
            .is_some_and(|s| mm_decide::STATES.contains(&s))
        && Exact::of(get(doc, "time").unwrap_or(&Value::Null)).is_some_and(|t| t.float() >= 0.0)
}

/// `fresh(timestamp, now, limit)`: `-FUTURE_SKEW_S <= now - timestamp < limit`.
pub fn fresh(timestamp: Option<&Value>, now: f64, limit: f64) -> bool {
    timestamp.and_then(json::float_of).is_some_and(|t| {
        let age = now - t;
        -fleet::FUTURE_SKEW_S <= age && age < limit
    })
}

/// `mapping(value)`: the dict, or an empty one.
pub fn mapping(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    }
}

const READING_RATIOS: [(&str, &str, &str); 6] = [
    (
        "free_pct",
        "memory_available_ratio",
        "Available memory as a fraction of the effective memory limit.",
    ),
    (
        "cpu_pct",
        "cpu_busy_ratio",
        "CPU busy fraction over the sampler interval.",
    ),
    (
        "sys_pct",
        "cpu_system_ratio",
        "CPU system fraction over the sampler interval.",
    ),
    (
        "psi_some_pct",
        "memory_psi_some_ratio",
        "Memory PSI some avg10 fraction (Linux).",
    ),
    (
        "psi_full_pct",
        "memory_psi_full_ratio",
        "Memory PSI full avg10 fraction (Linux).",
    ),
    (
        "seg_pct",
        "compressor_segments_ratio",
        "Compressor segments used as a fraction of the limit (macOS).",
    ),
];

const QUEUE: [(&str, &str, &str); 5] = [
    ("slots", "queue_slots", "Actual queue slot count."),
    (
        "slots_would",
        "queue_slots_desired",
        "Controller desired slot count, including observe/dry mode.",
    ),
    (
        "busy",
        "queue_busy_slots",
        "Queue slots held by running work.",
    ),
    (
        "calls",
        "queue_running_calls",
        "Distinct queue calls holding slots.",
    ),
    (
        "waiting",
        "queue_waiting_jobs",
        "Jobs waiting in the queue.",
    ),
];

/// `machine_metrics(out, ident, doc, now, limit)`: one machine's series; true when its snapshot is valid and fresh.
pub fn machine_metrics(out: &mut Metrics, ident: &str, doc: &Value, now: f64, limit: f64) -> bool {
    let labels: Labels = vec![("machine_id".into(), Value::from(ident))];
    let valid = valid_status(doc, ident);
    let is_fresh = valid && fresh(get(doc, "time"), now, limit);
    out.add_num(
        "machine_status_fresh",
        "Whether the machine snapshot is valid and fresh.",
        &labels,
        bool_num(is_fresh),
    );
    if valid && let Some(t) = Exact::of(get(doc, "time").unwrap_or(&Value::Null)) {
        out.add_exact(
            "machine_status_timestamp_seconds",
            "Machine snapshot source time in Unix seconds.",
            &labels,
            &t,
        );
    }
    let state = if is_fresh {
        get(doc, "state")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN")
    } else {
        "UNKNOWN"
    };
    for name in mm_decide::STATES {
        out.add_num(
            "machine_state",
            "Current machine state (one hot); stale snapshots are UNKNOWN.",
            &with(&labels, "state", Value::from(name)),
            bool_num(state == name),
        );
    }
    if !is_fresh {
        return false;
    }
    if let Some(mode) = get(doc, "mode")
        .and_then(Value::as_str)
        .filter(|m| MODES.contains(m))
    {
        for name in MODES {
            out.add_num(
                "machine_mode",
                "Current supervisor mode (one hot).",
                &with(&labels, "mode", Value::from(name)),
                bool_num(mode == name),
            );
        }
    }
    let mut gauge =
        |name: &str, help_text: &str, value: Option<&Value>, scale: Num, percent: bool| {
            if let Some(v) = value.and_then(Exact::of)
                && v.float() >= 0.0
                && (!percent || v.at_most(100))
                && let Some(product) = v.mul(scale)
            {
                out.add_exact(name, help_text, &labels, &product);
            }
        };
    let readings = mapping(get(doc, "readings"));
    let facts = mapping(get(doc, "facts"));
    for (key, name, help_text) in READING_RATIOS {
        gauge(name, help_text, readings.get(key), Num::Float(0.01), true);
    }
    let mib = Num::Int(1 << 20);
    for (key, name) in [
        ("swap_used_mb", "swap_used_bytes"),
        ("swap_total_mb", "swap_size_bytes"),
        ("comp_mb", "compressor_bytes"),
    ] {
        gauge(name, "Memory size in bytes.", readings.get(key), mib, false);
    }
    let one = Num::Int(1);
    gauge(
        "memory_pressure_level",
        "Platform memory pressure level.",
        readings.get("pressure"),
        one,
        false,
    );
    gauge(
        "load5",
        "Five minute system load average.",
        readings.get("load5"),
        one,
        false,
    );
    gauge(
        "memory_size_bytes",
        "Effective machine memory size in bytes.",
        facts.get("ram_mb"),
        mib,
        false,
    );
    gauge(
        "cpu_cores",
        "Machine logical CPU cores.",
        facts.get("cores"),
        one,
        false,
    );
    gauge(
        "storage_size_bytes",
        "Main filesystem total size in bytes.",
        facts.get("disk_gb_total"),
        Num::Float(1e9),
        false,
    );
    gauge(
        "storage_available_bytes",
        "Main filesystem space available to the supervisor in bytes.",
        get(doc, "disk_gb"),
        Num::Float(1e9),
        false,
    );
    for (key, name, help_text) in QUEUE {
        gauge(name, help_text, get(doc, key), one, false);
    }
    let alerts = mapping(get(doc, "alerts"));
    for level in ["ACTION", "ATTENTION", "INFO"] {
        // `type(count) is int and count >= 0`, of any size
        let count = alerts
            .get(level)
            .and_then(Exact::of)
            .filter(|c| !matches!(c, Exact::Num(Num::Float(_))) && c.float() >= 0.0);
        if let Some(count) = count {
            out.add_exact(
                "alerts_active",
                "Active alerts by level.",
                &with(&labels, "level", Value::from(level)),
                &count,
            );
        }
    }
    true
}

/// One machine's storage input for the exporter: `(machine id, validated snapshot or None, fresh)`.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageEntry {
    pub machine_id: String,
    pub snapshot: Option<Value>,
    pub fresh: bool,
}

const SNAPSHOT_HELP: &str = "Whether the cached document has valid identity and envelope fields.";

/// `render(ident, status, resources, peers, now, settings, storage=...)`: pure snapshot rendering. `status` and
/// `resources` are the decoded files (`Value::Null` for none); peers are `(configured id, validated cached status
/// or None)`. Returns the exposition text and whether the local status is fresh.
pub fn render(
    ident: &str,
    status: &Value,
    resources: &Value,
    peers: &[(String, Option<Value>)],
    now: f64,
    s: &Settings,
    storage: &[StorageEntry],
) -> Result<(String, bool), MmError> {
    render_limited(
        ident,
        status,
        resources,
        peers,
        now,
        s,
        storage,
        &prometheus_storage::Limits::default(),
    )
}

/// [`render`] under other storage byte targets (the test seam for the patched `STORAGE_TEXT_BYTES` and
/// `RESPONSE_TEXT_BYTES`).
#[doc(hidden)]
#[allow(clippy::too_many_arguments)] // render's arguments plus the seam
pub fn render_limited(
    ident: &str,
    status: &Value,
    resources: &Value,
    peers: &[(String, Option<Value>)],
    now: f64,
    s: &Settings,
    storage: &[StorageEntry],
    limits: &prometheus_storage::Limits,
) -> Result<(String, bool), MmError> {
    let limit = s.num("other.status_fresh_s")?;
    let mut out = Metrics::new();
    let source = |name: &str| -> Labels { vec![("source".into(), Value::from(name))] };
    out.add_num(
        "snapshot_valid",
        SNAPSHOT_HELP,
        &source("status"),
        bool_num(valid_status(status, ident)),
    );
    let local_fresh = machine_metrics(&mut out, ident, status, now, limit);
    for (peer, snapshot) in peers {
        machine_metrics(
            &mut out,
            peer,
            snapshot.as_ref().unwrap_or(&Value::Null),
            now,
            limit,
        );
    }
    let doc = mapping(Some(resources));
    let time = doc.get("time").cloned().unwrap_or(Value::Null);
    let valid = doc.get("kind").and_then(Value::as_str) == Some("resources")
        && is_int(doc.get("schema_version")) == Some(1)
        && doc.get("machine_id").and_then(Value::as_str) == Some(ident)
        && Exact::of(&time).is_some_and(|t| t.float() >= 0.0)
        && matches!(doc.get("resources"), Some(Value::Array(_)));
    out.add_num(
        "snapshot_valid",
        SNAPSHOT_HELP,
        &source("resources"),
        bool_num(valid),
    );
    let records = if valid {
        mm_decide::cap_records(doc.get("resources").unwrap_or(&Value::Null), &time)
    } else {
        Vec::new()
    };
    for rec in &records {
        let Value::Object(rec) = rec else { continue };
        let mut with_time = rec.clone();
        with_time.insert("time".into(), time.clone());
        let row = mm_decide::resource_row(&Value::Object(with_time), now, s)?;
        let rv = |k: &str| row.get(k).cloned().unwrap_or(Value::Null);
        if !py::truthy(&rv("resource")) || !py::truthy(&rv("id")) {
            continue;
        }
        // Mask full ids before resource_row truncates text, including the parent scope for duplicate runner names.
        let location = rv("location");
        let labels: Labels = vec![
            ("machine_id".into(), Value::from(ident)),
            ("resource".into(), rv("resource")),
            ("id".into(), rec.get("id").cloned().unwrap_or(Value::Null)),
            (
                "parent".into(),
                rec.get("parent")
                    .cloned()
                    .unwrap_or_else(|| Value::from("")),
            ),
            (
                "location".into(),
                if py::truthy(&location) {
                    location
                } else {
                    Value::from("")
                },
            ),
        ];
        let read = rec.get("read_time").filter(|v| !v.is_null());
        let is_fresh = py::truthy(&rv("fresh"))
            && fresh(Some(&time), now, limit)
            && read.is_none_or(|r| {
                Exact::of(r).is_some_and(|t| t.float() <= now + fleet::FUTURE_SKEW_S)
            });
        out.add_num(
            "resource_fresh",
            "Whether a resource record and its source read are fresh.",
            &labels,
            bool_num(is_fresh),
        );
        let state = if is_fresh {
            rv("state")
        } else {
            Value::from("UNKNOWN")
        };
        let state = state.as_str().filter(|s| mm_decide::STATES.contains(s));
        if let Some(state) = state {
            for name in mm_decide::STATES {
                out.add_num(
                    "resource_state",
                    "Resource state (one hot); stale records are UNKNOWN.",
                    &with(&labels, "state", Value::from(name)),
                    bool_num(state == name),
                );
            }
        }
        if !is_fresh || state == Some("UNKNOWN") {
            continue;
        }
        let unit = rv("unit");
        if py::truthy(&unit) {
            for field in ["total", "left", "reserve"] {
                out.add(
                    &format!("resource_capacity_{field}"),
                    "Resource capacity in its native unit.",
                    &with(&labels, "unit", unit.clone()),
                    &rv(field),
                );
            }
        }
        for field in ["running", "queued"] {
            out.add(
                &format!("resource_{field}"),
                "Resource load count.",
                &labels,
                &rv(field),
            );
        }
        for (key, value) in &row {
            if !mm_decide::FIXED.contains(&key.as_str()) && mm_decide::is_value_key(key) {
                let value = match value {
                    Value::Bool(b) => Value::from(i64::from(*b)),
                    other => other.clone(),
                };
                out.add(
                    "resource_value",
                    "Numeric resource value in the key's documented native unit.",
                    &with(&labels, "key", Value::from(key.as_str())),
                    &value,
                );
            }
        }
    }
    if !storage.is_empty() {
        // storage gets what legacy text leaves under the response target, never more than its own budget
        let legacy = out.text().len();
        if prometheus_storage::fits_in(legacy, storage.len(), limits) {
            // else no storage line at all: legacy output stays whole
            let mut budget = prometheus_storage::budget_in(legacy, limits);
            prometheus_storage::add_all(&mut out, storage, &mut budget);
        }
    }
    Ok((out.text(), local_fresh))
}

/// `export(profile, settings, now)`: read status.json, resources.json, the fleet cache and the storage snapshots
/// from the data folder `data`, then [`render`]. An unreadable storage cache never hides the other metrics; a bad
/// profile is an error (as the Python raises).
pub fn export(
    profile: &Map<String, Value>,
    data: &Path,
    s: &Settings,
    now: f64,
) -> Result<(String, bool), MmError> {
    let status = read_snapshot(&data.join("status.json"), STATUS_BYTES).unwrap_or(Value::Null);
    let resources =
        read_snapshot(&data.join("resources.json"), RESOURCE_BYTES).unwrap_or(Value::Null);
    let peers = fleet::cached_statuses(profile, data, now)?;
    let storage = storage_fleet::exported_snapshots(profile, data, now)?;
    let ident = mm_base::profile::machine_id(Some(profile));
    render(&ident, &status, &resources, &peers, now, s, &storage)
}
