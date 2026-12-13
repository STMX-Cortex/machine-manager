// SPDX-License-Identifier: Apache-2.0
//! The `[notify]` profile section (`mmnotify.section`, `config`, `check_line`).

use mm_base::MmError;
use mm_base::text;
use serde_json::{Map, Value};

use crate::{ALERT_LEVELS, PUSHOVER_URL, SERVICES, url};

/// The keys of `[notify]`, in the order of Python's `DEFAULTS`.
pub const KEYS: [&str; 12] = [
    "enabled",
    "service",
    "url",
    "topic",
    "secret_file",
    "alert_levels",
    "ring_levels",
    "send_cleared",
    "alerts_per_hour",
    "timeout_s",
    "ring_retry_s",
    "ring_expire_s",
];

/// The numeric keys: (key, low, high, whole numbers only), in Python's `RANGES` order.
pub const RANGES: [(&str, i64, i64, bool); 4] = [
    ("alerts_per_hour", 1, 600, true),
    ("timeout_s", 1, 30, false),
    ("ring_retry_s", 30, 3600, true),
    ("ring_expire_s", 60, 10800, true),
];

pub const FIX_PROFILE: &str = "correct [notify] in the profile (NOTIFY.md); mm check";

/// The validated `[notify]` settings with their defaults (notify is on).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// "ntfy" or "pushover".
    pub service: String,
    /// The ntfy base URL, or the Pushover URL (default [`PUSHOVER_URL`]); always valid ([`url::validate_url`]).
    pub url: String,
    /// The ntfy topic (required for ntfy); for Pushover the text given, if any.
    pub topic: Option<String>,
    /// The secret file, expanded and absolute; required for Pushover.
    pub secret_file: Option<String>,
    pub alert_levels: Vec<String>,
    pub ring_levels: Vec<String>,
    pub send_cleared: bool,
    pub alerts_per_hour: i64,
    /// The profile's value as written (an int stays an int).
    pub timeout_s: Value,
    pub ring_retry_s: i64,
    pub ring_expire_s: i64,
}

impl Config {
    /// The HTTP timeout in seconds.
    pub fn timeout(&self) -> f64 {
        match (py_int(&self.timeout_s), py_float(&self.timeout_s)) {
            (Some(i), _) => i64::try_from(i).map_or(10.0, lo_f),
            (None, Some(x)) => x,
            _ => 10.0,
        }
    }

    /// The Python `cfg` dict, keys in `DEFAULTS` order (what [`crate::render`] and [`crate::deliver`] take).
    pub fn to_map(&self) -> Map<String, Value> {
        let opt = |v: &Option<String>| v.clone().map_or(Value::Null, Value::String);
        let list = |v: &[String]| Value::Array(v.iter().cloned().map(Value::String).collect());
        let mut m = Map::new();
        m.insert("enabled".into(), Value::Bool(true));
        m.insert("service".into(), Value::String(self.service.clone()));
        m.insert("url".into(), Value::String(self.url.clone()));
        m.insert("topic".into(), opt(&self.topic));
        m.insert("secret_file".into(), opt(&self.secret_file));
        m.insert("alert_levels".into(), list(&self.alert_levels));
        m.insert("ring_levels".into(), list(&self.ring_levels));
        m.insert("send_cleared".into(), Value::Bool(self.send_cleared));
        m.insert("alerts_per_hour".into(), Value::from(self.alerts_per_hour));
        m.insert("timeout_s".into(), self.timeout_s.clone());
        m.insert("ring_retry_s".into(), Value::from(self.ring_retry_s));
        m.insert("ring_expire_s".into(), Value::from(self.ring_expire_s));
        m
    }
}

fn bad(key: &str, what: &str) -> MmError {
    MmError::new("E_PROFILE", format!("notify.{key} {what}"), FIX_PROFILE)
}

/// A small range bound as a float (exact).
fn lo_f(n: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let x = n as f64;
    x
}

/// The raw `[notify]` table, or None when the profile has none.
pub fn section(profile: &Map<String, Value>) -> Option<&Value> {
    profile.get("notify").filter(|v| !v.is_null())
}

/// A JSON number as Python's json module reads it: an int (exact; saturated beyond i128, which every check here
/// treats as out of range) or a float. Decided by the number's text, never by as_i64() (the JSON rule).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PyNum {
    Int(i128),
    Float(f64),
}

pub(crate) fn py_num(n: &serde_json::Number) -> PyNum {
    let t = n.as_str();
    if !mm_base::pyjson::is_int(n) {
        return PyNum::Float(mm_base::py::parse_float(t).unwrap_or(f64::NAN));
    }
    match t.parse::<i128>() {
        Ok(i) => PyNum::Int(i),
        Err(_) if t.starts_with('-') => PyNum::Int(i128::MIN),
        Err(_) => PyNum::Int(i128::MAX),
    }
}

/// Python `type(v) is int`: a JSON integer (never a bool), exact.
pub(crate) fn py_int(v: &Value) -> Option<i128> {
    match v {
        Value::Number(n) => match py_num(n) {
            PyNum::Int(i) => Some(i),
            PyNum::Float(_) => None,
        },
        _ => None,
    }
}

/// Python `type(v) is float`: a JSON float.
pub(crate) fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => match py_num(n) {
            PyNum::Float(x) => Some(x),
            PyNum::Int(_) => None,
        },
        _ => None,
    }
}

