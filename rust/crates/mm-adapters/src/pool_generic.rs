// SPDX-License-Identifier: Apache-2.0
//! The generic pool contract shared by the command and static adapters (adapters/ad_pool_generic.py,
//! ad_pool_static.py, ad_pool_command.py). Start commands are profile data, printed only: external state can
//! supply capacity, load, state and read_time; it cannot supply a command, reserve or job cost. Every cache read is
//! validated again. Failed, malformed, future or stale data is UNKNOWN and cannot place a job.

use crate::compat;
use crate::pyval::{self, Piece, float, str_of};
use mm_base::fs::write_atomic;
use mm_base::{MmError, Settings, paths, py, pyjson, text};
use mm_decide::Condition;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// The request fields a start_argv placeholder may name.
pub const FIELDS: [&str; 9] = [
    "kind",
    "shards",
    "sha",
    "branch",
    "crate",
    "diff_base",
    "race",
    "packages",
    "pool",
];
/// The shells whose `-c` form is refused in start_argv.
pub const SHELLS: [&str; 5] = ["sh", "bash", "dash", "zsh", "ksh"];
pub const STATES: [&str; 5] = ["GREEN", "STEADY", "AMBER", "RED", "UNKNOWN"];
const CAP_MAX: f64 = 1_000_000_000_000_000.0;

/// `[a-z][a-z0-9_-]{0,31}` whole.
pub fn is_resource_word(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_lowercase())
        && s.chars().count() <= 32
        && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// `os.path.basename`.
fn basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// `parse_state(raw)`: strict bounded JSON, checked for depth, repeated fields and finite numbers. Err: the
/// ValueError text.
pub fn parse_state(raw: &[u8]) -> Result<Value, String> {
    let invalid = || "read command returned invalid JSON".to_string();
    // json.loads(raw, object_pairs_hook=<refuse repeats>, parse_constant=<refuse>): loads_strict. A float token
    // beyond the float range (Python's inf) is the shared reader's E_JSON_NUMBER, Python's nonfinite case.
    let tree = match compat::loads_strict_bytes(raw) {
        Ok(t) => t,
        Err(e) if e.code == "E_JSON_NUMBER" => {
            return Err("read command returned a nonfinite number".to_string());
        }
        Err(_) => return Err(invalid()),
    };
    // Python's walk: a stack, children pushed in order and popped from the end
    let mut todo: Vec<(&Value, usize)> = vec![(&tree, 0)];
    while let Some((item, depth)) = todo.pop() {
        if depth > 32 {
            return Err("read command JSON nesting exceeds 32".to_string());
        }
        match item {
            Value::Object(o) => todo.extend(o.values().map(|v| (v, depth.saturating_add(1)))),
            Value::Array(a) => todo.extend(a.iter().map(|v| (v, depth.saturating_add(1)))),
            _ => {}
        }
    }
    Ok(tree)
}

fn is_int_value(v: &Value) -> bool {
    pyjson::value_is_int(v)
}

/// `pool-read.schema.json` (as mmschema checks it): true when the data matches.
pub fn pool_read_valid(v: &Value) -> bool {
    let Some(d) = v.as_object() else { return false };
    let allowed = [
        "schema_version",
        "read_time",
        "state",
        "capacity",
        "load",
        "why",
    ];
    if d.keys().any(|k| !allowed.contains(&k.as_str())) {
        return false;
    }
    let (Some(sv), Some(rt), Some(st), Some(cap), Some(load)) = (
        d.get("schema_version"),
        d.get("read_time"),
        d.get("state"),
        d.get("capacity"),
        d.get("load"),
    ) else {
        return false;
    };
    // const 1: Python's == (1, 1.0 and True all equal 1)
    let one = match sv {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() == Some(1.0),
        _ => false,
    };
    if !one || !pyval::num(rt).is_some_and(|x| x >= 0.0) {
        return false;
    }
    if !st.as_str().is_some_and(|s| STATES.contains(&s)) {
        return false;
    }
    let Some(cap) = cap.as_object() else {
        return false;
    };
    if cap
        .keys()
        .any(|k| !["unit", "total", "left"].contains(&k.as_str()))
    {
        return false;
    }
    let unit_ok = cap.get("unit").and_then(Value::as_str).is_some_and(|u| {
        // re.search("^[a-z][a-z0-9_-]{0,31}$"): `$` also matches before a final line feed
        is_resource_word(u.strip_suffix('\n').unwrap_or(u))
    });
    let bounded = |k: &str| {
        cap.get(k)
            .and_then(pyval::num)
            .is_some_and(|x| (0.0..=CAP_MAX).contains(&x))
    };
    if !unit_ok || !bounded("total") || !bounded("left") {
        return false;
    }
    let Some(load) = load.as_object() else {
        return false;
    };
    if load
        .keys()
        .any(|k| !["running", "queued"].contains(&k.as_str()))
    {
        return false;
    }
    let count = |k: &str| {
        load.get(k)
            .is_some_and(|v| is_int_value(v) && pyval::num(v).is_some_and(|x| x >= 0.0))
    };
    if !count("running") || !count("queued") {
        return false;
    }
    match d.get("why") {
        None | Some(Value::String(_)) => true,
        Some(_) => false,
    }
}

