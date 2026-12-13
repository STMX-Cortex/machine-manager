// SPDX-License-Identifier: Apache-2.0
//! `[capacity]` (capacity contract U2, 2.3 and 2.4): what this machine can take now, as ONE host entry (its own) for
//! status.json `capacity.hosts.<host>`. Joining several hosts is the consumer's work, never mm's.
//!
//! Pure: the supervisor gathers the inputs from the status record it writes ([`CapacityInput::from_status`]; the
//! machine facts come from that record only, never from resource rows). It only reports: no slot decision, the slots
//! file, the controller or an alert depends on it.

use serde_json::{Map, Value};

use crate::user_yield::YieldState;
use crate::{MmError, Settings, py};

/// `capacity.schema_version`.
pub const CAPACITY_SCHEMA_VERSION: i64 = 1;
/// The most reasons in a host entry.
pub const CAPACITY_REASONS_MAX: usize = 8;
/// The most characters of one reason.
pub const CAPACITY_REASON_CHARS: usize = 200;
/// The most slots the RAM ceiling adds above busy; a larger quotient gives `ram_ceiling` null.
pub const CAPACITY_RAM_SLOTS_MAX: i64 = 1024;

/// The `[capacity]` settings a host entry needs (None from [`CapacityConfig::from_settings`] when
/// `capacity.enabled` is false).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CapacityConfig {
    /// `capacity.host_name` ("" = the status record's machine_id).
    pub host_name: String,
    /// `capacity.p_pairs`, as configured.
    pub p_pairs: Vec<String>,
    /// `capacity.e_pairs`, as configured.
    pub e_pairs: Vec<String>,
    /// `capacity.max_fsync_slots`.
    pub max_fsync_slots: i64,
    /// `capacity.tags`.
    pub tags: Vec<String>,
    /// `capacity.per_slot_gb` as a number (0 = no RAM ceiling).
    pub per_slot_gb: f64,
    /// `capacity.per_slot_gb` as set (an int stays an int in the output).
    pub per_slot_gb_value: Value,
    /// `capacity.ram_reserve_gb`.
    pub ram_reserve_gb: f64,
    /// `slots.ceiling` (None when it is not set).
    pub configured_ceiling: Option<i64>,
}

fn list_setting(s: &Settings, key: &str) -> Result<Vec<String>, MmError> {
    match s.get(key) {
        Some(Value::Array(a)) => Ok(a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()),
        _ => Err(MmError::new(
            "E_SETTING",
            format!("setting {key} is not a list"),
            "correct settings.toml; mm check",
        )),
    }
}

impl CapacityConfig {
    /// The `[capacity]` settings, or None when `capacity.enabled` is false (then nothing is read or written).
    pub fn from_settings(s: &Settings) -> Result<Option<CapacityConfig>, MmError> {
        if !s.bool("capacity.enabled")? {
            return Ok(None);
        }
        CapacityConfig::read(s).map(Some)
    }

    /// The `[capacity]` settings and `slots.ceiling`, whatever `capacity.enabled` says.
    pub fn read(s: &Settings) -> Result<CapacityConfig, MmError> {
        let per_slot_gb_value = s
            .get("capacity.per_slot_gb")
            .cloned()
            .unwrap_or(Value::Null);
        Ok(CapacityConfig {
            host_name: s.str("capacity.host_name")?.to_string(),
            p_pairs: list_setting(s, "capacity.p_pairs")?,
            e_pairs: list_setting(s, "capacity.e_pairs")?,
            max_fsync_slots: s.int("capacity.max_fsync_slots")?,
            tags: list_setting(s, "capacity.tags")?,
            per_slot_gb: s.num("capacity.per_slot_gb")?,
            per_slot_gb_value,
            ram_reserve_gb: s.num("capacity.ram_reserve_gb")?,
            configured_ceiling: s.int("slots.ceiling").ok(),
        })
    }
}

