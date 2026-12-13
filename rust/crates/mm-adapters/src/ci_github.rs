// SPDX-License-Identifier: Apache-2.0
//! CI pool adapter "github-gh" (adapters/ad_ci_github.py): GitHub Actions read through `gh` (read-only), described
//! as a pool. Every gh call goes through [`gh_run`], which `MM_GH` replaces in tests. Nothing here pushes,
//! dispatches, deletes or changes GitHub.
//!
//! A read (the Python `res` dict) stays a JSON object: it is written to `github.json` and read back, and every
//! reader validates it again ([`usable_snapshot`]).

use crate::compat;
use crate::decimal::Dec;
use crate::exec::Runner;
use crate::pytime;
use crate::pyval::{self, FormatError, float, or_empty, str_of, type_name};
use mm_base::fs::{Locked, write_atomic};
use mm_base::pyjson;
use mm_base::{MmError, Settings, paths, py, text};
use mm_decide::Condition;
use mm_read as files;
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub const RUN_FIELDS: &str = "databaseId,workflowName,headBranch,status,conclusion,createdAt,startedAt,updatedAt,event,url,displayTitle";
pub const QUEUED: [&str; 4] = ["queued", "waiting", "pending", "requested"];
pub const FAILED: [&str; 3] = ["failure", "timed_out", "startup_failure"];
pub const MAX_JOB_READS: usize = 5;
pub const CACHE_BYTES: usize = 2 << 20;
pub const CACHE_DEPTH: usize = 32;
/// Runners kept from one read; the API page holds at most 100.
pub const RUNNERS_MAX: usize = 1000;
pub const READ_PARTS: [&str; 2] = ["runs", "billing"];
/// The alert keys conditions() raises: whole keys, and key prefixes.
pub const OWN_KEYS: [&str; 4] = ["SOURCE_STALE:gh", "GH_STUCK", "GUARD", "GH_PACE"];
pub const OWN_PREFIXES: [&str; 3] = ["SOURCE_STALE:gh-", "GH_FAIL:", "GH_DONE:"];

fn is_pool_id(s: &str) -> bool {
    let mut cs = s.chars();
    let first_ok = cs.next().is_some_and(|c| c.is_ascii_alphanumeric());
    first_ok
        && s.chars().count() <= 80
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// `gh_run(argv, timeout)`: `MM_GH` (tests) or `gh`, through the runner.
pub fn gh_run(
    runner: &dyn Runner,
    argv: &[String],
    timeout: f64,
) -> Result<(Option<i32>, String), MmError> {
    let exe = paths::env_var("MM_GH").unwrap_or_else(|| "gh".to_string());
    let mut full = vec![exe];
    full.extend(argv.iter().cloned());
    Ok(runner.run(&full, timeout))
}

fn args(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| (*s).to_string()).collect()
}

fn rc_text(rc: Option<i32>) -> String {
    rc.map_or_else(|| "None".to_string(), |r| r.to_string())
}

/// `iso(text)`: `datetime.fromisoformat(str(text).replace("Z", "+00:00")).timestamp()`; Err: the ValueError text.
pub fn iso(v: &Value) -> Result<f64, String> {
    pytime::fromisoformat(&str_of(v).replace('Z', "+00:00"))
}

// ------------------------------------------------------------------------------------------------ billing

/// `BillingError`: its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillingError(pub String);

/// What parse_billing can end in besides a result: a BillingError, or Python's decimal.Overflow (which is no
/// BillingError: the Python caller does not catch it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BillingFailure {
    Billing(BillingError),
    Overflow,
}

/// A billing JSON value: numbers are exact decimals (Python `parse_float=Decimal, parse_int=Decimal`), made
/// from each number's exact token (`pyjson::loads_decimal`, `pyjson::decimal_text`).
#[derive(Debug, Clone, PartialEq)]
enum Bv {
    Null,
    Bool(bool),
    Dec(Dec),
    Str(String),
    Arr(Vec<Bv>),
    Obj(Vec<(String, Bv)>),
}

impl Bv {
    fn from_value(v: &Value) -> Result<Bv, String> {
        Ok(match v {
            Value::Null => Bv::Null,
            Value::Bool(b) => Bv::Bool(*b),
            Value::Number(n) => Bv::Dec(
                Dec::from_json_number(pyjson::decimal_text(n))
                    .ok_or_else(|| "[<class 'decimal.ConversionSyntax'>]".to_string())?,
            ),
            Value::String(s) => Bv::Str(s.clone()),
            Value::Array(a) => Bv::Arr(a.iter().map(Bv::from_value).collect::<Result<_, _>>()?),
            // pyjson::loads keeps a dict's rule: the last of a repeated key wins, in the place of the first
            Value::Object(o) => Bv::Obj(
                o.iter()
                    .map(|(k, v)| Ok((k.clone(), Bv::from_value(v)?)))
                    .collect::<Result<_, String>>()?,
            ),
        })
    }