/// Which generic adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenericKind {
    /// "static": owner-maintained capacity from the profile.
    Static,
    /// "command": a bounded, schema-checked read command.
    Command,
}

/// A generic pool (`ad_pool_generic.Pool` and its two subclasses).
#[derive(Debug, Clone)]
pub struct GenericPool {
    pub kind: GenericKind,
    pub cfg: Map<String, Value>,
    pub id: String,
    pub prefix: String,
    pub unit: String,
    pub reserve: Value,
    pub stale_after: Value,
}

fn profile_error(what: String, fix: &str) -> MmError {
    MmError::new("E_PROFILE", what, fix)
}

fn cmp_num(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    pyval::num(a)?.partial_cmp(&pyval::num(b)?)
}

impl GenericPool {
    /// `Pool(cfg)`: every profile check of the Python, in its order (these are the security rules of start_argv
    /// and ssh_argv: an executable is literal, no direct SSH, no shell `-c`, documented placeholders only).
    pub fn new(cfg: &Map<String, Value>, kind: GenericKind) -> Result<GenericPool, MmError> {
        let need = |k: &str| {
            cfg.get(k).ok_or_else(|| {
                profile_error(format!("pool needs {k}"), "correct [[pools]]; mm check")
            })
        };
        let id = str_of(need("pool_id")?);
        let unit = str_of(need("unit")?);
        let reserve = need("reserve")?.clone();
        let stale_after = cfg.get("stale_after_s").cloned().unwrap_or(json!(300));
        for key in ["unit", "location"] {
            if let Some(v) = cfg.get(key)
                && !v.as_str().is_some_and(is_resource_word)
            {
                return Err(profile_error(
                    format!("pool {id} has invalid {key}"),
                    "use a resource word",
                ));
            }
        }
        if let Some(left) = cfg.get("left")
            && cmp_num(left, need("total")?) == Some(std::cmp::Ordering::Greater)
        {
            return Err(profile_error(
                format!("pool {id} left exceeds total"),
                "correct the static capacity",
            ));
        }
        let start: Vec<String> = match need("start_argv")? {
            Value::Array(a) if !a.is_empty() => a.iter().map(str_of).collect(),
            _ => {
                return Err(profile_error(
                    format!("pool {id} has no start_argv"),
                    "correct [[pools]]; mm check",
                ));
            }
        };
        let exe = start.first().map_or("", String::as_str);
        if exe.contains(['{', '}']) {
            return Err(profile_error(
                "pool executable must be literal".into(),
                "template start_argv arguments only",
            ));
        }
        if basename(exe) == "ssh" {
            return Err(profile_error(
                "use ssh_argv for an SSH pool".into(),
                "keep remote arguments in start_argv",
            ));
        }
        if SHELLS.contains(&basename(exe))
            && start
                .iter()
                .skip(1)
                .any(|x| x.starts_with('-') && !x.starts_with("--") && x.contains('c'))
        {
            return Err(profile_error(
                "shell command strings are not pool argv".into(),
                "use a literal script executable",
            ));
        }
        if let Some(ssh) = cfg.get("ssh_argv") {
            let words: Vec<String> = match ssh {
                Value::Array(a) => a.iter().map(str_of).collect(),
                _ => Vec::new(),
            };
            let bad = !(2..=64).contains(&words.len())
                || words.first().is_none_or(|w| basename(w) != "ssh")
                || words.iter().any(|x| {
                    x.contains(['{', '}']) || text::clean(x, "") != *x || text::mask(x) != *x
                });
            if bad {
                return Err(profile_error(
                    "pool ssh_argv must be fixed trusted SSH arguments".into(),
                    "use 2..64 SSH transport words without templates or control characters",
                ));
            }
        }
        for word in &start {
            let ok = match pyval::format_parse(word) {
                Ok(pieces) => pieces.iter().all(|p| match p {
                    Piece::Text(_) => true,
                    Piece::Field(name, spec, conv) => {
                        FIELDS.contains(&name.as_str()) && spec.is_empty() && conv.is_none()
                    }
                }),
                Err(_) => false,
            };
            if !ok {
                return Err(profile_error(
                    format!("pool {id} has an invalid start_argv template"),
                    "use simple documented request placeholders",
                ));
            }
        }
        Ok(GenericPool {
            kind,
            cfg: cfg.clone(),
            prefix: format!("POOL:{id}:"),
            id,
            unit,
            reserve,
            stale_after,
        })
    }