fn levels(raw: &Map<String, Value>, key: &str, default: &[&str]) -> Result<Vec<String>, MmError> {
    let Some(v) = raw.get(key) else {
        return Ok(default.iter().map(|s| (*s).to_string()).collect());
    };
    let err = || {
        bad(
            key,
            "must be a list of distinct levels from INFO, ATTENTION, ACTION",
        )
    };
    let Value::Array(a) = v else {
        return Err(err());
    };
    if a.len() > 3 {
        return Err(err());
    }
    let mut out: Vec<String> = Vec::new();
    for x in a {
        match x.as_str() {
            Some(s) if ALERT_LEVELS.contains(&s) => out.push(s.to_string()),
            _ => return Err(err()),
        }
    }
    let mut uniq = out.clone();
    uniq.sort();
    uniq.dedup();
    if uniq.len() != out.len() {
        return Err(err());
    }
    Ok(out)
}

/// The validated `[notify]` settings with their defaults, or None when notify is off (no section, or
/// `enabled = false`). An invalid section is E_PROFILE naming the key.
pub fn config(profile: &Map<String, Value>) -> Result<Option<Config>, MmError> {
    let Some(raw) = section(profile) else {
        return Ok(None);
    };
    let Value::Object(raw) = raw else {
        return Err(MmError::new(
            "E_PROFILE",
            "notify must be a table",
            FIX_PROFILE,
        ));
    };
    let mut unknown: Vec<&String> = raw.keys().filter(|k| !KEYS.contains(&k.as_str())).collect();
    unknown.sort();
    if let Some(k) = unknown.first() {
        let shown = text::quoted(k);
        return Err(bad(
            mm_base::py::slice(&shown, None, Some(60)),
            "is not a known key",
        ));
    }
    let enabled = match raw.get("enabled") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad("enabled", "must be true or false")),
    };
    if !enabled {
        return Ok(None);
    }
    let service = match raw.get("service").and_then(Value::as_str) {
        Some(s) if SERVICES.contains(&s) => s.to_string(),
        _ => return Err(bad("service", "must be \"ntfy\" or \"pushover\"")),
    };
    let alert_levels = levels(raw, "alert_levels", &["ATTENTION", "ACTION"])?;
    let ring_levels = levels(raw, "ring_levels", &["ACTION"])?;
    let send_cleared = match raw.get("send_cleared") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad("send_cleared", "must be true or false")),
    };
    let defaults: [i64; 4] = [30, 10, 60, 1800];
    let mut nums: Vec<Value> = Vec::new();
    for ((key, lo, hi, whole), dflt) in RANGES.iter().zip(defaults) {
        let v = raw.get(*key).cloned().unwrap_or_else(|| Value::from(dflt));
        let ok = match (py_int(&v), py_float(&v)) {
            (Some(i), _) => i128::from(*lo) <= i && i <= i128::from(*hi),
            (None, Some(x)) if !whole => x.is_finite() && lo_f(*lo) <= x && x <= lo_f(*hi),
            _ => false,
        };
        if !ok {
            let kind = if *whole { "whole number" } else { "number" };
            return Err(bad(key, &format!("must be a {kind} from {lo} to {hi}")));
        }
        nums.push(v);
    }
    let int_at = |i: usize| {
        nums.get(i)
            .and_then(py_int)
            .and_then(|n| i64::try_from(n).ok())
            .unwrap_or(0)
    };
    let url_v = raw.get("url");
    let topic_v = raw.get("topic");
    let topic;
    let secret_v = raw.get("secret_file");
    let url_v: Value = if service == "ntfy" {
        let Some(u) = url_v else {
            return Err(bad("url", "is required for ntfy (the server's base URL)"));
        };
        match topic_v.and_then(Value::as_str) {
            Some(t) if crate::render::topic_ok(t) => topic = Some(t.to_string()),
            _ => {
                return Err(bad(
                    "topic",
                    "is required for ntfy: 1 to 64 of A-Z a-z 0-9 _ -",
                ));
            }
        }
        u.clone()
    } else {
        let u = url_v
            .cloned()
            .unwrap_or_else(|| Value::String(PUSHOVER_URL.to_string()));
        topic = match topic_v {
            None => None,
            Some(Value::String(t)) => Some(t.clone()),
            Some(_) => return Err(bad("topic", "must be text (ntfy only)")),
        };
        if secret_v.is_none() {
            return Err(bad("secret_file", "is required for pushover"));
        }
        u
    };
    let Value::String(url_s) = url_v else {
        return Err(bad("url", "must be text"));
    };
    url::validate_url(&url_s)?;
    let secret_file = match secret_v {
        None => None,
        Some(v) => {
            let err = || {
                bad(
                    "secret_file",
                    "must be a path of 1 to 1024 printable characters",
                )
            };
            let Value::String(sf) = v else {
                return Err(err());
            };
            let n = mm_base::py::str_len(sf);
            if n == 0 || n > 1024 || text::clean(sf, "") != *sf {
                return Err(err());
            }
            let sf = mm_base::paths::expand(sf, &[]);
            if !sf.starts_with('/') {
                return Err(bad(
                    "secret_file",
                    "must be an absolute path (or start with ~)",
                ));
            }
            Some(sf)
        }
    };
    Ok(Some(Config {
        service,
        url: url_s,
        topic,
        secret_file,
        alert_levels,
        ring_levels,
        send_cleared,
        alerts_per_hour: int_at(0),
        timeout_s: nums.get(1).cloned().unwrap_or(Value::from(10)),
        ring_retry_s: int_at(2),
        ring_expire_s: int_at(3),
    }))
}

/// The `mm check` word for notify: None without a `[notify]` section (the output stays as before), else
/// `notify=off` or `notify=ok service=S`. An invalid section is E_PROFILE, as for [`config`].
pub fn check_line(profile: &Map<String, Value>) -> Result<Option<String>, MmError> {
    if section(profile).is_none() {
        return Ok(None);
    }
    Ok(Some(match config(profile)? {
        None => "notify=off".to_string(),
        Some(c) => format!("notify=ok service={}", c.service),
    }))
}
