// SPDX-License-Identifier: Apache-2.0
//! `core/mmstorage_io.py`: the pure device I/O contract and its rate arithmetic (STORAGE.md,
//! `schemas/storage-io.schema.json`, `schemas/storage-snapshot.schema.json`). No discovery, command, cache or control.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::StorageError;
use crate::model::{
    self, REASONS, RECORDS_MAX, Tok, field, has_keys, ident_ok, one_of, text_ok, token,
};
use crate::num::{self, Num, SAFE_INT_MAX};
use mm_base::pyjson;

/// 2**64 - 1.
pub const MAX_COUNTER: u64 = u64::MAX;
pub const COUNTERS: [&str; 4] = ["read_bytes", "write_bytes", "read_ops", "write_ops"];
pub const RATE_KEYS: [&str; 4] = [
    "read_bytes_per_s",
    "write_bytes_per_s",
    "read_ops_per_s",
    "write_ops_per_s",
];
pub const RATE_REASONS: [&str; 10] = [
    "unsupported",
    "permission_denied",
    "timeout",
    "read_failed",
    "invalid_data",
    "truncated",
    "baseline_missing",
    "counter_reset",
    "identity_changed",
    "interval_invalid",
];
pub const SCOPES: [&str; 2] = ["whole_device", "driver"];
/// The schema maximum: a full uint64 delta over the 1 ms minimum interval, `MAX_COUNTER * 1000`.
pub const RATE_MAX: Num = Num::Int(18_446_744_073_709_551_615_000);
/// 2**63 - 1: the bound of a `monotonic_ns` value.
const NS_MAX: i128 = 9_223_372_036_854_775_807;
/// The rate interval bounds, seconds.
pub const INTERVAL_MIN: Num = Num::Float(0.001);
pub const INTERVAL_MAX: Num = Num::Int(60);
/// The requested interval bounds, seconds.
pub const REQUESTED_MIN: Num = Num::Float(0.1);
pub const REQUESTED_MAX: Num = Num::Int(30);

/// The four cumulative counters of one device; `None` is a counter the source could not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    pub read_ops: Option<u64>,
    pub write_ops: Option<u64>,
}

impl Counters {
    /// Python `counters(...)`: every value of a `u64` is in range, so this cannot fail.
    pub fn new(
        read_bytes: Option<u64>,
        write_bytes: Option<u64>,
        read_ops: Option<u64>,
        write_ops: Option<u64>,
    ) -> Counters {
        Counters {
            read_bytes,
            write_bytes,
            read_ops,
            write_ops,
        }
    }

    /// The values in [`COUNTERS`] order.
    pub fn values(&self) -> [Option<u64>; 4] {
        [
            self.read_bytes,
            self.write_bytes,
            self.read_ops,
            self.write_ops,
        ]
    }

    /// Python `_counters(value)`: an object with exactly the four keys, each `null` or an int `0..=MAX_COUNTER`.
    pub fn from_value(value: &Value) -> Option<Counters> {
        let m = has_keys(value, &COUNTERS)?;
        let get = |k: &str| -> Option<Option<u64>> {
            let v = field(m, k);
            if v.is_null() {
                return Some(None);
            }
            num::int_in(v, 0, i128::from(MAX_COUNTER))
                .and_then(|i| u64::try_from(i).ok())
                .map(Some)
        };
        Some(Counters::new(
            get("read_bytes")?,
            get("write_bytes")?,
            get("read_ops")?,
            get("write_ops")?,
        ))
    }

    /// The Python dict, keys in [`COUNTERS`] order.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        for (k, v) in COUNTERS.iter().zip(self.values()) {
            m.insert((*k).to_owned(), v.map_or(Value::Null, Value::from));
        }
        Value::Object(m)
    }

    fn any_missing(&self) -> bool {
        self.values().iter().any(Option::is_none)
    }
}

/// Four rates per second, in [`RATE_KEYS`] order.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rates {
    pub read_bytes_per_s: f64,
    pub write_bytes_per_s: f64,
    pub read_ops_per_s: f64,
    pub write_ops_per_s: f64,
}

/// Python's `{'rates': ..., 'reason': ...}`: `rates` is `None` when every rate is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RateResult {
    pub rates: Option<Rates>,
    /// One of [`RATE_REASONS`], or `None` when the rates are available.
    pub reason: Option<&'static str>,
}

impl RateResult {
    fn unavailable(reason: Option<&'static str>) -> RateResult {
        RateResult {
            rates: None,
            reason,
        }
    }

