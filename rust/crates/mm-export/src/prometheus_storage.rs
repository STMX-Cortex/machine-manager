// SPDX-License-Identifier: Apache-2.0
//! `core/mmprometheus_storage.py`: Prometheus storage families from fleet storage snapshots; pure.
//!
//! Callers pass `(machine_id, snapshot or None, fresh)` entries from a validating reader. This renderer stays
//! defensive anyway: malformed rows are skipped, unknown values are absent (never zero), and a stale or missing
//! snapshot exports only freshness 0, its source time when known, and UNKNOWN inventory state. Each filesystem
//! and device is its own series; nothing is summed.
//!
//! Storage text has one byte budget per exposition, filled in entry order (local first, then peers):
//! `min(STORAGE_TEXT_BYTES, RESPONSE_TEXT_BYTES - legacy bytes)`, never negative. A machine whose filesystem/device
//! series would exceed it exports none of them and reports `storage_export_complete 0`.

use std::collections::HashSet;

use mm_storage::num::Num;
use serde_json::{Map, Value};

use crate::prometheus::{Labels, Metrics, SeriesKey, StorageEntry, with};

/// `mmstorage.RECORDS_MAX`: devices and filesystems, independently.
pub const ROWS_MAX: usize = 128;
/// At most half of mm serve's 16 MiB response cap.
pub const STORAGE_TEXT_BYTES: usize = 8 << 20;
/// Whole-exposition target: 1 MiB headroom under the mm serve/Prometheus 16 MiB caps.
pub const RESPONSE_TEXT_BYTES: usize = 15 << 20;
/// Per machine: 9 always-emitted lines with a 120-character (up to 4-byte UTF-8) machine_id label.
pub const STATE_RESERVE_BYTES: usize = 8192;
/// Inventory states.
pub const STATES: [&str; 3] = ["OK", "PARTIAL", "UNKNOWN"];
/// Device rate scopes.
pub const SCOPES: [&str; 2] = ["whole_device", "driver"];
/// (capacity key, metric suffix, help).
pub const CAPACITY: [(&str, &str, &str); 4] = [
    ("total_bytes", "size_bytes", "Filesystem size in bytes."),
    (
        "free_bytes",
        "free_bytes",
        "Filesystem unallocated bytes, including reserved space.",
    ),
    (
        "available_bytes",
        "available_bytes",
        "Filesystem bytes available to the collecting account.",
    ),
    (
        "used_bytes",
        "used_bytes",
        "Filesystem size minus free bytes.",
    ),
];
/// (rate key, metric suffix, help).
pub const RATES: [(&str, &str, &str); 4] = [
    (
        "read_bytes_per_s",
        "read_bytes_per_second",
        "Device read bytes per second over the sample interval.",
    ),
    (
        "write_bytes_per_s",
        "write_bytes_per_second",
        "Device write bytes per second over the sample interval.",
    ),
    (
        "read_ops_per_s",
        "read_ops_per_second",
        "Device completed read operations per second over the sample interval.",
    ),
    (
        "write_ops_per_s",
        "write_ops_per_second",
        "Device completed write operations per second over the sample interval.",
    ),
];
/// The completeness family: (name, help).
pub const COMPLETE: (&str, &str) = (
    "storage_export_complete",
    "Whether every filesystem and device series of a fresh snapshot fit the storage byte budget (1/0).",
);

fn number(value: Option<&Value>) -> Option<Num> {
    value
        .and_then(crate::json::number)
        .filter(|n| n.is_finite() && matches!(n.cmp_exact(Num::Int(0)), Some(o) if o.is_ge()))
}

fn text(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::String(s)) if !s.is_empty())
}

fn uint(value: Option<&Value>) -> Option<Num> {
    match value.and_then(crate::json::number) {
        Some(Num::Int(i)) if i >= 0 => Some(Num::Int(i)),
        _ => None,
    }
}

fn record<'a>(
    snapshot: &'a Map<String, Value>,
    key: &str,
    ident: &str,
) -> Option<&'a Map<String, Value>> {
    let doc = snapshot.get(key)?.as_object()?;
    let ok = doc.get("machine_id").and_then(Value::as_str) == Some(ident)
        && doc
            .get("state")
            .and_then(Value::as_str)
            .is_some_and(|s| STATES.contains(&s));
    ok.then_some(doc)
}