    fn stale_s(&self) -> f64 {
        pyval::num(&self.stale_after).unwrap_or(300.0)
    }

    /// `settings(s)`: the worker scheduler's two keys from this pool.
    pub fn settings(&self, s: &Settings) -> Settings {
        let mut out = s.clone();
        out.set(
            "github.read_interval_s",
            self.cfg
                .get("read_interval_s")
                .cloned()
                .unwrap_or(json!(60)),
        );
        out.set("github.stale_minutes", float(self.stale_s() / 60.0));
        out
    }

    pub fn cache_file(&self) -> Result<PathBuf, MmError> {
        paths::path(&["state", "pools", &self.id, "generic.json"])
    }

    pub fn watch_file(&self) -> Result<PathBuf, MmError> {
        paths::path(&["state", "pools", &self.id, "watch.json"])
    }

    fn max_bytes(&self) -> usize {
        self.cfg
            .get("max_bytes")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(65536)
    }

    /// `load_cache()`: a regular file only, no link or FIFO wait, finite strict bounded JSON; None otherwise.
    pub fn load_cache(&self) -> Option<Value> {
        let limit = self.max_bytes().checked_mul(6)?.checked_add(2048)?;
        let raw = mm_read::read_regular(&self.cache_file().ok()?, limit.checked_add(1)?)?;
        if raw.len() > limit {
            return None;
        }
        parse_state(&raw).ok()
    }

    /// `_validate(data, now)`.
    pub fn validate(&self, data: &Value, now: f64) -> Result<Value, String> {
        if !pool_read_valid(data) {
            return Err("pool state does not match pool-read schema".into());
        }
        let cap = data.get("capacity").unwrap_or(&Value::Null);
        if cap.get("unit").and_then(Value::as_str) != Some(self.unit.as_str()) {
            return Err("pool capacity unit differs from the profile".into());
        }
        if cmp_num(
            cap.get("left").unwrap_or(&Value::Null),
            cap.get("total").unwrap_or(&Value::Null),
        ) == Some(std::cmp::Ordering::Greater)
        {
            return Err("pool capacity left exceeds total".into());
        }
        if data
            .get("read_time")
            .and_then(pyval::num)
            .is_some_and(|t| t > now + 5.0)
        {
            return Err("pool read time is in the future".into());
        }
        Ok(data.clone())
    }

    fn static_read(&self, now: f64) -> Value {
        let total = self.cfg.get("total").cloned().unwrap_or(Value::Null);
        json!({"schema_version": 1, "read_time": float(now), "state": "GREEN",
               "capacity": {"unit": self.unit, "total": total,
                            "left": self.cfg.get("left").cloned().unwrap_or_else(|| total.clone())},
               "load": {"running": self.cfg.get("running").cloned().unwrap_or(json!(0)),
                        "queued": self.cfg.get("queued").cloned().unwrap_or(json!(0))}})
    }