    /// The rates as Python's `rates` gives them: a rate outside `0..=RATE_MAX` (a non-finite one too, never made
    /// by [`rates`]) makes every rate unavailable with reason `invalid_data`, as `rates` does for such a value.
    fn checked(&self) -> RateResult {
        match self.rates {
            Some(r)
                if [
                    r.read_bytes_per_s,
                    r.write_bytes_per_s,
                    r.read_ops_per_s,
                    r.write_ops_per_s,
                ]
                .iter()
                .any(|f| !num::in_range(Num::Float(*f), Num::Int(0), RATE_MAX)) =>
            {
                RateResult::unavailable(Some("invalid_data"))
            }
            _ => *self,
        }
    }

    /// The `rates` dict alone (four `null`s when unavailable); see [`RateResult::to_value`].
    pub fn rates_value(&self) -> Value {
        let checked = self.checked();
        let values = checked.rates.map(|r| {
            [
                r.read_bytes_per_s,
                r.write_bytes_per_s,
                r.read_ops_per_s,
                r.write_ops_per_s,
            ]
        });
        let mut m = Map::new();
        for (n, k) in RATE_KEYS.iter().enumerate() {
            // A checked rate is finite, so float_value cannot fail; the None arm is never taken.
            let v = values
                .as_ref()
                .and_then(|a| a.get(n))
                .and_then(|f| pyjson::float_value(*f).ok())
                .unwrap_or(Value::Null);
            m.insert((*k).to_owned(), v);
        }
        Value::Object(m)
    }

    /// The Python dict `{'rates': {...}, 'reason': ...}`. Every rate is finite and in range: a value outside
    /// `0..=RATE_MAX` gives the `invalid_data` result of Python's `rates`, never `null` in place of a number.
    pub fn to_value(&self) -> Value {
        let checked = self.checked();
        json!({"rates": checked.rates_value(), "reason": checked.reason})
    }
}

/// A computed float as JSON (`pyjson::float_value`): a non-finite one is an error, never `null`.
fn float_json(f: f64) -> Result<Value, StorageError> {
    Num::Float(f).to_value()
}

/// The `&'static str` of a known reason ([`RATE_REASONS`] includes every storage reason).
pub fn static_reason(reason: &str) -> Option<&'static str> {
    RATE_REASONS.iter().copied().find(|r| *r == reason)
}

/// Python `delta / elapsed_s`: int / int is correctly rounded; int / float converts the int to float first.
fn per_second(delta: u64, elapsed_s: Num) -> Option<f64> {
    match elapsed_s {
        Num::Float(f) => Some(delta as f64 / f),
        Num::Int(i) => num::int_true_div(delta, u64::try_from(i).ok()?),
    }
}

/// Python `rates(before, after, elapsed_s)` for typed counters (always valid, so it cannot fail). All rates are
/// unavailable on any reset or missing counter; an idle zero is a valid rate.
pub fn rates(before: Option<&Counters>, after: &Counters, elapsed_s: Num) -> RateResult {
    if !num::in_range(elapsed_s, INTERVAL_MIN, INTERVAL_MAX) {
        return RateResult::unavailable(Some("interval_invalid"));
    }
    let Some(before) = before else {
        return RateResult::unavailable(Some("baseline_missing"));
    };
    let pairs: Vec<(Option<u64>, Option<u64>)> =
        before.values().into_iter().zip(after.values()).collect();
    let mut deltas = [0u64; 4];
    for (slot, pair) in deltas.iter_mut().zip(&pairs) {
        let (Some(b), Some(a)) = pair else {
            return RateResult::unavailable(Some("read_failed"));
        };
        *slot = a.saturating_sub(*b);
    }
    if pairs
        .iter()
        .any(|p| matches!(p, (Some(b), Some(a)) if a < b))
    {
        return RateResult::unavailable(Some("counter_reset"));
    }
    let mut values = [0f64; 4];
    for (out, delta) in values.iter_mut().zip(deltas) {
        match per_second(delta, elapsed_s) {
            // float rounding at the uint64 / 1 ms edge; never an unbounded rate
            Some(v) if num::in_range(Num::Float(v), Num::Int(0), RATE_MAX) => *out = v,
            _ => return RateResult::unavailable(Some("invalid_data")),
        }
    }
    let [
        read_bytes_per_s,
        write_bytes_per_s,
        read_ops_per_s,
        write_ops_per_s,
    ] = values;
    RateResult {
        rates: Some(Rates {
            read_bytes_per_s,
            write_bytes_per_s,
            read_ops_per_s,
            write_ops_per_s,
        }),
        reason: None,
    }
}