    fn get(&self, k: &str) -> Option<&Bv> {
        match self {
            Bv::Obj(o) => o.iter().find(|(n, _)| n == k).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Python `str(v)` (`repr` inside containers).
    fn py_str(&self) -> String {
        match self {
            Bv::Str(s) => s.clone(),
            Bv::Dec(d) => d.to_sci(),
            other => other.py_repr(),
        }
    }

    fn py_repr(&self) -> String {
        match self {
            Bv::Null => "None".to_string(),
            Bv::Bool(true) => "True".to_string(),
            Bv::Bool(false) => "False".to_string(),
            Bv::Dec(d) => format!("Decimal('{}')", d.to_sci()),
            Bv::Str(s) => py::repr_str(s),
            Bv::Arr(a) => format!(
                "[{}]",
                a.iter().map(Bv::py_repr).collect::<Vec<_>>().join(", ")
            ),
            Bv::Obj(o) => format!(
                "{{{}}}",
                o.iter()
                    .map(|(k, v)| format!("{}: {}", py::repr_str(k), v.py_repr()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

/// `_num(v, what)`.
fn billing_num(v: &Bv, what: &str) -> Result<Dec, BillingError> {
    let short = |v: &Bv| py::slice(&v.py_str(), None, Some(40)).to_string();
    match v {
        Bv::Dec(d) if !d.is_negative() => Ok(d.clone()),
        Bv::Dec(_) => Err(BillingError(format!("{what} is not usable: {}", short(v)))),
        _ => Err(BillingError(format!(
            "{what} is not a number: {}",
            py::repr_str(&short(v))
        ))),
    }
}

/// `parse_billing(text, month, linux_sku)`: (Actions Linux minutes, Actions gross $, Actions net $) of one month
/// (YYYY-MM), exact decimals (each sum in Python's default decimal context).
pub fn parse_billing(
    text_: &str,
    month: &str,
    linux_sku: &str,
) -> Result<(Dec, Dec, Dec), BillingFailure> {
    let fail = |t: String| BillingFailure::Billing(BillingError(t));
    // json.loads(text, parse_float=Decimal, parse_int=Decimal): every number keeps its exact token. NaN, the
    // infinities and a lone surrogate are the shared reader's errors (E_JSON_NUMBER, E_JSON_UNICODE; PORT.md): a
    // BillingError, never a value
    let raw = pyjson::loads_decimal(text_)
        .map_err(|e| fail(format!("billing is not JSON: {}", e.what)))?;
    let data = Bv::from_value(&raw).map_err(|e| fail(format!("billing is not JSON: {e}")))?;
    let Some(Bv::Arr(items)) = data.get("usageItems") else {
        return Err(fail("billing has no usageItems list".to_string()));
    };
    let (mut minutes, mut gross, mut net) = (Dec::zero(), Dec::zero(), Dec::zero());
    let zero = Bv::Dec(Dec::zero());
    for it in items {
        let date = match it.get("date") {
            Some(Bv::Str(d)) if matches!(it, Bv::Obj(_)) => d,
            _ => return Err(fail("an item without a date".to_string())),
        };
        let product = it.get("product").map_or(String::new(), Bv::py_str);
        if py::slice(date, None, Some(7)) != month || product.to_lowercase() != "actions" {
            continue;
        }
        let sku = it.get("sku").map_or(String::new(), Bv::py_str);
        let add = |acc: &Dec, key: &str| -> Result<Dec, BillingFailure> {
            let v = billing_num(it.get(key).unwrap_or(&zero), &format!("{key} of {sku}"))
                .map_err(BillingFailure::Billing)?;
            acc.add(&v).map_err(|_| BillingFailure::Overflow)
        };
        gross = add(&gross, "grossAmount")?;
        net = add(&net, "netAmount")?;
        if sku.to_lowercase() == linux_sku {
            minutes = add(&minutes, "quantity")?;
        }
    }
    Ok((minutes, gross, net))
}

/// `float(Decimal)`.
fn dec_float(d: &Dec) -> f64 {
    d.fmt_f().parse::<f64>().unwrap_or(f64::NAN)
}

// ------------------------------------------------------------------------------------------------ runners

/// `parse_runners(text, labels)`: the runners that carry every label (case-insensitive). Err: the ValueError text.
pub fn parse_runners(text_: &str, labels: &[Value]) -> Result<Vec<Value>, String> {
    let data = pyjson::loads(text_).map_err(|_| "runners is not JSON".to_string())?;
    let Some(Value::Array(runners)) = data.get("runners") else {
        return Err("runners has no runners list".to_string());
    };
    let want: Vec<String> = labels.iter().map(|x| str_of(x).to_lowercase()).collect();
    let mut out = Vec::new();
    for r in runners.iter().take(RUNNERS_MAX) {
        let (Some(Value::String(name)), Some(Value::Array(rl))) = (r.get("name"), r.get("labels"))
        else {
            continue;
        };
        let names: Vec<&str> = rl
            .iter()
            .filter_map(|x| x.get("name").and_then(Value::as_str))
            .collect();
        let have: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
        if !want.iter().all(|w| have.contains(w)) {
            continue;
        }
        let labels: Vec<Value> = names
            .iter()
            .take(50)
            .map(|n| Value::String(py::slice(&text::clean(n, ""), None, Some(60)).to_string()))
            .collect();
        out.push(json!({
            "name": py::slice(&text::clean(name, ""), None, Some(100)),
            "online": r.get("status") == Some(&json!("online")),
            "busy": r.get("busy") == Some(&Value::Bool(true)),
            "labels": labels,
        }));
    }
    Ok(out)
}

/// `read_runners(cfg)`: (runners, None) or ([], why).
pub fn read_runners(
    runner: &dyn Runner,
    cfg: &Map<String, Value>,
) -> Result<(Vec<Value>, Option<String>), MmError> {
    let repo = cfg.get("repo").map(str_of).unwrap_or_default();
    let (rc, out) = gh_run(
        runner,
        &[
            "api".to_string(),
            format!("repos/{repo}/actions/runners?per_page=100"),
        ],
        60.0,
    )?;
    if rc != Some(0) {
        return Ok((
            Vec::new(),
            Some(format!(
                "gh api runners rc={} (the runner list needs admin access to the repository)",
                rc_text(rc)
            )),
        ));
    }
    let labels = match cfg.get("runner_labels") {
        Some(Value::Array(l)) => l.clone(),
        _ => Vec::new(),
    };
    Ok(match parse_runners(&out, &labels) {
        Ok(r) => (r, None),
        Err(e) => (
            Vec::new(),
            Some(py::slice(&text::mask(&e), None, Some(200)).to_string()),
        ),
    })
}

// ------------------------------------------------------------------------------------------------ runs

fn attr_error(v: &Value) -> String {
    format!("'{}' object has no attribute 'get'", type_name(v))
}

fn as_text<'a>(v: &'a Value, what: &str) -> Result<&'a str, String> {
    v.as_str().ok_or_else(|| {
        format!(
            "{what}: expected string or bytes-like object, got '{}'",
            type_name(v)
        )
    })
}

/// `is_noise(r, noise)`: a run that fails by design (profile ci.noise). Err: an error text (a pattern this port
/// cannot use, or a value of the wrong type).
pub fn is_noise(r: &Map<String, Value>, noise: &[Value]) -> Result<bool, String> {
    let empty = Value::String(String::new());
    let name_v = r
        .get("workflowName")
        .filter(|v| py::truthy(v))
        .unwrap_or(&empty);
    for n in noise {
        let Some(n) = n.as_object() else {
            return Err(attr_error(n));
        };
        if let Some(w) = n.get("workflow")
            && name_v != w
        {
            continue;
        }
        if let Some(rx) = n.get("workflow_regex") {
            let re = crate::queue_fifo::compile_pattern(
                as_text(rx, "workflow_regex")?,
                "a noise workflow_regex",
            )
            .map_err(|e| e.what)?;
            if text::search(&re, as_text(name_v, "workflowName")?).is_none() {
                continue;
            }
        }
        if let Some(ev) = n.get("event").filter(|v| py::truthy(v))
            && r.get("event") != Some(ev)
        {
            continue;
        }
        if let Some(rx) = n.get("branch_regex").filter(|v| py::truthy(v)) {
            let re = crate::queue_fifo::compile_pattern(
                as_text(rx, "branch_regex")?,
                "a noise branch_regex",
            )
            .map_err(|e| e.what)?;
            let branch = r
                .get("headBranch")
                .filter(|v| py::truthy(v))
                .unwrap_or(&empty);
            if text::search(&re, as_text(branch, "headBranch")?).is_none() {
                continue;
            }
        }
        return Ok(true);
    }
    Ok(false)
}

fn round_minutes(x: f64) -> Result<i64, String> {
    if x.is_nan() {
        return Err("cannot convert float NaN to integer".to_string());
    }
    py::round_int(x).ok_or_else(|| "cannot convert float infinity to integer".to_string())
}

fn key_error(k: &str) -> String {
    py::repr_str(k)
}

/// `(v or "")[:120]` for a run's display title.
fn title_of(v: Option<&Value>) -> Result<Value, String> {
    match v {
        Some(x) if py::truthy(x) => match x {
            Value::String(s) => Ok(Value::String(py::slice(s, None, Some(120)).to_string())),
            Value::Array(a) => Ok(Value::Array(a.iter().take(120).cloned().collect())),
            Value::Object(_) => Err("slice(None, 120, None)".to_string()),
            other => Err(format!(
                "'{}' object is not subscriptable",
                type_name(other)
            )),
        },
        _ => Ok(Value::String(String::new())),
    }
}

fn int_max(cur: &Value, x: i64) -> Value {
    if cur.as_i64().is_some_and(|c| c >= x) {
        cur.clone()
    } else {
        Value::from(x)
    }
}

/// `summarize_runs(runs, now, noise)`: counts and the failed and stuck runs. Err: the text of the Python exception.
pub fn summarize_runs(
    runs: &Value,
    now: f64,
    noise: &[Value],
) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    out.insert("in_progress".into(), json!(0));
    out.insert("queued".into(), json!(0));
    out.insert("oldest_queued_min".into(), json!(0));
    out.insert("longest_running_min".into(), json!(0));
    out.insert("failed_1h".into(), json!([]));
    out.insert("running".into(), json!([]));
    let list: Vec<Value> = match runs {
        Value::Array(a) => a.clone(),
        Value::Object(m) => m.keys().map(|k| Value::String(k.clone())).collect(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        other => return Err(format!("'{}' object is not iterable", type_name(other))),
    };
    let (mut in_progress, mut queued) = (0i64, 0i64);
    let mut running = Vec::new();
    let mut failed = Vec::new();
    for r in &list {
        let Some(r) = r.as_object() else {
            return Err(attr_error(r));
        };
        let st = r.get("status");
        if st == Some(&json!("in_progress")) {
            in_progress = in_progress.saturating_add(1);
            running.push(r.get("databaseId").cloned().unwrap_or(Value::Null));
            if let Some(sa) = r.get("startedAt").filter(|v| py::truthy(v)) {
                let m = round_minutes((now - iso(sa)?) / 60.0)?;
                let cur = out.get("longest_running_min").cloned().unwrap_or(json!(0));
                out.insert("longest_running_min".into(), int_max(&cur, m));
            }
        } else if st
            .and_then(Value::as_str)
            .is_some_and(|s| QUEUED.contains(&s))
        {
            queued = queued.saturating_add(1);
            let created = r.get("createdAt").ok_or_else(|| key_error("createdAt"))?;
            let m = round_minutes((now - iso(created)?) / 60.0)?;
            let cur = out.get("oldest_queued_min").cloned().unwrap_or(json!(0));
            out.insert("oldest_queued_min".into(), int_max(&cur, m));
        }
        let concluded = r
            .get("conclusion")
            .and_then(Value::as_str)
            .is_some_and(|c| FAILED.contains(&c));
        if concluded
            && !is_noise(r, noise)?
            && let Some(up) = r.get("updatedAt").filter(|v| py::truthy(v))
            && now - iso(up)? < 3600.0
        {
            let g = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
            let mut f = Map::new();
            f.insert("id".into(), g("databaseId"));
            f.insert("workflow".into(), g("workflowName"));
            f.insert("branch".into(), g("headBranch"));
            f.insert("url".into(), g("url"));
            f.insert("title".into(), title_of(r.get("displayTitle"))?);
            failed.push(Value::Object(f));
        }
    }
    out.insert("in_progress".into(), json!(in_progress));
    out.insert("queued".into(), json!(queued));
    out.insert("failed_1h".into(), Value::Array(failed));
    out.insert("running".into(), Value::Array(running));
    Ok(out)
}

/// The runs part of read_all; `res_runs` is set as soon as the summary exists (Python sets it before the job reads).
fn read_runs(
    runner: &dyn Runner,
    repo: &str,
    cfg: &Map<String, Value>,
    now: f64,
    res: &mut Map<String, Value>,
) -> Result<Result<(), String>, MmError> {
    let (rc, out) = gh_run(
        runner,
        &args(&[
            "run", "list", "-R", repo, "--limit", "100", "--json", RUN_FIELDS,
        ]),
        60.0,
    )?;
    if rc != Some(0) {
        return Ok(Err(format!("gh run list rc={}", rc_text(rc))));
    }
    let runs = match pyjson::loads(&out) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e.what)),
    };
    let noise = match cfg.get("noise") {
        Some(Value::Array(n)) => n.clone(),
        _ => Vec::new(),
    };
    let summary = match summarize_runs(&runs, now, &noise) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };
    let ids: Vec<Value> = match summary.get("running") {
        Some(Value::Array(a)) => a.iter().take(MAX_JOB_READS).cloned().collect(),
        _ => Vec::new(),
    };
    res.insert("runs".into(), Value::Object(summary));
    let mut oldest_job = 0.0f64;
    for rid in ids {
        let path = format!(
            "repos/{repo}/actions/runs/{}/jobs?per_page=100",
            str_of(&rid)
        );
        let (rc2, jo) = gh_run(runner, &["api".to_string(), path], 60.0)?;
        if rc2 != Some(0) {
            continue;
        }
        let doc = match pyjson::loads(&jo) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e.what)),
        };
        let Some(d) = doc.as_object() else {
            return Ok(Err(attr_error(&doc)));
        };
        let jobs: Vec<Value> = match d.get("jobs") {
            None => Vec::new(),
            Some(Value::Array(a)) => a.clone(),
            Some(Value::Object(m)) => m.keys().map(|k| Value::String(k.clone())).collect(),
            Some(Value::String(s)) => s.chars().map(|c| Value::String(c.to_string())).collect(),
            Some(other) => {
                return Ok(Err(format!(
                    "'{}' object is not iterable",
                    type_name(other)
                )));
            }
        };
        for job in jobs {
            let Some(j) = job.as_object() else {
                return Ok(Err(attr_error(&job)));
            };
            let q = j
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| QUEUED.contains(&s));
            if let Some(c) = j.get("created_at").filter(|v| py::truthy(v))
                && q
            {
                let t = match iso(c) {
                    Ok(t) => t,
                    Err(e) => return Ok(Err(e)),
                };
                oldest_job = oldest_job.max((now - t) / 60.0);
            }
        }
    }
    let m = match round_minutes(oldest_job) {
        Ok(m) => m,
        Err(e) => return Ok(Err(e)),
    };
    if let Some(Value::Object(r)) = res.get_mut("runs") {
        r.insert("oldest_queued_job_min".into(), json!(m));
    }
    Ok(Ok(()))
}