    /// `read(s, now)`: the static capacity, or the read command's output (never start_argv). Err: the ValueError.
    pub fn read(&self, now: f64) -> Result<Value, String> {
        match self.kind {
            GenericKind::Static => Ok(self.static_read(now)),
            GenericKind::Command => {
                let argv: Vec<String> = match self.cfg.get("read_argv") {
                    Some(Value::Array(a)) => {
                        a.iter().map(|x| paths::expand(&str_of(x), &[])).collect()
                    }
                    _ => return Err("read_argv missing".into()),
                };
                let cwd = self
                    .cfg
                    .get("read_cwd")
                    .filter(|v| py::truthy(v))
                    .map(|v| PathBuf::from(paths::expand(&str_of(v), &[])));
                let timeout = self
                    .cfg
                    .get("timeout_s")
                    .and_then(pyval::num)
                    .unwrap_or(10.0);
                let (rc, raw, error) =
                    mm_read::run_bounded(&argv, timeout, self.max_bytes(), cwd.as_deref());
                if let Some(e) = error {
                    return Err(e);
                }
                if rc != Some(0) {
                    return Err("read command failed".into());
                }
                parse_state(&raw)
            }
        }
    }

    /// `job(s, now)`: read, validate, write the cache (masked, cleaned); never fails on bad data.
    pub fn job(&self, now: f64) -> Result<Value, MmError> {
        let started = std::time::Instant::now();
        let result = match self.read(now) {
            Ok(data) => {
                let completed = now + started.elapsed().as_secs_f64();
                match self.validate(&data, completed) {
                    Ok(d) => json!({"time": float(completed), "data": d, "error": null}),
                    Err(_) => failed(now),
                }
            }
            Err(_) => failed(now),
        };
        let result = text::clean_obj(&text::mask_obj(&result));
        write_atomic(&self.cache_file()?, &pyjson::dumps_default(&result)).map_err(|e| {
            MmError::new("E_IO", py::oserror_text(&e, None), "check the data folder")
        })?;
        Ok(result)
    }

    /// `snapshot(read, now)`: (data, why); a corrupt cache never poisons another pool or a tick.
    pub fn snapshot(&self, read: Option<&Value>, now: f64) -> (Option<Value>, Option<String>) {
        if self.kind == GenericKind::Static {
            // a static value is the owner's declared capacity, not a sampled state that expires
            return (Some(self.static_read(now)), None);
        }
        let why = |t: &str| Some(t.to_string());
        let Some(r) = read.and_then(Value::as_object) else {
            return (None, why("no pool read"));
        };
        let Some(when) = r.get("time").and_then(pyval::finite) else {
            return (None, why("pool snapshot time invalid"));
        };
        if when > now + 5.0 {
            return (None, why("pool snapshot time is in the future"));
        }
        if r.get("error").is_some_and(py::truthy) {
            return (None, why("pool read failed"));
        }
        let Ok(data) = self.validate(r.get("data").unwrap_or(&Value::Null), now) else {
            return (None, why("pool snapshot invalid"));
        };
        let rt = data
            .get("read_time")
            .and_then(pyval::num)
            .unwrap_or(f64::NAN);
        if now - when >= self.stale_s() || now - rt >= self.stale_s() {
            return (Some(data), why("pool read is stale"));
        }
        (Some(data), None)
    }

    /// `latest(now)`.
    pub fn latest(&self, now: f64) -> (Option<Value>, Option<String>) {
        match self.kind {
            GenericKind::Static => (Some(self.static_read(now)), None),
            GenericKind::Command => self.snapshot(self.load_cache().as_ref(), now),
        }
    }

    fn state_of(data: &Value) -> &str {
        data.get("state").and_then(Value::as_str).unwrap_or("")
    }