/// Python `rates(before, after, elapsed_s)` on JSON values, with its order of checks: a bad interval wins over
/// bad counters; bad counters are an error. `before` may be `null`.
pub fn rates_value(
    before: &Value,
    after: &Value,
    elapsed_s: &Value,
) -> Result<RateResult, StorageError> {
    let Some(elapsed) =
        Num::from_value(elapsed_s).filter(|n| num::in_range(*n, INTERVAL_MIN, INTERVAL_MAX))
    else {
        return Ok(RateResult::unavailable(Some("interval_invalid")));
    };
    let bad = StorageError("invalid I/O rate counters");
    let after = Counters::from_value(after).ok_or(bad.clone())?;
    let before = if before.is_null() {
        None
    } else {
        Some(Counters::from_value(before).ok_or(bad)?)
    };
    Ok(rates(before.as_ref(), &after, elapsed))
}

/// The text test of `_safe`: `mmtext.mask(value) == value`.
fn mask_keeps(value: &str) -> bool {
    mm_base::text::mask(value) == value
}

/// Python `_safe(value, limit)`: valid text that `mmtext.mask` leaves unchanged.
pub fn safe(value: &str, limit: usize) -> bool {
    text_ok(value, limit) && mask_keeps(value)
}

/// [`safe`] for a JSON value.
pub fn safe_value(value: &Value, limit: usize) -> bool {
    value.as_str().is_some_and(|s| safe(s, limit))
}

fn ns_value(value: &Value) -> Option<i128> {
    num::int_in(value, 0, NS_MAX)
}

/// Python `_id(snapshot, row)`: the session id of a snapshot row. Without a generation there is no continuity
/// claim, and the snapshot's sample time keeps the id apart. Needs the string fields to be strings.
pub fn device_id(
    boot: &str,
    domain: &str,
    monotonic_ns: i128,
    scope: &str,
    key: &str,
    generation: Option<&str>,
) -> Result<String, StorageError> {
    let generation_tok = generation.map_or(Tok::Null, Tok::Str);
    let ns_tok = if generation.is_none() {
        Tok::Int(monotonic_ns)
    } else {
        Tok::Null
    };
    let value = token(&[
        Tok::Str(boot),
        Tok::Str(domain),
        Tok::Str(scope),
        Tok::Str(key),
        generation_tok,
        ns_tok,
    ]);
    model::storage_id("device", "session", &value)
}

/// [`device_id`] for a snapshot and a row already checked by [`snapshot_valid`]'s field tests.
fn row_id(snapshot: &Value, row: &Value) -> Result<String, StorageError> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let bad = StorageError("invalid storage identity value");
    let boot = s(snapshot, "boot").ok_or(bad.clone())?;
    let domain = s(snapshot, "domain").ok_or(bad.clone())?;
    let ns = snapshot
        .get("monotonic_ns")
        .and_then(ns_value)
        .ok_or(bad.clone())?;
    let scope = s(row, "scope").ok_or(bad.clone())?;
    let key = s(row, "key").ok_or(bad)?;
    let generation = s(row, "generation");
    device_id(&boot, &domain, ns, &scope, &key, generation.as_deref())
}

/// `reason not in REASONS if missing else reason is not None`, negated: the reason fits the counters.
fn reason_fits(reason: &Value, missing: bool) -> bool {
    if missing {
        one_of(reason, &REASONS)
    } else {
        reason.is_null()
    }
}

fn snapshot_row_ok(d: &Value) -> Option<(String, String)> {
    let keys = [
        "key",
        "generation",
        "name",
        "scope",
        "time",
        "monotonic_ns",
        "counters",
        "reason",
    ];
    let m = has_keys(d, &keys)?;
    let generation = field(m, "generation");
    let counters = Counters::from_value(field(m, "counters"));
    let ok = safe_value(field(m, "key"), 256)
        && safe_value(field(m, "name"), model::TEXT_MAX)
        && one_of(field(m, "scope"), &SCOPES)
        && (generation.is_null() || safe_value(generation, 256))
        && num::value_in_range(field(m, "time"), Num::Int(0), SAFE_INT_MAX)
        && ns_value(field(m, "monotonic_ns")).is_some()
        && counters.is_some_and(|c| reason_fits(field(m, "reason"), c.any_missing()));
    let key = field(m, "key").as_str()?.to_owned();
    let scope = field(m, "scope").as_str()?.to_owned();
    ok.then_some((key, scope))
}