/// The inputs of [`capacity_entry`], taken from the machine's status record.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CapacityInput {
    /// The status record's `machine_id` (the host key when `capacity.host_name` is "").
    pub machine_id: String,
    /// The status record's `time` (epoch s).
    pub time: f64,
    /// The machine state (`GREEN`, `STEADY`, `AMBER`, `RED`, `UNKNOWN`).
    pub machine_state: String,
    /// False when this tick has no queue record (then `paused`, `available` 0, no pairs, `no queue record`). A
    /// queue record with `slots_now` None is paused too (`slots unknown`).
    pub queue_present: bool,
    /// The queue record's slot count (status.json `slots`), None when unknown.
    pub slots_now: Option<i64>,
    /// The number of busy entries (status.json `busy`).
    pub busy: i64,
    /// The U1 state word (status.json `user_yield.state`).
    pub yield_state: String,
    /// The U1 cap (status.json `user_yield.cap`).
    pub yield_cap: Option<i64>,
    /// The U1 drain time (status.json `user_yield.drain_eta_s`).
    pub drain_eta_s: Option<i64>,
    /// The machine memory in MB (status.json `facts.ram_mb`, from the platform reader `machine_facts`).
    pub mem_total_mb: Option<f64>,
    /// Free memory in % (status.json `readings.free_pct`).
    pub free_pct: Option<f64>,
}

/// A JSON integer (not a bool, not a float) that fits i64.
fn int_of(v: Option<&Value>) -> Option<i64> {
    v.filter(|v| mm_base::pyjson::value_is_int(v))
        .and_then(Value::as_i64)
}

/// A finite JSON number (not a bool).
fn finite_of(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => mm_base::pyjson::number_to_f64(n)
            .ok()
            .filter(|f| f.is_finite()),
        _ => None,
    }
}