fn cut200(s: &str) -> String {
    py::slice(s, None, Some(200)).to_string()
}

/// `read_all(cfg, s, now, watch)`: one full GitHub read (runs, queued jobs of running runs, billing, runners,
/// watched runs). A failed part keeps its error text; the other parts still count. Err: an exception that the
/// Python does not catch here either (gh output that is not UTF-8, a decimal overflow).
pub fn read_all(
    runner: &dyn Runner,
    cfg: &Map<String, Value>,
    now: f64,
    watch: &mut Map<String, Value>,
) -> Result<Map<String, Value>, MmError> {
    let repo = cfg.get("repo").map(str_of).unwrap_or_default();
    let mut res = Map::new();
    res.insert("time".into(), float(now));
    let mut errors = Map::new();
    res.insert(
        "pool_id".into(),
        cfg.get("pool_id").cloned().unwrap_or(Value::Null),
    );
    if let Err(e) = read_runs(runner, &repo, cfg, now, &mut res)? {
        errors.insert("runs".into(), Value::String(cut200(&e)));
    }
    let billing_path = cfg.get("billing_path").map(str_of).unwrap_or_default();
    let (rc, out) = gh_run(runner, &["api".to_string(), billing_path], 60.0)?;
    let sku = cfg
        .get("linux_sku")
        .map_or_else(|| "actions linux".to_string(), str_of);
    let month = pytime::gm_year_month(now).unwrap_or_default();
    let parsed = if rc == Some(0) {
        parse_billing(&out, &month, &sku)
    } else {
        Err(BillingFailure::Billing(BillingError(format!(
            "gh api billing rc={}",
            rc_text(rc)
        ))))
    };
    match parsed {
        Ok((m, g, n)) => {
            res.insert(
                "billing".into(),
                json!({"minutes": pyval::float_checked(dec_float(&m))?,
                    "gross": pyval::float_checked(dec_float(&g))?, "net": pyval::float_checked(dec_float(&n))?}),
            );
        }
        Err(BillingFailure::Billing(BillingError(e))) => {
            errors.insert("billing".into(), Value::String(cut200(&e)));
        }
        Err(BillingFailure::Overflow) => {
            return Err(MmError::new(
                "E_BILLING",
                "billing sum overflows the decimal context",
                "check the billing data",
            ));
        }
    }
    if cfg.get("runner_labels").is_some_and(py::truthy) {
        let (runners, why) = match read_runners(runner, cfg) {
            Ok(x) => x,
            Err(e) => (
                Vec::new(),
                Some(cut200(&text::mask(&format!("runners read failed: {e}")))),
            ),
        };
        res.insert("runners".into(), Value::Array(runners));
        res.insert(
            "runners_error".into(),
            why.map_or(Value::Null, Value::String),
        );
    }
    poll_watched(runner, watch, now, &repo)?;
    res.insert("errors".into(), Value::Object(errors));
    res.insert("watched".into(), Value::Object(watch.clone()));
    Ok(reorder(res))
}

/// The Python dict's key order: time, errors, pool_id, then the parts as they were added.
fn reorder(mut res: Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for k in [
        "time",
        "errors",
        "pool_id",
        "runs",
        "billing",
        "runners",
        "runners_error",
        "watched",
    ] {
        if let Some(v) = res.remove(k) {
            out.insert(k.into(), v);
        }
    }
    out.extend(res);
    out
}

// ------------------------------------------------------------------------------------------------ gh-watch

/// `watch_file(pool_id)`.
pub fn watch_file(pool_id: Option<&str>) -> Result<PathBuf, MmError> {
    match pool_id {
        Some(id) => {
            if !is_pool_id(id) {
                return Err(MmError::new(
                    "E_VALUE",
                    "invalid pool id",
                    "use a pool id from the profile",
                ));
            }
            paths::path(&["state", "pools", id, "watch.json"])
        }
        None => paths::path(&["state", "gh-watch.json"]),
    }
}

fn lock_file(pool_id: Option<&str>) -> Result<PathBuf, MmError> {
    match pool_id {
        Some(_) => {
            let f = watch_file(pool_id)?;
            Ok(PathBuf::from(format!("{}.lock", f.to_string_lossy())))
        }
        None => paths::path(&["state", "gh-watch.lock"]),
    }
}