/// Python `snapshot_valid(doc)`: a device I/O source snapshot (one sample of one boot and domain).
pub fn snapshot_valid(doc: &Value) -> bool {
    let keys = [
        "boot",
        "domain",
        "time",
        "monotonic_ns",
        "state",
        "reason",
        "devices",
    ];
    let Some(m) = has_keys(doc, &keys) else {
        return false;
    };
    if !field(m, "boot")
        .as_str()
        .is_some_and(crate::uuid::is_canonical)
    {
        return false;
    }
    let state = field(m, "state").as_str().unwrap_or_default();
    let reason = field(m, "reason");
    let state_ok = match state {
        "OK" => reason.is_null(),
        "PARTIAL" => one_of(reason, &REASONS),
        _ => false,
    };
    let Some(devices) = field(m, "devices").as_array() else {
        return false;
    };
    if !safe_value(field(m, "domain"), model::TEXT_MAX)
        || !num::value_in_range(field(m, "time"), Num::Int(0), SAFE_INT_MAX)
        || ns_value(field(m, "monotonic_ns")).is_none()
        || !state_ok
        || devices.len() > RECORDS_MAX
    {
        return false;
    }
    let mut keys_seen = BTreeSet::new();
    for d in devices {
        let Some(key) = snapshot_row_ok(d) else {
            return false;
        };
        if !keys_seen.insert(key) {
            return false;
        }
        // reject an identity encoding that exceeds the shared input bound
        if row_id(doc, d).is_err() {
            return false;
        }
    }
    true
}

/// Python `envelope(machine_id, now, interval_s, reason)`: an I/O record with no devices; `UNKNOWN` when a
/// reason is given (an empty reason counts as none, as Python's truth test does). Ints stay exact at any i128
/// size. A non-finite float (a `Value` cannot hold it) is an error.
pub fn try_envelope(
    machine_id: &str,
    now: Num,
    interval_s: Num,
    reason: Option<&str>,
) -> Result<Value, StorageError> {
    let unknown = reason.is_some_and(|r| !r.is_empty());
    let mut m = Map::new();
    m.insert("schema_version".into(), Value::from(1));
    m.insert("kind".into(), Value::from("storage_io"));
    m.insert("machine_id".into(), Value::from(machine_id));
    m.insert("time".into(), now.to_value()?);
    m.insert(
        "state".into(),
        Value::from(if unknown { "UNKNOWN" } else { "OK" }),
    );
    m.insert("reason".into(), reason.map_or(Value::Null, Value::from));
    m.insert("requested_interval_s".into(), interval_s.to_value()?);
    m.insert("devices".into(), Value::Array(Vec::new()));
    m.insert("removed_ids".into(), Value::Array(Vec::new()));
    Ok(Value::Object(m))
}

/// [`try_envelope`] for numbers that are finite: every [`Num`] that [`Num::from_value`] gives, and every int.
/// Kept for callers without an error path; a non-finite float (no JSON value can hold it) gives `null` for the
/// whole record, which no validator accepts. Prefer [`try_envelope`].
pub fn envelope(machine_id: &str, now: Num, interval_s: Num, reason: Option<&str>) -> Value {
    try_envelope(machine_id, now, interval_s, reason).unwrap_or(Value::Null)
}

/// The `reason` text of a snapshot.
fn reason_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(|s| s.get("reason")).and_then(Value::as_str)
}

/// The first truthy text of Python's `a or b or c` over optional reasons.
fn first_reason<'a>(values: &[Option<&'a str>]) -> Option<&'a str> {
    values.iter().flatten().copied().find(|r| !r.is_empty())
}