fn rows<'a>(doc: Option<&'a Map<String, Value>>, key: &str) -> Vec<&'a Map<String, Value>> {
    let Some(doc) = doc else { return Vec::new() };
    if doc.get("state").and_then(Value::as_str) == Some("UNKNOWN") {
        return Vec::new();
    }
    match doc.get(key) {
        Some(Value::Array(rows)) => rows
            .iter()
            .take(ROWS_MAX)
            .filter_map(Value::as_object)
            .collect(),
        _ => Vec::new(),
    }
}

/// Encoded storage exposition bytes (sample lines plus new family headers) shared by all machines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    pub limit: usize,
    pub used: usize,
    /// Completeness families already paid for.
    pub headers: HashSet<String>,
    /// Completeness series already paid for.
    pub reserved: HashSet<SeriesKey>,
}

impl Budget {
    /// `Budget(limit)`; None = [`STORAGE_TEXT_BYTES`].
    pub fn new(limit: Option<usize>) -> Budget {
        Budget {
            limit: limit.unwrap_or(STORAGE_TEXT_BYTES),
            used: 0,
            headers: HashSet::new(),
            reserved: HashSet::new(),
        }
    }
}

/// Test seams: the byte targets the Python tests patch (`STORAGE_TEXT_BYTES`, `RESPONSE_TEXT_BYTES`), passed to
/// [`crate::prometheus::render_limited`] so that tests running in parallel never share them. The default is the
/// crate's constants.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `STORAGE_TEXT_BYTES`.
    pub storage_text_bytes: usize,
    /// `RESPONSE_TEXT_BYTES`.
    pub response_text_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            storage_text_bytes: STORAGE_TEXT_BYTES,
            response_text_bytes: RESPONSE_TEXT_BYTES,
        }
    }
}

/// Whether storage may be added at all: its always-emitted state lines must also stay under the target.
pub fn fits(legacy_bytes: usize, machines: usize) -> bool {
    fits_in(legacy_bytes, machines, &Limits::default())
}

/// [`fits`] under the given limits.
#[doc(hidden)]
pub fn fits_in(legacy_bytes: usize, machines: usize, limits: &Limits) -> bool {
    legacy_bytes.saturating_add(STATE_RESERVE_BYTES.saturating_mul(machines.saturating_add(1)))
        <= limits.response_text_bytes
}

/// The storage budget left beside `legacy_bytes` of already-rendered exposition text.
pub fn budget_for(legacy_bytes: usize) -> Budget {
    budget_in(legacy_bytes, &Limits::default())
}

/// [`budget_for`] under the given limits.
#[doc(hidden)]
pub fn budget_in(legacy_bytes: usize, limits: &Limits) -> Budget {
    Budget::new(Some(
        limits
            .storage_text_bytes
            .min(limits.response_text_bytes.saturating_sub(legacy_bytes)),
    ))
}