    fn left_of(data: &Value) -> Value {
        data.get("capacity")
            .and_then(|c| c.get("left"))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn at_reserve(&self, data: &Value) -> bool {
        matches!(
            cmp_num(&Self::left_of(data), &self.reserve),
            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
        )
    }

    /// `candidate(req, s, now)`: this pool as a placement candidate (a general pool, marked `generic`).
    pub fn candidate(&self, req: &Map<String, Value>, now: f64) -> Value {
        let (data, mut why) = self.latest(now);
        let data = data.filter(|d| d.as_object().is_some_and(|m| !m.is_empty()));
        if let Some(d) = &data {
            let st = Self::state_of(d);
            if st == "RED" || st == "UNKNOWN" {
                why = Some(format!("pool state is {st}"));
            }
        }
        let (_, command_why) = self.guard_args(req);
        let why = why.or(command_why);
        let kind = req.get("kind").map(str_of).unwrap_or_default();
        let cost = self
            .cfg
            .get("job_costs")
            .and_then(|c| c.get(&kind))
            .or_else(|| self.cfg.get("job_cost"))
            .cloned()
            .unwrap_or(Value::Null);
        let left = match (&why, &data) {
            (None, Some(d)) => Self::left_of(d),
            _ => Value::Null,
        };
        json!({"id": self.id, "generic": true, "unit": self.unit, "capacity_left": left,
               "source": why.clone().unwrap_or_else(|| "the pool's read".to_string()), "reserve": self.reserve,
               "job_cost": cost, "plan_cost": self.cfg.get("plan_cost").cloned().unwrap_or(json!(0)),
               "guard": "skip", "guard_why": why,
               "stop_active": data.as_ref().is_some_and(|d| Self::state_of(d) == "RED")})
    }

    /// `conditions(read, s, now, mk)`.
    pub fn conditions(&self, read: Option<&Value>, now: f64) -> Vec<Condition> {
        let (data, why) = self.snapshot(read, now);
        let stale = format!("{}SOURCE_STALE", self.prefix);
        let guard = format!("{}GUARD", self.prefix);
        let (Some(data), None) = (data, &why) else {
            let w = why.unwrap_or_default();
            return vec![Condition::new(
                &stale,
                "SOURCE_STALE",
                "ATTENTION",
                &format!("pool {}: {w}", self.id),
            )];
        };
        let st = Self::state_of(&data);
        if st == "RED" || self.at_reserve(&data) {
            return vec![Condition::new(
                &guard,
                "GUARD_STOP",
                "ACTION",
                &format!("pool {}: capacity reserve reached or pool stopped", self.id),
            )];
        }
        if st == "UNKNOWN" {
            return vec![Condition::new(
                &stale,
                "SOURCE_STALE",
                "ATTENTION",
                &format!("pool {}: state UNKNOWN", self.id),
            )];
        }
        if st == "AMBER" {
            return vec![Condition::new(
                &guard,
                "GUARD_NEAR",
                "ATTENTION",
                &format!("pool {}: state AMBER", self.id),
            )];
        }
        Vec::new()
    }

    /// `good_keys(read)`: only actual validation clears a source failure.
    pub fn good_keys(&self, read: Option<&Value>) -> Vec<String> {
        let when = read
            .and_then(Value::as_object)
            .map_or(0.0, |r| r.get("time").and_then(pyval::num).unwrap_or(0.0));
        let (_, why) = self.snapshot(read, when);
        if why.is_none() {
            vec![format!("{}SOURCE_STALE", self.prefix)]
        } else {
            Vec::new()
        }
    }

    pub fn owns(&self, key: &str) -> bool {
        key == format!("{}SOURCE_STALE", self.prefix) || key == format!("{}GUARD", self.prefix)
    }

    /// `resource(read, now)`: the pool's resource record.
    pub fn resource(&self, read: Option<&Value>, now: f64) -> Value {
        let (data, mut why) = self.snapshot(read, now);
        let cap = data.as_ref().and_then(|d| d.get("capacity"));
        let g = |k: &str| cap.and_then(|c| c.get(k)).cloned().unwrap_or(Value::Null);
        let capacity = json!({"unit": self.unit, "total": g("total"), "left": g("left"), "reserve": self.reserve});
        let mut state = match (&why, &data) {
            (None, Some(d)) => Self::state_of(d).to_string(),
            _ => "UNKNOWN".to_string(),
        };
        if state != "UNKNOWN" && data.as_ref().is_some_and(|d| self.at_reserve(d)) {
            state = "RED".into();
            why = Some("capacity reserve reached".into());
        }
        let why_v = match why {
            Some(w) => json!(w),
            None => data
                .as_ref()
                .and_then(|d| d.get("why"))
                .cloned()
                .unwrap_or(Value::Null),
        };
        let load = data
            .as_ref()
            .and_then(|d| d.get("load"))
            .cloned()
            .unwrap_or_else(|| json!({"running": null, "queued": null}));
        json!({"resource": "pool", "id": self.id,
               "location": self.cfg.get("location").cloned().unwrap_or(json!("cloud")),
               "read_time": data.as_ref().and_then(|d| d.get("read_time")).cloned().unwrap_or(Value::Null),
               "stale_after_s": self.stale_after, "state": state, "why": why_v, "capacity": capacity, "load": load,
               "values": [{"key": "job_cost", "value": self.cfg.get("job_cost").cloned().unwrap_or(Value::Null)},
                          {"key": "plan_cost", "value": self.cfg.get("plan_cost").cloned().unwrap_or(json!(0))}]})
    }

    pub fn resources(&self, read: Option<&Value>, now: f64) -> Vec<Value> {
        vec![self.resource(read, now)]
    }

    /// `status(read, s, now, alerts)`: the pool's status record, masked and cleaned.
    pub fn status(&self, read: Option<&Value>, now: f64, alerts: &[Value]) -> Value {
        let row = self.resource(read, now);
        let g = |k: &str| row.get(k).cloned().unwrap_or(Value::Null);
        let why = g("why");
        let reasons = if py::truthy(&why) {
            json!([why])
        } else {
            json!([])
        };
        let rec = json!({"kind": "pool", "time": float(now), "state": g("state"), "reasons": reasons,
                         "capacity": g("capacity"), "load": g("load"), "alerts": alerts, "read_time": g("read_time")});
        let stamped = match rec {
            Value::Object(m) => Value::Object(mm_base::profile::stamp(&m, None, Some(&self.id))),
            other => other,
        };
        text::clean_obj(&text::mask_obj(&stamped))
    }

    /// `guard_args(req)`: the filled start_argv, or (None, why).
    pub fn guard_args(&self, req: &Map<String, Value>) -> (Option<Vec<String>>, Option<String>) {
        let mut values = Map::new();
        for (k, v) in req {
            if v.is_null() {
                continue;
            }
            let t = match v {
                Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
                other => str_of(other),
            };
            values.insert(k.clone(), json!(t));
        }
        values.insert("pool".into(), json!(self.id));
        values.insert(
            "shards".into(),
            json!(str_of(req.get("shards").unwrap_or(&json!(1)))),
        );
        let mut argv = Vec::new();
        if let Some(Value::Array(a)) = self.cfg.get("start_argv") {
            for x in a {
                match pyval::format_named(&str_of(x), &values) {
                    Ok(w) => argv.push(w),
                    Err(pyval::FormatError::Missing(k)) => {
                        return (
                            None,
                            Some(format!("start command needs --{}", k.replace('_', "-"))),
                        );
                    }
                    Err(pyval::FormatError::Other(_)) => {
                        return (None, Some("start command has an invalid template".into()));
                    }
                }
            }
        }
        if argv
            .iter()
            .any(|x| text::clean(x, "") != *x || text::mask(x) != *x)
        {
            return (
                None,
                Some("start command withheld: a word needs cleaning or masking".into()),
            );
        }
        (Some(argv), None)
    }

    pub fn guard(&self, _gargs: &[String]) -> (i32, String) {
        (0, "pool capacity checked".into())
    }

    /// `commands(req)`: the printed start command (one shell-quoted line), through ssh_argv when set.
    pub fn commands(&self, req: &Map<String, Value>) -> Vec<String> {
        let (argv, why) = self.guard_args(req);
        let Some(mut argv) = argv.filter(|a| !a.is_empty()) else {
            return Vec::new();
        };
        if why.is_some() {
            return Vec::new();
        }
        if let Some(Value::Array(ssh)) = self.cfg.get("ssh_argv").filter(|v| py::truthy(v)) {
            let mut full: Vec<String> = ssh.iter().map(str_of).collect();
            full.push(shlex_join(&argv));
            argv = full;
        }
        vec![shlex_join(&argv)]
    }
}

fn failed(now: f64) -> Value {
    json!({"time": float(now), "data": null, "error": "pool read failed or returned invalid state"})
}

/// `shlex.join(words)`.
pub fn shlex_join(words: &[String]) -> String {
    words
        .iter()
        .map(|w| py::shlex_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_state_refuses_a_lone_surrogate() {
        // R3b B5: the shared reader refuses it; it is never repaired into usable GREEN capacity
        let raw = br#"{"schema_version":1,"read_time":1000,"state":"GREEN","capacity":{"unit":"jobs","total":10,"left":10},"load":{"running":0,"queued":0},"why":"\ud800"}"#;
        assert_eq!(
            parse_state(raw),
            Err("read command returned invalid JSON".to_string())
        );
        let ok = String::from_utf8_lossy(raw).replace("\\ud800", "fine");
        assert!(parse_state(ok.as_bytes()).is_ok());
        assert_eq!(
            parse_state(b"[1e400]"),
            Err("read command returned a nonfinite number".to_string())
        );
        assert_eq!(
            parse_state(b"[NaN]"),
            Err("read command returned invalid JSON".to_string())
        );
    }

    fn cfg(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn base() -> Value {
        json!({"pool_id": "p1", "adapter": "static", "unit": "gpu_h", "reserve": 2, "job_cost": 1,
               "start_argv": ["/opt/run", "--kind={kind}", "--n={shards}"], "total": 10})
    }

    #[test]
    fn profile_checks() {
        let ok = GenericPool::new(&cfg(base()), GenericKind::Static).unwrap();
        assert_eq!(ok.prefix, "POOL:p1:");
        let bad = |patch: Value| {
            let mut c = cfg(base());
            for (k, v) in patch.as_object().unwrap() {
                c.insert(k.clone(), v.clone());
            }
            GenericPool::new(&c, GenericKind::Static).unwrap_err().what
        };
        assert_eq!(
            bad(json!({"start_argv": ["/usr/bin/ssh", "h"]})),
            "use ssh_argv for an SSH pool"
        );
        assert_eq!(
            bad(json!({"start_argv": ["{kind}"]})),
            "pool executable must be literal"
        );
        assert_eq!(
            bad(json!({"start_argv": ["/bin/bash", "-lc", "x"]})),
            "shell command strings are not pool argv"
        );
        assert_eq!(
            bad(json!({"start_argv": ["/opt/run", "{nope}"]})),
            "pool p1 has an invalid start_argv template"
        );
        assert_eq!(
            bad(json!({"start_argv": ["/opt/run", "{kind!r}"]})),
            "pool p1 has an invalid start_argv template"
        );
        assert_eq!(
            bad(json!({"start_argv": ["/opt/run", "{"]})),
            "pool p1 has an invalid start_argv template"
        );
        assert_eq!(
            bad(json!({"ssh_argv": ["ssh"]})),
            "pool ssh_argv must be fixed trusted SSH arguments"
        );
        assert_eq!(
            bad(json!({"ssh_argv": ["ssh", "{host}"]})),
            "pool ssh_argv must be fixed trusted SSH arguments"
        );
        assert_eq!(
            bad(json!({"ssh_argv": ["ssh", "a\u{7}"]})),
            "pool ssh_argv must be fixed trusted SSH arguments"
        );
        assert_eq!(bad(json!({"left": 11})), "pool p1 left exceeds total");
        assert_eq!(bad(json!({"unit": "GPU"})), "pool p1 has invalid unit");
    }

    #[test]
    fn commands_are_quoted() {
        let mut c = cfg(base());
        c.insert("ssh_argv".into(), json!(["ssh", "-p", "22", "host"]));
        let p = GenericPool::new(&c, GenericKind::Static).unwrap();
        let req = cfg(json!({"kind": "go test", "shards": 2, "race": true, "sha": null}));
        assert_eq!(
            p.commands(&req),
            vec!["ssh -p 22 host '/opt/run '\"'\"'--kind=go test'\"'\"' --n=2'"]
        );
        let cand = p.candidate(&req, 100.0);
        assert_eq!(cand["capacity_left"], json!(10));
        assert_eq!(cand["source"], json!("the pool's read"));
    }

    #[test]
    fn state_parse() {
        assert!(parse_state(br#"{"a": 1, "a": 2}"#).is_err());
        assert!(parse_state(b"[NaN]").is_err());
        assert_eq!(
            parse_state(b"[1e400]"),
            Err("read command returned a nonfinite number".into())
        );
        let deep = format!("{}1{}", "[".repeat(33), "]".repeat(33));
        assert_eq!(
            parse_state(deep.as_bytes()),
            Err("read command JSON nesting exceeds 32".into())
        );
        let ok = format!("{}1{}", "[".repeat(32), "]".repeat(32));
        assert!(parse_state(ok.as_bytes()).is_ok());
        let good = json!({"schema_version": 1, "read_time": 5, "state": "GREEN",
                          "capacity": {"unit": "gpu_h", "total": 3, "left": 2}, "load": {"running": 0, "queued": 1}});
        assert!(pool_read_valid(&good));
        let mut bad = good.clone();
        bad["load"]["running"] = json!(1.0);
        assert!(!pool_read_valid(&bad));
    }
}