/// Python `observation(machine_id, before, after, requested_interval_s, baseline_error)`: pair two source
/// samples by boot, domain and native generation (never by display name alone) and give the I/O record.
pub fn observation(
    machine_id: &str,
    before: Option<&Value>,
    after: &Value,
    requested_interval_s: Num,
    baseline_error: Option<&str>,
) -> Result<Value, StorageError> {
    let bad = StorageError("invalid I/O observation inputs");
    if !safe(machine_id, 120)
        || !num::in_range(requested_interval_s, REQUESTED_MIN, REQUESTED_MAX)
        || !snapshot_valid(after)
        || before.is_some_and(|b| !snapshot_valid(b))
        || baseline_error.is_some_and(|e| !REASONS.contains(&e))
    {
        return Err(bad);
    }
    let after_time = after
        .get("time")
        .and_then(Num::from_value)
        .ok_or(bad.clone())?;
    let after_devices = after
        .get("devices")
        .and_then(Value::as_array)
        .ok_or(bad.clone())?;
    let mut previous: BTreeMap<String, &Value> = BTreeMap::new();
    let mut names: BTreeSet<&str> = BTreeSet::new();
    if let Some(b) = before {
        for d in b
            .get("devices")
            .and_then(Value::as_array)
            .ok_or(bad.clone())?
        {
            previous.insert(row_id(b, d)?, d);
            if let Some(n) = d.get("name").and_then(Value::as_str) {
                names.insert(n);
            }
        }
    }
    let mut current_ids: BTreeSet<String> = BTreeSet::new();
    let mut devices: Vec<(String, Value)> = Vec::new();
    for row in after_devices {
        let ident = row_id(after, row)?;
        current_ids.insert(ident.clone());
        let old = previous.get(&ident).copied();
        let ns = |v: &Value| v.get("monotonic_ns").and_then(ns_value);
        // (row - old) / 1e9: an int difference, converted to float, then divided.
        let elapsed = match old {
            Some(o) => {
                let diff = ns(row)
                    .ok_or(bad.clone())?
                    .checked_sub(ns(o).ok_or(bad.clone())?)
                    .ok_or(bad.clone())?;
                Some(diff as f64 / 1e9)
            }
            None => None,
        };
        let interval =
            elapsed.filter(|e| num::in_range(Num::Float(*e), INTERVAL_MIN, INTERVAL_MAX));
        let row_reason = row
            .get("reason")
            .and_then(Value::as_str)
            .and_then(static_reason);
        let counters_value = row.get("counters").cloned().unwrap_or(Value::Null);
        let mut result = RateResult::unavailable(row_reason);
        if row_reason.is_none() {
            let generation_missing = row.get("generation").is_none_or(Value::is_null);
            let name = row.get("name").and_then(Value::as_str).unwrap_or_default();
            if generation_missing {
                result.reason = Some("unsupported");
            } else if let Some(o) = old {
                if o.get("reason").is_some_and(|r| !r.is_null()) {
                    result.reason = Some("baseline_missing");
                } else {
                    let before_c = o
                        .get("counters")
                        .and_then(Counters::from_value)
                        .ok_or(bad.clone())?;
                    let after_c = Counters::from_value(&counters_value).ok_or(bad.clone())?;
                    let e = elapsed.ok_or(bad.clone())?;
                    result = rates(Some(&before_c), &after_c, Num::Float(e));
                }
            } else {
                result.reason = Some(if names.contains(name) {
                    "identity_changed"
                } else {
                    "baseline_missing"
                });
            }
        }
        let mut d = Map::new();
        d.insert("id".into(), Value::from(ident.clone()));
        d.insert(
            "name".into(),
            row.get("name").cloned().unwrap_or(Value::Null),
        );
        d.insert(
            "scope".into(),
            row.get("scope").cloned().unwrap_or(Value::Null),
        );
        d.insert(
            "time".into(),
            row.get("time").cloned().unwrap_or(Value::Null),
        );
        d.insert("counters".into(), counters_value);
        d.insert(
            "counter_reason".into(),
            row_reason.map_or(Value::Null, Value::from),
        );
        let interval_value = match interval {
            Some(e) => float_json(e)?,
            None => Value::Null,
        };
        d.insert("interval_s".into(), interval_value);
        let result = result.checked();
        d.insert("rates".into(), result.rates_value());
        d.insert(
            "rate_reason".into(),
            result.reason.map_or(Value::Null, Value::from),
        );
        devices.push((ident, Value::Object(d)));
    }
    let after_state = after
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut removed: Vec<String> = Vec::new();
    if before.is_some() && after_state == "OK" {
        let uncertain: BTreeSet<(&str, &str)> = after_devices
            .iter()
            .filter(|r| r.get("generation").is_none_or(Value::is_null))
            .filter_map(|r| Some((r.get("key")?.as_str()?, r.get("scope")?.as_str()?)))
            .collect();
        // BTreeMap keys iterate sorted, as Python's sorted() gives them.
        for (ident, r) in &previous {
            let key = (
                r.get("key").and_then(Value::as_str).unwrap_or_default(),
                r.get("scope").and_then(Value::as_str).unwrap_or_default(),
            );
            if !current_ids.contains(ident)
                && r.get("generation").is_some_and(|g| !g.is_null())
                && !uncertain.contains(&key)
            {
                removed.push(ident.clone());
            }
        }
    }
    let problem = first_reason(&[reason_of(Some(after)), baseline_error, reason_of(before)]);
    // Python sorts the list of dicts by id (a stable sort).
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    let mut record = try_envelope(machine_id, after_time, requested_interval_s, None)?;
    if let Value::Object(m) = &mut record {
        m.insert(
            "devices".into(),
            Value::Array(devices.into_iter().map(|(_, d)| d).collect()),
        );
        m.insert(
            "removed_ids".into(),
            Value::Array(removed.into_iter().map(Value::from).collect()),
        );
        if let Some(p) = problem {
            m.insert("state".into(), Value::from("PARTIAL"));
            m.insert("reason".into(), Value::from(p));
        }
    }
    if !valid(&record) {
        return Err(StorageError("invalid I/O observation"));
    }
    Ok(record)
}