impl CapacityInput {
    /// The inputs from a machine status record (status.json as the supervisor writes it). `queue_present`: this
    /// tick had a queue record.
    pub fn from_status(rec: &Map<String, Value>, queue_present: bool) -> CapacityInput {
        let sub = |k: &str| rec.get(k).and_then(Value::as_object);
        let uy = sub("user_yield");
        CapacityInput {
            machine_id: rec
                .get("machine_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            time: finite_of(rec.get("time")).unwrap_or(0.0),
            machine_state: rec
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("UNKNOWN")
                .to_string(),
            queue_present,
            slots_now: int_of(rec.get("slots")),
            busy: int_of(rec.get("busy")).unwrap_or(0),
            yield_state: uy
                .and_then(|u| u.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("OFF")
                .to_string(),
            yield_cap: int_of(uy.and_then(|u| u.get("cap"))),
            drain_eta_s: int_of(uy.and_then(|u| u.get("drain_eta_s"))),
            mem_total_mb: finite_of(sub("facts").and_then(|f| f.get("ram_mb"))),
            free_pct: finite_of(sub("readings").and_then(|r| r.get("free_pct"))),
        }
    }
}

/// The platform tag of the build target: `linux-x86_64`, `linux-aarch64`, `darwin-arm64`, `darwin-x86_64`;
/// other targets `<os>-<arch>` in lower case.
pub fn platform_tag() -> String {
    platform_tag_for(std::env::consts::OS, std::env::consts::ARCH)
}

/// [`platform_tag`] for a given Rust target OS and architecture (`macos` is `darwin`; `aarch64` on darwin is
/// `arm64`).
pub fn platform_tag_for(os: &str, arch: &str) -> String {
    let os = if os == "macos" { "darwin" } else { os };
    let arch = if os == "darwin" && arch == "aarch64" {
        "arm64"
    } else {
        arch
    };
    format!("{os}-{arch}").to_ascii_lowercase()
}

/// `floor(x)` for x >= 0 as an i64: 0 for a negative x (or NaN), i64::MAX beyond the range.
fn floor_nonneg(x: f64) -> i64 {
    if x.is_nan() || x <= 0.0 {
        return 0;
    }
    if x >= 9.0e18 {
        return i64::MAX;
    }
    // in range: 0 < x < 9e18, so the conversion keeps the floored value
    x.floor() as i64
}

fn opt_int(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::from)
}

fn texts(v: &[String]) -> Value {
    Value::Array(v.iter().map(|t| Value::String(t.clone())).collect())
}

/// The host key: `capacity.host_name`, or the status record's machine_id when that is "". Err (E_CAPACITY) when it
/// does not match `^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$` (the entry would not pass the capacity schema).
pub fn capacity_host(inp: &CapacityInput, cfg: &CapacityConfig) -> Result<String, MmError> {
    let host = if cfg.host_name.is_empty() {
        inp.machine_id.clone()
    } else {
        cfg.host_name.clone()
    };
    if mm_base::settings::is_valid_capacity_host(&host) {
        Ok(host)
    } else {
        Err(MmError::new(
            "E_CAPACITY",
            format!(
                "capacity host name {} does not match {}",
                py::repr(&Value::String(host)),
                mm_base::settings::CAPACITY_HOST_PATTERN
            ),
            "set capacity.host_name in settings.toml",
        ))
    }
}

/// The host entry (contract 2.3, rules 2.4.1-11), keys in the contract's order. Err only for a host key that does
/// not match the pattern ([`capacity_host`]). `available` is never negative; a missing queue record, a queue
/// record without a slot count (`slots unknown`) or a RED machine gives `paused` and `available` 0.
///
/// Reads `capacity.*` and `slots.ceiling` from `s` (whatever `capacity.enabled` says; the caller decides whether
/// to write it).
pub fn capacity_entry(inp: &CapacityInput, s: &Settings) -> Result<Map<String, Value>, MmError> {
    capacity_entry_with(inp, &CapacityConfig::read(s)?)
}

/// [`capacity_entry`] with the settings already read.
pub fn capacity_entry_with(
    inp: &CapacityInput,
    cfg: &CapacityConfig,
) -> Result<Map<String, Value>, MmError> {
    let host = capacity_host(inp, cfg)?;
    // a word that is not a U1 state counts as UNKNOWN (toward the person)
    let ys = YieldState::parse(&inp.yield_state).unwrap_or(YieldState::Unknown);
    let session_active = matches!(ys, YieldState::UserActive | YieldState::Unknown);
    let busy = inp.busy.max(0);

    // contract rule 3: memory in MB unrounded; available_gb shown rounded, the ceiling from the unrounded GB
    let avail_mb = match (inp.mem_total_mb, inp.free_pct) {
        (Some(mb), Some(free)) if mb > 0.0 && free >= 0.0 => Some(mb * free.min(100.0) / 100.0),
        _ => None,
    };
    let available_gb = avail_mb.map(|m| m / 1024.0);
    // a quotient above CAPACITY_RAM_SLOTS_MAX gives no RAM ceiling (null), never a saturated number
    let ram_ceiling = match available_gb {
        Some(a) if cfg.per_slot_gb > 0.0 => {
            let more = floor_nonneg((a - cfg.ram_reserve_gb) / cfg.per_slot_gb);
            (more <= CAPACITY_RAM_SLOTS_MAX).then_some(busy.saturating_add(more))
        }
        _ => None,
    };
    let mem_avail_mb = avail_mb.map(floor_nonneg);

    // rules 4-6: the effective ceiling, available, paused
    let effective = [inp.slots_now, inp.yield_cap, ram_ceiling]
        .into_iter()
        .flatten()
        .min();
    // a queue record without a slot count fails closed, as a missing queue record does
    let slots_unknown = inp.queue_present && inp.slots_now.is_none();
    let paused = inp.machine_state == "RED" || !inp.queue_present || slots_unknown;
    let available = if paused {
        0
    } else {
        effective.map_or(0, |e| e.checked_sub(busy).map_or(0, |d| d.max(0)))
    };

    // rule 7: the offered pairs (n of them; the drop order depends on the user_yield state)
    let total = cfg.p_pairs.len().saturating_add(cfg.e_pairs.len());
    let n = usize::try_from(available).unwrap_or(0).min(total);
    let (p_keep, e_keep) = if ys.is_capped() {
        // USER_ACTIVE, MONITOR_DRAINING, MONITOR_READY, UNKNOWN: drop P pairs first (leave the fast cores to the
        // person), then E pairs, each from the end
        let e_keep = n.min(cfg.e_pairs.len());
        (n.saturating_sub(e_keep), e_keep)
    } else {
        // otherwise drop E pairs first (keep the fast cores for work), then P pairs, each from the end
        let p_keep = n.min(cfg.p_pairs.len());
        (p_keep, n.saturating_sub(p_keep))
    };
    let free_p: Vec<String> = cfg.p_pairs.iter().take(p_keep).cloned().collect();
    let free_e: Vec<String> = cfg.e_pairs.iter().take(e_keep).cloned().collect();

    // rule 8
    let max_fsync = cfg
        .max_fsync_slots
        .max(0)
        .min(i64::try_from(n).unwrap_or(i64::MAX));

    // rule 9: the platform tag and the configured tags, sorted and unique
    let mut tags = vec![platform_tag()];
    tags.extend(cfg.tags.iter().cloned());
    tags.sort();
    tags.dedup();

    // contract rule 10: every limit below configured_ceiling (each limit when that is null), RED, a missing queue
    // record and an unknown slot count whenever they apply; in this order, not only the binding one
    let limits = |l: i64| cfg.configured_ceiling.is_none_or(|c| l < c);
    let mut reasons: Vec<String> = Vec::new();
    if let Some(c) = inp.yield_cap
        && limits(c)
    {
        reasons.push(format!("user_yield {} cap {c}", ys.as_str()));
    }
    if let (Some(r), Some(a)) = (ram_ceiling, available_gb)
        && limits(r)
    {
        reasons.push(format!(
            "ram ceiling {r} (available {} GB)",
            py::float_repr(py::round(a, 1))
        ));
    }
    if inp.machine_state == "RED" {
        reasons.push("machine state RED".to_string());
    }
    if let Some(sn) = inp.slots_now
        && limits(sn)
    {
        reasons.push(format!("slots now {sn}"));
    }
    if !inp.queue_present {
        reasons.push("no queue record".to_string());
    }
    if slots_unknown {
        reasons.push("slots unknown".to_string());
    }
    let reasons: Vec<Value> = reasons
        .iter()
        .take(CAPACITY_REASONS_MAX)
        .map(|r| {
            let masked = mm_base::text::mask(r);
            Value::String(masked.chars().take(CAPACITY_REASON_CHARS).collect())
        })
        .collect();

    let mut slots = Map::new();
    slots.insert("configured_ceiling".into(), opt_int(cfg.configured_ceiling));
    slots.insert("effective_ceiling".into(), opt_int(effective));
    slots.insert("busy".into(), Value::from(busy));
    slots.insert("available".into(), Value::from(available));

    let mut ram = Map::new();
    ram.insert(
        "available_gb".into(),
        match available_gb {
            Some(a) => mm_base::pyjson::float_value(py::round(a, 1))?,
            None => Value::Null,
        },
    );
    ram.insert("per_slot_gb".into(), cfg.per_slot_gb_value.clone());
    ram.insert("ram_ceiling".into(), opt_int(ram_ceiling));

    let mut caps = Map::new();
    caps.insert("tags".into(), texts(&tags));

    let mut e = Map::new();
    e.insert("host".into(), Value::String(host));
    e.insert("user_yield".into(), Value::String(ys.as_str().to_string()));
    e.insert("user_session_active".into(), Value::Bool(session_active));
    e.insert(
        "drain_eta_s".into(),
        opt_int(inp.drain_eta_s.filter(|d| *d >= 0)),
    );
    e.insert("paused".into(), Value::Bool(paused));
    e.insert("available".into(), Value::from(available));
    e.insert("free_p_pairs".into(), texts(&free_p));
    e.insert("free_e_pairs".into(), texts(&free_e));
    e.insert("max_fsync_slots".into(), Value::from(max_fsync));
    e.insert("capabilities".into(), Value::Object(caps));
    e.insert("slots".into(), Value::Object(slots));
    e.insert("ram".into(), Value::Object(ram));
    if let Some(mb) = mem_avail_mb {
        e.insert("mem_avail_mb".into(), Value::from(mb));
    }
    e.insert("reasons".into(), Value::Array(reasons));
    Ok(e)
}

/// The whole `capacity` object of status.json: `{"schema_version": 1, "time": <status time>, "hosts": {<host>:
/// <entry>}}` with exactly one host (this machine).
pub fn capacity_block(inp: &CapacityInput, cfg: &CapacityConfig) -> Result<Value, MmError> {
    let entry = capacity_entry_with(inp, cfg)?;
    let host = entry
        .get("host")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut hosts = Map::new();
    hosts.insert(host, Value::Object(entry));
    let mut out = Map::new();
    out.insert(
        "schema_version".into(),
        Value::from(CAPACITY_SCHEMA_VERSION),
    );
    out.insert("time".into(), mm_base::pyjson::float_value(inp.time)?);
    out.insert("hosts".into(), Value::Object(hosts));
    Ok(Value::Object(out))
}

/// The plain `mm resources` line of a capacity object (its one host):
/// `capacity <host>: available N of C (p P, e E), user_yield STATE[, ram ceiling R]`; C is `slots.configured_ceiling`
/// (`-` when null); the ram part only when `ram.ram_ceiling` is a number. None when the object has no host entry.
pub fn capacity_line(cap: &Value) -> Option<String> {
    let (host, e) = cap.get("hosts")?.as_object()?.iter().next()?;
    let e = e.as_object()?;
    let count = |k: &str| e.get(k).and_then(Value::as_array).map_or(0, Vec::len);
    let slots = e.get("slots").and_then(Value::as_object);
    let of = slots
        .and_then(|s| int_of(s.get("configured_ceiling")))
        .map_or_else(|| "-".to_string(), |c| c.to_string());
    let available = int_of(e.get("available")).unwrap_or(0);
    let uy = e.get("user_yield").and_then(Value::as_str).unwrap_or("OFF");
    let mut line = format!(
        "capacity {host}: available {available} of {of} (p {}, e {}), user_yield {uy}",
        count("free_p_pairs"),
        count("free_e_pairs")
    );
    if let Some(r) = int_of(
        e.get("ram")
            .and_then(Value::as_object)
            .and_then(|r| r.get("ram_ceiling")),
    ) {
        line.push_str(&format!(", ram ceiling {r}"));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> CapacityConfig {
        CapacityConfig {
            host_name: "build-host-1".into(),
            p_pairs: vec!["0,1".into(), "2,3".into()],
            e_pairs: vec!["8,9".into(), "10,11".into()],
            max_fsync_slots: 1,
            tags: vec!["ext4".into()],
            per_slot_gb: 0.0,
            per_slot_gb_value: json!(0),
            ram_reserve_gb: 4.0,
            configured_ceiling: Some(10),
        }
    }

    fn inp() -> CapacityInput {
        CapacityInput {
            machine_id: "m1".into(),
            time: 100.0,
            machine_state: "GREEN".into(),
            queue_present: true,
            slots_now: Some(10),
            busy: 7,
            yield_state: "IDLE_FULL".into(),
            ..CapacityInput::default()
        }
    }

    #[test]
    fn idle_host_drops_e_pairs_first() {
        let e = capacity_entry_with(&inp(), &cfg()).unwrap();
        assert_eq!(e["available"], json!(3));
        assert_eq!(e["free_p_pairs"], json!(["0,1", "2,3"]));
        assert_eq!(e["free_e_pairs"], json!(["8,9"]));
        assert_eq!(e["max_fsync_slots"], json!(1));
        assert!(e.get("mem_avail_mb").is_none());
    }

    #[test]
    fn user_active_drops_p_pairs_first() {
        let mut i = inp();
        i.yield_state = "USER_ACTIVE".into();
        i.yield_cap = Some(9);
        i.busy = 6;
        let e = capacity_entry_with(&i, &cfg()).unwrap();
        assert_eq!(e["available"], json!(3));
        assert_eq!(e["free_p_pairs"], json!(["0,1"]));
        assert_eq!(e["free_e_pairs"], json!(["8,9", "10,11"]));
        assert_eq!(e["user_session_active"], json!(true));
        assert_eq!(e["reasons"], json!(["user_yield USER_ACTIVE cap 9"]));
    }

    #[test]
    fn red_and_missing_queue_pause() {
        let mut i = inp();
        i.machine_state = "RED".into();
        let e = capacity_entry_with(&i, &cfg()).unwrap();
        assert_eq!(
            (e["paused"].clone(), e["available"].clone()),
            (json!(true), json!(0))
        );
        let mut i = inp();
        i.queue_present = false;
        i.slots_now = None;
        i.busy = 0;
        let e = capacity_entry_with(&i, &cfg()).unwrap();
        assert_eq!(e["available"], json!(0));
        assert_eq!(e["free_p_pairs"], json!([]));
        assert_eq!(e["reasons"], json!(["no queue record"]));
    }

    #[test]
    fn ram_ceiling_from_unrounded_memory() {
        let mut c = cfg();
        c.per_slot_gb = 2.0;
        c.per_slot_gb_value = json!(2);
        let mut i = inp();
        i.mem_total_mb = Some(16384.0);
        i.free_pct = Some(50.0);
        let e = capacity_entry_with(&i, &c).unwrap();
        assert_eq!(e["mem_avail_mb"], json!(8192));
        assert_eq!(
            e["ram"],
            json!({"available_gb": 8.0, "per_slot_gb": 2, "ram_ceiling": 9})
        );
        assert_eq!(e["available"], json!(2));
        assert_eq!(e["reasons"], json!(["ram ceiling 9 (available 8.0 GB)"]));
    }

    #[test]
    fn ram_ceiling_null_above_the_limit() {
        let mut c = cfg();
        c.ram_reserve_gb = 0.0;
        c.per_slot_gb = 8.0 / 1024.0;
        let mut i = inp();
        i.mem_total_mb = Some(16384.0);
        i.free_pct = Some(50.0);
        // exactly 1024 more slots: still a number
        let e = capacity_entry_with(&i, &c).unwrap();
        assert_eq!(e["ram"]["ram_ceiling"], json!(1031));
        // 1025 or more: null, and the slot count is the limit
        c.per_slot_gb = 7.0 / 1024.0;
        let e = capacity_entry_with(&i, &c).unwrap();
        assert_eq!(e["ram"]["ram_ceiling"], json!(null));
        assert_eq!(e["slots"]["effective_ceiling"], json!(10));
        assert_eq!(e["available"], json!(3));
    }

    #[test]
    fn null_slots_with_a_queue_record_pause() {
        let mut i = inp();
        i.slots_now = None;
        let e = capacity_entry_with(&i, &cfg()).unwrap();
        assert_eq!(e["paused"], json!(true));
        assert_eq!(e["available"], json!(0));
        assert_eq!(e["slots"]["available"], json!(0));
        assert_eq!(e["free_p_pairs"], json!([]));
        assert_eq!(e["free_e_pairs"], json!([]));
        assert_eq!(e["reasons"], json!(["slots unknown"]));
    }

    #[test]
    fn platform_tags() {
        assert_eq!(platform_tag_for("macos", "aarch64"), "darwin-arm64");
        assert_eq!(platform_tag_for("linux", "aarch64"), "linux-aarch64");
        assert_eq!(platform_tag_for("linux", "x86_64"), "linux-x86_64");
    }
}
