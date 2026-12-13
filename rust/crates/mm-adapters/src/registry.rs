// SPDX-License-Identifier: Apache-2.0
//! The adapter table (core/mmadapters.py): profile adapter names -> adapters. A second project adds its adapter
//! here (no plugin system). `records` turns one adapter's resource records into the strict, masked, cleaned records
//! of resources.json; a failure is one UNKNOWN record, never a failed tick.

use crate::ci_github::GithubPool;
use crate::deliver_claude::Delivery;
use crate::exec::Runner;
use crate::pool_generic::{GenericKind, GenericPool};
use crate::pyval::str_of;
use crate::queue_fifo::Queue;
use mm_base::settings::SettingsFile;
use mm_base::{MmError, Settings, paths, py, text};
use mm_decide::{Condition, RECORDS_MAX, VALUES_MAX};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub const QUEUE: [&str; 1] = ["fifo-gates"];
pub const POOL: [&str; 3] = ["command", "github-gh", "static"];
pub const DELIVERY: [&str; 1] = ["claude-code-hook"];

/// The pool id rule of `[[pools]]`.
pub fn is_pool_id(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().count() <= 80
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// `_make`'s first step: the adapter name of a profile section; None when it has none (no adapter).
fn adapter_name(
    cfg: Option<&Value>,
    table: &[&str],
    part: &str,
) -> Result<Option<String>, MmError> {
    let Some(name) = cfg.and_then(|c| c.get("adapter")).filter(|v| py::truthy(v)) else {
        return Ok(None);
    };
    match name.as_str() {
        Some(n) if table.contains(&n) => Ok(Some(n.to_string())),
        _ => Err(MmError::new(
            "E_PROFILE",
            format!("unknown {part} adapter {}", py::repr(name)),
            format!("use one of {}", table.join(", ")),
        )),
    }
}

fn section(profile: &Map<String, Value>, key: &str) -> Map<String, Value> {
    profile
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// `queue(profile)`.
pub fn queue(profile: &Map<String, Value>) -> Result<Option<Queue>, MmError> {
    match adapter_name(profile.get("queue"), &QUEUE, "queue")? {
        None => Ok(None),
        Some(_) => Queue::new(&section(profile, "queue")).map(Some),
    }
}

/// `pool_configs(profile)`: normalized pool configs. Legacy [ci] keeps its files and keys; [[pools]] uses explicit,
/// unique ids.
pub fn pool_configs(profile: &Map<String, Value>) -> Result<Vec<Map<String, Value>>, MmError> {
    let Some(configs) = profile.get("pools") else {
        let ci = profile.get("ci").and_then(Value::as_object);
        return Ok(match ci {
            Some(c) if c.get("adapter").is_some_and(py::truthy) => vec![c.clone()],
            _ => Vec::new(),
        });
    };
    if profile.get("ci").is_some_and(py::truthy) {
        return Err(MmError::new(
            "E_PROFILE",
            "[ci] and [[pools]] cannot be combined",
            "use [[pools]] for every pool",
        ));
    }
    let Value::Array(configs) = configs else {
        return Err(MmError::new(
            "E_PROFILE",
            "pools must be a list",
            "use [[pools]] entries",
        ));
    };
    let schema = mm_alerts::schema::load("profile")?;
    let item_schema = schema
        .get("properties")
        .and_then(|p| p.get("pools"))
        .and_then(|p| p.get("items"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for cfg in configs {
        let problems = mm_alerts::schema::validate(cfg, &item_schema)?;
        if let Some(p) = problems.first() {
            return Err(MmError::new(
                "E_PROFILE",
                format!("pool: {p}"),
                "correct [[pools]]; mm check",
            ));
        }
        let Some(c) = cfg.as_object() else {
            return Err(MmError::new(
                "E_PROFILE",
                "pool: not an object",
                "correct [[pools]]; mm check",
            ));
        };
        let ident_v = c.get("id").cloned().unwrap_or(Value::Null);
        let ident = str_of(&ident_v);
        let folded = ident.to_lowercase();
        if !ident_v.is_string() || !is_pool_id(&ident) || seen.contains(&folded) {
            return Err(MmError::new(
                "E_PROFILE",
                format!("pool id is invalid or repeated: {}", py::repr(&ident_v)),
                "use unique ids of 1..80 letters, digits, dots, - or _, starting with a letter or digit",
            ));
        }
        for key in [
            "reserve_minutes",
            "included_minutes",
            "job_minutes",
            "plan_minutes",
        ] {
            if let Some(v) = c.get(key)
                && !crate::pyval::num(v).is_some_and(|x| (0.0..=10_000_000.0).contains(&x))
            {
                return Err(MmError::new(
                    "E_PROFILE",
                    format!("pool {ident} has invalid {key}"),
                    "use a finite number from 0 to 10000000",
                ));
            }
        }
        seen.push(folded);
        let mut n = c.clone();
        n.insert("pool_id".into(), json!(ident));
        n.insert("_multi_pool".into(), json!(true));
        out.push(n);
    }
    Ok(out)
}

/// One pool adapter.
#[derive(Debug, Clone)]
pub enum PoolAdapter {
    Github(GithubPool),
    Generic(GenericPool),
}

impl PoolAdapter {
    /// `_make(POOL, cfg, "pool")`.
    pub fn new(cfg: &Map<String, Value>) -> Result<Option<PoolAdapter>, MmError> {
        let v = Value::Object(cfg.clone());
        Ok(match adapter_name(Some(&v), &POOL, "pool")?.as_deref() {
            None => None,
            Some("github-gh") => Some(PoolAdapter::Github(GithubPool::new(cfg)?)),
            Some("static") => Some(PoolAdapter::Generic(GenericPool::new(
                cfg,
                GenericKind::Static,
            )?)),
            Some(_) => Some(PoolAdapter::Generic(GenericPool::new(
                cfg,
                GenericKind::Command,
            )?)),
        })
    }

    pub fn id(&self) -> &str {
        match self {
            PoolAdapter::Github(p) => &p.id,
            PoolAdapter::Generic(p) => &p.id,
        }
    }

    pub fn prefix(&self) -> &str {
        match self {
            PoolAdapter::Github(p) => &p.prefix,
            PoolAdapter::Generic(p) => &p.prefix,
        }
    }

    /// `scoped`: keys carry the POOL:<id>: prefix.
    pub fn scoped(&self) -> bool {
        match self {
            PoolAdapter::Github(p) => p.scoped,
            PoolAdapter::Generic(_) => true,
        }
    }

    /// `supports_watch`.
    pub fn supports_watch(&self) -> bool {
        matches!(self, PoolAdapter::Github(_))
    }

    pub fn settings(&self, s: &Settings) -> Settings {
        match self {
            PoolAdapter::Github(p) => p.settings(s),
            PoolAdapter::Generic(p) => p.settings(s),
        }
    }

    pub fn cache_file(&self) -> Result<PathBuf, MmError> {
        match self {
            PoolAdapter::Github(p) => p.cache_file(),
            PoolAdapter::Generic(p) => p.cache_file(),
        }
    }

    pub fn watch_file(&self) -> Result<PathBuf, MmError> {
        match self {
            PoolAdapter::Github(p) => p.watch_file(),
            PoolAdapter::Generic(p) => p.watch_file(),
        }
    }

    /// `load_cache()` as a JSON value (None when unusable).
    pub fn load_cache(&self) -> Option<Value> {
        match self {
            PoolAdapter::Github(p) => p.load_cache().map(Value::Object),
            PoolAdapter::Generic(p) => p.load_cache(),
        }
    }

    /// `job(s, now)`: one read in a worker; writes the cache.
    pub fn job(&self, runner: &dyn Runner, now: f64) -> Result<Value, MmError> {
        match self {
            PoolAdapter::Github(p) => p.job(runner, now).map(Value::Object),
            PoolAdapter::Generic(p) => p.job(now),
        }
    }

    pub fn conditions(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
        owner: &str,
    ) -> Result<Vec<Condition>, MmError> {
        match self {
            PoolAdapter::Github(p) => p.conditions(read, s, now, owner),
            PoolAdapter::Generic(p) => Ok(p.conditions(read, now)),
        }
    }

    pub fn good_keys(&self, read: Option<&Value>) -> Vec<String> {
        match self {
            PoolAdapter::Github(p) => p.good_keys(read),
            PoolAdapter::Generic(p) => p.good_keys(read),
        }
    }

    pub fn owns(&self, key: &str) -> bool {
        match self {
            PoolAdapter::Github(p) => p.owns(key),
            PoolAdapter::Generic(p) => p.owns(key),
        }
    }

    pub fn status(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
        alerts: &[Value],
    ) -> Result<Value, MmError> {
        match self {
            PoolAdapter::Github(p) => p.status(read, s, now, alerts),
            PoolAdapter::Generic(p) => Ok(p.status(read, now, alerts)),
        }
    }

    pub fn resources(
        &self,
        read: Option<&Value>,
        s: &Settings,
        now: f64,
    ) -> Result<Vec<Value>, MmError> {
        match self {
            PoolAdapter::Github(p) => p.resources(read, s, now),
            PoolAdapter::Generic(p) => Ok(p.resources(read, now)),
        }
    }

    /// `guard_args(req)`.
    pub fn guard_args(
        &self,
        req: &Map<String, Value>,
    ) -> Result<(Option<Vec<String>>, Option<String>), MmError> {
        match self {
            PoolAdapter::Github(p) => p.guard_args(req),
            PoolAdapter::Generic(p) => Ok(p.guard_args(req)),
        }
    }

    /// `guard(args)`.
    pub fn guard(&self, gargs: &[String]) -> (i32, String) {
        match self {
            PoolAdapter::Github(p) => p.guard(gargs),
            PoolAdapter::Generic(p) => p.guard(gargs),
        }
    }

    /// `commands(req, gargs, watch_cmd)`.
    pub fn commands(
        &self,
        req: &Map<String, Value>,
        gargs: &[String],
        watch_cmd: &str,
    ) -> Result<Vec<String>, MmError> {
        match self {
            PoolAdapter::Github(p) => p.commands(req, gargs, watch_cmd),
            PoolAdapter::Generic(p) => Ok(p.commands(req)),
        }
    }
}

/// `pools(profile)`.
pub fn pools(profile: &Map<String, Value>) -> Result<Vec<PoolAdapter>, MmError> {
    let mut out = Vec::new();
    for cfg in pool_configs(profile)? {
        if let Some(p) = PoolAdapter::new(&cfg)? {
            out.push(p);
        }
    }
    Ok(out)
}

/// `pool(profile)`: the first pool.
pub fn pool(profile: &Map<String, Value>) -> Result<Option<PoolAdapter>, MmError> {
    Ok(pools(profile)?.into_iter().next())
}

/// `delivery(profile)`.
pub fn delivery(profile: &Map<String, Value>) -> Result<Option<Delivery>, MmError> {
    Ok(
        adapter_name(profile.get("delivery"), &DELIVERY, "delivery")?
            .map(|_| Delivery::new(&section(profile, "delivery"))),
    )
}

/// `settings(profile)`: the settings file as the supervisor builds it (real_slots: the queue's slot file), without
/// real_slots when the queue adapter cannot load.
pub fn settings(profile: &Map<String, Value>) -> Result<SettingsFile, MmError> {
    let real = queue(profile).ok().flatten().map(|q| q.slots_path());
    SettingsFile::new(None, real)
}

fn depth_ok(v: &Value, depth: usize) -> bool {
    if depth > 900 {
        return false;
    }
    match v {
        Value::Array(a) => a.iter().all(|x| depth_ok(x, depth.saturating_add(1))),
        Value::Object(m) => m.values().all(|x| depth_ok(x, depth.saturating_add(1))),
        _ => true,
    }
}

/// `records(ad, read, s, now, part)`: the resource records of one adapter (part: ci, delivery or queue) for
/// resources.json. `got`: None when there is no adapter or it has no resources; else the call of its `resources`
/// (a panic in it counts as a failure). The list is cut to RECORDS_MAX records (each one's values to VALUES_MAX),
/// masked, cleaned and checked. Any failure gives one UNKNOWN record (resource "adapter", id part) and one
/// errors.log line.
pub fn records(
    part: &str,
    now: f64,
    got: Option<&dyn Fn() -> Result<Vec<Value>, MmError>>,
) -> Vec<Value> {
    let Some(call) = got else {
        return Vec::new();
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(call));
    let failure = match result {
        Ok(Ok(list)) => {
            let mut out = Vec::new();
            let mut bad = None;
            for r in list.into_iter().take(RECORDS_MAX) {
                let Value::Object(mut r) = r else { continue };
                if let Some(Value::Array(vals)) = r.get_mut("values") {
                    vals.truncate(VALUES_MAX);
                }
                let r = text::clean_obj(&text::mask_obj(&Value::Object(r)));
                if !depth_ok(&r, 0) {
                    bad = Some("RecursionError('maximum recursion depth exceeded')".to_string());
                    break;
                }
                out.push(r);
            }
            match bad {
                None => return out,
                Some(b) => b,
            }
        }
        Ok(Err(e)) => format!("MMError({})", py::repr_str(&e.to_string())),
        Err(_) => "panic".to_string(),
    };
    if let Ok(log) = paths::path(&["state", "errors.log"]) {
        let line = text::mask(&format!(
            "{} resources {part} {failure}",
            mm_base::time::now_local(Some(now))
        ));
        let _ = mm_base::fs::append_line(&log, &line, mm_base::fs::LOG_MAX_BYTES);
    }
    let why = text::clean(
        &text::mask(&format!("{part}.resources failed: {failure}")),
        "",
    );
    vec![
        json!({"resource": "adapter", "id": part, "location": null, "read_time": null, "stale_after_s": null,
                "state": "UNKNOWN", "why": py::slice(&why, None, Some(200))}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_cut_and_fail() {
        let ok = || -> Result<Vec<Value>, MmError> {
            Ok(vec![
                json!({"resource": "pool", "id": "a|b", "values": (0..70).map(|i| json!({"key": "k", "value": i})).collect::<Vec<_>>()}),
                json!(5),
            ])
        };
        let got = records("ci", 0.0, Some(&ok));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["id"], json!("a?b"));
        assert_eq!(got[0]["values"].as_array().map(Vec::len), Some(VALUES_MAX));
        assert!(records("queue", 0.0, None).is_empty());
    }

    #[test]
    fn adapter_names() {
        let p: Map<String, Value> = json!({"queue": {"adapter": "nope"}})
            .as_object()
            .unwrap()
            .clone();
        let e = queue(&p).unwrap_err();
        assert_eq!(
            e.to_string(),
            "E_PROFILE unknown queue adapter 'nope'; fix: use one of fifo-gates"
        );
        let p: Map<String, Value> = json!({"ci": {"adapter": "github-gh"}, "pools": []})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            pool_configs(&p).unwrap_err().what,
            "[ci] and [[pools]] cannot be combined"
        );
    }
}