fn io_device_ok(d: &Value) -> Option<&str> {
    let keys = [
        "id",
        "name",
        "scope",
        "time",
        "counters",
        "counter_reason",
        "interval_s",
        "rates",
        "rate_reason",
    ];
    let m = has_keys(d, &keys)?;
    let id = field(m, "id").as_str().filter(|i| ident_ok(i, "device"))?;
    let counters = Counters::from_value(field(m, "counters"))?;
    if !safe_value(field(m, "name"), model::TEXT_MAX)
        || !one_of(field(m, "scope"), &SCOPES)
        || !num::value_in_range(field(m, "time"), Num::Int(0), SAFE_INT_MAX)
    {
        return None;
    }
    let missing = counters.any_missing();
    if !reason_fits(field(m, "counter_reason"), missing) {
        return None;
    }
    let interval = field(m, "interval_s");
    if !interval.is_null() && !num::value_in_range(interval, INTERVAL_MIN, INTERVAL_MAX) {
        return None;
    }
    let rv = has_keys(field(m, "rates"), &RATE_KEYS)?;
    let rate_reason = field(m, "rate_reason");
    if rv.values().all(Value::is_null) {
        if !one_of(rate_reason, &RATE_REASONS) {
            return None;
        }
    } else if rv
        .values()
        .any(|v| !num::value_in_range(v, Num::Int(0), RATE_MAX))
        || !rate_reason.is_null()
        || interval.is_null()
        || missing
    {
        return None;
    }
    Some(id)
}

/// Python `valid(record)`: a decoded storage I/O record, with the relations beyond the JSON Schema.
pub fn valid(record: &Value) -> bool {
    let keys = [
        "schema_version",
        "kind",
        "machine_id",
        "time",
        "state",
        "reason",
        "requested_interval_s",
        "devices",
        "removed_ids",
    ];
    let Some(m) = has_keys(record, &keys) else {
        return false;
    };
    let state = field(m, "state").as_str().unwrap_or_default();
    let reason = field(m, "reason");
    let state_ok = match state {
        "OK" => reason.is_null(),
        "PARTIAL" | "UNKNOWN" => one_of(reason, &REASONS),
        _ => false,
    };
    if num::int_in(field(m, "schema_version"), 1, 1).is_none()
        || field(m, "kind").as_str() != Some("storage_io")
        || !safe_value(field(m, "machine_id"), 120)
        || !num::value_in_range(field(m, "time"), Num::Int(0), SAFE_INT_MAX)
        || !num::value_in_range(
            field(m, "requested_interval_s"),
            REQUESTED_MIN,
            REQUESTED_MAX,
        )
        || !state_ok
    {
        return false;
    }
    let (Some(devices), Some(removed)) = (
        field(m, "devices").as_array(),
        field(m, "removed_ids").as_array(),
    ) else {
        return false;
    };
    if devices.len() > RECORDS_MAX || removed.len() > RECORDS_MAX {
        return false;
    }
    if state == "UNKNOWN" && (!devices.is_empty() || !removed.is_empty()) {
        return false;
    }
    let mut ids = Vec::with_capacity(devices.len());
    for d in devices {
        let Some(id) = io_device_ok(d) else {
            return false;
        };
        ids.push(id);
    }
    if !model::sorted_unique(&ids) || !removed.iter().all(|i| model::ident_value(i, "device")) {
        return false;
    }
    let removed: Vec<&str> = removed.iter().filter_map(Value::as_str).collect();
    let id_set: BTreeSet<&str> = ids.iter().copied().collect();
    model::sorted_unique(&removed) && !removed.iter().any(|r| id_set.contains(r))
}