/// One machine's measurement samples, collected so that their size is known before any is exported.
#[derive(Debug, Default)]
struct Pending {
    samples: Vec<(&'static str, (SeriesKey, String))>,
}

impl Pending {
    fn add(&mut self, name: &str, help_text: &'static str, labels: &Labels, value: Num) {
        if let Some(sample) = Metrics::sample(name, labels, value) {
            self.samples.push((help_text, sample));
        }
    }
}

fn size(
    out: &Metrics,
    help_text: &str,
    key: &SeriesKey,
    line: &str,
    families: &mut HashSet<String>,
) -> usize {
    let mut n = line.len().saturating_add(1);
    if !out.families.contains_key(&key.0) && !families.contains(&key.0) {
        families.insert(key.0.clone());
        n = n.saturating_add(Metrics::header(&key.0, help_text).len());
    }
    n
}

fn put(
    out: &mut Metrics,
    budget: &mut Budget,
    name: &str,
    help_text: &str,
    labels: &Labels,
    value: Num,
    counted: bool,
) {
    if let Some((key, line)) = Metrics::sample(name, labels, value) {
        let n = size(out, help_text, &key, &line, &mut HashSet::new());
        if out.put(help_text, (key, line)) && counted {
            budget.used = budget.used.saturating_add(n);
        }
    }
}

fn filesystem(out: &mut Pending, ident: &str, row: &Map<String, Value>) {
    let group = row.get("capacity_group").filter(|g| !g.is_null());
    let mounts = match row.get("mounts") {
        Some(Value::Array(m)) if !m.is_empty() && m.iter().all(|x| text(Some(x))) => {
            m.iter().filter_map(Value::as_str).collect::<Vec<_>>()
        }
        _ => return,
    };
    let Some(Value::Object(cap)) = row.get("capacity") else {
        return;
    };
    if !(text(row.get("id")) && text(row.get("fs_type")) && group.is_none_or(|g| text(Some(g)))) {
        return;
    }
    let known = row.get("capacity_reason").is_none_or(Value::is_null);
    if known && !CAPACITY.iter().all(|(k, _, _)| uint(cap.get(*k)).is_some()) {
        return; // a "known" reading with a missing value is malformed, not partially known
    }
    let Some(mount) = mounts.iter().min() else {
        return;
    };
    let labels: Labels = vec![
        ("machine_id".into(), Value::from(ident)),
        (
            "filesystem_id".into(),
            row.get("id").cloned().unwrap_or(Value::Null),
        ),
        ("mount".into(), Value::from(*mount)),
        (
            "fs_type".into(),
            row.get("fs_type").cloned().unwrap_or(Value::Null),
        ),
        (
            "capacity_group".into(),
            group.cloned().unwrap_or_else(|| Value::from("")),
        ),
    ];
    out.add(
        "storage_filesystem_capacity_known",
        "Whether every filesystem capacity value is known (1/0).",
        &labels,
        Num::Int(i128::from(known)),
    );
    for (key, name, help_text) in CAPACITY {
        if let Some(v) = uint(cap.get(key)) {
            out.add(&format!("storage_filesystem_{name}"), help_text, &labels, v);
        }
    }
    if let Some(Value::Bool(ro)) = row.get("read_only") {
        out.add(
            "storage_filesystem_read_only",
            "Whether the selected filesystem aliases are read-only (1/0).",
            &labels,
            Num::Int(i128::from(*ro)),
        );
    }
}

fn device(out: &mut Pending, ident: &str, row: &Map<String, Value>) {
    let Some(Value::Object(rates)) = row.get("rates") else {
        return;
    };
    let scope_ok = row
        .get("scope")
        .and_then(Value::as_str)
        .is_some_and(|s| SCOPES.contains(&s));
    if !(text(row.get("id")) && text(row.get("name")) && scope_ok) {
        return;
    }
    let known = row.get("rate_reason").is_none_or(Value::is_null);
    if known
        && !RATES
            .iter()
            .all(|(k, _, _)| number(rates.get(*k)).is_some())
    {
        return;
    }
    let labels: Labels = vec![
        ("machine_id".into(), Value::from(ident)),
        (
            "device_id".into(),
            row.get("id").cloned().unwrap_or(Value::Null),
        ),
        (
            "device".into(),
            row.get("name").cloned().unwrap_or(Value::Null),
        ),
        (
            "scope".into(),
            row.get("scope").cloned().unwrap_or(Value::Null),
        ),
    ];
    out.add(
        "storage_device_rates_known",
        "Whether the device I/O rates are known (1/0).",
        &labels,
        Num::Int(i128::from(known)),
    );
    if known {
        for (key, name, help_text) in RATES {
            if let Some(v) = number(rates.get(key)) {
                out.add(&format!("storage_device_{name}"), help_text, &labels, v);
            }
        }
    }
}

/// The fresh sub-records of one machine (`capacity`, `io`), each None when absent or invalid.
#[derive(Debug, Clone, Default)]
pub struct Docs {
    pub capacity: Option<Map<String, Value>>,
    pub io: Option<Map<String, Value>>,
}

/// Freshness, time and inventory state (always exported); returns the fresh sub-records or None.
fn state(
    out: &mut Metrics,
    budget: &mut Budget,
    machine_id: &str,
    snapshot: Option<&Value>,
    fresh: bool,
) -> Option<Docs> {
    let labels: Labels = vec![("machine_id".into(), Value::from(machine_id))];
    let snapshot = snapshot
        .and_then(Value::as_object)
        .filter(|s| s.get("machine_id").and_then(Value::as_str) == Some(machine_id));
    let is_fresh = fresh && snapshot.is_some();
    put(
        out,
        budget,
        "storage_snapshot_fresh",
        "Whether the storage snapshot is valid and fresh.",
        &labels,
        Num::Int(i128::from(is_fresh)),
        true,
    );
    if let Some(t) = snapshot.and_then(|s| number(s.get("time"))) {
        put(
            out,
            budget,
            "storage_snapshot_timestamp_seconds",
            "Storage snapshot source time in Unix seconds.",
            &labels,
            t,
            true,
        );
    }
    let docs = Docs {
        capacity: snapshot
            .filter(|_| is_fresh)
            .and_then(|s| record(s, "capacity", machine_id))
            .cloned(),
        io: snapshot
            .filter(|_| is_fresh)
            .and_then(|s| record(s, "io", machine_id))
            .cloned(),
    };
    for (source, doc) in [("capacity", &docs.capacity), ("io", &docs.io)] {
        let st = doc
            .as_ref()
            .and_then(|d| d.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN");
        for name in STATES {
            let l = with(
                &with(&labels, "source", Value::from(source)),
                "state",
                Value::from(name),
            );
            put(
                out,
                budget,
                "storage_inventory_state",
                "Storage inventory state (one hot); stale snapshots are UNKNOWN.",
                &l,
                Num::Int(i128::from(st == name)),
                true,
            );
        }
    }
    if !is_fresh {
        return None;
    }
    if let Some((key, line)) = Metrics::sample(COMPLETE.0, &labels, Num::Int(0))
        && !out.seen.contains(&key)
        && !budget.reserved.contains(&key)
    {
        // reserved now (header once), exported after measurement
        let mut headers = std::mem::take(&mut budget.headers);
        let n = size(out, COMPLETE.1, &key, &line, &mut headers);
        budget.headers = headers;
        budget.reserved.insert(key);
        budget.used = budget.used.saturating_add(n);
    }
    Some(docs)
}

/// All of one fresh machine's filesystem/device series if they fit the remaining budget, else none.
fn measure(out: &mut Metrics, budget: &mut Budget, machine_id: &str, docs: &Docs) -> bool {
    let mut pending = Pending::default();
    for row in rows(docs.capacity.as_ref(), "filesystems") {
        filesystem(&mut pending, machine_id, row);
    }
    for row in rows(docs.io.as_ref(), "devices") {
        device(&mut pending, machine_id, row);
    }
    let mut keys = HashSet::new();
    let mut families = HashSet::new();
    let mut total: usize = 0;
    for (help_text, (key, line)) in &pending.samples {
        if !out.seen.contains(key) && !keys.contains(key) {
            keys.insert(key.clone());
            total = total.saturating_add(size(out, help_text, key, line, &mut families));
        }
    }
    let complete = total == 0 || budget.used.saturating_add(total) <= budget.limit;
    if complete {
        for (help_text, sample) in pending.samples {
            out.put(help_text, sample);
        }
        budget.used = budget.used.saturating_add(total);
    }
    let labels: Labels = vec![("machine_id".into(), Value::from(machine_id))];
    put(
        out,
        budget,
        COMPLETE.0,
        COMPLETE.1,
        &labels,
        Num::Int(i128::from(complete)),
        false,
    );
    complete
}

/// `add(out, machine_id, snapshot, fresh, budget)`: one machine's storage series; whether measurements were
/// exported.
pub fn add(
    out: &mut Metrics,
    machine_id: &str,
    snapshot: Option<&Value>,
    fresh: bool,
    budget: &mut Budget,
) -> bool {
    match state(out, budget, machine_id, snapshot, fresh) {
        Some(docs) => measure(out, budget, machine_id, &docs),
        None => false,
    }
}

/// `add_all(out, storage, budget)`: every machine's state series first, then measurements while the budget lasts.
pub fn add_all(out: &mut Metrics, storage: &[StorageEntry], budget: &mut Budget) {
    let states: Vec<(&str, Option<Docs>)> = storage
        .iter()
        .map(|e| {
            (
                e.machine_id.as_str(),
                state(out, budget, &e.machine_id, e.snapshot.as_ref(), e.fresh),
            )
        })
        .collect();
    for (machine_id, docs) in states {
        if let Some(docs) = docs {
            measure(out, budget, machine_id, &docs);
        }
    }
}