fn is_run_id(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// `_watch_records(doc)`: the usable watched runs; a bad completion time is pending again.
pub fn watch_records(doc: Option<&Map<String, Value>>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(doc) = doc else {
        return out;
    };
    for (rid, row) in doc {
        let Some(row) = row.as_object() else { continue };
        if !is_run_id(rid) {
            continue;
        }
        let mut row = row.clone();
        if let Some(d) = row.get("done_at")
            && !d.is_null()
            && !snapshot_number(d)
        {
            row.insert("done_at".into(), Value::Null);
        }
        out.insert(rid.clone(), Value::Object(row));
    }
    out
}

fn io_error(e: &std::io::Error) -> MmError {
    MmError::new("E_IO", py::oserror_text(e, None), "check the data folder")
}

/// `watch_add(run_id, note, now, pool_id)`.
pub fn watch_add(run_id: &str, note: &str, now: f64, pool_id: Option<&str>) -> Result<(), MmError> {
    if !is_run_id(run_id) {
        return Err(MmError::new(
            "E_VALUE",
            "a run id is digits only",
            "pass the numeric run id",
        ));
    }
    let file = watch_file(pool_id)?;
    let _lock = Locked::new(&lock_file(pool_id)?).map_err(|e| io_error(&e))?;
    let mut w = watch_records(cache_object(&file).as_ref());
    w.insert(
        run_id.to_string(),
        json!({"added": float(now), "note": py::slice(note, None, Some(200)), "status": null,
               "conclusion": null, "done_at": null}),
    );
    write_atomic(&file, &pyjson::dumps_sorted(&Value::Object(w))).map_err(|e| io_error(&e))
}

/// `poll_watched(watch, now, repo)`: refresh each watched run that is not done (in place).
pub fn poll_watched(
    runner: &dyn Runner,
    watch: &mut Map<String, Value>,
    now: f64,
    repo: &str,
) -> Result<(), MmError> {
    for (rid, w) in watch.iter_mut() {
        let Some(w) = w.as_object_mut() else {
            return Err(MmError::new("E_WATCH", attr_error(w), "mm watch again"));
        };
        if w.get("done_at").is_some_and(py::truthy) {
            continue;
        }
        let (rc, out) = gh_run(
            runner,
            &args(&[
                "run",
                "view",
                rid,
                "-R",
                repo,
                "--json",
                "status,conclusion,url,workflowName,displayTitle,updatedAt",
            ]),
            60.0,
        )?;
        if rc != Some(0) {
            w.insert(
                "error".into(),
                Value::String(format!("gh run view rc={}", rc_text(rc))),
            );
            continue;
        }
        let Ok(d) = pyjson::loads(&out) else {
            w.insert("error".into(), Value::String("unreadable".into()));
            continue;
        };
        let Some(d) = d.as_object() else {
            return Err(MmError::new(
                "E_WATCH",
                attr_error(&d),
                "check the gh output",
            ));
        };
        let g = |k: &str| d.get(k).cloned().unwrap_or(Value::Null);
        let title = title_of(d.get("displayTitle"))
            .map_err(|e| MmError::new("E_WATCH", e, "check the gh output"))?;
        w.insert("status".into(), g("status"));
        w.insert("conclusion".into(), g("conclusion"));
        w.insert("url".into(), g("url"));
        w.insert("title".into(), title);
        w.insert("error".into(), Value::Null);
        if d.get("status") == Some(&json!("completed")) {
            w.insert("done_at".into(), float(now));
        }
    }
    Ok(())
}

/// `save_watch(watch, pool_id)`: merge the observed status into the file (runs added meanwhile stay); forget runs
/// done more than a day ago.
pub fn save_watch(watch: &Map<String, Value>, pool_id: Option<&str>) -> Result<(), MmError> {
    let file = watch_file(pool_id)?;
    let _lock = Locked::new(&lock_file(pool_id)?).map_err(|e| io_error(&e))?;
    let mut cur = watch_records(cache_object(&file).as_ref());
    for (rid, w) in watch {
        if let (Some(Value::Object(row)), Some(w)) = (cur.get_mut(rid), w.as_object()) {
            for (k, v) in w {
                if k != "added" && k != "note" {
                    row.insert(k.clone(), v.clone());
                }
            }
        }
    }
    let t = mm_base::time::now();
    let mut kept = Map::new();
    for (k, v) in cur {
        let done = v.get("done_at");
        let keep = match done {
            Some(d) if py::truthy(d) => pyval::num(d).is_some_and(|d| t - d < 86_400.0),
            _ => true,
        };
        if keep {
            kept.insert(k, v);
        }
    }
    write_atomic(&file, &pyjson::dumps_sorted(&Value::Object(kept))).map_err(|e| io_error(&e))
}

// ------------------------------------------------------------------------------------------------ alerts

fn s_num(s: &Settings, k: &str) -> Result<f64, MmError> {
    s.num(k)
}

fn s_val<'a>(s: &'a Settings, k: &str) -> Result<&'a Value, MmError> {
    s.get(k).ok_or_else(|| {
        MmError::new(
            "E_SETTING",
            format!("setting {k} is missing"),
            "correct settings.toml; mm check",
        )
    })
}

/// `money_stop(gross, s)`: allowed_gross_usd 0 = no paid use: any gross amount stops; else the stop is at the limit.
pub fn money_stop(gross: f64, s: &Settings) -> Result<bool, MmError> {
    let lim = s_num(s, "github.allowed_gross_usd")?;
    Ok(if lim == 0.0 {
        gross > lim
    } else {
        gross >= lim
    })
}

pub fn money_near(gross: f64, s: &Settings) -> Result<bool, MmError> {
    let lim = s_num(s, "github.allowed_gross_usd")?;
    Ok(lim > 0.0 && gross >= lim * s_num(s, "github.near_gross_pct")? / 100.0)
}

/// `month_pace(minutes, now)`.
pub fn month_pace(minutes: f64, now: f64) -> f64 {
    let Some((y, m, d, h, mi, _)) = pytime::gmtime(now) else {
        return f64::NAN;
    };
    // gmtime's fields: day 1..31, hour 0..23, minute 0..59
    #[allow(clippy::cast_precision_loss)]
    let day = (d as f64 - 1.0) + (h as f64 * 3600.0 + mi as f64 * 60.0) / 86400.0;
    #[allow(clippy::cast_precision_loss)]
    let dim = pytime::days_in_month(y, m) as f64;
    minutes / day.max(0.5) * dim
}

/// `good_keys(gh)`: the SOURCE_STALE keys a fresh read proves good.
pub fn good_keys(gh: Option<&Map<String, Value>>) -> Vec<String> {
    let Some(gh) = gh.filter(|g| !g.is_empty()) else {
        return Vec::new();
    };
    let errs = gh.get("errors").and_then(Value::as_object);
    let mut out = vec!["SOURCE_STALE:gh".to_string()];
    for p in READ_PARTS {
        if !errs.is_some_and(|e| e.contains_key(p)) {
            out.push(format!("SOURCE_STALE:gh-{p}"));
        }
    }
    out
}

/// `owns(key)`: an alert key this adapter raises.
pub fn owns(key: &str) -> bool {
    OWN_KEYS.contains(&key) || OWN_PREFIXES.iter().any(|p| key.starts_with(p))
}

fn time_of(gh: &Map<String, Value>) -> f64 {
    gh.get("time").and_then(pyval::num).unwrap_or(0.0)
}

fn need_num(m: &Map<String, Value>, k: &str) -> Result<f64, MmError> {
    m.get(k).and_then(pyval::num).ok_or_else(|| {
        MmError::new(
            "E_INPUT",
            format!("{} is missing or not a number", py::repr_str(k)),
            "pass a valid read",
        )
    })
}

fn sub_map<'a>(gh: &'a Map<String, Value>, k: &str) -> Option<&'a Map<String, Value>> {
    gh.get(k)
        .filter(|v| py::truthy(v))
        .and_then(Value::as_object)
}

/// `conditions(gh, s, now, mk, owner)`: GH_FAIL, GH_STUCK, GH_DONE, GUARD_NEAR/STOP, GH_PACE and gh SOURCE_STALE
/// from the last read.
pub fn conditions(
    gh: Option<&Map<String, Value>>,
    s: &Settings,
    now: f64,
    owner: &str,
) -> Result<Vec<Condition>, MmError> {
    let mut out = Vec::new();
    let gh = gh.filter(|g| !g.is_empty());
    let stale = s_num(s, "github.stale_minutes")? * 60.0;
    if gh.is_none_or(|g| now - time_of(g) > stale) {
        let age = match gh {
            None => "never read".to_string(),
            Some(g) => format!("{} min old", py::fmt_f((now - time_of(g)) / 60.0, 0)),
        };
        out.push(Condition::new(
            "SOURCE_STALE:gh",
            "SOURCE_STALE",
            "ATTENTION",
            &format!("source gh is stale: {age}"),
        ));
    }
    let Some(gh) = gh else { return Ok(out) };
    if let Some(errs) = gh.get("errors").and_then(Value::as_object) {
        for (part, err) in errs {
            let e = err
                .as_str()
                .map(|t| py::slice(t, None, Some(100)).to_string())
                .unwrap_or_else(|| str_of(err));
            out.push(Condition::new(
                &format!("SOURCE_STALE:gh-{part}"),
                "SOURCE_STALE",
                "ATTENTION",
                &format!("GitHub {part} read failed: {e}"),
            ));
        }
    }
    if let Some(r) = sub_map(gh, "runs") {
        if let Some(Value::Array(failed)) = r.get("failed_1h") {
            for f in failed {
                let g = |k: &str| f.get(k).map(str_of).unwrap_or_else(|| "None".to_string());
                let title = f.get("title").and_then(Value::as_str).unwrap_or("");
                let mut c = Condition::new(
                    &format!("GH_FAIL:{}", g("id")),
                    "GH_FAIL",
                    "ATTENTION",
                    &format!(
                        "GitHub run failed: {} on {} ({}) {}",
                        g("workflow"),
                        g("branch"),
                        py::slice(title, None, Some(50)),
                        g("url")
                    ),
                );
                c.investigate = json!({"question": "Why did this GitHub run fail?",
                                       "hypotheses": ["a real test failure", "a known Linux-only case", "infrastructure"]});
                out.push(c);
            }
        }
        let mut stuck = Vec::new();
        let n = |k: &str| r.get(k).and_then(pyval::num).unwrap_or(0.0);
        let d = |k: &str| py::fmt_d(n(k)).unwrap_or_default();
        if n("oldest_queued_min") > s_num(s, "github.stuck_queued_minutes")? {
            stuck.push(format!("a run queued {} min", d("oldest_queued_min")));
        }
        if n("oldest_queued_job_min") > s_num(s, "github.stuck_queued_minutes")? {
            stuck.push(format!("a job queued {} min", d("oldest_queued_job_min")));
        }
        if n("longest_running_min") > s_num(s, "github.stuck_running_minutes")? {
            stuck.push(format!("a run running {} min", d("longest_running_min")));
        }
        if !stuck.is_empty() {
            out.push(Condition::new(
                "GH_STUCK",
                "GH_STUCK",
                "ATTENTION",
                &format!("GitHub: {}.", stuck.join("; ")),
            ));
        }
    }
    if let Some(b) = sub_map(gh, "billing") {
        let m = need_num(b, "minutes")?;
        let gross = need_num(b, "gross")?;
        let limit = s_num(s, "github.allowed_gross_usd")?;
        let mv = b.get("minutes").cloned().unwrap_or(Value::Null);
        if money_stop(gross, s)? || m >= s_num(s, "github.stop_minutes")? {
            let mut c = Condition::new(
                "GUARD",
                "GUARD_STOP",
                "ACTION",
                &format!(
                    "GitHub: gross ${} of ${}, {} of {} minutes this month: no dispatch; tell {owner}.",
                    py::fmt_f(gross, 2),
                    py::fmt_g(limit),
                    py::fmt_f(m, 0),
                    py::fmt_g(s_num(s, "github.included_minutes")?)
                ),
            );
            c.value = mv.clone();
            c.band = json!(5000);
            out.push(c);
        } else if money_near(gross, s)? || m >= s_num(s, "github.near_minutes")? {
            let mut c = Condition::new(
                "GUARD",
                "GUARD_NEAR",
                "ATTENTION",
                &format!(
                    "GitHub: gross ${} of ${}, {} minutes this month.",
                    py::fmt_f(gross, 2),
                    py::fmt_g(limit),
                    py::fmt_f(m, 0)
                ),
            );
            c.value = mv.clone();
            c.band = json!(5000);
            out.push(c);
        }
        let pace = month_pace(m, now);
        if pace > s_num(s, "github.pace_minutes")? {
            let mut c = Condition::new(
                "GH_PACE",
                "GH_PACE",
                "ATTENTION",
                &format!(
                    "GitHub month pace {} minutes ({} used); limit {}.",
                    py::fmt_f(pace, 0),
                    py::fmt_f(m, 0),
                    py::fmt_g(s_num(s, "github.pace_minutes")?)
                ),
            );
            c.value = pyval::float_checked(pace)?;
            c.band = json!(5000);
            out.push(c);
        }
    }
    if let Some(watched) = sub_map(gh, "watched") {
        let window = s_num(s, "github.done_alert_minutes")? * 60.0;
        for (rid, w) in watched {
            let Some(done) = w.get("done_at").filter(|v| py::truthy(v)) else {
                continue;
            };
            if pyval::num(done).is_some_and(|d| now - d < window) {
                let g = |k: &str| w.get(k).map(str_of).unwrap_or_else(|| "None".to_string());
                out.push(Condition::new(
                    &format!("GH_DONE:{rid}"),
                    "GH_DONE",
                    "ATTENTION",
                    &format!(
                        "Watched GitHub run {rid} ended: {} ({}). {} {}",
                        g("conclusion"),
                        or_empty(w.get("note")),
                        or_empty(w.get("title")),
                        or_empty(w.get("url"))
                    ),
                ));
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------ the pool record

/// `_snapshot_number(v)`: a finite number >= 0, not a bool.
pub fn snapshot_number(v: &Value) -> bool {
    pyval::finite(v).is_some_and(|x| x >= 0.0)
}

/// `_cache_object`'s walk: false for nesting at CACHE_DEPTH or a number that is not a snapshot number (finite,
/// >= 0). A repeated key and the non-finite constants are refused by `loads_strict` before.
fn cache_ok(v: &Value, depth: usize) -> bool {
    match v {
        Value::Array(_) | Value::Object(_) if depth >= CACHE_DEPTH => false,
        Value::Array(a) => a.iter().all(|x| cache_ok(x, depth.saturating_add(1))),
        Value::Object(o) => o.values().all(|x| cache_ok(x, depth.saturating_add(1))),
        Value::Number(_) => snapshot_number(v),
        _ => true,
    }
}

/// `_cache_object(path)`: a bounded cached JSON object; None for a bad file (never an error).
pub fn cache_object(path: &std::path::Path) -> Option<Map<String, Value>> {
    let raw = files::read_regular(path, CACHE_BYTES + 1)?;
    if raw.len() > CACHE_BYTES {
        return None;
    }
    // json.loads(raw, object_pairs_hook=<refuse repeats>, parse_constant=<refuse>): loads_strict; any error
    // (also the port's E_JSON_NUMBER and E_JSON_UNICODE) makes the cache unavailable
    let tree = compat::loads_strict_bytes(&raw).ok()?;
    if !cache_ok(&tree, 0) {
        return None;
    }
    match tree {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// `usable_snapshot(read, now)`: a cached adapter read, or None when it cannot be used safely.
pub fn usable_snapshot(read: Option<&Value>, now: Option<f64>) -> Option<&Map<String, Value>> {
    let r = read?.as_object()?;
    let t = r.get("time")?;
    if !snapshot_number(t) {
        return None;
    }
    if let Some(now) = now
        && pyval::num(t)? > now + 5.0
    {
        return None;
    }
    match r.get("errors") {
        Some(e) if py::truthy(e) => {
            let e = e.as_object()?;
            if e.values().any(|v| !v.is_string()) {
                return None;
            }
        }
        _ => {}
    }
    if let Some(b) = r.get("billing")
        && !b.is_null()
    {
        let b = b.as_object()?;
        if ["minutes", "gross"]
            .iter()
            .any(|k| !b.get(*k).is_some_and(snapshot_number))
        {
            return None;
        }
    }
    let empty = Map::new();
    let runs = match r.get("runs") {
        Some(v) if py::truthy(v) => v.as_object()?,
        _ => &empty,
    };
    for k in [
        "in_progress",
        "queued",
        "oldest_queued_min",
        "oldest_queued_job_min",
        "longest_running_min",
    ] {
        if let Some(v) = runs.get(k)
            && !snapshot_number(v)
        {
            return None;
        }
    }
    let failed = match runs.get("failed_1h") {
        None => &[][..],
        Some(Value::Array(a)) => a.as_slice(),
        Some(_) => return None,
    };
    for row in failed {
        let row = row.as_object()?;
        if !row.contains_key("id") || !row.get("title").is_some_and(Value::is_string) {
            return None;
        }
        for k in ["workflow", "branch", "url"] {
            match row.get(k) {
                Some(Value::String(_) | Value::Null) => {}
                _ => return None,
            }
        }
    }
    match r.get("watched") {
        Some(w) if py::truthy(w) => {
            let w = w.as_object()?;
            for row in w.values() {
                let row = row.as_object()?;
                if let Some(d) = row.get("done_at")
                    && !d.is_null()
                    && !snapshot_number(d)
                {
                    return None;
                }
            }
        }
        _ => {}
    }
    Some(r)
}

/// `pool_state(gh, s, now)`: GREEN / AMBER / RED / UNKNOWN and the reasons.
pub fn pool_state(
    gh: Option<&Map<String, Value>>,
    s: &Settings,
    now: f64,
) -> Result<(String, Vec<String>), MmError> {
    let stale = s_num(s, "github.stale_minutes")? * 60.0;
    let Some(gh) = gh.filter(|g| !g.is_empty() && now - time_of(g) <= stale) else {
        return Ok(("UNKNOWN".into(), vec!["no fresh read".into()]));
    };
    let mut why = Vec::new();
    if let Some(b) = sub_map(gh, "billing") {
        let (gross, m) = (need_num(b, "gross")?, need_num(b, "minutes")?);
        if money_stop(gross, s)? || m >= s_num(s, "github.stop_minutes")? {
            return Ok((
                "RED".into(),
                vec![format!(
                    "budget stop: gross ${}, {} minutes",
                    py::fmt_f(gross, 2),
                    py::fmt_f(m, 0)
                )],
            ));
        }
        if money_near(gross, s)? || m >= s_num(s, "github.near_minutes")? {
            why.push("budget near".to_string());
        }
    }
    if let Some(r) = sub_map(gh, "runs")
        && r.get("oldest_queued_min")
            .and_then(pyval::num)
            .unwrap_or(0.0)
            > s_num(s, "github.stuck_queued_minutes")?
    {
        why.push("runs queue".to_string());
    }
    if let Some(e) = gh.get("errors").filter(|v| py::truthy(v)) {
        let keys: Vec<String> = match e {
            Value::Object(m) => m.keys().cloned().collect(),
            Value::Array(a) => a.iter().map(str_of).collect(),
            Value::String(t) => t.chars().map(String::from).collect(),
            other => vec![str_of(other)],
        };
        why.push(format!("read errors: {}", keys.join(", ")));
    }
    Ok(if why.is_empty() {
        ("GREEN".into(), vec!["budget and queue fine".into()])
    } else {
        ("AMBER".into(), why)
    })
}

fn runner_state(online: Option<bool>, busy: Option<bool>) -> &'static str {
    match (online, busy) {
        (None, _) | (Some(true), None) => "UNKNOWN",
        (Some(false), _) => "RED",
        (Some(true), Some(true)) => "STEADY",
        (Some(true), Some(false)) => "GREEN",
    }
}

/// `pool_resources(gh, s, now, pool_id)`: the pool's resource records from its last read (pure).
pub fn pool_resources(
    gh: Option<&Map<String, Value>>,
    s: &Settings,
    now: f64,
    pool_id: &str,
) -> Result<Vec<Value>, MmError> {
    let (st, why) = pool_state(gh, s, now)?;
    let empty = Map::new();
    let g = gh.unwrap_or(&empty);
    let b = sub_map(g, "billing");
    let r = sub_map(g, "runs").unwrap_or(&empty);
    let read_time = g.get("time").cloned().unwrap_or(Value::Null);
    let stale_after = pyval::mul(s_val(s, "github.stale_minutes")?, &json!(60))?;
    let included = s_val(s, "github.included_minutes")?.clone();
    let left = match b {
        None => Value::Null,
        Some(b) => {
            let m = b
                .get("minutes")
                .ok_or_else(|| MmError::new("E_INPUT", "'minutes'", "pass a valid read"))?;
            pyval::round_nd(&pyval::sub(&included, m)?, 1)?
        }
    };
    let used = match b {
        None => Value::Null,
        Some(b) => {
            let gross = b
                .get("gross")
                .ok_or_else(|| MmError::new("E_INPUT", "'gross'", "pass a valid read"))?;
            pyval::round_nd(gross, 2)?
        }
    };
    let mut pool = Map::new();
    pool.insert("resource".into(), json!("pool"));
    pool.insert("id".into(), json!(pool_id));
    pool.insert("location".into(), json!("cloud"));
    pool.insert("read_time".into(), read_time.clone());
    pool.insert("stale_after_s".into(), stale_after.clone());
    pool.insert("state".into(), json!(st));
    pool.insert(
        "why".into(),
        if st == "GREEN" {
            Value::Null
        } else {
            json!(why.join("; "))
        },
    );
    pool.insert(
        "capacity".into(),
        json!({"unit": "minutes", "total": included, "left": left,
               "reserve": s_val(s, "github.reserve_minutes")?}),
    );
    pool.insert(
        "load".into(),
        json!({"running": r.get("in_progress").cloned().unwrap_or(Value::Null),
               "queued": r.get("queued").cloned().unwrap_or(Value::Null)}),
    );
    pool.insert(
        "values".into(),
        json!([{"key": "used_usd", "value": used},
               {"key": "allowed_usd", "value": s_val(s, "github.allowed_gross_usd")?}]),
    );
    let mut out = vec![Value::Object(pool)];
    let head = |id: &str| {
        let mut m = Map::new();
        m.insert("resource".into(), json!("runner"));
        m.insert("id".into(), json!(id));
        m.insert("parent".into(), json!(pool_id));
        m.insert("location".into(), json!("self-hosted"));
        m.insert("read_time".into(), read_time.clone());
        m.insert("stale_after_s".into(), stale_after.clone());
        m
    };
    if let Some(Value::Array(runners)) = g.get("runners") {
        for x in runners {
            let Some(name) = x
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
            else {
                continue;
            };
            let online = x.get("online").and_then(Value::as_bool);
            let busy = x.get("busy").and_then(Value::as_bool);
            let mut m = head(name);
            m.insert("state".into(), json!(runner_state(online, busy)));
            m.insert("why".into(), Value::Null);
            m.insert(
                "values".into(),
                json!([{"key": "online", "value": online}, {"key": "busy", "value": busy}]),
            );
            out.push(Value::Object(m));
        }
    }
    if let Some(Value::String(e)) = g.get("runners_error")
        && !e.is_empty()
    {
        let mut m = head("runners");
        m.insert("state".into(), json!("UNKNOWN"));
        m.insert("why".into(), json!(e));
        out.push(Value::Object(m));
    }
    Ok(out)
}

/// The GitHub pool adapter object (`Pool(cfg)`).
#[derive(Debug, Clone)]
pub struct GithubPool {
    pub cfg: Map<String, Value>,
    pub id: String,
    pub scoped: bool,
    pub prefix: String,
}

impl GithubPool {
    pub fn new(cfg: &Map<String, Value>) -> Result<GithubPool, MmError> {
        let id = match cfg.get("pool_id") {
            Some(Value::String(s)) => s.clone(),
            _ => {
                return Err(MmError::new(
                    "E_PROFILE",
                    "a pool has no id",
                    "correct the profile; mm check",
                ));
            }
        };
        let scoped = cfg.get("_multi_pool").is_some_and(py::truthy);
        let prefix = if scoped {
            format!("POOL:{id}:")
        } else {
            String::new()
        };
        Ok(GithubPool {
            cfg: cfg.clone(),
            id,
            scoped,
            prefix,
        })
    }

    /// `settings(s)`: the global thresholds, with this pool's capacity and reserve when configured.
    pub fn settings(&self, s: &Settings) -> Settings {
        let mut out = s.clone();
        for k in ["reserve_minutes", "included_minutes"] {
            if let Some(v) = self.cfg.get(k) {
                out.set(&format!("github.{k}"), v.clone());
            }
        }
        out
    }

    pub fn cache_file(&self) -> Result<PathBuf, MmError> {
        if self.scoped {
            paths::path(&["state", "pools", &self.id, "github.json"])
        } else {
            paths::path(&["state", "github.json"])
        }
    }

    pub fn load_cache(&self) -> Option<Map<String, Value>> {
        cache_object(&self.cache_file().ok()?)
    }

    fn scope(&self) -> Option<&str> {
        self.scoped.then_some(self.id.as_str())
    }

    pub fn watch_file(&self) -> Result<PathBuf, MmError> {
        watch_file(self.scope())
    }

    pub fn load_watch(&self) -> Map<String, Value> {
        watch_records(
            self.watch_file()
                .ok()
                .and_then(|f| cache_object(&f))
                .as_ref(),
        )
    }

    /// `read(s, now, watch)`.
    pub fn read(
        &self,
        runner: &dyn Runner,
        now: f64,
        watch: &mut Map<String, Value>,
    ) -> Result<Map<String, Value>, MmError> {
        read_all(runner, &self.cfg, now, watch)
    }

    pub fn conditions(
        &self,
        gh: Option<&Value>,
        s: &Settings,
        now: f64,
        owner: &str,
    ) -> Result<Vec<Condition>, MmError> {
        let mut found = conditions(
            usable_snapshot(gh, Some(now)),
            &self.settings(s),
            now,
            owner,
        )?;
        if self.scoped {
            for c in &mut found {
                c.key = format!("{}{}", self.prefix, c.key);
                c.text = format!("pool {}: {}", self.id, c.text);
            }
        }
        Ok(found)
    }

    pub fn good_keys(&self, gh: Option<&Value>) -> Vec<String> {
        good_keys(usable_snapshot(gh, None))
            .into_iter()
            .map(|k| format!("{}{k}", self.prefix))
            .collect()
    }

    pub fn owns(&self, key: &str) -> bool {
        key.strip_prefix(&self.prefix).is_some_and(owns)
    }

    /// `job(s, now)`: one full read in a worker; the watched runs too; writes the cache file.
    pub fn job(&self, runner: &dyn Runner, now: f64) -> Result<Map<String, Value>, MmError> {
        let wf = self.watch_file()?;
        let raw_watch = cache_object(&wf);
        let mut watch = watch_records(raw_watch.as_ref());
        let mut res = read_all(runner, &self.cfg, now, &mut watch)?;
        let malformed = raw_watch.as_ref() != Some(&watch)
            && (raw_watch.is_some() || std::fs::symlink_metadata(&wf).is_ok());
        if malformed && let Some(Value::Object(e)) = res.get_mut("errors") {
            e.insert(
                "watched".into(),
                json!("watched-run state was malformed; unusable entries ignored"),
            );
        }
        let watched = res
            .get("watched")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        save_watch(&watched, self.scope())?;
        write_atomic(
            &self.cache_file()?,
            &pyjson::dumps_sorted(&Value::Object(res.clone())),
        )
        .map_err(|e| io_error(&e))?;
        Ok(res)
    }

    /// `status(gh, s, now, alerts)`: the pool's status record.
    pub fn status(
        &self,
        gh: Option<&Value>,
        s: &Settings,
        now: f64,
        alerts: &[Value],
    ) -> Result<Value, MmError> {
        let gh = usable_snapshot(gh, Some(now));
        let s = self.settings(s);
        let (st, why) = pool_state(gh, &s, now)?;
        let empty = Map::new();
        let b = gh.and_then(|g| sub_map(g, "billing"));
        let r = gh.and_then(|g| sub_map(g, "runs")).unwrap_or(&empty);
        let left = match b {
            Some(b) => pyval::sub(
                s_val(&s, "github.included_minutes")?,
                b.get("minutes").unwrap_or(&Value::Null),
            )?,
            None => Value::Null,
        };
        let rec = json!({"kind": "pool", "time": float(now), "state": st, "reasons": why,
                         "capacity": {"minutes_left": left, "reserve_minutes": s_val(&s, "github.reserve_minutes")?},
                         "load": {"running": r.get("in_progress").cloned().unwrap_or(Value::Null),
                                  "queued": r.get("queued").cloned().unwrap_or(Value::Null)},
                         "alerts": alerts, "read_time": gh.and_then(|g| g.get("time")).cloned().unwrap_or(Value::Null)});
        let Value::Object(m) = rec else {
            return Ok(rec);
        };
        Ok(Value::Object(mm_base::profile::stamp(
            &m,
            None,
            Some(&self.id),
        )))
    }

    pub fn resources(
        &self,
        gh: Option<&Value>,
        s: &Settings,
        now: f64,
    ) -> Result<Vec<Value>, MmError> {
        pool_resources(
            usable_snapshot(gh, Some(now)),
            &self.settings(s),
            now,
            &self.id,
        )
    }

    /// `minutes_left(s, now)`: (minutes, source) from the supervisor's read, else `gh api` now.
    pub fn minutes_left(
        &self,
        runner: &dyn Runner,
        s: &Settings,
        now: f64,
    ) -> Result<(Option<Value>, String), MmError> {
        let s = self.settings(s);
        let included = s_val(&s, "github.included_minutes")?.clone();
        if let Some(gh) = self.load_cache()
            && let Some(Value::Object(billing)) = gh.get("billing")
            && let (Some(t), Some(m)) = (gh.get("time"), billing.get("minutes"))
            && snapshot_number(t)
            && snapshot_number(m)
        {
            let age = now - pyval::num(t).unwrap_or(f64::NAN);
            if (-5.0..s_num(&s, "github.stale_minutes")? * 60.0).contains(&age) {
                return Ok((
                    Some(pyval::sub(&included, m)?),
                    "the supervisor's read".into(),
                ));
            }
        }
        let path = self.cfg.get("billing_path").map(str_of).unwrap_or_default();
        let (rc, out) = gh_run(runner, &["api".to_string(), path], 60.0)?;
        if rc != Some(0) {
            return Ok((None, format!("billing unreadable (gh rc={})", rc_text(rc))));
        }
        let sku = self
            .cfg
            .get("linux_sku")
            .map_or_else(|| "actions linux".to_string(), str_of);
        match parse_billing(&out, &pytime::gm_year_month(now).unwrap_or_default(), &sku) {
            Ok((m, _, _)) => Ok((
                Some(pyval::sub(
                    &included,
                    &pyval::float_checked(dec_float(&m))?,
                )?),
                "gh api now".into(),
            )),
            Err(BillingFailure::Billing(BillingError(e))) => {
                Ok((None, format!("billing unreadable: {e}")))
            }
            Err(BillingFailure::Overflow) => Err(MmError::new(
                "E_BILLING",
                "billing sum overflows the decimal context",
                "check the billing data",
            )),
        }
    }

    /// `guard_args(req)`: the budget guard's arguments from the profile's ci.guard_args; (None, reason) when the
    /// profile has none or the request lacks a value a placeholder needs.
    pub fn guard_args(
        &self,
        req: &Map<String, Value>,
    ) -> Result<(Option<Vec<String>>, Option<String>), MmError> {
        let kind = req.get("kind").map(str_of).unwrap_or_default();
        let tpl = self.cfg.get("guard_args").and_then(Value::as_object);
        let t = tpl.and_then(|t| t.get(&kind).or_else(|| t.get("default")));
        let Some(Value::Array(t)) = t else {
            return Ok((
                None,
                Some(format!("no ci.guard_args for kind {kind} in the profile")),
            ));
        };
        let mut fill: Map<String, Value> = self
            .cfg
            .get("guard_defaults")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let race = if req.get("race").is_some_and(py::truthy) {
            "true"
        } else {
            "false"
        };
        let given = [
            ("kind", Some(json!(kind))),
            (
                "shards",
                Some(json!(str_of(req.get("shards").unwrap_or(&json!(1))))),
            ),
            ("race", Some(json!(race))),
            ("packages", req.get("packages").cloned()),
            ("crate", req.get("crate").cloned()),
            ("diff_base", req.get("diff_base").cloned()),
        ];
        for (k, v) in given {
            if let Some(v) = v.filter(py::truthy) {
                fill.insert(k.into(), v);
            }
        }
        let words: Vec<String> = t.iter().map(str_of).collect();
        let mut need: Vec<String> = Vec::new();
        for w in &words {
            for name in placeholder_names(w) {
                if !need.contains(&name) {
                    need.push(name);
                }
            }
        }
        need.sort();
        let missing: Vec<String> = need
            .iter()
            .filter(|n| !fill.get(*n).is_some_and(py::truthy))
            .cloned()
            .collect();
        if !missing.is_empty() {
            let flags: Vec<String> = missing
                .iter()
                .map(|n| format!("--{}", n.replace('_', "-")))
                .collect();
            return Ok((
                None,
                Some(format!(
                    "{kind} needs {} for the guard",
                    flags.join(" and ")
                )),
            ));
        }
        let mut out = Vec::new();
        for w in &words {
            out.push(pyval::format_named(w, &fill).map_err(|e| format_error(&e))?);
        }
        Ok((Some(out), None))
    }

    /// `guard(args)`: run the profile's budget guard (MM_GUARD in tests): (rc, its last output line).
    pub fn guard(&self, gargs: &[String]) -> (i32, String) {
        let mut full: Vec<String> = match paths::env_var("MM_GUARD") {
            Some(c) => vec![c],
            None => match self.cfg.get("guard_argv") {
                Some(Value::Array(a)) => a.iter().map(str_of).collect(),
                _ => Vec::new(),
            },
        };
        full.extend(gargs.iter().cloned());
        let cwd = self
            .cfg
            .get("guard_cwd")
            .filter(|v| py::truthy(v))
            .map(str_of);
        run_capture(&full, 120.0, cwd.as_deref())
    }

    /// `commands(req, gargs, watch_cmd)`: the push/dispatch or scratch commands to print (never run).
    pub fn commands(
        &self,
        req: &Map<String, Value>,
        gargs: &[String],
        watch_cmd: &str,
    ) -> Result<Vec<String>, MmError> {
        let kind = req.get("kind").map(str_of).unwrap_or_default();
        let sha = req
            .get("sha")
            .filter(|v| py::truthy(v))
            .map_or_else(|| "<sha>".to_string(), str_of);
        let branch = match req.get("branch").filter(|v| py::truthy(v)) {
            Some(b) => str_of(b),
            None => format!("scratch-{kind}-{}", py::slice(&sha, None, Some(8))),
        };
        let mut fill = Map::new();
        fill.insert("sha".into(), json!(sha));
        fill.insert("branch".into(), json!(branch));
        let mut quoted = Map::new();
        quoted.insert("sha".into(), json!(py::shlex_quote(&sha)));
        quoted.insert("branch".into(), json!(py::shlex_quote(&branch)));
        let fmt = |key: &str, values: &Map<String, Value>| -> Result<String, MmError> {
            let t = self.cfg.get(key).map(str_of).ok_or_else(|| {
                MmError::new(
                    "E_PROFILE",
                    format!("pool {} has no {key}", self.id),
                    "correct the profile; mm check",
                )
            })?;
            pyval::format_named(&t, values).map_err(|e| format_error(&e))
        };
        let dispatch = match self.cfg.get("dispatch_kinds") {
            Some(Value::Array(k)) => k.iter().any(|x| x.as_str() == Some(kind.as_str())),
            _ => false,
        };
        if dispatch {
            let mut disp = Vec::new();
            if let Some(Value::Array(a)) = self.cfg.get("dispatch_argv") {
                for x in a {
                    disp.push(
                        pyval::format_named(&str_of(x), &fill).map_err(|e| format_error(&e))?,
                    );
                }
            }
            disp.extend(gargs.iter().cloned());
            let joined: Vec<String> = disp.iter().map(|x| py::shlex_quote(x)).collect();
            return Ok(vec![
                fmt("push_command", &quoted)?,
                joined.join(" "),
                watch_cmd.to_string(),
            ]);
        }
        Ok(vec![
            fmt("scratch_command", &quoted)?,
            watch_cmd.to_string(),
        ])
    }
}

/// `re.findall(r"\{(\w+)\}", word)`.
fn placeholder_names(w: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = w.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let next = i.saturating_add(1);
        if chars.get(i) == Some(&'{') {
            let mut j = next;
            while chars.get(j).is_some_and(|c| py::is_word(*c)) {
                j = j.saturating_add(1);
            }
            if j > next && chars.get(j) == Some(&'}') {
                out.push(chars.get(next..j).unwrap_or(&[]).iter().collect());
                i = j.saturating_add(1);
                continue;
            }
        }
        i = next;
    }
    out
}

fn format_error(e: &FormatError) -> MmError {
    match e {
        FormatError::Missing(k) => MmError::new(
            "E_PROFILE",
            format!("template needs {}", py::repr_str(k)),
            "correct the profile; mm check",
        ),
        FormatError::Other(t) => MmError::new(
            "E_PROFILE",
            format!("template unusable: {t}"),
            "correct the profile; mm check",
        ),
    }
}

/// `subprocess.run(full, capture_output=True, text=True, timeout=..., cwd=...)`: (returncode, the last line of
/// stdout + stderr, stripped); a failure to start or a timeout is (2, `str(e)[:200]`).
///
/// It runs through mm-read's runner (`mm_read::run_capture`): one deadline over the exit and the end of both pipes
/// (a descendant that keeps a pipe open is a timeout, never an unbounded wait; R3b B6), mm-base's environment
/// overrides (R3b S5), stdin inherited as in Python, the stop registry, and no process-group kill here (R8: a group
/// kill only inside mm-read's run helper).
pub fn run_capture(full: &[String], timeout: f64, cwd: Option<&str>) -> (i32, String) {
    let Some(exe) = full.first() else {
        // Popen([]): IndexError
        return (2, "list index out of range".to_string());
    };
    match mm_read::run_capture(full, timeout, cwd.map(std::path::Path::new), None) {
        mm_read::Captured::Done { rc, stdout, stderr } => {
            let both = crate::exec::universal_newlines(&format!(
                "{}{}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            ));
            let lines = pyval::splitlines(py::strip(&both, None));
            (rc, lines.last().cloned().unwrap_or_default())
        }
        mm_read::Captured::Spawn(e) => {
            // Python names the working folder in the OSError when the chdir failed, else the program
            let named = match cwd {
                Some(c) if !std::path::Path::new(c).is_dir() => c,
                _ => exe.as_str(),
            };
            (2, cut200(&py::oserror_text(&e, Some(named))))
        }
        mm_read::Captured::Timeout => {
            let shown: Vec<String> = full.iter().map(|x| py::repr_str(x)).collect();
            (
                2,
                cut200(&format!(
                    "Command '[{}]' timed out after {} seconds",
                    shown.join(", "),
                    py::float_repr(timeout).trim_end_matches(".0")
                )),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn billing_refuses_what_the_shared_reader_refuses() {
        // R3b B5: NaN is no zero sum; a lone surrogate is no repaired text
        for t in [
            r#"{"usageItems":[],"ignored":NaN}"#,
            r#"{"usageItems":[],"note":"\ud800"}"#,
        ] {
            assert!(
                matches!(
                    parse_billing(t, "2026-11", "actions linux"),
                    Err(BillingFailure::Billing(BillingError(ref e))) if e.starts_with("billing is not JSON: ")
                ),
                "{t}"
            );
        }
    }

    #[test]
    fn billing_tiny_exponent_is_bounded() {
        // R3b B4: Python gives the sums (0, 0E-1000026, 0) without an allocation per discarded position
        let t = r#"{"usageItems":[{"date":"2026-11-01","product":"actions","sku":"actions linux","grossAmount":1e-100000000000000000}]}"#;
        let (m, g, n) = parse_billing(t, "2026-11", "actions linux").unwrap();
        assert_eq!(
            (m.to_sci(), g.to_sci(), n.to_sci()),
            ("0".into(), "0E-1000026".into(), "0".into())
        );
    }

    #[test]
    fn billing_examples() {
        let t = r#"{"usageItems": [{"date": "2026-10-01T00:00:00Z", "product": "actions", "sku": "Actions Linux", "quantity": 1200, "grossAmount": 4.8, "netAmount": 0}, {"date": "2026-10-02T00:00:00Z", "product": "Actions", "sku": "Actions storage", "quantity": 1.5, "grossAmount": 4.987e-06, "netAmount": 0}]}"#;
        let (m, g, n) = parse_billing(t, "2026-10", "actions linux").unwrap();
        assert_eq!(
            (
                m.normalize().fmt_f(),
                g.normalize().fmt_f(),
                n.normalize().fmt_f()
            ),
            ("1200".into(), "4.800004987".into(), "0".into())
        );
        let bad = r#"{"usageItems": [{"date": "2026-10-01", "product": "actions", "sku": "x", "grossAmount": "4.8"}]}"#;
        assert_eq!(
            parse_billing(bad, "2026-10", "actions linux"),
            Err(BillingFailure::Billing(BillingError(
                "grossAmount of x is not a number: '4.8'".into()
            )))
        );
        let neg = r#"{"usageItems": [{"date": "2026-10-01", "product": "actions", "sku": "x", "grossAmount": -1e5}]}"#;
        assert_eq!(
            parse_billing(neg, "2026-10", "actions linux"),
            Err(BillingFailure::Billing(BillingError(
                "grossAmount of x is not usable: -1E+5".into()
            )))
        );
        assert!(matches!(parse_billing("<html>", "2026-10", "a"),
                         Err(BillingFailure::Billing(BillingError(t))) if t.starts_with("billing is not JSON: Expecting value")));
    }

    #[test]
    fn placeholders() {
        assert_eq!(
            placeholder_names("--x={kind}/{diff_base}{a.b}"),
            vec!["kind", "diff_base"]
        );
    }

    #[test]
    fn ownership() {
        assert!(owns("GH_FAIL:12") && owns("GUARD") && !owns("GUARD_KILL"));
    }
}
